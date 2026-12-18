// @vitest-environment jsdom
import { createRequire } from 'node:module';

import { createRawSnippet, flushSync, mount, unmount, type ComponentProps } from 'svelte';
import type { AddressInfo, RawData, WebSocketServer as Server } from 'ws';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

/**
 * `ws` by its CommonJS entry, because this file runs in jsdom and the
 * package's `browser` field resolves the import to a client-only shim with no
 * server in it. The page needs a DOM to mount into and a real socket to talk
 * to, and this is the one line that gets both.
 */
const { WebSocketServer, WebSocket: ClientSocket } = createRequire(import.meta.url)('ws') as {
  WebSocketServer: typeof Server;
  WebSocket: unknown;
};

/**
 * The page's client socket, from the same place.
 *
 * Node's own `WebSocket` and jsdom's `Event` are two different `Event` classes,
 * and the one undici builds its frames with is not the one a jsdom document
 * dispatches, so the connect throws inside Node before the page sees anything.
 * `ws`'s client takes the global's place for this file.
 */
(globalThis as { WebSocket?: unknown }).WebSocket = ClientSocket;

import { get, writable, type Writable } from 'svelte/store';

import { forgetAsk, noteAsk, retireFor } from '../ask-ledger';
import { pendingAsksFor } from '../ask-ledger.testing';
import { git } from '../chat/git.svelte';
import { outputs } from '../chat/outputs.svelte';
import { Chat } from '../chat/conversation';
import { conversationsFor, places } from '../chat/conversations';
import { list, setMeasured } from '../chat/testing/records';
import { installResizeObserver, resized } from '../chat/testing/viewport';
import { homeWire } from '../dev/fixture.data';
import sessionFixture from '../dev/fixtures/session.json';
import type {
  AskEvent,
  ServerMessage,
  SessionUpdate,
  SnapshotProvenance,
  Subject,
} from '../protocol';
import { PROTOCOL_VERSION, SUBSCRIBE_TURNS, seatOfSubject, subjectKey } from '../protocol';
import type { Route } from '../routes';
import Router from '../shell/Router.svelte';
import { connect, MAX_RETRY_MS, type Connection, type ConnectionStatus } from '../socket';
import { Stores, type Store, type StoreState, type StoreValue } from '../stores';
import { DEFAULT_SETTINGS, type SessionSlot } from '../wire/types';
import { REPLACES } from './apply';
import { clearReview, releaseSeat, rereadSeat, watchSession, type SessionRead } from './live';
import Session from './Session.svelte';
import { StreamGate } from './stream';
import Routes from './testing/Routes.svelte';
import type { SessionRecord } from './wire';

// This is the one page mounted over a REAL connection, so it drives the
// column's store and status branches too - and its record is frozen where the
// class publishes it, like every other file that mounts the column.
vi.mock('../chat/conversation', async (importOriginal) => {
  const { frozenConversation } = await import('../chat/testing/frozen');
  return frozenConversation(await importOriginal<typeof import('../chat/conversation')>());
});

// **The list is a stub here too, so the rows draw.** jsdom performs no layout,
// and `virtua` draws nothing until its viewport has been measured - a switch
// asserted on the drawn conversation would read an empty list either way.
vi.mock('virtua/svelte', async () => {
  const { default: List } = await import('../chat/testing/List.svelte');
  return { VList: List };
});

/**
 * **The replay order is observable only through the fold calls.** A
 * page-only moment and a take frame touch disjoint record fields, so the
 * final record looks the same whichever order they replay in; this records
 * the order for the one case that asserts arrival-order replay.
 */
const applyOrder = vi.hoisted(() => ({ recording: false, calls: [] as string[] }));

vi.mock('./apply', async (importOriginal) => {
  const actual = await importOriginal<typeof import('./apply')>();
  return {
    ...actual,
    applyUpdate: (held: SessionRecord, update: SessionUpdate) => {
      if (applyOrder.recording) {
        applyOrder.calls.push(`moment:${actual.variantOf(update)[0] ?? '?'}`);
      }
      return actual.applyUpdate(held, update);
    },
    applyTake: (held: SessionRecord, update: SessionUpdate) => {
      if (applyOrder.recording) {
        applyOrder.calls.push(`take:${actual.variantOf(update)[0] ?? '?'}`);
      }
      return actual.applyTake(held, update);
    },
  };
});

/**
 * The page over a REAL socket, which is the only arrangement the unit tests
 * cannot reach.
 *
 * **`render` from `svelte/server` runs no effects, so every case in
 * `Session.test.ts` draws a page with NO record** - and the record is where
 * eight of the nine sections, the header's four facts and the account chip come
 * from. This is the test that sees the populated page, and the two defects that
 * reached the browser first were both in that gap: a subject compared by
 * identity rather than by key, and a Slack target narrowed against an object
 * the socket never sends.
 */
// The column's list is `virtua`'s, and a Router-mounted page draws it: jsdom
// has no ResizeObserver to offer it.
installResizeObserver();

const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

/** A forge that answers the two subjects a session page watches. */
async function stubServer(
  session: unknown,
  conversations: Record<string, unknown[]> = {},
  home: typeof homeWire = homeWire,
  options: { holdOlder?: boolean; refuseSeat?: boolean } = {},
) {
  // **A `::` listener can share a port with a v4 one**, and the page's v4 dial
  // then lands on that process; bind the address the page dials.
  const server = new WebSocketServer({ host: '127.0.0.1', port: 0 });
  await new Promise((resolve) => server.once('listening', resolve));
  const { port } = server.address() as AddressInfo;

  const received: Subscribe[] = [];
  const gone: Subscribe[] = [];
  /** Every history read the client sent, which is what a walk above the page is. */
  const reads: Subscribe[] = [];
  const shown: (SessionSlot | null)[] = [];
  /**
   * Every message the page sent, in the order it landed: a seat subscribe's
   * key, or a showing's seat. **The seam a switch's order is read at**: the
   * shell's catch-up joins a seat's own ask only while that ask is out, which
   * is this order and nothing else `client/src-tauri/src/bridge.rs` sees.
   */
  const trail: string[] = [];
  const held: { socket: import('ws').WebSocket; before: string }[] = [];
  const sockets = new Set<import('ws').WebSocket>();
  server.on('connection', (socket) => {
    sockets.add(socket);
    socket.on('close', () => sockets.delete(socket));
    const greeting: ServerMessage = {
      kind: 'greeting',
      version: PROTOCOL_VERSION,
      settings: DEFAULT_SETTINGS,
    };
    socket.send(JSON.stringify(greeting));
    socket.on('message', (data) => {
      const message = JSON.parse(text(data)) as Subscribe;
      if (message.kind === 'showing') {
        shown.push(message.seat ?? null);
        if (message.seat !== null && message.seat !== undefined) {
          trail.push(`showing ${subjectKey({ session: message.seat })}`);
        }
        return;
      }
      if (
        message.kind === 'subscribe' &&
        typeof message.what === 'object' &&
        message.what !== null
      ) {
        trail.push(`subscribe ${subjectKey(message.what as Subject)}`);
      }
      if (message.kind === 'unsubscribe') {
        gone.push(message);
        return;
      }
      // The column pages for its history on the way up, so a stub that never
      // answers holds it in its loading state and nothing under the header
      // draws - the strip and the queue included.
      if (message.kind === 'more') {
        reads.push(message);
        const asked = (message as { conversation?: SessionSlot }).conversation ?? ORCHESTRATOR;
        const key = subjectKey({ session: asked });
        // An older ask can be held open, so a test can read the page in its
        // flight; the newest page is always answered, or nothing would draw.
        if (options.holdOlder && message.before !== null && message.before !== undefined) {
          held.push({ socket, before: message.before });
          return;
        }
        const turns =
          conversations[key] ??
          (session as { conversation: { turns: unknown[] } }).conversation.turns;
        socket.send(
          JSON.stringify({
            kind: 'page',
            conversation: asked,
            turns,
            // A held stack needs a handle for the reader's ask to carry, and
            // a null one ends the walk before an older ask can be made.
            cursor: options.holdOlder && message.before === null ? 'c1' : null,
          } satisfies ServerMessage),
        );
        return;
      }
      if (message.kind !== 'subscribe') return;
      received.push(message);
      // **A session snapshot carries that seat's newest page** (#2420), which
      // is what the real server answers a subscribe with - so the per-seat
      // override the test hands this stub has to ride it, not only the `more`.
      const what = message.what;
      if (
        options.refuseSeat === true &&
        what !== null &&
        typeof what === 'object' &&
        'session' in what
      ) {
        // The refusal a lagging fold gives (#2514), in the server's own words:
        // no snapshot follows it, and the seat itself is what was refused.
        socket.send(
          JSON.stringify({
            kind: 'error',
            what: 'subscribe',
            why: `the seat's stream has not settled for ${ORCHESTRATOR.org}/${ORCHESTRATOR.project}/${ORCHESTRATOR.label}; the fold has not applied its replay, whose window an answer would be missing`,
            seat: ORCHESTRATOR,
            dispatch_id: null,
            ...(typeof (message as unknown as { ask?: unknown }).ask === 'number'
              ? { ask: (message as unknown as { ask: number }).ask }
              : {}),
          } satisfies ServerMessage),
        );
        return;
      }
      let body: unknown = session;
      if (what === 'home') {
        body = home;
      } else if (what !== null && typeof what === 'object' && 'session' in what) {
        const key = subjectKey(what as { session: SessionSlot });
        const turns =
          conversations[key] ??
          (session as { conversation: { turns: unknown[] } }).conversation.turns;
        body = {
          ...(session as object),
          conversation: {
            ...(session as { conversation: object }).conversation,
            turns,
            // The snapshot is the page a `more` would answer, handle and all
            // (#2420); a held stack needs a cursor for the reader's ask.
            cursor: options.holdOlder ? 'c1' : null,
          },
        };
      }
      const snapshot: ServerMessage = {
        kind: 'snapshot',
        subject: message.what as ServerMessage extends { subject: infer S } ? S : never,
        ask:
          typeof (message as unknown as { ask?: unknown }).ask === 'number'
            ? (message as unknown as { ask: number }).ask
            : 0,
        data: body,
      };
      socket.send(JSON.stringify(snapshot));
    });
  });

  return {
    url: `ws://127.0.0.1:${port}/socket`,
    /** Every subscribe the client made, which is where the answering role is declared. */
    received,
    /** Every unsubscribe the client sent: the other half of the count. */
    gone,
    /** Every `more` the client sent: a history read, newest page or older. */
    reads,
    /** The shown seat after every `showing` frame, in order. */
    shown,
    /** Every seat subscribe and showing, in the order they landed. */
    trail,
    /**
     * Drop every socket the client holds, as a laptop left open overnight
     * does: the client reconnects on its own, and nothing about it is asked.
     */
    drop() {
      for (const socket of sockets) socket.terminate();
    },
    /** How many older asks this server is holding open. */
    heldCount: () => held.length,
    /** Answer every older ask this server held, with the history's end. */
    answerHeld() {
      for (const entry of held.splice(0)) {
        entry.socket.send(
          JSON.stringify({
            kind: 'page',
            conversation: ORCHESTRATOR,
            turns: [],
            cursor: null,
          } satisfies ServerMessage),
        );
      }
    },
    /** Push one frame the way the server would: an update on the seat. */
    push(message: ServerMessage) {
      for (const socket of sockets) socket.send(JSON.stringify(message));
    },
    async close() {
      for (const socket of sockets) socket.terminate();
      await new Promise((resolve) => server.close(resolve));
    },
  };
}

/** One subscribe as the client sent it. */
interface Subscribe {
  kind: string;
  what?: unknown;
  answering?: boolean;
  /** A `more`'s handle: null for the newest page, a cursor for an older one. */
  before?: string | null;
  /** A `showing` frame's seat: null is "nothing of mine is on screen". */
  seat?: SessionSlot | null;
}

function text(data: RawData): string {
  if (Array.isArray(data)) return Buffer.concat(data).toString('utf8');
  if (data instanceof ArrayBuffer) return Buffer.from(data).toString('utf8');
  return data.toString('utf8');
}

/** The page as a reader reads it. */
const drawn = (): string => document.body.innerHTML;

/**
 * How long a wait may run before it is a failure rather than a slow machine.
 *
 * **Every wait here is a socket hop on the loopback plus a paint**, and what
 * the waits follow is the operating point: a drop resets the client's backoff,
 * so the re-ask they wait on rides `RETRY_MS` and lands in tens of
 * milliseconds. The corner the deadline has to clear is a connection that has
 * failed repeatedly, where the delay has doubled to `MAX_RETRY_MS` - derived
 * from it rather than restated, so raising that ceiling cannot silently
 * shorten every wait in this file. The 60 x 5 ms budget this replaces was the
 * quiet-machine figure, and a loaded `just check` ran it out.
 */
const WAIT_MS = MAX_RETRY_MS + 1_000;

/**
 * How long a claim that nothing was sent is held open: the span a frame needs
 * to arrive and be recorded, at the 60 x 5 ms the old silent `settle` burned
 * whether or not anything drew.
 */
const QUIET_MS = 300;

// A case can carry several waits in sequence, so the file's deadline is a sum
// rather than one wait: vitest's five-second default leaves nothing for the
// test's own work once two of them run long.
vi.setConfig({ testTimeout: 20_000 });

/**
 * Let a snapshot land: a launch is a promise chain over a socket.
 *
 * The marker is the facts row, which the record's own header draws. The
 * `data-k="sec-"` rows this waited on went with the inspector on 2026-10-07;
 * the silent return this replaces hid that they were gone.
 */
async function settle(budgetMs: number = WAIT_MS): Promise<void> {
  const deadline = Date.now() + budgetMs;
  while (Date.now() < deadline) {
    flushSync();
    await new Promise((resolve) => setTimeout(resolve, 5));
    flushSync();
    if (document.querySelector('.sess .facts') !== null) return;
  }
  throw new Error("timed out waiting for the seat's record to draw");
}

/**
 * Hold a quiet window, for a claim that nothing was sent.
 *
 * **This waits on nothing drawing** - the page is already drawn, and what the
 * window buys is the span a frame needs to arrive and be recorded, so the
 * absence asserts about the socket rather than about the instant the read
 * happened. `settle` cannot serve here: it returns as soon as the record has
 * drawn, which is a few milliseconds in.
 */
async function quiet(ms: number = QUIET_MS): Promise<void> {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    flushSync();
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
  flushSync();
}

/**
 * Let a predicate hold, over a bounded number of paints.
 *
 * **A `history.back()` is an asynchronous browser event**, and one tick is a
 * race the CI machine schedules differently from a dev machine - the round
 * where the palette's entry hand-off landed passed locally on one tick and
 * failed there. The condition is what is waited on, never the tick, and a
 * budget that runs out is a named failure rather than a silent return.
 *
 * The budget is a parameter so a case can bound a wait that is not a hop -
 * the wait's own self-check below - and every case that waits on the page
 * takes the file's.
 */
async function until(ok: () => boolean, what: string, budgetMs: number = WAIT_MS): Promise<void> {
  const deadline = Date.now() + budgetMs;
  while (Date.now() < deadline) {
    flushSync();
    if (ok()) return;
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
  throw new Error(`timed out waiting for ${what}`);
}

let app: Record<string, unknown> | null = null;
let server: Awaited<ReturnType<typeof stubServer>> | null = null;
let connection: Connection | null = null;

afterEach(async () => {
  // The clock goes back to real FIRST: a case that froze it would otherwise
  // run the teardown below - a socket close, an unmount - on fake time.
  vi.useRealTimers();
  if (app !== null) await unmount(app);
  app = null;
  connection?.close();
  connection = null;
  await server?.close();
  server = null;
  document.body.innerHTML = '';
  git.show(null);
  git.sync(null);
  // And a case that hid the page must not leave it hidden for the next one.
  delete (document as { hidden?: boolean }).hidden;
});

/** Make the page hidden, as a covered window or a background tab is. */
function hidePage(): void {
  Object.defineProperty(document, 'hidden', { configurable: true, value: true });
}

/**
 * The real socket, with the ask ledger emulated while the transport slice is
 * not yet on this branch.
 *
 * The integrated transport mints ask ids and reports them through `onAsk`;
 * until that slice lands the page tests still need a page's subscribe and
 * range asks tracked, so the wrapper mints ids and stamps the echoed ask on
 * the inbound answer the way the server does. With a transport that already
 * declares `onAsk` this is a no-op.
 */
function dial(url: string): ReturnType<typeof connect> {
  const raw = connect(url);
  if (typeof (raw as { onAsk?: unknown }).onAsk === 'function') return raw;
  const askListeners = new Set<(event: AskEvent) => void>();
  const pending: { ask: number; seat: SessionSlot; kind: 'subscribe' | 'range' }[] = [];
  let nextAsk = 1;
  const same = (a: SessionSlot, b: SessionSlot): boolean =>
    a.org === b.org && a.project === b.project && a.label === b.label;
  const emit = (event: AskEvent): void => {
    for (const fn of askListeners) fn(event);
  };
  const mint = (seat: SessionSlot | null, kind: 'subscribe' | 'range'): void => {
    if (seat === null) return;
    const ask = nextAsk;
    nextAsk += 1;
    pending.push({ ask, seat, kind });
    emit({ seat, ask, kind, state: 'sent' });
  };
  const stamped = new WeakMap<ServerMessage, ServerMessage>();
  const wrapped = {
    ...raw,
    subscribe: (what: Subject, options?: Parameters<typeof raw.subscribe>[1]) => {
      const store = raw.subscribe(what, options);
      mint(seatOfSubject(what), 'subscribe');
      return store;
    },
    refresh: (what: Subject, options?: Parameters<typeof raw.refresh>[1]) => {
      const ok = raw.refresh(what, options);
      if (ok) mint(seatOfSubject(what), 'subscribe');
      return ok;
    },
    relist: (what: Subject, options?: Parameters<typeof raw.relist>[1]) => {
      raw.relist(what, options);
      mint(seatOfSubject(what), 'subscribe');
    },
    seatRange: (slot: SessionSlot, epoch: string | null, from: number, to: number) => {
      const ok = raw.seatRange(slot, epoch, from, to);
      if (ok) mint(slot, 'range');
      return ok;
    },
    onAsk: (fn: (event: AskEvent) => void) => {
      askListeners.add(fn);
      return () => askListeners.delete(fn);
    },
    onMessage: (fn: (message: ServerMessage) => void) =>
      raw.onMessage((message) => {
        let out = stamped.get(message);
        if (out === undefined) {
          out = message;
          if (message.kind === 'snapshot') {
            if (message.provenance !== undefined) {
              stamped.set(message, out);
              fn(out);
              return;
            }
            const seat = seatOfSubject(message.subject);
            const ask =
              typeof message.ask === 'number' && message.ask > 0 ? message.ask : undefined;
            if (ask === undefined) {
              const at = pending.findIndex(
                (entry) => entry.kind === 'subscribe' && seat !== null && same(entry.seat, seat),
              );
              if (at >= 0) {
                const [entry] = pending.splice(at, 1);
                if (entry !== undefined) out = { ...message, ask: entry.ask };
              }
            } else {
              const at = pending.findIndex((entry) => entry.ask === ask);
              if (at >= 0) pending.splice(at, 1);
            }
          }
          if (
            message.kind === 'error' &&
            message.what === 'seat_range' &&
            message.seat != null &&
            message.ask === undefined
          ) {
            const at = pending.findIndex(
              (entry) => entry.kind === 'range' && same(entry.seat, message.seat as SessionSlot),
            );
            if (at >= 0) {
              const [entry] = pending.splice(at, 1);
              if (entry !== undefined) out = { ...message, ask: entry.ask };
            }
          }
          stamped.set(message, out);
        }
        fn(out);
      }),
  };
  return wrapped;
}

/** Mount the page against a socket answering with `session`. */
async function open(
  session: unknown,
  wire: typeof homeWire = homeWire,
  props: Record<string, unknown> = {},
): Promise<void> {
  server = await stubServer(session);
  connection = dial(server.url);
  app = mount(Session, {
    target: document.body,
    props: { slot: ORCHESTRATOR, connection, wire, ...props },
  });
  await settle();
}

/**
 * Whether a received message is a SEAT subscribe.
 *
 * **The board is an object subject too**, so an object test alone would count
 * a project's board as a seat's subscription.
 */
function isSeatSubscribe(message: Subscribe): boolean {
  return (
    message.kind === 'subscribe' &&
    typeof message.what === 'object' &&
    message.what !== null &&
    'session' in message.what
  );
}

/** What the client asked the server for, of the seat's own subject. */
function seatSubscribe(): Subscribe | undefined {
  return server?.received.find(isSeatSubscribe);
}

/**
 * The newest subscribe of the seat's own subject.
 *
 * By subject rather than by position in the received list: the connection
 * takes its `dictate` subscription when it opens, so a seat's first ask is no
 * longer the first message the server received.
 */
function lastSeatSubscribe(): Subscribe | undefined {
  return server?.received.filter(isSeatSubscribe).at(-1);
}

/** How many times the client subscribed the seat, which is the count a journey is read by. */
function seatSubscribes(): number {
  return server?.received.filter(isSeatSubscribe).length ?? 0;
}

/** One assistant frame saying `text`, which a page carries as a turn's words. */
function say(text: string): unknown {
  return {
    type: 'assistant',
    message: {
      id: `m-${text}`,
      role: 'assistant',
      model: 'claude-opus-5',
      content: [{ type: 'text', text }],
    },
  };
}

/** How many times the client subscribed ONE seat, by its key. */
function seatSubscribesOf(slot: SessionSlot): number {
  const want = subjectKey({ session: slot });
  return (
    server?.received.filter(
      (message) => isSeatSubscribe(message) && subjectKey(message.what as Subject) === want,
    ).length ?? 0
  );
}

/** How many times the client gave ONE seat back. */
function seatUnsubscribesOf(slot: SessionSlot): number {
  const want = subjectKey({ session: slot });
  return (
    server?.gone.filter(
      (message) => typeof message.what === 'object' && subjectKey(message.what as Subject) === want,
    ).length ?? 0
  );
}

/** Leave the page, keeping the connection it was reading through. */
async function leave(): Promise<void> {
  if (app === null) throw new Error('nothing is mounted to leave');
  await unmount(app);
  app = null;
}

/** Come back to the seat over the connection the last visit left. */
function revisit(extra: Record<string, unknown> = {}): void {
  if (connection === null) throw new Error('a revisit needs the connection its last visit made');
  app = mount(Session, {
    target: document.body,
    props: { slot: ORCHESTRATOR, connection, wire: homeWire, ...extra },
  });
}

/**
 * The props a mounted shell needs, for the tests that go through the Router.
 *
 * The Router is the mount the app makes: it hands the session page its
 * conversation and composer columns, which is the arrangement `Session`
 * mounted on its own does not reach.
 */
function routerProps(
  home: typeof homeWire = homeWire,
): Omit<ComponentProps<typeof Router>, 'route'> {
  if (connection === null) throw new Error('the Router needs the connection the case made');
  return {
    settings: DEFAULT_SETTINGS,
    address: server?.url ?? '',
    home: { wire: home, refused: null, failed: null, report: null },
    failure: null,
    connected: true,
    connection,
    notice: null,
    onconnect: () => undefined,
  };
}

describe('the session page over a socket', () => {
  it('draws the seat record the server answered with', async () => {
    await open(sessionFixture);

    // The tree row is the page's own reader of the record, so its store
    // holding the fixture's branch is the record reaching the page.
    expect(git.strip()?.label, 'the seat record never reached the page').toContain('worktree-pr');
    const facts = document.querySelector('.sess .facts');
    expect(facts?.textContent, 'the header drew no facts from the record').toContain('max');
  });

  /** **The record's engine reaches the rail's stamp.** The decoder and the
   *  Rail are each tested alone; this is the page line joining them, so a
   *  page that never passes the record's engine draws no stamp at all. */
  it("draws the engine the record's header names", async () => {
    const withEngine = {
      ...sessionFixture,
      header: { ...sessionFixture.header, engine: 'cli' },
    };
    await open(withEngine);

    expect(
      document.querySelector('.rfoot')?.textContent,
      'the rail never received the engine the record named',
    ).toContain('engine CLI');
    expect(
      document.querySelector('.rfoot')?.textContent,
      'and draws nothing but the value the server named',
    ).not.toContain('engine claude');
  });

  /**
   * **A refused seat subscribe is drawn, in the server's own words.**
   *
   * The page held the refusal and never drew it: the conversation copy still
   * answered the chat's own `more`, so the page read as a seat with nothing
   * said rather than one forge would not answer for. The line is the seat's,
   * so it draws whether or not the chat holds a page.
   */
  it("draws the server's refusal for the seat, over the conversation it still holds", async () => {
    server = await stubServer(sessionFixture, {}, homeWire, { refuseSeat: true });
    connection = dial(server.url);
    app = mount(Router, {
      target: document.body,
      props: { route: { name: 'session', slot: ORCHESTRATOR }, ...routerProps() },
    });

    await until(
      () =>
        drawn().includes('This forge would not answer for the seat') && drawn().includes('hello'),
      'the refusal to draw over the conversation',
    );
    expect(drawn(), "the refusal drew without the server's own words").toContain(
      'has not applied its replay',
    );
  });

  /**
   * **The column's edge states hang off the conversation's own box**, not the
   * page's column, where they would land behind the seat's header. Both are
   * drawn only in a state - the loading line while an older page is in
   * flight, the way back while the reader is off the foot - so this drives
   * the one gesture that shows both at once: a reader reaching the top of a
   * history whose answer the server holds.
   */
  it('draws the loading line and the way back inside the conversation box', async () => {
    // Two turns, because a first page holding only one is a fresh open's
    // fill: it asks for the history above on its own, and that ask is not the
    // reader's. The gesture under test needs the reader to be the asker.
    const first = (sessionFixture as { conversation: { turns: unknown[] } }).conversation.turns[0];
    const second = {
      key: 'second',
      messages: [
        { type: 'user', message: { role: 'user', content: [{ type: 'text', text: 'again' }] } },
      ],
    };
    server = await stubServer(
      sessionFixture,
      { [subjectKey({ session: ORCHESTRATOR })]: [first, second] },
      homeWire,
      { holdOlder: true },
    );
    connection = dial(server.url);
    app = mount(Router, {
      target: document.body,
      props: { ...routerProps(), route: { name: 'session', slot: ORCHESTRATOR } },
    });
    await settle();

    const box = document.querySelector('.conv-body');
    expect(box, 'the page drew no conversation box').not.toBeNull();
    expect(box?.querySelector('.conv'), 'the conversation is not inside the box').not.toBeNull();

    // jsdom reports no layout, so the list is told the tall history and the
    // room it scrolls in: without them a reader at 0 is at the foot of a
    // zero-height list, which re-arms the follow instead of taking it off.
    // The size change then re-pins the foot, which is the landing the reader
    // moves away from.
    setMeasured(500, 320);
    resized();
    flushSync();

    // The open's own refreshes can still be in flight when the page first
    // draws, and an ask already out swallows this one, so the reader pulls
    // until the ask gets out.
    await until(() => {
      if (box?.querySelector('.older-loading') !== null) return true;
      list()?.scrolledTo(0, 500, 320);
      flushSync();
      return false;
    }, "the reader's older ask to go out");
    expect(
      server.heldCount(),
      "no older ask went: the reader's pull never reached the server",
    ).toBe(1);
    expect(
      box?.querySelector('.older-loading'),
      'the ask is out and the loading line did not draw inside the conversation box',
    ).not.toBeNull();
    expect(
      box?.querySelector('.follow'),
      'the way back did not draw inside the conversation box',
    ).not.toBeNull();

    server.answerHeld();
    await until(
      () => document.querySelector('.older-loading') === null,
      'the held page to settle the loading line',
    );
  });

  /**
   * The tab's name is the shell's own effect, so only a mounted shell shows
   * it: the server-rendered Router suite never runs effects. An orchestrator's
   * seat names its project, a thread's adds the thread's label.
   */
  it('names the tab after the seat the route holds', async () => {
    server = await stubServer(sessionFixture);
    connection = dial(server.url);
    const props = {
      settings: DEFAULT_SETTINGS,
      address: server.url,
      home: { wire: homeWire, refused: null, failed: null, report: null },
      failure: null,
      connected: true,
      connection,
      notice: null,
      onconnect: () => undefined,
    };
    app = mount(Router, {
      target: document.body,
      props: { ...props, route: { name: 'session', slot: ORCHESTRATOR } },
    });
    await settle();
    expect(document.title, "an orchestrator's tab is its project").toBe('proj');

    await unmount(app);
    document.body.innerHTML = '';
    app = mount(Router, {
      target: document.body,
      props: { ...props, route: { name: 'session', slot: { ...ORCHESTRATOR, label: 'w1' } } },
    });
    await settle();
    expect(document.title, 'a thread adds its own label').toBe('proj \u{b7} w1');
  });

  /**
   * **The count is the conversation's, so the header reads it off
   * `conversation` and not off `header`** - and the view this client replaced
   * drew it on the row that carries the context figure, which is this one. A
   * page that stops at the context figure leaves a reader no way to see a
   * session has been compacted at all.
   */
  it('draws the compactions the conversation has taken, beside the context', async () => {
    await open({
      ...sessionFixture,
      conversation: { ...sessionFixture.conversation, compaction_count: 54 },
    });

    const facts = document.querySelector('.sess .facts');
    expect(facts?.textContent, 'the header drew no compaction count from the record').toContain(
      '54 compactions',
    );
  });

  /** A session with no boundary in its transcript draws no figure, not a zero. */
  it('draws no compaction figure for a session that has never compacted', async () => {
    await open(sessionFixture);

    const facts = document.querySelector('.sess .facts');
    expect(
      facts?.textContent ?? '',
      'a session that never compacted claimed a count',
    ).not.toContain('compaction');
  });

  /**
   * **A boundary arriving live moves the figure.** The count is the
   * conversation's, and a `chat_appended` carrying a boundary is that
   * conversation compacting - the same event a read counts off the transcript.
   * A record that only takes the count from a read leaves a session that
   * compacts while open showing the figure it had before, with no jump to the
   * cut, until the reader reconnects.
   */
  it('moves the compaction figure when a boundary arrives live', async () => {
    await open(sessionFixture);
    expect(
      document.querySelector('.sess .facts')?.textContent ?? '',
      'precondition: the fixture has taken no compaction',
    ).not.toContain('compaction');

    const socket = server;
    if (socket === null) throw new Error('the harness has no server');
    socket.push({
      kind: 'update',
      update: {
        chat_appended: {
          key: ORCHESTRATOR,
          msg: {
            type: 'system',
            subtype: 'compact_boundary',
            uuid: 'compact-live',
            compact_metadata: { trigger: 'auto', pre_tokens: 10, post_tokens: 2 },
          },
        },
      },
    });

    await until(
      () => (document.querySelector('.sess .facts')?.textContent ?? '').includes('1 compaction'),
      'the header to draw the compaction the live boundary announced',
    );
  });

  /**
   * The rail comes from the home subject, which the shell holds for its whole
   * life - so this is also the assertion that the page reads two subjects and
   * not one.
   */
  it('draws the rail from the home the connection also carries', async () => {
    await open(sessionFixture);
    expect(drawn()).toContain('class="pr on"');
    expect(drawn()).toContain('1 live / 1');
  });

  /**
   * The mount the app actually makes, asserted rather than walked by hand: the
   * Router's session branch is what puts the page on screen, and nothing else
   * in the suite renders it.
   */
  it('reaches the page through the Router a session URL lands on', async () => {
    // A queued prompt rides the record, and this is the one arrangement where
    // the pile has no home of its own: the page handing its column the queue
    // snippet is the whole of what draws it, so dropping that prop would
    // silently stop drawing the pile everywhere.
    server = await stubServer({
      ...sessionFixture,
      state: {
        ...sessionFixture.state,
        queue: [{ uuid: 'q1', source: 'you', text: 'a queued prompt' }],
      },
    });
    connection = dial(server.url);
    app = mount(Router, {
      target: document.body,
      props: {
        route: { name: 'session', slot: ORCHESTRATOR },
        settings: DEFAULT_SETTINGS,
        address: '',
        home: { wire: homeWire, refused: null, failed: null, report: null },
        failure: null,
        connected: true,
        connection,
        notice: null,
        onconnect: () => {},
      },
    });
    await settle();

    expect(git.strip()?.label, 'the URL-reached page drew no seat record').toContain('worktree-pr');
    expect(document.querySelector('.sess .nm')?.textContent, 'the page drew its seat').toBe('proj');
    expect(
      document.querySelector('.pile .qcard .w')?.textContent,
      'the queued row did not reach the column through the page',
    ).toBe('a queued prompt');
    // **The pile is a child of the conversation box, after the scroller**:
    // its `max-height: 50%` resolves against `.conv-body` and the viewport
    // shrinks by its flow height, so moving it out of the box would lose both.
    const box = document.querySelector('main.chat > .conv-body');
    const kids = box === null ? [] : [...box.children];
    const scroller = kids.findIndex((el) => el.classList.contains('conv'));
    const pile = kids.findIndex((el) => el.classList.contains('pile'));
    expect(scroller, 'the conversation box holds the scroller').toBeGreaterThanOrEqual(0);
    expect(pile, 'the pile follows the scroller inside the same box').toBeGreaterThan(scroller);
  });

  /**
   * **A cold switch subscribes the seat once**, and the second subscription
   * was a whole record sent twice: the page's record and the conversation
   * both read the seat's frames, and each opened a subscription of its own -
   * 6.5 MB encoded and sent twice on the dotfiles/orchestrator seat (measured
   * 2026-10-09). The conversation only listens now (the maintainer, 2026-10-25), so the
   * page's own read is the one subscription.
   */
  it('subscribes the seat once when the conversation mounts with the page', async () => {
    server = await stubServer(sessionFixture);
    connection = dial(server.url);
    app = mount(Router, {
      target: document.body,
      props: { ...routerProps(), route: { name: 'session', slot: ORCHESTRATOR } },
    });
    await settle();

    // The column is mounted and folded a page, so the count below is one seat
    // held by two readers rather than a page whose conversation never started.
    expect(
      document.querySelectorAll('.conv .turn').length,
      'precondition: the conversation column never mounted',
    ).toBeGreaterThan(0);
    expect(seatSubscribes(), 'the seat was subscribed twice for one cold switch').toBe(1);
    // **And the one subscribe is the page's own role.** Nothing else opens a
    // subscription for the seat - the conversation only folds its frames - so
    // the page that can answer is what opens it, as itself. A subscription
    // opened as an observer first would leave this page unhanded a browser
    // or terminal hand-off raised on the seat.
    expect(
      seatSubscribe()?.answering,
      'the seat was subscribed under a weaker role than the page declares',
    ).toBe(true);
  });

  /**
   * **A switch asks for its seat before it names it shown.**
   *
   * The shell's catch-up, owed when a switch draws a seat the page has to
   * open itself, joins that ask instead of reading the seat a second time
   * (`client/src-tauri/src/bridge.rs`, its ask ledger). The join needs
   * the ask still outstanding when the `showing` lands, and this case pins
   * the page's own half of that order: its session page asks for the seat
   * before its router names the seat shown. **Both transports share this
   * page, so both make the calls in this order; what this case does not
   * prove is how the desktop delivers them** - the two IPC invokes cross in
   * the order they are made, and that is the shell's own behaviour, not
   * anything this file can see.
   */
  it('asks for a seat on a switch before it names it shown', async () => {
    const W1: SessionSlot = { ...ORCHESTRATOR, label: 'w1' };
    server = await stubServer(sessionFixture);
    connection = dial(server.url);
    const route = writable<Route>({ name: 'session', slot: ORCHESTRATOR });
    app = mount(Routes, {
      target: document.body,
      props: { route, props: routerProps() },
    });
    await settle();

    const key = subjectKey({ session: W1 });
    route.set({ name: 'session', slot: W1 });
    await until(
      () =>
        (server?.trail.includes(`subscribe ${key}`) ?? false) &&
        server?.shown.at(-1)?.label === 'w1',
      'the switch to ask for w1 and name it shown',
    );
    const asked = server?.trail.indexOf(`subscribe ${key}`) ?? -1;
    const shown = server?.trail.indexOf(`showing ${key}`) ?? -1;
    expect(asked, 'the switch never asked for w1').toBeGreaterThanOrEqual(0);
    expect(shown, 'the switch never named w1 shown').toBeGreaterThanOrEqual(0);
    expect(asked, 'the seat was named shown before the page asked for it').toBeLessThan(shown);
  });

  /**
   * **A return sends nothing because the seat was never given up.** The first
   * visit subscribes it and the leave keeps it (the maintainer, 2026-10-25), so the
   * return draws the record the frames kept current rather than paying a
   * whole record re-encoded and re-sent for a client that still holds it.
   */
  it('sends nothing when the route returns to a visit it already made', async () => {
    const W1: SessionSlot = { ...ORCHESTRATOR, label: 'w1' };
    server = await stubServer(sessionFixture);
    connection = dial(server.url);
    const route = writable<Route>({ name: 'session', slot: ORCHESTRATOR });
    app = mount(Routes, {
      target: document.body,
      props: { route, props: routerProps() },
    });
    await settle();
    expect(seatSubscribes(), 'precondition: the first visit subscribed the seat').toBe(1);

    // The switch subscribes the seat it moves to, and the frame has a socket
    // hop to make - so the count is waited on, never read once.
    route.set({ name: 'session', slot: W1 });
    await until(() => seatSubscribesOf(W1) === 1, 'the switch to subscribe w1');
    expect(seatSubscribesOf(W1), 'precondition: the switch subscribed w1').toBe(1);

    route.set({ name: 'session', slot: ORCHESTRATOR });
    await until(
      () => document.querySelectorAll('.conv .turn').length > 0,
      "the orchestrator's conversation rows to draw",
    );
    expect(
      document.querySelector('.sess .nm')?.textContent,
      'precondition: the route never came back to the orchestrator',
    ).toBe('proj');

    // Frames are written synchronously and land a hop later, so the window a
    // frame would have taken is what makes "nothing was sent" a claim.
    await quiet();
    expect(seatSubscribesOf(ORCHESTRATOR), 'the return subscribed the seat again').toBe(1);
    expect(
      seatUnsubscribesOf(ORCHESTRATOR),
      'the switch gave the seat back, so the return had to ask again',
    ).toBe(0);
  });

  /**
   * **A reconnect leaves the column on the seat it draws, and the next switch
   * still moves it.**
   *
   * The report that started this came from a client open for hours - long
   * enough for its socket to have dropped and come back unattended - and a
   * reconnect is the one thing none of the clean paths has inside it: a
   * re-subscribe and a fresh snapshot landing against state the client
   * already holds. Both halves are checked, because the reconnect alone is
   * the smaller failure if it is the trigger: the column must keep drawing
   * its seat, and a switch after it must move.
   */
  it('keeps drawing its seat through a reconnect, and still switches after one', async () => {
    const W1: SessionSlot = { ...ORCHESTRATOR, label: 'w1' };
    server = await stubServer(sessionFixture, {
      [subjectKey({ session: ORCHESTRATOR })]: [
        { key: 'orchestrator-t1', messages: [say('the orchestrator said this')] },
      ],
      [subjectKey({ session: W1 })]: [{ key: 'w1-t1', messages: [say('the thread said this')] }],
    });
    connection = dial(server.url);
    const route = writable<Route>({ name: 'session', slot: ORCHESTRATOR });
    app = mount(Routes, {
      target: document.body,
      props: { route, props: routerProps() },
    });
    await until(
      () => drawn().includes('the orchestrator said this'),
      "the orchestrator's words to draw",
    );

    const before = seatSubscribesOf(ORCHESTRATOR);
    server?.drop();
    // The reconnect re-asks what the connection holds: one ask per seat, and
    // the seat is held once however many readers share it. **Waited past the
    // count the drop found, never on a number**: a fixed count is satisfied
    // before the drop even happens once the seat is subscribed twice, which is
    // the state this change removes - the assertion would then be reading the
    // pre-drop count and claiming a reconnect that never had to happen.
    await until(() => seatSubscribesOf(ORCHESTRATOR) > before, 'the reconnect to re-ask the seat');
    expect(seatSubscribesOf(ORCHESTRATOR), 'the reconnect did not re-ask the seat').toBe(
      before + 1,
    );
    await until(
      () => drawn().includes('the orchestrator said this'),
      'the conversation to draw again after the reconnect',
    );
    expect(drawn(), 'the reconnect left the column without its conversation').toContain(
      'the orchestrator said this',
    );

    route.set({ name: 'session', slot: W1 });
    await until(
      () => drawn().includes('the thread said this'),
      "the thread's words after the switch",
    );
    expect(drawn(), 'the switch after a reconnect kept the seat it left').not.toContain(
      'the orchestrator said this',
    );
  });

  /**
   * **A resume re-attaches only the seat the reader is on.** A visited seat
   * keeps its subscription for the connection's life, but a drop takes the
   * server's half with it, and re-attaching every visited seat would pay a
   * whole record each for seats nobody is looking at. The shown seat comes
   * back live; the rest stay stale until their next click.
   */
  it('re-attaches only the shown seat after a reconnect', async () => {
    const W1: SessionSlot = { ...ORCHESTRATOR, label: 'w1' };
    server = await stubServer(sessionFixture, {
      [subjectKey({ session: ORCHESTRATOR })]: [
        { key: 'orchestrator-t1', messages: [say('the orchestrator said this')] },
      ],
      [subjectKey({ session: W1 })]: [{ key: 'w1-t1', messages: [say('the thread said this')] }],
    });
    connection = dial(server.url);
    const route = writable<Route>({ name: 'session', slot: ORCHESTRATOR });
    app = mount(Routes, {
      target: document.body,
      props: { route, props: routerProps() },
    });
    await settle();

    route.set({ name: 'session', slot: W1 });
    await until(() => seatSubscribesOf(W1) === 1, 'the visit to subscribe w1');
    route.set({ name: 'session', slot: ORCHESTRATOR });
    await until(
      () => server?.shown.at(-1)?.label === 'orchestrator',
      'the return to show the orchestrator again',
    );

    const orchestrator = seatSubscribesOf(ORCHESTRATOR);
    const thread = seatSubscribesOf(W1);
    server.drop();
    await until(
      () => seatSubscribesOf(ORCHESTRATOR) > orchestrator,
      'the reconnect to re-attach the shown seat',
    );
    expect(seatSubscribesOf(ORCHESTRATOR), 'the reconnect asked more than once').toBe(
      orchestrator + 1,
    );
    expect(
      seatSubscribesOf(W1),
      'a seat away from the reader re-attached by itself on resume',
    ).toBe(thread);
    expect(server.shown.at(-1)?.label, 'the reconnect forgot which seat is shown').toBe(
      'orchestrator',
    );
  });

  /**
   * **A stale seat draws what it holds on its first click, then catches up.**
   * The record a resume left behind is kept, so the click draws it at once
   * with no server round trip - and the attach that makes it live again is
   * exactly one subscribe.
   */
  it('draws a held seat on its first click after a reconnect, then attaches it', async () => {
    const W1: SessionSlot = { ...ORCHESTRATOR, label: 'w1' };
    server = await stubServer(sessionFixture, {
      [subjectKey({ session: ORCHESTRATOR })]: [
        { key: 'orchestrator-t1', messages: [say('the orchestrator said this')] },
      ],
      [subjectKey({ session: W1 })]: [{ key: 'w1-t1', messages: [say('the thread said this')] }],
    });
    connection = dial(server.url);
    const route = writable<Route>({ name: 'session', slot: ORCHESTRATOR });
    app = mount(Routes, {
      target: document.body,
      props: { route, props: routerProps() },
    });
    await settle();
    route.set({ name: 'session', slot: W1 });
    await until(() => drawn().includes('the thread said this'), "w1's record to draw");
    route.set({ name: 'session', slot: ORCHESTRATOR });
    await until(
      () => server?.shown.at(-1)?.label === 'orchestrator',
      'the return to the orchestrator',
    );

    const orchestrator = seatSubscribesOf(ORCHESTRATOR);
    const thread = seatSubscribesOf(W1);
    server.drop();
    await until(
      () => seatSubscribesOf(ORCHESTRATOR) > orchestrator,
      'the reconnect to re-attach the shown seat',
    );
    // **The resume left the stale seat alone**, and the count is frozen here
    // so the click below cannot be credited with an attach the reconnect
    // made: a wait on `> thread` alone passes either way.
    await quiet();
    const stale = seatSubscribesOf(W1);
    expect(stale, 'the resume re-attached a seat away from the reader').toBe(thread);

    route.set({ name: 'session', slot: W1 });
    flushSync();
    expect(
      drawn(),
      'the click waited on the server instead of drawing the record it holds',
    ).toContain('the thread said this');
    await until(() => seatSubscribesOf(W1) > stale, 'the click to attach w1');
    expect(seatSubscribesOf(W1), 'the click attached w1 more than once').toBe(stale + 1);
  });

  /**
   * **A Home round trip draws the held conversation at once, with no read.**
   * The seat's subscription outlives the page, so nothing comes back on the
   * return to seed a fresh column: the conversation the frames folded has to
   * survive the page unmounting, which is module state
   * (`chat/conversations.ts`) rather than the column's own.
   */
  it('draws the held conversation after a Home round trip, with no read', async () => {
    const W1: SessionSlot = { ...ORCHESTRATOR, label: 'w1' };
    server = await stubServer(sessionFixture, {
      [subjectKey({ session: W1 })]: [{ key: 'w1-t1', messages: [say('the thread said this')] }],
    });
    connection = dial(server.url);
    const route = writable<Route>({ name: 'session', slot: W1 });
    app = mount(Routes, {
      target: document.body,
      props: { route, props: routerProps() },
    });
    await until(() => drawn().includes('the thread said this'), "w1's first draw");

    route.set({ name: 'home' });
    await until(() => document.querySelector('.conv') === null, 'the home route');
    // A row lands while the reader is away: the seat is still subscribed, so
    // the client folds it into the conversation it holds.
    server.push(updateOf({ chat_appended: { key: W1, msg: say('landed while away') } }));
    await quiet();

    const subscribes = seatSubscribesOf(W1);
    const reads = server.reads.length;
    route.set({ name: 'session', slot: W1 });
    flushSync();
    expect(
      drawn(),
      'the return waited on the server instead of drawing the held conversation',
    ).toContain('landed while away');
    expect(drawn(), 'the return lost the held conversation').toContain('the thread said this');
    await settle();
    expect(seatSubscribesOf(W1), 'the return subscribed the seat again').toBe(subscribes);
    expect(server.reads.length, 'the return read the history from the server').toBe(reads);
  });

  /**
   * **A return draws what it holds before it walks the history above it.**
   *
   * The column's paging rides the list's first measurements, and a browser
   * delivers those after layout and BEFORE the paint - so a return could send
   * a history read for a frame the reader had not seen yet, and a page slow
   * enough to fetch then prepended into the window the return is meant to be
   * instant in. The entry holds the walk until the frame it drew has painted;
   * the walk above is still owed and runs after it.
   */
  /**
   * A Home round trip to a seat the client already holds, with the returned
   * window the caller gives (a fitting one by default) and every history read
   * counted at the client's own send.
   *
   * **The send, not the socket**: a hop lands after the frame that would have
   * asked, so the server's count cannot say WHEN the walk left, only that it
   * did.
   */
  async function roundTripToFittingSeat(
    window: [total: number, room: number] = [400, 800],
  ): Promise<{ asked: (string | null)[] }> {
    const W1: SessionSlot = { ...ORCHESTRATOR, label: 'w1' };
    // Two turns, so the first landing is not a fresh open's one-pull fill and
    // the read under test can only be the return's.
    server = await stubServer(
      sessionFixture,
      {
        [subjectKey({ session: W1 })]: [
          { key: 'w1-t1', messages: [say('the first turn')] },
          { key: 'w1-t2', messages: [say('the second turn')] },
        ],
      },
      homeWire,
      { holdOlder: true },
    );
    connection = dial(server.url);
    const asked: (string | null)[] = [];
    const send = connection.more.bind(connection);
    connection.more = (slot: SessionSlot, before: string | null = null, turns?: number) => {
      asked.push(before);
      return send(slot, before, turns);
    };
    const route = writable<Route>({ name: 'session', slot: W1 });
    app = mount(Routes, {
      target: document.body,
      props: { route, props: routerProps() },
    });
    await until(() => drawn().includes('the second turn'), "w1's page to draw");
    // The first visit's window is too short for its history, so nothing asks
    // above the page it holds; the rows report so the return has their sizes.
    setMeasured(1200, 500);
    resized(200);
    flushSync();
    expect(asked, 'precondition: the first visit walked the history').toEqual([]);

    route.set({ name: 'home' });
    await until(() => document.querySelector('.conv') === null, 'the home route');
    server.push(updateOf({ chat_appended: { key: W1, msg: say('landed while away') } }));
    await quiet();

    setMeasured(...window);
    route.set({ name: 'session', slot: W1 });
    flushSync();
    expect(drawn(), 'the return did not draw the row it held').toContain('landed while away');
    return { asked };
  }

  /**
   * Two seats the client already holds, each with history above the page it
   * holds, and every read counted with the seat it asked for.
   */
  async function twoHeldSeats(): Promise<{
    asked: { seat: SessionSlot; before: string | null }[];
    route: Writable<Route>;
    W1: SessionSlot;
    W2: SessionSlot;
  }> {
    const W1: SessionSlot = { ...ORCHESTRATOR, label: 'w1' };
    const W2: SessionSlot = { ...ORCHESTRATOR, label: 'w2' };
    // Two turns each, so no first landing is a fresh open's one-pull fill.
    server = await stubServer(
      sessionFixture,
      {
        [subjectKey({ session: W1 })]: [
          { key: 'w1-t1', messages: [say('w1 first')] },
          { key: 'w1-t2', messages: [say('w1 second')] },
        ],
        [subjectKey({ session: W2 })]: [
          { key: 'w2-t1', messages: [say('w2 first')] },
          { key: 'w2-t2', messages: [say('w2 second')] },
        ],
      },
      homeWire,
      { holdOlder: true },
    );
    connection = dial(server.url);
    const asked: { seat: SessionSlot; before: string | null }[] = [];
    const send = connection.more.bind(connection);
    connection.more = (slot: SessionSlot, before: string | null = null, turns?: number) => {
      asked.push({ seat: slot, before });
      return send(slot, before, turns);
    };
    const route = writable<Route>({ name: 'session', slot: W1 });
    app = mount(Routes, {
      target: document.body,
      props: { route, props: routerProps() },
    });
    await until(() => drawn().includes('w1 second'), 'the first visit to w1');
    route.set({ name: 'session', slot: W2 });
    await until(() => drawn().includes('w2 second'), 'the first visit to w2');
    expect(asked, 'precondition: a first visit walked the history').toEqual([]);
    return { asked, route, W1, W2 };
  }

  it('holds the history walk until the seat a return entered has drawn', async () => {
    const { asked } = await roundTripToFittingSeat();

    // A browser's row measurements land after layout and before the paint,
    // which is the moment the walk used to leave.
    resized(200);
    flushSync();
    expect(asked, 'the return walked the history for a frame the reader had not seen').toEqual([]);

    // The entry's frame paints, and the walk above is still owed and still
    // runs - on the frame after the one it drew in.
    paint();
    flushSync();
    expect(asked, 'the hold lifted on the frame the entry drew in').toEqual([]);
    paint();
    flushSync();
    expect(asked, 'the walk died with the entry it was held behind').toEqual(['c1']);
    expect(drawn(), 'the walk took the held row away').toContain('landed while away');
  });

  /**
   * **The hold is the fit's, not the reader's.** A person pulling at the top
   * is asking for the page above, and their read goes at once, on the frame
   * the automatic one is still held back from.
   *
   * **A guard against a broader hold, not a revert's killer**: nothing this
   * cut ships gates the reach ask, so it turns red only when a later change
   * extends the entry's hold over the reader's own pull.
   */
  it("sends a reader's own pull during a return's hold", async () => {
    const { asked } = await roundTripToFittingSeat();
    resized(200);
    flushSync();
    expect(asked, 'precondition: the fit walked the history').toEqual([]);

    list()?.scrolledTo(0, 400, 800);
    flushSync();
    expect(asked, "the reader's pull waited on the entry").toEqual(['c1']);
  });

  /**
   * **The entry's own pin echo is not a reader's pull.** The pin that places a
   * returned seat writes the foot, and the event it comes back as carries the
   * reach ask when that foot is inside REACH. A window that overflows by a
   * little is serviced only by that ask - the fit has nothing to ask - so it
   * must wait for the entry's paint like the fit does, and run after it.
   */
  it("holds the pin echo's reach ask until the return has drawn", async () => {
    // 500 into 320: overflows, so no fit, and its foot (180) is inside REACH.
    const { asked } = await roundTripToFittingSeat([500, 320]);
    // The pin's write comes back as a scroll event a microtask later.
    await Promise.resolve();
    flushSync();
    expect(asked, "the entry's own pin echo walked the history before the paint").toEqual([]);

    paint();
    paint();
    flushSync();
    expect(asked, 'the reach ask the entry refused never ran').toEqual(['c1']);
  });

  /**
   * **A hold belongs to the entry that took it.** A switch into another held
   * seat while a return's hold is pending must not let the old hold run: it
   * would lift the new entry's hold and read its history before that seat's
   * own first paint.
   */
  it("does not let one seat's hold lift the seat switched into", async () => {
    const { asked, route, W1, W2 } = await twoHeldSeats();
    setMeasured(400, 800);
    route.set({ name: 'session', slot: W1 });
    flushSync();
    // One frame of W1's hold, then the switch: the stale lift lands a frame
    // before the new entry's own.
    paint();
    flushSync();
    route.set({ name: 'session', slot: W2 });
    flushSync();
    paint();
    flushSync();
    expect(asked, 'the hold taken for one seat asked for the seat switched into').toEqual([]);
    paint();
    flushSync();
    expect(
      asked.map((read) => read.seat.label),
      'the seat switched into lost the walk its own entry owed',
    ).toEqual(['w2']);
  });

  /**
   * **A hold does not outlive the page that took it.** Leaving the session
   * page during a return's hold and opening a different seat must not let the
   * old column's lift read the seat it left.
   */
  it('does not let a hold outlive the page that took it', async () => {
    const { asked, route, W1, W2 } = await twoHeldSeats();
    setMeasured(400, 800);
    route.set({ name: 'session', slot: W1 });
    flushSync();
    // The page goes before the hold lifts, and the next page is another seat.
    route.set({ name: 'home' });
    await until(() => document.querySelector('.conv') === null, 'the home route');
    route.set({ name: 'session', slot: W2 });
    flushSync();
    paint();
    flushSync();
    expect(asked, 'a lift ran before its entry painted').toEqual([]);
    paint();
    flushSync();
    expect(
      asked.map((read) => read.seat.label),
      'the hold of the page that went asked for the seat it left',
    ).toEqual(['w2']);
  });

  /**
   * **A page that cannot paint holds nothing.** A hidden window produces no
   * frames, so a return on one must not leave the fit waiting for a paint
   * that is not coming.
   */
  it('lets the fit run at once when the page cannot paint', async () => {
    hidePage();
    const { asked } = await roundTripToFittingSeat();

    resized(200);
    flushSync();
    expect(asked, 'the fit waited for a paint a hidden page cannot produce').toEqual(['c1']);
  });

  /**
   * **A hold whose paint never comes lifts on its own deadline.** A window
   * that becomes throttled mid-hold produces no frames at all, and the fit
   * the entry refused must still run.
   */
  it('lifts a hold whose paint never comes', async () => {
    const { asked } = await roundTripToFittingSeat();
    resized(200);
    flushSync();
    expect(asked, 'precondition: the fit walked the history').toEqual([]);

    // Nothing paints this column: the deadline is the only way it lifts.
    await until(() => asked.length > 0, 'the hold to lift on its deadline');
    expect(asked, 'the hold waited on a paint that never came').toEqual(['c1']);
  });

  /**
   * **A frame that arrives while the page cannot paint still reaches the
   * column.** The publish waits for a painted frame, which is what turns a
   * burst into one draw of the latest - and a hidden page produces none at
   * all: WebKit stops producing frames entirely when its window is not
   * visible, measured with an offscreen WKWebView reporting `hidden` with its
   * frame counter at 0. Waiting there is waiting for something the page
   * cannot produce, so the write goes out at once and the reader meets a
   * current column the moment it paints again.
   */
  it('draws a frame that arrives while the page is hidden', async () => {
    server = await stubServer(sessionFixture, {
      [subjectKey({ session: ORCHESTRATOR })]: [
        { key: 'orchestrator-t1', messages: [say('the orchestrator said this')] },
      ],
    });
    connection = dial(server.url);
    app = mount(Router, {
      target: document.body,
      props: { ...routerProps(), route: { name: 'session', slot: ORCHESTRATOR } },
    });
    await until(
      () => drawn().includes('the orchestrator said this'),
      "the orchestrator's words to draw",
    );
    expect(drawn(), 'precondition: the seat drew before the page was hidden').toContain(
      'the orchestrator said this',
    );

    // The page stops painting, the way a hidden one does, and the two things
    // the publish's gate is made of go with it: no frame, and no deadline.
    hidePage();
    vi.useFakeTimers({
      toFake: ['requestAnimationFrame', 'cancelAnimationFrame', 'setTimeout', 'clearTimeout'],
    });

    server.push({
      kind: 'update',
      update: { chat_appended: { key: ORCHESTRATOR, msg: say('arrived while hidden') } },
    });
    // The frame rides the socket, so the event loop gets turns rather than
    // one: a single check-phase callback can run before the read lands.
    for (let i = 0; i < 10; i += 1) await new Promise((resolve) => setImmediate(resolve));
    flushSync();

    expect(
      drawn(),
      'the frame never reached the column: the gate never flushed, or the frame did not ' +
        'arrive within the turns this waits',
    ).toContain('arrived while hidden');
  });

  /* The queue-above-strip order is pinned where the column itself draws it:
     `Chat.test.ts` mounts the chat with a queue snippet and reads the two
     rows' document order. */

  /**
   * **A switch leaves the conversation of the seat it left behind**, through
   * the mount the app makes.
   *
   * The route is the shell's, and the page it draws is re-derived from it -
   * the header, the rail, the URL. The chat column is handed its seat through
   * the page's own snippet, so a switch that kept drawing the seat it left
   * says the reader is somewhere they are not, while everything around it
   * says otherwise. Reported live 2026-10-10, on the desktop app and the
   * browser both.
   */
  it('draws the seat the route moved to, not the one it left', async () => {
    const W1: SessionSlot = { ...ORCHESTRATOR, label: 'w1' };
    const say = (text: string): unknown => ({
      type: 'assistant',
      message: {
        id: `m-${text}`,
        role: 'assistant',
        model: 'claude-opus-5',
        content: [{ type: 'text', text }],
      },
    });
    // The thread's own row on the home: a seat the roster does not name is
    // the column's "not running" state, and the conversation is what this
    // case is about.
    const named = {
      ...homeWire,
      agents: [
        ...homeWire.agents,
        { ...(homeWire.agents[0] as object), slot: W1, label: 'w1' },
      ] as typeof homeWire.agents,
    };
    server = await stubServer(
      sessionFixture,
      {
        [subjectKey({ session: ORCHESTRATOR })]: [
          { key: 'orchestrator-t1', messages: [say('the orchestrator said this')] },
        ],
        [subjectKey({ session: W1 })]: [{ key: 'w1-t1', messages: [say('the thread said this')] }],
      },
      named,
    );
    connection = dial(server.url);
    const route = writable<Route>({ name: 'session', slot: ORCHESTRATOR });
    app = mount(Routes, {
      target: document.body,
      props: { route, props: routerProps(named) },
    });
    await settle();
    expect(drawn(), 'precondition: the first seat drew its conversation').toContain(
      'the orchestrator said this',
    );

    route.set({ name: 'session', slot: W1 });
    await until(
      () => drawn().includes('the thread said this'),
      "the route's seat to draw its own conversation",
    );

    expect(drawn(), 'the chat kept drawing the conversation of the seat it left').not.toContain(
      'the orchestrator said this',
    );
    expect(drawn(), 'the seat the route moved to never drew').toContain('the thread said this');
  });

  /**
   * **Below the fold width the rail parks, whatever the preference.** The
   * column is a wide-page shape; a folded page draws the rail off-canvas
   * and slides it over when the chip, Cmd+Left or the palette opens it.
   */
  it('keeps the rail parked at every width until it is summoned', async () => {
    matchMediaTo(true);
    await open(sessionFixture);

    const app = document.querySelector('.session-page')?.className ?? '';
    expect(app, 'the rail claimed a column on a narrow page').not.toContain('rail-open');
    expect(app, 'the width did not fold the column').not.toContain('rail-static');
    expect(document.querySelector('.rail.left'), 'the rail is drawn, to summon').not.toBeNull();
    expect(document.querySelector('.rail-tog.tog-r'), 'the inspector handle is gone').toBeNull();
  });

  /**
   * **The default is the column**: a wide page carries the rail statically,
   * with the pin to float it. The drawer's own content - the working rows,
   * the spend and the versions - is on the left from arrival.
   */
  it('keeps the projects rail as the column by default', async () => {
    // The stub is global once installed by the fold test above, so the wide
    // reading is asked for explicitly rather than assumed.
    matchMediaTo(false);
    await open(sessionFixture);

    const app = document.querySelector('.session-page')?.className ?? '';
    expect(app, 'the default did not pin the rail').toContain('rail-static');
    expect(document.querySelector('.banner .pin'), 'the pin is the way to float it').not.toBeNull();
  });

  /**
   * **The palette driven from the page itself.** Nothing else in the suite
   * presses the real key or reads history, which is how a stranded entry
   * survived a round: Cmd+K opens it, the walk starts on THIS org's orchestrator (a
   * namesake in another org must not take it), the arrows move, and one Back
   * closes what it opened.
   */
  it('opens the palette from the page, walks it, and gives one Back', async () => {
    const base = homeWire.agents[0];
    if (base === undefined) throw new Error('the fixture holds no agent');
    await open(sessionFixture, {
      ...homeWire,
      agents: [base, { ...base, slot: { ...base.slot, org: 'Other' } }],
    });

    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', metaKey: true }));
    flushSync();
    expect(document.querySelector('.pal'), 'Cmd+K drew no palette').not.toBeNull();
    expect(
      document.querySelector('.it.sel')?.id,
      'the walk started on the wrong org orchestrator',
    ).toBe('pal-row-TestOrg/proj/orchestrator');

    document
      .querySelector('.pal input')
      ?.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
    flushSync();
    expect(document.querySelector('.it.sel')?.id, 'ArrowDown did not walk').toBe(
      'pal-row-Other/proj/orchestrator',
    );

    history.back();
    await until(() => document.querySelector('.pal') === null, 'Back to close the palette');
    expect(document.querySelector('.pal'), 'Back left the palette up').toBeNull();
  });

  /**
   * **The peek's entry becomes the rail's** - the round's finding: one Back
   * closes the rail, rather than the peek stranding a forward entry under a
   * pushed one and the next Back leaving the page.
   */
  it("hands the palette's peek entry to the rail, so one Back closes", async () => {
    matchMediaTo(true);
    await open(sessionFixture);
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', metaKey: true }));
    flushSync();
    const field = document.querySelector<HTMLInputElement>('.pal input');
    if (field === null) throw new Error('the palette drew no input');
    field.value = 'peek at the fleet';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    field.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    flushSync();

    expect(document.querySelector('.pal'), 'the peek left the palette up').toBeNull();
    expect(
      document.querySelector('.session-page')?.className ?? '',
      'the peek did not open the rail',
    ).toContain('rail-open');
    const state = history.state as { forgeRail?: string } | null;
    expect(state?.forgeRail, "the entry on top is not the rail's").toBe('left');

    history.back();
    await until(
      () => !(document.querySelector('.session-page')?.className ?? '').includes('rail-open'),
      'Back to close the rail',
    );
    expect(
      document.querySelector('.session-page')?.className ?? '',
      'one Back did not close the rail',
    ).not.toContain('rail-open');
  });

  /**
   * **The folded rail keeps its pointer door, whatever the stored mode.** A
   * static preference at a folded width must still answer the chip's hover:
   * the guard is the fold, not the preference - and nothing else in the
   * suite dispatches this pointer.
   */
  it('summons the folded rail on the chip hover', async () => {
    matchMediaTo(true);
    await open(sessionFixture);
    expect(
      document.querySelector('.session-page')?.className ?? '',
      'the folded rail opened by itself',
    ).not.toContain('rail-open');

    document
      .querySelector('.needchip')
      ?.dispatchEvent(new PointerEvent('pointerenter', { pointerType: 'mouse' }));
    flushSync();
    expect(
      document.querySelector('.session-page')?.className ?? '',
      'the folded rail ignored the chip hover',
    ).toContain('rail-open');
  });

  /**
   * **A Back returns the keyboard where the palette took it**: the pop path
   * restores focus the same way Escape and Cmd+K do.
   */
  it('returns the keyboard to the opener when a Back closes the palette', async () => {
    await open(sessionFixture);
    const chip = document.querySelector<HTMLElement>('.needchip');
    chip?.focus();
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', metaKey: true }));
    flushSync();
    expect(document.querySelector('.pal'), 'Cmd+K drew no palette').not.toBeNull();

    history.back();
    await until(() => document.querySelector('.pal') === null, 'Back to close the palette');
    expect(document.activeElement, 'the pop left the keyboard nowhere').toBe(chip);
  });

  /**
   * **Escape's route consumes its own entry**: one Back after an
   * Escape-closed palette must not find a stranded step - the same class R1
   * named, through the other door.
   */
  it('consumes the palette entry when Escape closes it', async () => {
    await open(sessionFixture);
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', metaKey: true }));
    flushSync();
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    await until(() => document.querySelector('.pal') === null, 'Escape to close the palette');

    const left = (): string | undefined =>
      (history.state as { forgeRail?: string } | null)?.forgeRail;
    await until(() => left() === undefined, "Escape's route to consume its entry");
    expect(left(), "Escape's route stranded its entry").toBeUndefined();
  });

  /**
   * **The answering role is declared when, and only when, the page can
   * answer.** The dock that answers a prompt lives in the composer, so a page
   * without one must subscribe as an observer: a client counted as able to
   * answer a prompt it cannot display hangs the turn, which is worse than the
   * cancel an observer gets.
   */
  it('subscribes as an observer while it has no dock to answer from', async () => {
    await open(sessionFixture);
    expect(seatSubscribe()?.answering, 'the page claimed an ability it has not got').toBe(false);
  });

  /**
   * The role flips with the presence of a dock, and nothing else moves.
   *
   * The snippet here is a RAW one, which is a harness convenience rather than
   * the shape the integration uses: the seam is written for a `{#snippet box(p)}`
   * in markup, where `p` arrives as the props object. `createRawSnippet` gets
   * its parameters by Svelte's internal convention instead, so this asserts the
   * role and that the box draws, and leaves the props to the site that binds
   * them.
   */
  it('declares the answering role once the composer is wired in', async () => {
    const composer = createRawSnippet(() => ({ render: () => '<span class="box"></span>' }));
    await open(sessionFixture, homeWire, { composer });

    expect(seatSubscribe()?.answering, 'a page with a dock subscribed as an observer').toBe(true);
    expect(drawn(), 'the composer did not draw').toContain('class="box"');
  });

  /**
   * **The composer is an in-flow flex child inside the chat column, not a
   * page-grid sibling.** The v1.2.36 desktop WKWebView detached the composer
   * from the chat column's foot when it shared the page grid's one cell with
   * `main.chat` (positioned, z-indexed, `align-self: end`; removing any one
   * of position: relative, z-index, padding, the rail's row span or the row
   * template cleared it there, and a relayout re-edged it). The composer now
   * sits inside `main.chat` after `.conv-body` as an in-flow flex child at
   * the column's foot, so this test guards that structure.
   */
  it('anchors the composer inside the chat column after the conversation', async () => {
    const composer = createRawSnippet(() => ({ render: () => '<span class="box"></span>' }));
    await open(sessionFixture, homeWire, { composer });
    const chat = document.querySelector('main.chat');
    const kids = chat === null ? [] : [...chat.children];
    const composerEl = kids.find((el) => el.classList.contains('composer')) ?? null;
    const convEl = kids.find((el) => el.classList.contains('conv-body')) ?? null;
    expect(composerEl, 'the composer is not inside the chat column').not.toBeNull();
    expect(convEl?.nextElementSibling, 'the composer does not follow the conversation box').toBe(
      composerEl,
    );
    expect(
      composerEl?.querySelector('.box'),
      'the composer snippet is not in its wrapper',
    ).not.toBeNull();
    expect(
      document.querySelector('.session-page > .composer'),
      'the composer is a page-grid sibling again',
    ).toBeNull();
  });

  /**
   * **A visited seat keeps its subscription between visits.** The first visit
   * opens it and the leave no longer gives it back, so a return draws the
   * record the frames kept current without a second subscribe. Only a session
   * ending, the connection closing, and the server refusing the seat release
   * it.
   */
  it('subscribes on the first visit and keeps the seat between visits', async () => {
    await open(sessionFixture);
    expect(seatSubscribes(), 'precondition: the first visit subscribed the seat').toBe(1);

    await leave();
    await quiet();
    expect(server?.gone.length, 'the leave gave the seat back').toBe(0);

    revisit();
    await settle();
    expect(seatSubscribes(), 'the return re-asked a seat still subscribed').toBe(1);
  });

  /**
   * A returning page draws from what is held rather than waiting on an answer,
   * which is the burst a return used to cost. Nothing is flushed here beyond
   * the mount: a page that needed the server to answer would draw nothing
   * until a socket round trip had been and come back.
   */
  it('draws a returning page from the record it already holds', async () => {
    await open(sessionFixture);
    await leave();
    revisit();
    flushSync();

    expect(git.strip()?.label, 'the return drew nothing until the server answered again').toContain(
      'worktree-pr',
    );
  });

  /**
   * **A seat's role only ever rises, and a page that gains its dock later has
   * to say so.** Every seat the app makes is subscribed answering, so this is
   * the path a seat subscribed as an observer takes when a page with a dock
   * arrives at it - and without it that page keeps the observer's role, so a
   * browser or terminal hand-off raised on the seat is not handed to it.
   */
  it('re-asks a seat under the answering role when a page arrives with a dock', async () => {
    await open(sessionFixture);
    expect(seatSubscribe()?.answering, 'precondition: the first visit had no dock').toBe(false);

    await leave();
    const composer = createRawSnippet(() => ({ render: () => '<span class="box"></span>' }));
    revisit({ composer });
    await settle();

    expect(seatSubscribes(), 'the second visit did not re-ask under the stronger role').toBe(2);
    expect(
      lastSeatSubscribe()?.answering,
      'the escalation did not declare the answering role',
    ).toBe(true);
    // The leave kept the subscription, so the second subscribe is the
    // escalation's own and nothing was given back.
    expect(server?.gone.length, 'the escalation gave a subscription back of its own').toBe(0);
  });
});

/** Answer every media query with `matches`, as a narrow window would. */
function matchMediaTo(matches: boolean): void {
  (globalThis as { matchMedia?: unknown }).matchMedia = () => ({
    matches,
    addEventListener: () => {},
    removeEventListener: () => {},
  });
}

/**
 * The painted frames a page waits for, run by hand.
 *
 * **The waiting is half of what these cases are about**, so a case has to be
 * able to say when a frame paints. jsdom does provide `requestAnimationFrame` -
 * vitest builds its window with `pretendToBeVisual` - but on a timer of its
 * own, so a publish would land whenever that clock said. The queue here is the
 * test's, and `paint()` is the paint.
 *
 * The stub is the whole file's, so a case anywhere in it that lands an update
 * and then reads the page needs `paint()` - and one that lands an update on a
 * page it has hidden must not, because that write does not wait for a frame.
 */
let frames = new Map<number, () => void>();
let nextFrame = 1;

/** Take the global frame callbacks over, so `paint()` is the only clock. */
function stubFrames(): void {
  frames = new Map();
  nextFrame = 1;
  const global = globalThis as {
    requestAnimationFrame?: (callback: FrameRequestCallback) => number;
    cancelAnimationFrame?: (id: number) => void;
  };
  global.requestAnimationFrame = (callback) => {
    const id = nextFrame;
    nextFrame += 1;
    frames.set(id, () => callback(0));
    return id;
  };
  global.cancelAnimationFrame = (id) => {
    frames.delete(id);
  };
}

/** Paint one frame: everything waiting for one runs, in the order it asked. */
function paint(): void {
  const waiting = [...frames.values()];
  frames.clear();
  for (const run of waiting) run();
}

/**
 * The page listeners a case has left installed, as `document/focus` lines.
 *
 * **A listener on the document is what pins a seat** (#2136): each one closes
 * over the seat that registered it, and through the seat over the connection
 * it was made on - so a listener left behind holds a whole connection's stores
 * reachable for as long as the page lives. The ledger reads registrations the
 * way the DOM would: what was added and never taken back.
 */
function pageListeners(): () => string[] {
  const spies = [
    { at: 'document', drop: false, spy: vi.spyOn(document, 'addEventListener') },
    { at: 'document', drop: true, spy: vi.spyOn(document, 'removeEventListener') },
    { at: 'window', drop: false, spy: vi.spyOn(window, 'addEventListener') },
    { at: 'window', drop: true, spy: vi.spyOn(window, 'removeEventListener') },
  ];
  return () => {
    const held = new Map<string, number>();
    for (const { at, drop, spy } of spies) {
      for (const call of spy.mock.calls) {
        const key = `${at}/${String(call[0])}`;
        held.set(key, (held.get(key) ?? 0) + (drop ? -1 : 1));
      }
    }
    return [...held]
      .filter(([, count]) => count > 0)
      .map(([key, count]) => (count > 1 ? `${key} x${count}` : key));
  };
}

beforeEach(stubFrames);

// A test that fails part-way through a fake-timer case would otherwise leave
// every later case in this file on fake time - the twin carries the same
// guard for the same reason (`chat/conversation.test.ts`).
//
// The spies are restored here for the same reason: a stubbed `window.open`
// left behind by a red case would be in place for every case after it.
afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  delete (document as { hidden?: boolean }).hidden;
});

/**
 * One seat's stream, without a socket.
 *
 * **The page's own work is the question here**, and a real socket cannot be
 * asked it: what matters is whether the page asked for a read, and what it did
 * with what it heard. So this answers both - every ask is counted, and a test
 * lands a message by hand.
 */
interface Watching {
  /** Deliver one message, as the connection would. */
  land(message: ServerMessage): void;
  /** Move the connection through one state, as a drop and its reconnect do. */
  wentTo(next: ConnectionStatus): void;
  /** How many times the page asked the server for the session again. */
  reads(): number;
  /**
   * How many times the store handed its readers the record.
   *
   * A subscribe is handed the value the store holds, so the count starts at
   * one and a case reads the rest against a baseline it took itself.
   */
  publishes(): number;
  /** What the page currently holds. */
  read(): SessionRead;
  stop(): void;
}

function watch(connection: Driveable, slot: SessionSlot = ORCHESTRATOR): Watching {
  const view = watchSession(connection, slot, true);
  let publishes = 0;
  const stop = view.subscribe(() => {
    publishes += 1;
  });
  return {
    land: (message) => connection.land(message),
    wentTo: (next) => connection.wentTo(next),
    reads: () => connection.reads(),
    publishes: () => publishes,
    read: () => get(view),
    stop,
  };
}

/**
 * A connection a test drives by hand, answering the shape the page uses of one.
 *
 * The other members are present because the page takes a whole `Connection`:
 * a page that dispatches a command or asks for a page of turns is not what any
 * of these cases exercises, so they are the quietest thing that satisfies the
 * type and a test that reaches one fails loudly rather than silently.
 */
interface Driveable extends Omit<Connection, 'status'> {
  land(message: ServerMessage): void;
  wentTo(next: ConnectionStatus): void;
  reads(): number;
  /** How many times the seat's subscription was asked for: a subscribe, or a re-ask of one. */
  subscribes(): number;
  /**
   * Stop holding what was asked for, keeping the stores it answered with.
   *
   * This is the state a dropped socket leaves a seat in: the store survives,
   * the want does not, and the page that shows the seat is the thing that asks
   * again - the same shape `socket.ts`'s own `dropped` makes for a seat.
   */
  loseWants(): void;
  /** Every subscribe's declaration, in order. */
  opens: { answering?: boolean; review?: boolean; ask?: string }[];
  /** Every re-ask's own options, in order. */
  refreshes: { review?: boolean; ask?: string }[];
  /** Every declaration the page made, in order: nothing asked for. */
  declarations: { review: boolean }[];
  /** How many subscriptions were given back. */
  unsubscribes(): number;
  /** The seat's session appears, so a later read answers with a record. */
  ready(): void;
  /** The server's answer turns the seat's store refused, as a refusal does. */
  refuse(): void;
  status(): ConnectionStatus;
  /** Every range ask the seat made, in order. */
  ranges: { slot: SessionSlot; epoch: string | null; from: number; to: number }[];
  /** Make every range ask from here on fail, as a closed socket does. */
  failRanges(): void;
  /** The ask lifecycle listener the transports report. */
  onAsk(listener: (event: AskEvent) => void): () => void;
  /** Emit an ask event by hand, as a transport does on send or cancellation. */
  emitAsk(event: AskEvent): void;
  /** Every ask this connection minted, in order. */
  asks: { ask: number; seat: SessionSlot; kind: 'subscribe' | 'range' }[];
  /** Stamp the ask the server would echo on an answer, without delivering it. */
  echo(message: ServerMessage): ServerMessage;
}

/** A seat the server holds no session for, worded as it words the refusal. */
const NO_SESSION = 'forge holds no session for this seat';

/**
 * A stream gate wired over a driven connection the way both transports wire
 * it: the gate's ask goes out through the connection's own `seatRange`, the
 * connection's ask events feed the gate's marks and range-ask entries, and
 * its output lands on the connection's listeners.
 */
function gated(connection: Driveable): {
  gate: StreamGate;
  inbound: (message: ServerMessage) => void;
} {
  const gate = new StreamGate({
    ask: (slot, epoch, from, to) => connection.seatRange(slot, epoch, from, to),
    emit: (messages) => {
      for (const message of messages) connection.land(message);
    },
    follows: () => true,
  });
  connection.onAsk((event) => {
    if (event.state === 'sent') {
      if (event.kind === 'subscribe') gate.askSent(event.seat, event.ask);
      else gate.rangeAskSent(event.seat, event.ask);
    } else if (event.kind === 'subscribe') {
      gate.askLost(event.seat, event.ask);
    }
  });
  return {
    gate,
    inbound: (message) => {
      const prepared = connection.echo(message);
      for (const out of gate.inbound(prepared)) connection.land(out);
    },
  };
}

/** The server's refusal of a range ask, as the core words it. */
function rangeRefusal(ask?: number): ServerMessage {
  return {
    kind: 'error',
    what: 'seat_range',
    why: "the seat's occupant has changed since those numbers were minted",
    seat: ORCHESTRATOR,
    ...(ask === undefined ? {} : { ask }),
  };
}

function drivable(
  refusedAtFirst = false,
  rangeAskFails = false,
  answersReplacements = false,
): Driveable {
  const listeners = new Set<(message: ServerMessage) => void>();
  const watchers = new Set<(status: ConnectionStatus) => void>();
  const askListeners = new Set<(event: AskEvent) => void>();
  const snapshot = new Map<string, unknown>();
  let reads = 0;
  let subscribed = 0;
  let unsubscribed = 0;
  let refused = refusedAtFirst;
  let askFails = rangeAskFails;
  let status: ConnectionStatus = 'open';
  /** The subjects whose subscriptions this connection holds, by key. */
  const wants = new Set<string>();
  const ranges: { slot: SessionSlot; epoch: string | null; from: number; to: number }[] = [];
  const opens: { answering?: boolean; review?: boolean; ask?: string }[] = [];
  const refreshes: { review?: boolean; ask?: string }[] = [];
  const declarations: { review: boolean }[] = [];
  const asks: { ask: number; seat: SessionSlot; kind: 'subscribe' | 'range' }[] = [];
  /** The asks sent and not yet answered, in ask order. */
  const pending: { ask: number; seat: SessionSlot; kind: 'subscribe' | 'range' }[] = [];
  let nextAsk = 1;

  const sameSlot = (a: SessionSlot, b: SessionSlot): boolean =>
    a.org === b.org && a.project === b.project && a.label === b.label;

  const emitAsk = (event: AskEvent): void => {
    for (const fn of askListeners) fn(event);
  };

  const mintAsk = (seat: SessionSlot | null, kind: 'subscribe' | 'range'): void => {
    if (seat === null || status === 'closed') return;
    const ask = nextAsk;
    nextAsk += 1;
    const entry = { ask, seat, kind };
    asks.push(entry);
    pending.push(entry);
    emitAsk({ seat, ask, kind, state: 'sent' });
  };

  const loseAsk = (entry: {
    ask: number;
    seat: SessionSlot;
    kind: 'subscribe' | 'range';
  }): void => {
    emitAsk({ seat: entry.seat, ask: entry.ask, kind: entry.kind, state: 'lost' });
  };

  const seatState = (): StoreState =>
    refused ? { kind: 'refused', why: NO_SESSION } : { kind: 'ready' };

  const store = (subject: Subject): Store => {
    const key = subjectKey(subject);
    return {
      subject,
      value: writable<StoreValue>({
        snapshot: null,
        updates: [],
        state: { kind: 'ready' },
        dropped: 0,
        version: null,
        unexpected: [],
      }),
      snapshot: () => snapshot.get(key) ?? null,
      updates: () => [],
      state: seatState,
      dropped: () => 0,
      version: () => null,
      unexpected: () => [],
      set: (next: unknown) => {
        snapshot.set(key, next);
      },
      applied: (_version: number | null, next: unknown) => {
        snapshot.set(key, next);
      },
      gap: () => {},
      unplaced: () => {},
      push: () => {},
      compact: () => {},
      compacted: () => false,
      generation: () => 0,
      takeAudio: () => [],
      refuse: () => {},
    };
  };

  const echoMessage = (message: ServerMessage): ServerMessage => {
    let out = message;
    if (message.kind === 'snapshot') {
      const snapshotKey = subjectKey(message.subject);
      if (message.provenance?.fresh === false) {
        // **A stale shell answer seeds nothing** (rust.ts's rule): the held
        // snapshot stays and only the four read-only slices merge when the
        // occupants match.
        const epochOf = (value: unknown): string | null => {
          const header = (value as { header?: { session_id?: unknown } } | null)?.header;
          return typeof header?.session_id === 'string' ? header.session_id : null;
        };
        const heldSnapshot = snapshot.get(snapshotKey);
        if (
          heldSnapshot !== null &&
          heldSnapshot !== undefined &&
          typeof heldSnapshot === 'object' &&
          message.data !== null &&
          typeof message.data === 'object' &&
          epochOf(heldSnapshot) === epochOf(message.data)
        ) {
          const merged: Record<string, unknown> = {
            ...(heldSnapshot as Record<string, unknown>),
          };
          const data = message.data as Record<string, unknown>;
          for (const field of ['diff', 'reviews', 'tree_reviews', 'resume_sessions']) {
            if (field in data) merged[field] = data[field];
          }
          snapshot.set(snapshotKey, merged);
        }
      } else {
        snapshot.set(snapshotKey, message.data);
      }
      // A shell-origin snapshot (provenance named) answers no page ask: its
      // ask is not consumed from the page's pending asks.
      if (message.provenance !== undefined) return out;
      const seat = seatOfSubject(message.subject);
      const ask = typeof message.ask === 'number' && message.ask > 0 ? message.ask : undefined;
      if (ask === undefined) {
        // The server echoes the ask it answered: a test that does not name
        // one gets the oldest pending subscribe ask for the seat, or a fresh
        // ask minted and answered at once when none is pending (the answer to
        // a read the test did not drive through `refresh`).
        const at = pending.findIndex(
          (entry) => entry.kind === 'subscribe' && seat !== null && sameSlot(entry.seat, seat),
        );
        if (at >= 0) {
          const [entry] = pending.splice(at, 1);
          if (entry !== undefined) out = { ...message, ask: entry.ask };
        } else if (seat !== null) {
          const fresh = nextAsk;
          nextAsk += 1;
          asks.push({ ask: fresh, seat, kind: 'subscribe' });
          emitAsk({ seat, ask: fresh, kind: 'subscribe', state: 'sent' });
          out = { ...message, ask: fresh };
        }
      } else {
        const at = pending.findIndex((entry) => entry.ask === ask);
        if (at >= 0) pending.splice(at, 1);
      }
    }
    if (message.kind === 'error') {
      if (message.what === 'seat_range' && message.seat != null) {
        const ask = typeof message.ask === 'number' ? message.ask : undefined;
        if (ask === undefined) {
          const at = pending.findIndex(
            (entry) => entry.kind === 'range' && sameSlot(entry.seat, message.seat as SessionSlot),
          );
          if (at >= 0) {
            const [entry] = pending.splice(at, 1);
            if (entry !== undefined) out = { ...message, ask: entry.ask };
          }
        } else {
          const at = pending.findIndex((entry) => entry.ask === ask);
          if (at >= 0) pending.splice(at, 1);
        }
      } else if (message.what === 'subscribe') {
        const ask = typeof message.ask === 'number' ? message.ask : undefined;
        const seat = message.seat ?? null;
        const at =
          ask !== undefined
            ? pending.findIndex((entry) => entry.ask === ask)
            : pending.findIndex(
                (entry) =>
                  entry.kind === 'subscribe' && (seat === null || sameSlot(entry.seat, seat)),
              );
        if (at >= 0) {
          const [entry] = pending.splice(at, 1);
          if (entry !== undefined) loseAsk(entry);
        }
      }
    }
    return out;
  };

  const connection: Driveable = {
    subscribe: (what, options) => {
      subscribed += 1;
      opens.push(options ?? {});
      const key = subjectKey(what);
      // **An ask is held while this connection can carry it.** A refused
      // seat's store is an answer, not a subscription, and `loseWants` is the
      // drop that takes a want away without taking its store.
      if (status !== 'closed') wants.add(key);
      snapshot.set(key, null);
      mintAsk(seatOfSubject(what), 'subscribe');
      return store(what);
    },
    unsubscribe: (what) => {
      unsubscribed += 1;
      wants.delete(subjectKey(what));
    },
    refresh: (what, options) => {
      refreshes.push(options ?? {});
      reads += 1;
      mintAsk(seatOfSubject(what), 'subscribe');
      return true;
    },
    showing: () => undefined,
    claimVaultEnrolment: () => undefined,
    relist: (what) => {
      // **A re-ask is an ask too**: the answer a seat waits on comes whichever
      // door the subscription was asked through.
      subscribed += 1;
      if (status !== 'closed') wants.add(subjectKey(what));
      mintAsk(seatOfSubject(what), 'subscribe');
    },
    holds: (what) => status !== 'closed' && wants.has(subjectKey(what)),
    loseWants: () => {
      wants.clear();
    },
    declare: (_what, options) => {
      declarations.push(options);
    },
    release: (what) => {
      // One entry, which is what these cases hold: the seat's release gives
      // back what the connection holds for it.
      unsubscribed += 1;
      wants.delete(subjectKey(what));
    },
    dispatch: () => {
      throw new Error('this page dispatched a command the case did not expect');
    },
    more: () => false,
    commitDiff: () => false,
    fileContent: () => false,
    readDocument: () => false,
    seatRange: (slot, epoch, from, to) => {
      ranges.push({ slot, epoch, from, to });
      if (askFails) return false;
      mintAsk(slot, 'range');
      return true;
    },
    frame: () => false,
    browserInput: () => false,
    onBrowserFrame: () => () => {},
    onAsk: (fn) => {
      askListeners.add(fn);
      return () => askListeners.delete(fn);
    },
    emitAsk,
    asks,
    onMessage: (fn) => {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
    onStatus: (fn) => {
      watchers.add(fn);
      return () => watchers.delete(fn);
    },
    store: () => undefined,
    settings: () => null,
    skew: () => null,
    serverProtocol: () => PROTOCOL_VERSION,
    lastHeard: () => null,
    onHeard: () => () => {},
    // Whether this transport answers a replacement itself, as the shell does:
    // a case about the shell's own read turns it on.
    answersReplacements,
    // The state the case last drove it to, as both connections report theirs:
    // a seat asks before it takes its page listeners.
    status: () => status,
    probe: () => {},
    close: () => {},
    echo: echoMessage,
    land: (message) => {
      const out = echoMessage(message);
      for (const fn of listeners) fn(out);
    },
    wentTo: (next) => {
      status = next;
      for (const fn of watchers) fn(next);
    },
    reads: () => reads,
    subscribes: () => subscribed,
    opens,
    refreshes,
    declarations,
    unsubscribes: () => unsubscribed,
    ready: () => {
      refused = false;
    },
    refuse: () => {
      refused = true;
    },
    failRanges: () => {
      askFails = true;
    },
    ranges,
  };
  return connection;
}

/**
 * The same driven connection, with the real stores behind its seats.
 *
 * The default fake answers `updates()` with nothing, which is all the page's
 * own work needs; a case about what the store RETAINS needs the store.
 */
function stored(): { connection: Driveable; held: Stores } {
  const held = new Stores();
  const base = drivable();
  return {
    connection: {
      ...base,
      subscribe: (what, options) => {
        base.subscribe(what, options);
        return held.open(what);
      },
      release: (what) => {
        while (held.get(what) !== undefined) held.close(what);
      },
      store: (what) => held.get(what),
    },
    held,
  };
}

/**
 * Land the server's refusal of the seat's subscribe.
 *
 * Both halves of it, the way the socket delivers one: the store is set to
 * refused first, then the frame goes to every listener with the subject the
 * socket attributed it to.
 */
function refuseSeat(connection: Driveable, why: string = NO_SESSION): void {
  connection.refuse();
  connection.land({
    kind: 'error',
    what: 'subscribe',
    why,
    seat: ORCHESTRATOR,
    subject: { session: ORCHESTRATOR },
    dispatch_id: null,
  });
}

/**
 * The seat's own answer, with whatever a case wants carried on it.
 *
 * `reach` is the (epoch, seq) pair every record carries: the occupant whose
 * numbers the seat's stream is on, and the number its next frame will bear.
 * One is a live seat's first frame; a record from before the fields answers
 * with neither, which is the default a case that does not care gets.
 */
function snapshotOf(
  slot: SessionSlot,
  extra: Record<string, unknown> = {},
  reach: { epoch?: string | null; seq?: number } = {},
  options: { ask?: number; provenance?: SnapshotProvenance } = {},
): ServerMessage {
  return {
    kind: 'snapshot',
    subject: { session: slot },
    ask: options.ask ?? 0,
    ...(options.provenance === undefined ? {} : { provenance: options.provenance }),
    data: {
      slot,
      state: { scan_cwd: '/tmp' },
      ...extra,
      // Merged INTO whatever header facts the case carries, so a case about
      // one of them does not lose the epoch and the number beside it.
      header: {
        ...(extra['header'] as Record<string, unknown> | undefined),
        session_id: reach.epoch ?? null,
        seq: reach.seq ?? 1,
      },
    },
  };
}

/** One update, as the server sends it. */
function updateOf(update: SessionUpdate): ServerMessage {
  return { kind: 'update', update };
}

/** One seat patch, as the socket delivers the server's whole-field delta. */
function patchOf(slot: SessionSlot, data: Record<string, unknown>): ServerMessage {
  return { kind: 'patch', subject: { session: slot }, data };
}

/** One numbered frame, as the server sends a seat's: the number minted for
 * it, and how many of the seat's numbers it stands for. */
function frameOf(update: SessionUpdate, seq: number | null, span = 1): ServerMessage {
  return { kind: 'update', update, seq, span };
}

/** One repaired stretch, as the server answers a range ask. */
function repairOf(
  seat: SessionSlot,
  frames: { seq: number; update: SessionUpdate }[],
  ask = 0,
): ServerMessage {
  return { kind: 'seat_frames', slot: seat, epoch: null, frames, ask };
}

/** The seat taking a new occupant, which is a read rather than a patch. */
function occupant(sessionId: string): SessionUpdate {
  return {
    connected: {
      key: ORCHESTRATOR,
      session_id: sessionId,
      cwd: '/tmp',
      current_model: null,
      available_models: [],
      mode: null,
      history: [],
      compaction_count: 0,
    },
  };
}

/** The same occupant arriving under another name the seat is replaced by. */
function occupantAs(name: string): SessionUpdate {
  return { [name]: Object.values(occupant('new'))[0] };
}

/**
 * A prompt as the CLI writes one: the frame shape the dev fixture carries.
 *
 * It carries a tool result naming the text as well - the record keeps a
 * frame's join facts and not its body, so this is what a test reads back.
 */
function spoke(text: string, uuid = 'u1'): Record<string, unknown> {
  return {
    type: 'user',
    uuid,
    message: {
      role: 'user',
      content: [
        { type: 'text', text },
        { type: 'tool_result', tool_use_id: text, content: '' },
      ],
    },
    session_id: 's',
  };
}

/** One assistant frame: traffic no reader of the seat store folds. */
function chatFrame(at: number): SessionUpdate {
  return {
    chat_appended: {
      key: ORCHESTRATOR,
      msg: {
        type: 'assistant',
        uuid: `a-${at}`,
        message: { role: 'assistant', content: [{ type: 'text', text: `row ${at}` }] },
      },
    },
  };
}

/**
 * Every word the record's turns carry, in the order its frames arrived.
 *
 * The record keeps each frame's join facts and not the frame, so a test reads
 * back the id `spoke` names its tool result by.
 */
function spoken(page: Watching): string[] {
  return (page.read().wire?.conversation.turns ?? []).flatMap((turn) =>
    turn.events.flatMap((event) => (event.kind === 'result' ? [event.id] : [])),
  );
}

describe('the record a page holds over an update stream', () => {
  it('applies an update for this seat instead of asking for the session again', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));
    const before = page.read().wire;
    const asked = page.reads();

    page.land(updateOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('hello') } }));
    paint();

    expect(page.read().wire, 'the update never reached the record').not.toBe(before);
    expect(page.read().wire?.conversation.turns, 'the frame is not in the record').toHaveLength(1);
    expect(page.reads(), 'the page asked for a read on an update').toBe(asked);
    page.stop();
  });

  it("puts a repository mutation on the shown seat's strip, not in the conversation", () => {
    const connection = drivable();
    // The page's own effect calls this; the store-only harness names the seat.
    git.show(ORCHESTRATOR);
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));
    page.land(
      updateOf({
        chat_appended: {
          key: ORCHESTRATOR,
          msg: {
            type: 'system',
            subtype: 'vcs_state_changed',
            kind: 'commit',
            branch: 'main',
            uuid: 'v1',
          },
        },
      }),
    );

    expect(git.noteNow()?.line, 'the strip carries the event').toBe('committed on main');
    page.stop();
  });

  it('puts a published action with no chat row on the strip', () => {
    const connection = drivable();
    git.show(ORCHESTRATOR);
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));
    page.land(
      updateOf({
        chat_appended: {
          key: ORCHESTRATOR,
          msg: {
            type: 'system',
            subtype: 'code_change_published',
            provider: 'github',
            url: 'https://github.com/example/example/pull/123',
            repo: 'example/example',
            identifier: '123',
            action: 'edited',
            uuid: 'c1',
          },
        },
      }),
    );

    expect(git.noteNow()?.line, 'the edit is not silent').toBe('PR #123 edited in example/example');
    page.stop();
  });

  /**
   * **A visited seat keeps folding.** The store runs every subscribed seat's
   * frames, and the strip is one singleton, so a thread's commit would
   * otherwise land beside the orchestrator's branch. The note belongs to the shown
   * seat only.
   */
  it("does not put an away seat's mutation on the shown seat's strip", () => {
    const W1: SessionSlot = { ...ORCHESTRATOR, label: 'w1' };
    const connection = drivable();
    git.show(ORCHESTRATOR);
    const away = watch(connection, W1);
    away.land(snapshotOf(W1));
    away.land(
      updateOf({
        chat_appended: {
          key: W1,
          msg: {
            type: 'system',
            subtype: 'vcs_state_changed',
            kind: 'push',
            branch: 'main',
            uuid: 'v2',
          },
        },
      }),
    );

    expect(git.noteNow(), "the away seat's commit is not the orchestrator's news").toBeNull();
    away.stop();
  });

  /**
   * **The mounted page names the shown seat for the strip.** The store-only
   * harness calls `git.show` itself; if the page does not, no live note ever
   * reaches the strip - and if it does not drop the name on unmount, an away
   * seat keeps arming notes nobody draws.
   */
  it('the mounted page names the shown seat, and drops it on unmount', async () => {
    await open(sessionFixture);
    if (server === null) throw new Error('the page opened with no stub server');
    server.push(
      updateOf({
        chat_appended: {
          key: ORCHESTRATOR,
          msg: {
            type: 'system',
            subtype: 'vcs_state_changed',
            kind: 'commit',
            branch: 'main',
            uuid: 'v-mounted',
          },
        },
      }),
    );
    await settle();

    expect(git.noteNow()?.line, 'the page named the seat, so the note reached the strip').toBe(
      'committed on main',
    );

    if (app !== null) await unmount(app);
    app = null;
    git.note(ORCHESTRATOR, 'after the page');
    expect(git.noteNow(), 'an unmounted page names no seat').toBeNull();
  });

  /**
   * A paint that never comes must not stop the record either.
   *
   * Same flag, same callback-only clear as the chat's `soon()` - this is its
   * twin, and a browser that drops one scheduled callback (a suspended page,
   * a locked screen) must cost one throttled write, not every later frame.
   */
  it('a paint that never comes does not stop the record', () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));

    page.land(updateOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('hello') } }));
    expect(
      page.read().wire?.conversation.turns,
      'the update waits for the paint that is owed it',
    ).toHaveLength(0);

    vi.advanceTimersByTime(1_000);

    expect(
      page.read().wire?.conversation.turns,
      'the watchdog writes it without the paint',
    ).toHaveLength(1);

    // And the deadline is spent, not just fired: a watchdog that wrote without
    // clearing the flag would land this one and re-wedge on the next frame.
    page.land(
      updateOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('after the deadline', 'u2') } }),
    );
    vi.advanceTimersByTime(1_000);
    expect(spoken(page), 'and the next frame lands too').toContain('after the deadline');

    // The other half of spending it: a paint that lands clears the deadline,
    // so the stale timer must not write a second time behind it.
    page.land(
      updateOf({
        chat_appended: { key: ORCHESTRATOR, msg: spoke('painted, and no timer behind it', 'u3') },
      }),
    );
    paint();
    expect(spoken(page), 'the paint lands it').toContain('painted, and no timer behind it');
    const settled = page.publishes();
    vi.advanceTimersByTime(1_000);
    expect(page.publishes(), 'and the spent deadline writes nothing more').toBe(settled);
    page.stop();
  });

  /**
   * **The record's deadline survives a lost paint AND a lost timer** (#2132).
   *
   * The twin of the chat's case: a page suspended at the moment an update's
   * publish is armed loses the paint and can lose the deadline with it, and a
   * callback is the only thing that ever cleared `queued` - so every later
   * update was swallowed and the record was dead until a read landed. The
   * armed-at stamp is wall-clock: an update past the deadline flushes what
   * the paint never did.
   */
  it('flushes a record that lost its paint and its deadline at the next update past the deadline', () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    // The suspended page's shape: `stubFrames` holds the armed frame and no
    // paint runs, and the deadline timer is never advanced.
    const start = Date.now();
    const clock = vi.spyOn(Date, 'now').mockReturnValue(start);
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));

    page.land(
      updateOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('armed, and never painted') } }),
    );
    expect(spoken(page), 'folded, and its draw waits for a paint nobody delivers').not.toContain(
      'armed, and never painted',
    );

    // Inside the deadline the guard still holds: the wedge as it stands, the
    // record moving where nobody sees it.
    page.land(
      updateOf({
        chat_appended: { key: ORCHESTRATOR, msg: spoke('swallowed inside the deadline', 'u2') },
      }),
    );
    expect(spoken(page), 'inside the deadline the publish is still waited for').not.toContain(
      'swallowed inside the deadline',
    );

    // Wall-clock time passes - the page spent it suspended - and the next
    // update finds the stamp stale: it flushes instead of being swallowed.
    clock.mockReturnValue(start + 1_000);
    page.land(
      updateOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('the frame that heals', 'u3') } }),
    );

    expect(spoken(page), 'an update past the deadline draws what the paint never did').toContain(
      'the frame that heals',
    );
    expect(spoken(page), 'and the frame the wedge began with is in it').toContain(
      'armed, and never painted',
    );

    // And the gate is restored rather than bypassed: the next update waits
    // for its paint again, and a deadline that does fire still draws it.
    page.land(
      updateOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('gate restored', 'u4') } }),
    );
    expect(spoken(page), 'the next update waits for a paint again').not.toContain('gate restored');
    vi.advanceTimersByTime(1_000);
    expect(spoken(page), 'and its own deadline draws it').toContain('gate restored');
    page.stop();
  });

  /**
   * **A return draws the newest, with no frame and no read** (#2132).
   *
   * The other half of the wedge, and the half no update can give: the page
   * becoming reachable again IS the moment - visibility returning, a bfcache
   * restore, the window regaining focus - and what a return draws is the
   * record the suspended page folded.
   */
  it.each([
    [
      'visibilitychange',
      (): void => {
        document.dispatchEvent(new Event('visibilitychange'));
      },
    ],
    [
      'focus',
      (): void => {
        window.dispatchEvent(new Event('focus'));
      },
    ],
    [
      'pageshow',
      (): void => {
        window.dispatchEvent(new Event('pageshow'));
      },
    ],
  ])('a %s return draws the newest after a suspended paint', (_door, arrive) => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));

    page.land(
      updateOf({
        chat_appended: { key: ORCHESTRATOR, msg: spoke('folded while the window was away') },
      }),
    );
    expect(spoken(page), 'armed, and no paint is coming').not.toContain(
      'folded while the window was away',
    );

    arrive();

    expect(spoken(page), 'the return draws it, with no update and no read').toContain(
      'folded while the window was away',
    );
    page.stop();
  });

  /**
   * **A seat's lifetime ends with the connection it was made on** (#2136).
   *
   * The shell closes the socket and replaces it when the address changes, and
   * the seat's return-to-visibility listeners are registered on the DOCUMENT -
   * so a seat outliving its connection left its three behind, each closing
   * over the seat and, through it, the old connection and its stores: a whole
   * connection's records kept reachable for the page's life, one set per
   * address change.
   */
  it('a seat released with its connection leaves no page listeners behind', () => {
    const held = pageListeners();
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));
    expect(held(), 'the seat listens for the page from its first moment').toHaveLength(3);

    // A drop is not an end: the same connection reconnects, and these are
    // what a return draws the suspended paint with (#2132).
    connection.wentTo('connecting');
    expect(held(), 'a drop must not end the seat').toHaveLength(3);
    connection.wentTo('open');

    // The address changed: the shell closes the connection the pages were
    // reading through and hands them the new one.
    connection.wentTo('closed');

    expect(held(), "a replaced connection's seat still holds its page listeners").toEqual([]);

    // And it is let go rather than left deaf on a dead connection: the next
    // ask for the seat is a new one, holding nothing of the old, and it takes
    // no page listener of its own either.
    const back = watch(connection);
    expect(back.read().wire, 'the released seat was handed back on the dead connection').toBeNull();
    expect(held(), 'a seat born on a closed connection took a page listener').toEqual([]);
    back.stop();
    page.stop();
  });

  /**
   * **A delivery's typed update touches no field of the record.** The row is
   * drawn from the CLI's own frame, which carries whatever the row needs, so
   * the pump hands the record through untouched rather than inventing state
   * for a delivery the record has nothing to say about.
   */
  it('leaves the record alone for a delivery drawn elsewhere', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));
    const before = page.read().wire;

    page.land(
      updateOf({
        gotify_notification_appended: {
          key: ORCHESTRATOR,
          notification: {
            app: 'ci',
            title: 'deploy finished',
            message: 'green',
            priority: 3,
          },
          uuid: 'cap-gotify',
        },
      }),
    );
    paint();

    expect(page.read().wire, 'the record itself is untouched by it').toBe(before);
    page.stop();
  });

  /**
   * **A burst of updates is one redraw.** The record moves on every frame, and
   * a page is handed the record once per painted frame - so a stream arriving
   * faster than the display refreshes costs one redraw rather than one per
   * update, with nothing dropped and the order kept.
   */
  it('publishes a burst of updates as one painted frame', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));
    const published = page.publishes();

    for (const word of ['one', 'two', 'three']) {
      page.land(updateOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke(word) } }));
    }

    expect(page.publishes(), 'a frame published before the paint').toBe(published);
    paint();
    expect(page.publishes(), 'the burst cost a publish per update').toBe(published + 1);
    expect(spoken(page), 'the burst was not published whole, or not in order').toEqual([
      'one',
      'two',
      'three',
    ]);

    // And the queue is armed again by the next frame rather than spent on the
    // first paint: a stream is many of these, not one.
    page.land(updateOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('four') } }));
    paint();
    expect(page.publishes(), 'the queue published once and stopped').toBe(published + 2);
    expect(spoken(page), 'a frame after the first paint was lost').toEqual([
      'one',
      'two',
      'three',
      'four',
    ]);
    page.stop();
  });

  /**
   * **A settings pick moves the record the moment the core echoes it.** The
   * update carries the whole set and the seat folds it the way the view this
   * client replaced folded it, so the panel follows the pick instead of
   * waiting for a read to carry the record past it.
   */
  it("leaves an override echo alone: the axes are this client's own now", () => {
    // The core echoes `dictate_overrides` for the `/dictate` overlay of the
    // view this client replaced; this client holds its own axes, so the echo
    // is an update with nothing here to write it to - and it must not cost a
    // read either.
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));
    const asked = page.reads();
    const before = page.read().wire;

    page.land(
      updateOf({
        dictate_overrides: {
          key: ORCHESTRATOR,
          overrides: { styling: 'formal', structure: 'lists', context: null },
        },
      }),
    );
    paint();

    expect(page.read().wire, 'the echo wrote nothing').toBe(before);
    expect(page.reads(), 'and it cost no read').toBe(asked);
    page.stop();
  });

  it('leaves the record alone for another seat sent over the same connection', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));
    const held = page.read().wire;

    page.land(
      updateOf({
        chat_appended: {
          key: { org: 'Busytools', project: 'forge', label: 'other' },
          msg: spoke('hi'),
        },
      }),
    );

    expect(page.read().wire, "another seat's frames reached this page").toBe(held);
    page.stop();
  });

  it('holds an update that arrives before the first read', () => {
    const connection = drivable();
    const page = watch(connection);

    page.land(updateOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('hello') } }));

    expect(page.read().wire, 'an update invented a record out of nothing').toBeNull();
    expect(page.read().refused).toBeNull();
    page.stop();
  });

  it('replaces the record wholesale when the connection comes back', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));
    page.land(updateOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('hello') } }));
    paint();
    expect(page.read().wire?.conversation.turns, 'precondition: the frame landed').toHaveLength(1);

    // A drop reports `connecting` on both connections; `closed` is the shell
    // replacing the connection, which releases the seat instead.
    page.wentTo('connecting');
    page.wentTo('open');
    page.land(snapshotOf(ORCHESTRATOR, { conversation: { turns: [], compaction_count: 0 } }));

    expect(
      page.read().wire?.conversation.turns,
      'the reconnect did not replace what the drop left behind',
    ).toHaveLength(0);
    page.stop();
  });

  it('asks for a whole record for every name that replaces the seat', () => {
    // The four are one property - a seat that wakes, connects, takes a new
    // occupant, or is handed a history cannot be answered by the record the
    // last one left - and the branch that reads them is what a page's whole
    // history hangs on.
    //
    // **The names are written out rather than read off `REPLACES`.** A loop
    // over the list under test cannot see the list change: a name dropped from
    // it takes its own coverage with it, and every test stays green while a
    // `/new` or a `/resume` stops being re-read.
    const replacing = ['spawning', 'connected', 'session_replaced'];
    expect(
      [...REPLACES].sort(),
      'the list the page reads is not the list this test covers',
    ).toEqual([...replacing].sort());

    for (const name of replacing) {
      const connection = drivable();
      const page = watch(connection);
      page.land(snapshotOf(ORCHESTRATOR));
      const asked = page.reads();

      page.land(updateOf(occupantAs(name)));

      expect(page.reads(), `${name} was never re-read`).toBe(asked + 1);
      page.stop();
    }
  });

  /**
   * **One replacement is one read, and the shell owns it.**
   *
   * The desktop's shell folds every seat's record itself, so it answers a
   * REPLACES frame with its own read and forwards the answer here as the
   * ordinary snapshot frame. A page reading too spends a second whole encode
   * of the same seat on every swap - measured at 2-6 re-subscribes for one
   * replacement on the client's own perf log.
   */
  it('asks nothing for a replacement the transport answers itself', () => {
    for (const name of ['spawning', 'connected', 'session_replaced']) {
      const connection = drivable(false, false, true);
      const page = watch(connection);
      page.land(snapshotOf(ORCHESTRATOR));
      const asked = page.reads();

      page.land(updateOf(occupantAs(name)));

      expect(page.reads(), `${name} asked a read the shell already owns`).toBe(asked);
      page.stop();
    }
  });

  /**
   * **The shell's answer is the replacement, all the same.** The forwarded
   * snapshot lands on this page exactly as if it had asked: the record is
   * taken, and the adopter is the store's listener, not a read of this page's
   * own.
   */
  it("takes the shell's own replacement answer", () => {
    const connection = drivable(false, false, true);
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, { conversation: { turns: [], compaction_count: 0 } }));
    const asked = page.reads();

    page.land(updateOf(occupant('a-new-occupant')));
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          header: { engine: 'cli' },
          conversation: { turns: [], compaction_count: 0 },
        },
        { epoch: 'a-new-occupant' },
      ),
    );

    expect(page.reads(), 'the shell answered and the page read too').toBe(asked);
    expect(page.read().wire?.header.session_id, 'the shell answer did not become the record').toBe(
      'a-new-occupant',
    );
    page.stop();
  });

  /**
   * **A spawning then connected pair is one replacement, and one read.** The
   * first frame asks; the second names the occupant that pair was starting,
   * and joins the read already in flight rather than queueing a second whole
   * encode behind it.
   */
  it('asks one read for a spawning-then-connected pair', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));
    const asked = page.reads();

    page.land(
      updateOf({
        spawning: {
          key: ORCHESTRATOR,
          project_name: 'proj',
          cwd: '/tmp',
          display_name: 'orchestrator',
        },
      }),
    );
    expect(page.reads(), 'the pair asked one read').toBe(asked + 1);
    page.land(updateOf(occupant('an-occupant')));

    // The answer lands and nothing more is served: the second frame joined.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 } },
        { epoch: 'an-occupant' },
      ),
    );
    expect(page.reads(), 'the pair bought a second read').toBe(asked + 1);
    page.stop();
  });

  /**
   * **A replacement read sent before a numbered seal cannot join the new run.**
   * `spawning` asks one read with no occupant yet; a numbered `connected` then
   * restarts the run under a new generation. The in-flight read's answer is
   * pre-reset and dropped, so the read for the new occupant must go out rather
   * than leaving the seat stale on the previous record.
   */
  it('re-asks for a replacement whose read predates a numbered seal', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'A' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    paint();
    expect(page.read().wire?.header.session_id, 'precondition: record A landed').toBe('A');
    const asked = page.reads();

    page.land(
      updateOf({
        spawning: {
          key: ORCHESTRATOR,
          project_name: 'proj',
          cwd: '/tmp',
          display_name: 'orchestrator',
        },
      }),
    );
    expect(page.reads(), 'precondition: spawning asked one read').toBe(asked + 1);

    // The numbered seal restarts the run before that read's answer lands.
    page.land(frameOf(occupant('B'), 2));

    // The old read's answer is pre-reset: dropped, and the read for B goes out.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'dropped' } },
        { epoch: 'B', seq: 1 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the pre-reset answer was adopted').toBe('A');
    expect(connection.refreshes, 'the numbered seal did not ask for B').toHaveLength(asked + 2);

    // B's own answer lands and the new run's first frame draws on it.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'B' } },
        { epoch: 'B', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('b first', 'b1') } }, 1));
    paint();
    expect(page.read().wire?.header.session_id, 'B record did not land').toBe('B');
    expect(page.read().wire?.work.branch, 'B record did not land').toBe('B');
    expect(spoken(page), 'the frozen frame did not draw onto B').toEqual(['b first']);
    expect(page.reads(), 'one read per replacement and no more').toBe(asked + 2);
    page.stop();
  });

  /**
   * **A burst naming a different occupant asks anew.** The join is for one
   * replacement, not for any frame that follows one: the answer in flight was
   * encoded for the occupant that left.
   */
  it('asks again when the burst names a different occupant', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));
    const asked = page.reads();

    page.land(updateOf(occupant('first-occupant')));
    expect(page.reads(), 'the first occupant asked').toBe(asked + 1);
    page.land(updateOf(occupant('second-occupant')));

    // The first read's answer lands, and the want it latched goes out.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 } },
        { epoch: 'first-occupant' },
      ),
    );
    expect(page.reads(), 'the second occupant was folded into the first read').toBe(asked + 2);
    page.stop();
  });

  /**
   * **The shell's catch-up is taken even when frames moved.**
   *
   * The page drops an answer the frames have outrun. The shell's copy carries
   * the number its own fold has reached (`records::reached`), so a park's
   * repair lands: a turn ending and a queued prompt the ring dropped both
   * arrive on it. The copy at the last read's own number is the control - it
   * is the answer an unadvanced fold would hand over, and it is refused.
   */
  it("takes the shell's catch-up record after frames moved", () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          header: { turn_in_flight: true },
          conversation: { turns: [], compaction_count: 0 },
          state: { queue: [] },
        },
        { epoch: 'e1', seq: 1 },
      ),
    );
    // A frame the page folds on its own: its stream now stands at 1.
    page.land({
      kind: 'update',
      seq: 1,
      span: 1,
      update: { chat_appended: { key: ORCHESTRATOR, msg: spoke('live') } },
    });
    paint();
    expect(page.read().wire?.header.turn_in_flight, 'precondition: the turn still runs').toBe(true);

    // **The unadvanced copy is stale and leaves the run alone.** This is what
    // the shell hands over when its fold has not advanced, and it loses the
    // repair.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          header: { turn_in_flight: false },
          conversation: { turns: [], compaction_count: 0 },
          state: { queue: [{ uuid: 'p1', source: 'you', text: 'returned words' }] },
        },
        { epoch: 'e1', seq: 1 },
        { provenance: { kind: 'catch_up', fresh: false } },
      ),
    );
    paint();
    expect(page.read().wire?.header.turn_in_flight, 'an outrun answer settled the turn').toBe(true);
    expect(page.read().wire?.queue, 'an outrun answer queued a prompt').toEqual([]);

    // **The fold's number covers what the page missed**: a fresh catch-up
    // resets the run to the record's number and takes the turn ending and
    // queued prompt.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          header: { turn_in_flight: false },
          conversation: { turns: [], compaction_count: 0 },
          state: { queue: [{ uuid: 'p1', source: 'you', text: 'returned words' }] },
        },
        { epoch: 'e1', seq: 3 },
        { provenance: { kind: 'catch_up', fresh: true } },
      ),
    );
    paint();
    expect(page.read().wire?.header.turn_in_flight, 'the catch-up did not settle the turn').toBe(
      false,
    );
    expect(
      page.read().wire?.queue.map((row) => row.uuid),
      'the ring-dropped queued prompt did not come back',
    ).toEqual(['p1']);
    page.stop();
  });

  /**
   * **A respawn redraws the engine stamp.** The value is the record's, so the
   * whole-record re-read a seat replacement already asks for is what carries
   * a `/new` from the CLI back to the built-in engine - there is no frame of
   * the engine's own to hear.
   */
  it('redraws the engine when a respawn replaces the occupant', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(ORCHESTRATOR, {
        header: { engine: 'cli' },
        conversation: { turns: [], compaction_count: 0 },
      }),
    );
    expect(page.read().wire?.header.engine, 'the seat starts on the CLI').toBe('cli');
    const asked = page.reads();

    // `/new` mints an id the store never held, and the answer carries the
    // engine the new launch resolved - asked for by the replacement's own
    // whole-record read, not guessed.
    page.land(updateOf(occupant('a-new-occupant')));
    expect(page.reads(), 'the replacement asked for the whole record').toBe(asked + 1);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { header: { engine: null }, conversation: { turns: [], compaction_count: 0 } },
        { epoch: 'a-new-occupant' },
      ),
    );

    expect(
      page.read().wire?.header.engine,
      'the stamp follows the occupant the respawn started',
    ).toBe(null);
    page.stop();
  });

  /**
   * **A machine turn's ending is the record's to state, and it arrives as a
   * patch.** The core's abort says only "not a handoff" - a CLI compaction
   * that was running under the handoff is still running - so the frame is not
   * the answer; the server folds both sources and patches the composer.
   */
  /**
   * **A seat patch before the seat's first read asks for another read.** The
   * patch has no base to apply to, and it can be the only delivery of a
   * landing after a reconnect: the take's own frames reach the connection
   * that dictated, which a page that just reconnected no longer is. The
   * answer the read in flight brings was encoded before the patch, so one
   * more whole read is owed - the lost-data door rule 32 keeps.
   */
  it('asks for the seat when a patch arrives before its first read', () => {
    const connection = drivable();
    const page = watch(connection);
    const asked = page.reads();
    page.land(
      patchOf(ORCHESTRATOR, {
        composer: { machine: null, bind: 'hold', mode: 'toggle', notice: null },
      }),
    );
    // The answer cannot carry the patch; the want is served when it lands.
    page.land(snapshotOf(ORCHESTRATOR, {}));
    paint();
    expect(page.reads(), 'a patch with no record left the seat without a read').toBe(asked + 1);
    page.stop();
  });

  it('draws the machine turn a patch carries, and asks no read', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));
    const asked = page.reads();

    page.land(
      patchOf(ORCHESTRATOR, {
        composer: { machine: 'compacting', bind: 'hold', mode: 'toggle', notice: null },
      }),
    );
    paint();
    expect(page.reads(), 'a machine turn patch asked for a read').toBe(asked);
    expect(page.read().wire?.composer.machine, 'the patch did not land on the record').toBe(
      'compacting',
    );
    page.stop();
  });

  /**
   * **A patch carries no take, and the take this connection drew survives
   * it.** The whole-record rule is #1880's: a replace that dropped the take
   * emptied the screen while the recording stayed live. A composer patch now
   * also arrives when a take LANDS (the seat is marked so a page that
   * reconnected before the landing hears it), and a landing can arrive beside
   * the reader's next take on the same seat - so the patch path keeps the
   * same rule the snapshot path does.
   */
  it('keeps the take this connection drew across a composer patch', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}));
    page.land(updateOf({ dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 1 } }));
    paint();
    expect(page.read().wire?.composer.take, 'precondition: the fold drew the take').not.toBeNull();

    page.land(
      patchOf(ORCHESTRATOR, {
        composer: {
          machine: null,
          bind: 'hold',
          mode: 'toggle',
          notice: {
            kind: 'landed',
            text: 'the words',
            truncated: false,
            carried: true,
            generation: 2,
          },
        },
      }),
    );
    paint();

    expect(page.read().wire?.composer.take, 'a patch emptied the recording row').not.toBeNull();
    expect(page.read().wire?.composer.notice, 'the patch notice did not land').toMatchObject({
      kind: 'landed',
      text: 'the words',
    });
    page.stop();
  });

  /**
   * **A review touched on the seat arrives as a patch.** Reviews ride the
   * record rather than a frame - the notice carries no field the record has -
   * so the server re-reads its own record and patches the review rows.
   */
  it('draws the reviews a patch carries, and asks no read', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));
    const asked = page.reads();

    page.land(
      patchOf(ORCHESTRATOR, {
        reviews: {
          threads: { outcome: 'read', value: [] },
          reviews: { outcome: 'read', value: [] },
        },
      }),
    );
    paint();

    expect(page.reads(), 'a review patch asked for a read').toBe(asked);
    expect(page.read().wire?.reviews.reviews.outcome, 'the patch did not land on the record').toBe(
      'read',
    );
    page.stop();
  });

  /**
   * **The tree half arrives as a patch too.** It is one of the three
   * live-patched slices no frame carries, and the server re-reads and patches
   * it - the fold must take the field rather than wait for a whole read.
   */
  it('draws the tree reviews a patch carries, and asks no read', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));
    const asked = page.reads();

    page.land(
      patchOf(ORCHESTRATOR, {
        tree_reviews: {
          threads: { outcome: 'read', value: [] },
          reviews: { outcome: 'read', value: [] },
        },
      }),
    );
    paint();

    expect(page.reads(), 'a tree review patch asked for a read').toBe(asked);
    expect(
      page.read().wire?.tree_reviews.threads.outcome,
      'the patch did not land on the record',
    ).toBe('read');
    page.stop();
  });

  /**
   * **A diff is not a seat patch field.** The review page's own read answers
   * it, base and all; a patch that lands beside it keeps the held diff
   * rather than replacing or dropping it, and asks no read.
   */
  const reviewDiff = {
    worktree: 'clean',
    branch_ahead: { populated: [] },
    base: 'local',
    base_error: null,
    truncated: false,
  };

  it('keeps the held diff across a reviews patch, and asks no read', () => {
    const connection = drivable();
    const view = watchSession(connection, ORCHESTRATOR, true, { review: true });
    const stop = view.subscribe(() => {});
    connection.land(snapshotOf(ORCHESTRATOR, { diff: reviewDiff }));
    expect(get(view).wire?.diff?.base, 'precondition: the review read landed the diff').toEqual({
      state: 'local',
    });
    const asked = connection.reads();

    connection.land(
      patchOf(ORCHESTRATOR, {
        reviews: {
          threads: { outcome: 'read', value: [] },
          reviews: { outcome: 'read', value: [] },
        },
      }),
    );
    paint();

    expect(connection.reads(), 'a reviews patch asked for a read').toBe(asked);
    expect(get(view).wire?.reviews.threads.outcome, 'the patch did not land').toBe('read');
    expect(get(view).wire?.diff?.branchAhead.state, 'the patch dropped the held diff').toBe(
      'populated',
    );
    expect(get(view).wire?.diff?.base, 'and lost the checked base').toEqual({ state: 'local' });
    stop();
  });

  it('lands the diff a review-scoped snapshot carries', () => {
    const connection = drivable();
    const view = watchSession(connection, ORCHESTRATOR, true, { review: true });
    const stop = view.subscribe(() => {});

    connection.land(snapshotOf(ORCHESTRATOR, { diff: reviewDiff }));

    expect(get(view).wire?.diff?.branchAhead.state, 'the diff did not land').toBe('populated');
    expect(get(view).wire?.diff?.base, 'the read lost its checked base').toEqual({
      state: 'local',
    });
    stop();
  });

  it('keeps the held diff when an outrun ordinary answer carries none', () => {
    const connection = drivable();
    const view = watchSession(connection, ORCHESTRATOR, true, { review: true });
    const stop = view.subscribe(() => {});
    connection.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, diff: reviewDiff },
        { epoch: 'one', seq: 1 },
      ),
    );
    expect(get(view).wire?.diff?.base, 'precondition: the diff is held').toEqual({
      state: 'local',
    });
    connection.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('hello') } }, 1));
    paint();

    // An ordinary read goes out, and a frame carries the record past its
    // encode point: the answer lands as an outrun one, carrying no diff.
    rereadSeat(connection, ORCHESTRATOR, { review: false });
    connection.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('more', 'u2') } }, 2));
    paint();
    connection.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: { turns: [], compaction_count: 0 },
          diff: null,
          reviews: {
            threads: { outcome: 'failed', value: 'reviews from the outrun answer' },
            reviews: { outcome: 'read', value: [] },
          },
          tree_reviews: {
            threads: { outcome: 'failed', value: 'tree reviews from the outrun answer' },
            reviews: { outcome: 'read', value: [] },
          },
          resume_sessions: ['outrun-session'],
        },
        { epoch: 'one', seq: 1 },
      ),
    );
    paint();

    expect(get(view).wire?.diff?.base, 'an outrun answer wiped the held diff').toEqual({
      state: 'local',
    });
    expect(get(view).wire?.diff?.branchAhead.state, 'and kept its layer').toBe('populated');
    expect(
      get(view).wire?.reviews.threads,
      "the outrun answer's review rows are absorbed, not dropped",
    ).toEqual({ outcome: 'failed', value: 'reviews from the outrun answer' });
    expect(
      get(view).wire?.tree_reviews.threads,
      "the outrun answer's tree review rows are absorbed, not dropped",
    ).toEqual({ outcome: 'failed', value: 'tree reviews from the outrun answer' });
    expect(
      get(view).wire?.resume_sessions,
      "the outrun answer's resume list is absorbed, not dropped",
    ).toEqual(['outrun-session']);
    stop();
  });

  it('keeps the held diff when an ordinary whole answer carries none', () => {
    const connection = drivable();
    const view = watchSession(connection, ORCHESTRATOR, true, { review: true });
    const stop = view.subscribe(() => {});
    connection.land(snapshotOf(ORCHESTRATOR, { diff: reviewDiff }, { epoch: 'e1', seq: 1 }));
    expect(get(view).wire?.diff?.base, 'precondition: the diff is held').toEqual({
      state: 'local',
    });

    // An ordinary read answers the whole record while the page still holds
    // the seat: its diff is null and must leave the held one standing.
    rereadSeat(connection, ORCHESTRATOR, { review: false });
    connection.land(snapshotOf(ORCHESTRATOR, { diff: null }, { epoch: 'e1', seq: 2 }));

    expect(get(view).wire?.diff?.base, 'an ordinary whole answer wiped the held diff').toEqual({
      state: 'local',
    });
    expect(get(view).wire?.diff?.branchAhead.state, 'and kept its layer').toBe('populated');
    stop();
  });

  it('drops the held diff when the review page lets the seat go', () => {
    const connection = drivable();
    const view = watchSession(connection, ORCHESTRATOR, true, { review: true });
    const stop = view.subscribe(() => {});
    connection.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, diff: reviewDiff },
        { epoch: 'e1', seq: 1 },
      ),
    );
    expect(get(view).wire?.diff?.base, 'precondition: the diff is held').toEqual({
      state: 'local',
    });
    connection.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('hello') } }, 1));
    paint();

    // A review read goes out and a frame carries the record past its encode
    // point: the answer lands as an outrun one, keeping the held diff.
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    connection.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('more', 'u2') } }, 2));
    paint();
    connection.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, diff: null },
        { epoch: 'e1', seq: 1 },
      ),
    );
    paint();

    expect(get(view).wire?.diff?.base, 'precondition: the outrun absorb kept the diff').toEqual({
      state: 'local',
    });
    expect(
      get(view).review,
      'precondition: the review answer marked the record as a review read',
    ).toBe(true);
    expect(get(view).outran, 'precondition: the outrun answer marked the seat').toBe(true);

    clearReview(connection, ORCHESTRATOR);

    expect(get(view).wire?.diff, 'a stale diff outlived the review page').toBeNull();
    expect(get(view).review, 'the cleared review read still marked the record as one').toBe(false);
    expect(get(view).outran, 'the cleared seat still carried an outrun mark').toBe(false);
    stop();
  });

  it('publishes no review mark for a refusal while a review ask is in flight', () => {
    const connection = drivable();
    const view = watchSession(connection, ORCHESTRATOR, true, { review: true });
    const stop = view.subscribe(() => {});
    refuseSeat(connection);
    expect(get(view).refused, 'precondition: the seat was refused').toBe(NO_SESSION);
    expect(get(view).review, 'a refusal marked itself a review read').toBe(false);
    expect(get(view).outran, 'a refusal marked itself an outrun answer').toBe(false);
    stop();
  });

  /**
   * **A `/resume` list arrives as a patch.** The picker draws it off the
   * record, so the fold must take the rows the server sends rather than
   * spending a whole read for them.
   */
  it('draws the resume list a patch carries, and asks no read', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));
    const asked = page.reads();

    page.land(
      patchOf(ORCHESTRATOR, {
        resume_sessions: [{ session_id: 'another', summary: 'the other session' }],
      }),
    );
    paint();

    expect(page.reads(), 'a resume patch asked for a read').toBe(asked);
    expect(page.read().wire?.resume_sessions, 'the patch did not land on the record').toEqual([
      { session_id: 'another', summary: 'the other session' },
    ]);
    page.stop();
  });

  /**
   * **The notice's own number is counted like any other frame's.** It is a
   * frame in the seat's stream, so a branch that returned there would leave
   * the number unminted, and the frame behind it - the successor of a number
   * the record never took - would read as a hole and hold every later frame
   * behind a repair ask for a notice that needed none.
   */
  it('counts a review notice in the seat numbering', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(ORCHESTRATOR, { conversation: { turns: [], compaction_count: 0 } }, { seq: 1 }),
    );
    const asked = connection.reads();

    page.land(
      frameOf(
        {
          review_activity_notice: {
            key: ORCHESTRATOR,
            branch: 'feat',
            waiting: 2,
            message: 'a thread addressed review #4',
          },
        },
        1,
      ),
    );
    expect(connection.reads(), 'the notice asked for a read').toBe(asked);

    // The frame behind it is its successor: no hole, nothing held.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('after') } }, 2));
    paint();
    expect(connection.ranges, 'the successor frame was held behind a repair ask').toEqual([]);
    expect(page.read().wire?.conversation.turns, 'the successor never drew').toHaveLength(1);
    page.stop();
  });

  /**
   * **A page leaving keeps its seat subscribed** - the record and the frames
   * both stay - and only a session ending, the connection closing or the
   * server refusing the seat releases it (the maintainer, 2026-10-25).
   */
  it('keeps the subscription when the last reader leaves, and the record with it', () => {
    const connection = drivable();
    const away = watch(connection);
    away.land(snapshotOf(ORCHESTRATOR));
    away.stop();
    expect(connection.unsubscribes(), 'the leave gave the seat back').toBe(0);

    const back = watch(connection);
    expect(connection.subscribes(), 'the return subscribed a seat it never let go').toBe(1);
    expect(back.read().wire, 'the held record draws').not.toBeNull();
    back.stop();
    expect(connection.unsubscribes(), 'the second leave gave it back too').toBe(0);
  });

  /**
   * **A released seat stops listening.** Its session ended, so its listeners
   * go with it: a seat left bound would pin its record and keep folding a
   * same-slot successor's frames into a record nothing draws.
   */
  it('unbinds a released seat, so a same-slot successor is not folded', () => {
    const connection = drivable();
    const first = watch(connection);
    first.land(snapshotOf(ORCHESTRATOR));
    const published = first.publishes();

    releaseSeat(connection, ORCHESTRATOR);
    connection.land(
      updateOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke("a successor's row") } }),
    );
    paint();

    expect(first.publishes(), 'a released seat kept folding frames').toBe(published);
    expect(spoken(first), 'the released seat folded a successor frame').toEqual([]);
  });

  it("marks a released seat's pending asks forgotten so a successor ask pairs with its own", () => {
    const connection = drivable();
    const first = watch(connection);
    first.land(snapshotOf(ORCHESTRATOR));
    const key = subjectKey({ session: ORCHESTRATOR });
    const oldFirst = noteAsk(connection, key);
    const oldSecond = noteAsk(connection, key);
    expect(pendingAsksFor(connection, key), 'precondition: the seat has asks pending').toBe(2);

    releaseSeat(connection, ORCHESTRATOR);

    expect(pendingAsksFor(connection, key), 'the released asks stay as tombstones').toBe(2);

    const successor = noteAsk(connection, key);
    const page = (): ServerMessage => ({
      kind: 'page',
      conversation: ORCHESTRATOR,
      turns: [],
      cursor: null,
    });
    expect(retireFor(connection, page()), 'the old answer retires its own forgotten token').toEqual(
      {
        token: oldFirst,
        state: 'forgotten',
        meta: null,
      },
    );
    expect(retireFor(connection, page()), 'the second old answer retires its own token').toEqual({
      token: oldSecond,
      state: 'forgotten',
      meta: null,
    });
    expect(retireFor(connection, page()), 'the successor ask pairs with its own answer').toEqual({
      token: successor,
      state: 'live',
      meta: null,
    });
  });

  it("clears a released seat's superseded ask metadata so it cannot fold into a successor", () => {
    const connection = drivable();
    const first = watch(connection);
    first.land(snapshotOf(ORCHESTRATOR));
    const key = subjectKey({ session: ORCHESTRATOR });
    const old = noteAsk(connection, key);
    forgetAsk(connection, key, old, { direction: 'older', before: 'c1' });

    releaseSeat(connection, ORCHESTRATOR);

    expect(
      retireFor(connection, {
        kind: 'page',
        conversation: ORCHESTRATOR,
        turns: [],
        cursor: null,
      }),
      'the late answer carries no supersede metadata to fold by',
    ).toEqual({ token: old, state: 'forgotten', meta: null });
  });

  /**
   * **A released seat's opened tool outputs go with it.** They are held by
   * call id for the client's life, so a seat that ended would keep every
   * answer its reader had opened.
   */
  it('drops the call outputs a released seat had opened', () => {
    const connection = drivable();
    const first = watch(connection);
    first.land(snapshotOf(ORCHESTRATOR));
    const key = subjectKey({ session: ORCHESTRATOR });
    outputs.post(key, 'tu-released', { kind: 'no_path' });

    releaseSeat(connection, ORCHESTRATOR);

    expect(outputs.of('tu-released'), 'a released seat kept a call output').toBeUndefined();
  });

  /**
   * **A page leaving stops the seat store retaining frames**; the seat itself
   * stays. Without the drain, every frame a busy seat streams while nobody
   * reads stays in the store's tail until the next whole read.
   */
  it('drains the seat store when the page leaves, and keeps draining', () => {
    const { connection, held } = stored();
    const seat = watchSession(connection, ORCHESTRATOR, false);
    const stop = seat.subscribe(() => {});
    const store = held.get({ session: ORCHESTRATOR });
    expect(store, 'the seat opened no store').toBeDefined();
    if (store === undefined) return;
    store.set({ header: { turn_in_flight: false } });

    // A busy seat while the page is up: the tail is the store's to hand a folder.
    for (let at = 0; at < 50; at += 1) store.push(chatFrame(at));
    expect(store.updates().length, 'precondition: the seat kept a tail').toBe(50);

    stop();
    expect(store.updates().length, 'the page left and the tail stayed').toBeLessThan(2);

    // And the frames after the leave do not rebuild it.
    for (let at = 0; at < 100; at += 1) store.push(chatFrame(at + 50));
    expect(store.updates().length, 'a left seat kept streaming frames').toBeLessThan(2);
  });

  /**
   * **A frame keeps folding into a seat nobody is drawing, and the return
   * draws it** (rule 25). The subscription outlives the page, so the row that
   * landed while the reader was elsewhere is in the record the click draws -
   * not re-read, and not lost to a page that stopped listening.
   */
  it('folds a frame that lands on an away seat, and draws it on the return', () => {
    const connection = drivable();
    const away = watch(connection);
    away.land(snapshotOf(ORCHESTRATOR));
    away.stop();

    connection.land(
      updateOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('landed while away') } }),
    );

    const back = watch(connection);
    paint();
    expect(spoken(back), 'the row that landed on the away seat was dropped').toEqual([
      'landed while away',
    ]);
    expect(connection.subscribes(), 'the return asked for the seat again').toBe(1);
    back.stop();
  });

  /**
   * **A refused seat is given back and kept.** A refusal is an answer, not a
   * subscription - the next visit opens it afresh - while the seat itself
   * stays for that visit to find.
   */
  it('gives a refused seat back and keeps it for the next visit', () => {
    const connection = drivable(true);
    const first = watch(connection);
    first.land(snapshotOf(ORCHESTRATOR));
    first.stop();
    expect(connection.unsubscribes(), 'the refused visit gave its subscription back').toBe(1);

    connection.ready();
    const second = watch(connection);
    second.land(snapshotOf(ORCHESTRATOR));
    second.stop();
    expect(connection.unsubscribes(), 'a healthy seat was given back on leave').toBe(1);
    expect(connection.subscribes(), 'the second visit never re-opened the seat').toBe(2);
  });

  /**
   * **What only the store knows is drawn too.** A patch this client cannot
   * place is held there, and a skipped version marks the store resyncing;
   * neither rides a frame, and a seat that repainted only on frames and
   * answers left both silently undrawn (rule 25).
   */
  it('draws the patches it could not place, and says it is catching up', () => {
    const { connection, held } = stored();
    const page = watch(connection);
    const store = held.get({ session: ORCHESTRATOR });
    expect(store, 'the seat opened no store').toBeDefined();
    if (store === undefined) return;

    const seeded = {
      slot: ORCHESTRATOR,
      state: { scan_cwd: '/tmp' },
      header: { session_id: null, seq: 1 },
    };
    const answer: ServerMessage = {
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: seeded,
    };

    store.set(seeded);
    page.land(answer);
    expect(page.read().heldPatches ?? [], 'a clean read held something').toHaveLength(0);

    store.gap('a skipped version');
    expect(page.read().resyncing, 'the gap was not drawn').toBe(true);

    store.unplaced({ state: 'unreadable' });
    expect(page.read().heldPatches, 'the held patch was not drawn').toHaveLength(1);

    // The whole read the gap asked for answers: current, and holding nothing.
    store.set(seeded);
    page.land(answer);
    expect(page.read().resyncing, 'the answer did not draw as current').toBe(false);
    expect(page.read().heldPatches ?? [], 'the answer kept a held patch').toHaveLength(0);
    page.stop();
  });

  /**
   * **The escalation opens the seat's subscription, never a tab.** The arm
   * that raises the role lives outside the seat's own factory, where a bare
   * `open()` is the DOM global: the role would rise with nothing subscribed,
   * and every gate would stay green - `open()` with no arguments is valid
   * TypeScript, and a page that does subscribe opens the seat one step later
   * anyway.
   *
   * The case that catches it is the one the seat's own doc names: a caller
   * that takes the store and never subscribes, so the escalation is the only
   * opener there is.
   */
  it('opens the seat itself when the answering role arrives', () => {
    const windowed = vi.spyOn(window, 'open').mockImplementation(() => null);
    const connection = drivable();
    watchSession(connection, ORCHESTRATOR, false);
    watchSession(connection, ORCHESTRATOR, true);

    expect(connection.subscribes(), 'the escalation opened nothing').toBe(1);
    expect(windowed, 'the escalation called the DOM global').not.toHaveBeenCalled();
  });

  /**
   * **The seat's own record publishes while the page cannot paint.** The same
   * gate, the other store: a frame the page is not there to paint is a frame
   * a reader has to be able to draw when it is, so the write goes out at once
   * rather than waiting on a frame the hidden page will not produce.
   */
  it('publishes a record frame while the page is hidden', async () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));
    const published = page.publishes();

    hidePage();
    vi.useFakeTimers({
      toFake: ['requestAnimationFrame', 'cancelAnimationFrame', 'setTimeout', 'clearTimeout'],
    });
    connection.land(
      updateOf({ chat_appended: { key: ORCHESTRATOR, msg: say('arrived while hidden') } }),
    );

    expect(page.publishes(), 'the frame waited for a paint that cannot come').toBe(published + 1);

    // **And no deadline was armed behind it.** A write that went out AND left
    // a watchdog running would publish a second time, outside the window the
    // line above reads - twice the store's own quarter-second, which is past
    // any deadline it could have set.
    await vi.advanceTimersByTimeAsync(600);
    expect(page.publishes(), 'the hidden write left a deadline running').toBe(published + 1);
    page.stop();
  });

  /**
   * **A frame armed when the page goes hidden does not swallow the ones after
   * it.** That is the common way into the state - a display going off while a
   * turn streams leaves a frame in flight - and an armed frame never fires
   * there, so a gate that answered "one is already pending" would stall this
   * fold and every fold after it. The write goes out instead, taking the
   * frame and its deadline with it.
   */
  it('publishes when the page goes hidden with a frame already pending', async () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));
    const published = page.publishes();

    // The clock is frozen before the first frame, so the frame it arms is
    // still pending when the page goes hidden.
    vi.useFakeTimers({
      toFake: ['requestAnimationFrame', 'cancelAnimationFrame', 'setTimeout', 'clearTimeout'],
    });
    connection.land(
      updateOf({ chat_appended: { key: ORCHESTRATOR, msg: say('armed while visible') } }),
    );
    expect(page.publishes(), 'precondition: the visible frame waited for a paint').toBe(published);

    hidePage();
    connection.land(
      updateOf({ chat_appended: { key: ORCHESTRATOR, msg: say('arrived while hidden') } }),
    );

    expect(
      page.publishes(),
      'the frame pending when the page went hidden swallowed the fold after it',
    ).toBe(published + 1);

    // **And the armed frame went down with it.** A write that published and
    // left the frame in flight would fire it a moment later - a second
    // publish for the record already drawn - so the clock is advanced past
    // the frame's own sixteen milliseconds and the count is read again.
    await vi.advanceTimersByTimeAsync(20);
    expect(page.publishes(), 'the frame the hidden write should have taken down fired').toBe(
      published + 1,
    );
    page.stop();
  });

  /**
   * **An away seat the client still holds is kept current.** Its subscription
   * outlives the page, so a replacement frame asks for the record afresh
   * rather than leaving the seat on the old occupant until a return: the
   * refresh is an ask on the subscription the seat still has, not a second
   * subscription.
   */
  it('refreshes an away seat it still holds when a replacement frame lands', () => {
    const connection = drivable();
    const away = watch(connection);
    away.land(snapshotOf(ORCHESTRATOR));
    away.stop();
    const asked = connection.reads();

    connection.land(updateOf(occupant('new-occupant')));

    expect(connection.reads(), 'the away seat was left on the old occupant').toBe(asked + 1);
    expect(connection.subscribes(), 'the refresh opened a second subscription').toBe(1);
    expect(connection.unsubscribes(), 'the refresh gave the subscription back').toBe(0);
  });

  /**
   * **A record still waiting for a frame is handed over when the page goes.**
   * No frame paints for a page that has left, so a frame that arrived before
   * the leave and would have been published at the next paint is published by
   * the leave itself - and that is the record a return draws.
   */
  it('hands a record waiting for a frame over when the page leaves', () => {
    const connection = drivable();
    const showing = watch(connection);
    showing.land(snapshotOf(ORCHESTRATOR));
    showing.land(updateOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('held') } }));
    // A frame was waiting for a paint when the page left.
    showing.stop();

    const back = watch(connection);
    // The paint that follows has nothing left to write: the leave took the
    // waiting frame out of the queue along with the record it carried. The one
    // write counted here is the subscribe's own handing over.
    paint();
    expect(back.publishes(), 'the leave left a frame armed to paint again').toBe(1);
    expect(spoken(back), 'the frame the leave cut short was lost').toEqual(['held']);
    back.stop();
  });
});

/**
 * The seat between visits: what the client holds, what it asks for again, and
 * what it must not.
 *
 * **The client owns a seat's state, and a seat is not the page drawing it.**
 * The view this client replaced did this for forge's life - one subscribe,
 * every seat's record held, and moving between sessions changing what it
 * draws and nothing else - so these are the cases that hold the same property
 * here.
 */
describe('the seat the client holds between visits', () => {
  /**
   * A subscription lives on one socket, so a client that moved to another
   * address holds a seat on each. A registry keyed on the slot alone hands the
   * new connection the old connection's record, which then draws whatever the
   * seat said before the move and takes no update from the socket now carrying
   * it.
   */
  it('holds a seat per connection rather than per slot', () => {
    const a = drivable();
    const b = drivable();
    const onA = watch(a);
    onA.land(snapshotOf(ORCHESTRATOR));
    expect(onA.read().wire, 'precondition: the first connection holds a record').not.toBeNull();

    const onB = watch(b);

    expect(b.subscribes(), 'the second connection never subscribed the seat itself').toBe(1);
    expect(onB.read().wire, "one connection's record was drawn from another connection").toBeNull();
    onB.stop();
    onA.stop();
  });

  /**
   * **A refusal gives its subscription back, and the next visit opens the
   * seat afresh.** The server watches nothing for a seat it refused - "a
   * refused subscribe leaves nothing to hear" - so the record is cleared and
   * the return subscribes again, which is what a seat that starts later
   * needs. The seat itself is kept; what it does not keep is a subscription
   * that was never granted.
   */
  it('opens a refused seat afresh on the next visit', () => {
    const connection = drivable(true);
    const first = watch(connection);
    expect(first.read().refused, 'precondition: the server refused the seat').toBe(NO_SESSION);
    first.stop();

    const back = watch(connection);

    expect(
      connection.subscribes(),
      'a seat the server held nothing behind was kept as though it were subscribed',
    ).toBe(2);
    expect(back.read().refused, 'the return drew nothing of the refusal').toBe(NO_SESSION);
    back.stop();
  });

  /**
   * **A seat whose want the connection lost is asked again on the next
   * visit** (#3002).
   *
   * This is the contract state a dropped socket leaves: the seat's store
   * survives, the connection's hold on it does not, and nothing tells the
   * page. Counting the seat as open from its store is the state the blank
   * page comes from - neither a return nor a reconnect asks again - so the
   * visit asks from what the connection holds.
   */
  it('opens again a seat whose subscription the connection no longer holds', () => {
    const connection = drivable();
    const first = watch(connection);
    expect(connection.subscribes(), 'precondition: the visit asked for the seat').toBe(1);
    expect(first.read().wire, 'precondition: nothing answered').toBeNull();

    first.stop();
    connection.loseWants();
    const back = watch(connection);

    expect(connection.subscribes(), 'the return left the seat unsubscribed').toBe(2);
    expect(
      connection.opens,
      'the re-ask was a relist over the kept store, not a second subscribe',
    ).toHaveLength(1);
    expect(connection.holds({ session: ORCHESTRATOR }), 'the seat is held again').toBe(true);
    back.stop();
  });

  /**
   * **A shown seat is opened again when the connection opens without holding
   * it.** The open is the moment the loss becomes visible, and a store that is
   * not refused emits nothing of its own: without this, the seat stays blank
   * until a click.
   */
  it('opens a shown seat again when the connection opens without its want', () => {
    const connection = drivable();
    connection.wentTo('connecting');
    const page = watch(connection);
    expect(connection.subscribes(), 'precondition: the visit asked while connecting').toBe(1);
    connection.loseWants();

    connection.wentTo('open');

    expect(connection.subscribes(), 'the open left the shown seat unsubscribed').toBe(2);
    expect(
      connection.opens,
      'the open subscribed a store the page already had instead of relisting it',
    ).toHaveLength(1);
    expect(connection.holds({ session: ORCHESTRATOR }), 'the shown seat is held again').toBe(true);
    page.stop();
  });

  /**
   * **A seat the connection still holds is left alone when one opens.** A
   * relist over a hold that never went would count a second reader and a
   * second whole record on the next reconnect (#3002).
   */
  it('leaves a held seat alone when the connection opens', () => {
    const connection = drivable();
    connection.wentTo('connecting');
    const page = watch(connection);
    expect(connection.subscribes(), 'precondition: the visit asked while connecting').toBe(1);
    expect(connection.holds({ session: ORCHESTRATOR }), 'precondition: the ask is held').toBe(true);

    connection.wentTo('open');

    expect(connection.subscribes(), 'the open re-asked a seat the connection held').toBe(1);
    page.stop();
  });

  /**
   * **A read wanted for a seat the connection does not hold is dropped, not
   * latched.** The connection's hold is what says a read has a subscription
   * to ride; a seat whose ask never went holds nothing, so a wanted read has
   * nothing behind it - and latched instead it would fire later as a whole
   * encode nobody asked for (#3002).
   */
  it('drops a wanted read while the connection holds no subscription', () => {
    const connection = drivable();
    const page = watch(connection);
    expect(connection.subscribes(), 'precondition: the visit asked').toBe(1);
    connection.loseWants();

    rereadSeat(connection, ORCHESTRATOR);

    // The connection comes back holding the seat and the answer lands: a read
    // latched above would fire here, as a second whole record.
    page.wentTo('connecting');
    page.wentTo('open');
    page.land(snapshotOf(ORCHESTRATOR));

    expect(connection.reads(), 'a read latched onto nothing fired later').toBe(0);
    page.stop();
  });

  /**
   * **A subscribe the transport could not take is asked again on the beat.**
   * The transport reports the loss with the same `error` frame a refusal
   * rides, and the refusal beat is the re-ask: a seat with no subscription
   * has nothing a read could ride, so the ask that goes is an open.
   */
  it('asks again a seat whose subscribe the transport could not take', () => {
    vi.useFakeTimers({
      toFake: ['requestAnimationFrame', 'cancelAnimationFrame', 'setTimeout', 'clearTimeout'],
    });
    try {
      const connection = drivable();
      const page = watch(connection);
      expect(connection.subscribes(), 'precondition: the visit asked').toBe(1);
      connection.loseWants();

      connection.land({
        kind: 'error',
        what: 'subscribe',
        why: 'the subscribe did not reach the app',
        subject: { session: ORCHESTRATOR },
        dispatch_id: null,
      });
      vi.advanceTimersByTime(2_000);

      expect(connection.subscribes(), 'the seat was never asked again').toBe(2);
      page.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **A refused seat is asked again while a page shows it, and the answer it
   * meets replaces the refusal.**
   *
   * Nothing arrives to resolve a refusal: the states a session subscribe is
   * refused on are the transport copy's own - behind the answer's number, a
   * seal or a replay the fold has not applied - and the fold catching up is
   * transport state that emits no frame. So a refused subscribe cannot be
   * watched into an answer; the page's own re-ask is what finds it, as a
   * refused `more` already says ("asking again may find it").
   */
  it('asks a refused seat again on a beat, and lands the answer it meets', () => {
    vi.useFakeTimers({
      toFake: ['requestAnimationFrame', 'cancelAnimationFrame', 'setTimeout', 'clearTimeout'],
    });
    try {
      const connection = drivable();
      const page = watch(connection);
      refuseSeat(connection);
      expect(page.read().refused, 'precondition: the seat was refused').toBe(NO_SESSION);

      vi.advanceTimersByTime(1_900);
      expect(connection.reads(), 'the seat was asked again before the beat').toBe(0);
      vi.advanceTimersByTime(200);
      expect(connection.reads(), 'the refused seat was never asked again').toBe(1);

      // The re-ask comes back refused too: the beat keeps going rather than
      // stopping at the first re-ask, because a fold can take more than one.
      const published = page.publishes();
      refuseSeat(connection);
      expect(
        page.publishes(),
        'the same refusal was published again, redrawing the page for no news',
      ).toBe(published);
      vi.advanceTimersByTime(2_000);
      expect(connection.reads(), 'a refusal that repeats stopped the beat').toBe(2);

      connection.ready();
      page.land(snapshotOf(ORCHESTRATOR));
      expect(page.read().wire, "the retry's answer did not land").not.toBeNull();
      expect(page.read().refused, 'the answer did not clear the refusal').toBeNull();

      vi.advanceTimersByTime(5_000);
      expect(connection.reads(), 'a seated record was asked for again').toBe(2);
      page.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **A beat that is still pending when the answer lands has nothing to ask
   * for.** The record is the answer the beat was asking for, so firing it
   * would unsubscribe and subscribe a seat that has just been answered.
   */
  it('asks nothing after the answer lands with the beat still pending', () => {
    vi.useFakeTimers({
      toFake: ['requestAnimationFrame', 'cancelAnimationFrame', 'setTimeout', 'clearTimeout'],
    });
    try {
      const connection = drivable();
      const page = watch(connection);
      refuseSeat(connection);
      expect(page.read().refused, 'precondition: the seat was refused').toBe(NO_SESSION);

      // The answer lands inside the beat, and the refusal is gone with it.
      connection.ready();
      page.land(snapshotOf(ORCHESTRATOR));
      expect(page.read().wire, 'precondition: the answer landed').not.toBeNull();

      vi.advanceTimersByTime(5_000);
      expect(connection.reads(), 'a beat fired over a seat that had answered').toBe(0);
      page.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **A leave gives the refused seat back, and the beat dies with it.** This
   * is the leave's own teardown rather than a retry guard: `leaving` gives the
   * subscription back and clears the seat's held store, which is what keeps a
   * beat from outliving the page that armed it.
   */
  it('gives the seat back on leave, so a pending beat asks nothing', () => {
    vi.useFakeTimers({
      toFake: ['requestAnimationFrame', 'cancelAnimationFrame', 'setTimeout', 'clearTimeout'],
    });
    try {
      const connection = drivable();
      const page = watch(connection);
      refuseSeat(connection);
      expect(page.read().refused, 'precondition: the seat was refused').toBe(NO_SESSION);

      page.stop();
      expect(connection.unsubscribes(), 'the leave kept the refused subscription').toBe(1);
      vi.advanceTimersByTime(5_000);
      expect(connection.reads(), 'the beat asked after its page had gone').toBe(0);
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **A seat opened for the answering role, with no page showing it yet, is
   * not asked again either.** The escalation opens the subscription before
   * any page subscribes the store, so `shown` is the only thing that says
   * nobody is drawing it.
   */
  it('asks nothing for a seat no page shows', () => {
    vi.useFakeTimers({
      toFake: ['requestAnimationFrame', 'cancelAnimationFrame', 'setTimeout', 'clearTimeout'],
    });
    try {
      const connection = drivable();
      // The role opens the seat; nothing subscribes the store, so no page is
      // showing it.
      watchSession(connection, ORCHESTRATOR, false);
      watchSession(connection, ORCHESTRATOR, true);
      refuseSeat(connection);

      vi.advanceTimersByTime(5_000);
      expect(connection.reads(), 'a seat no page showed was asked again').toBe(0);
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **A hidden page does not ask, and its return picks the beat up.** A
   * background tab retrying a refused seat forever is a whole encode per
   * beat for a record nobody is looking at; the return is the moment the
   * page can say it is looking again.
   */
  it('stops the beat while the page is hidden, and picks it up when it returns', () => {
    vi.useFakeTimers({
      toFake: ['requestAnimationFrame', 'cancelAnimationFrame', 'setTimeout', 'clearTimeout'],
    });
    try {
      const connection = drivable();
      const page = watch(connection);
      refuseSeat(connection);
      hidePage();

      vi.advanceTimersByTime(5_000);
      expect(connection.reads(), 'a hidden page kept asking for a refused seat').toBe(0);

      delete (document as { hidden?: boolean }).hidden;
      document.dispatchEvent(new Event('visibilitychange'));
      vi.advanceTimersByTime(2_000);
      expect(connection.reads(), 'the returning page did not pick the beat up').toBe(1);
      page.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **A lost ask re-arms on the return too.** A page hidden when its
   * subscribe was lost has no refused store to draw and no cue left once its
   * beat stopped; without the hold test in `wake`, the return would arm
   * nothing and the seat would come back blank (#3002).
   */
  it('re-arms on the return for a seat whose ask was lost while hidden', () => {
    vi.useFakeTimers({
      toFake: ['requestAnimationFrame', 'cancelAnimationFrame', 'setTimeout', 'clearTimeout'],
    });
    try {
      const connection = drivable();
      const page = watch(connection);
      expect(connection.subscribes(), 'precondition: the visit asked').toBe(1);
      connection.loseWants();
      hidePage();

      connection.land({
        kind: 'error',
        what: 'subscribe',
        why: 'the subscribe did not reach the app',
        subject: { session: ORCHESTRATOR },
        dispatch_id: null,
      });
      vi.advanceTimersByTime(2_000);
      expect(connection.subscribes(), 'a hidden page asked for a seat nobody was looking at').toBe(
        1,
      );

      delete (document as { hidden?: boolean }).hidden;
      document.dispatchEvent(new Event('visibilitychange'));
      vi.advanceTimersByTime(2_000);
      expect(connection.subscribes(), 'the return did not re-ask the lost seat').toBe(2);
      page.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **A reconnect's own subscribe is the ask, so a beat armed across the drop
   * is a second one.** The socket re-subscribes every subject it holds when
   * the socket opens again; a beat firing behind it unsubscribes and
   * subscribes a seat the reconnect has just asked for.
   */
  it("drops the beat a reconnect's own subscribe answers", () => {
    vi.useFakeTimers({
      toFake: ['requestAnimationFrame', 'cancelAnimationFrame', 'setTimeout', 'clearTimeout'],
    });
    try {
      const connection = drivable();
      const page = watch(connection);
      refuseSeat(connection);

      connection.wentTo('connecting');
      connection.wentTo('open');
      vi.advanceTimersByTime(2_000);
      expect(connection.reads(), 'the beat asked behind the reconnect').toBe(0);
      page.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **Another seat's refusal is not this seat's answer.** The connection is
   * shared, so every seat hears every refusal; a seat whose own store is
   * refused from an earlier ask must not have the ask it has in flight spent
   * by a refusal the socket named for someone else.
   */
  it("spends no ask on another seat's refusal", () => {
    vi.useFakeTimers({
      toFake: ['requestAnimationFrame', 'cancelAnimationFrame', 'setTimeout', 'clearTimeout'],
    });
    try {
      const connection = drivable();
      const page = watch(connection);
      refuseSeat(connection);
      vi.advanceTimersByTime(2_000);
      expect(connection.reads(), 'precondition: the beat asked').toBe(1);

      const other: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'thread' };
      connection.land({
        kind: 'error',
        what: 'subscribe',
        why: NO_SESSION,
        seat: other,
        subject: { session: other },
        dispatch_id: null,
      });
      // A frame that wants a whole record asks only when nothing is in flight:
      // spent by the other seat's refusal, this one would ask again.
      page.land(frameOf(occupant('new'), 2));
      expect(connection.reads(), "another seat's refusal spent this seat's ask").toBe(1);
      page.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **A refusal with no subject is this seat's when its store says so.** The
   * wire's own errors name no subject, so a frame off an older server falls
   * back to the store the socket refused - and that answer still spends the
   * ask in flight rather than leaving it standing forever.
   */
  it('spends the ask on an unattributed refusal', () => {
    vi.useFakeTimers({
      toFake: ['requestAnimationFrame', 'cancelAnimationFrame', 'setTimeout', 'clearTimeout'],
    });
    try {
      const connection = drivable();
      const page = watch(connection);
      refuseSeat(connection);
      vi.advanceTimersByTime(2_000);
      expect(connection.reads(), 'precondition: the beat asked').toBe(1);

      // No `subject`: the wire's own refusal, attributed by the store alone.
      expect(
        () => connection.land({ kind: 'error', what: 'subscribe', why: NO_SESSION }),
        'an unattributed refusal threw instead of falling back to the store',
      ).not.toThrow();
      page.land(frameOf(occupant('new'), 2));
      expect(connection.reads(), 'the unattributed refusal left the ask standing').toBe(2);
      page.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **A refusal is cleared with the visit that met it, not carried.**
   *
   * It is an answer rather than a record, so the leave writes it away and the
   * next visit is handed a cold load rather than the refusal it met. **Read
   * off the return's own subscription, and off its FIRST value**: the leave's
   * write goes to whoever comes next, and the subscriber that left is already
   * gone by the time it lands. The seat is ready by then, so nothing re-reads
   * over the top of it - a read of a ready store with no snapshot yet
   * publishes nothing, which is what leaves the cleared value to be seen.
   */
  it('clears a refusal with the visit that met it', () => {
    const connection = drivable(true);
    const first = watch(connection);
    expect(first.read().refused, 'precondition: the server refused the seat').toBe(NO_SESSION);
    first.stop();
    connection.ready();

    const seen: (string | null)[] = [];
    const back = watchSession(connection, ORCHESTRATOR, true);
    const stop = back.subscribe((read) => seen.push(read.refused));

    expect(seen[0], 'the return drew the refusal the last visit met').toBeNull();
    stop();
  });

  /**
   * A drop and its reconnect are the seat's, not the page's: the reconnect
   * answers with a snapshot of its own, and it replaces the record rather than
   * merging into it. Left to the page, a drop nobody was showing leaves the
   * pacing armed for the pre-drop read, and the reconnect's whole record is
   * merged away - the previous occupant's conversation standing as this one's.
   */
  it('replaces the record on a reconnect even when nobody was showing the seat', () => {
    const connection = drivable();
    const away = watch(connection);
    away.land(snapshotOf(ORCHESTRATOR, { conversation: { turns: [], compaction_count: 0 } }));
    away.land(updateOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('hello') } }));
    paint();
    expect(away.read().wire?.conversation.turns, 'precondition: the frame landed').toHaveLength(1);
    away.stop();

    // A drop reports `connecting` on both connections; `closed` is the shell
    // replacing the connection, which releases the seat instead.
    connection.wentTo('connecting');
    connection.wentTo('open');
    connection.land(snapshotOf(ORCHESTRATOR, { conversation: { turns: [], compaction_count: 0 } }));

    const back = watch(connection);
    expect(
      back.read().wire?.conversation.turns,
      'the reconnect merged into the record the drop left instead of replacing it',
    ).toHaveLength(0);
    back.stop();
  });
});

/**
 * The read this client still makes, and the one answer it refuses.
 *
 * **Every slice a frame can carry has a handler now**, so a read is the whole
 * record and there is no field a timer keeps fresh: the poll retired with the
 * last one. What is left to pin is when an ANSWER is taken - a cold load, a
 * reconnect and a swap are owed the whole record, and an answer the frames
 * have already outrun is not.
 */
describe('the read, and the answer a frame has outrun', () => {
  /**
   * **A seat shown again draws what it holds and asks for nothing.** The
   * record it kept is the one the frames kept fresh, so a return is a draw
   * rather than a read - the burst this whole series exists to delete.
   */
  it('draws a seat shown again without asking for it', () => {
    const connection = drivable();
    const showing = watch(connection);
    showing.land(snapshotOf(ORCHESTRATOR));
    showing.stop();

    const back = watch(connection);
    // The seat is answered as it would be on a socket, where the reconnect
    // that carried the page back also answered the subscribe.
    back.land(snapshotOf(ORCHESTRATOR));
    const asked = connection.reads();
    expect(asked, 'the return read the seat rather than drawing what it holds').toBe(0);

    back.stop();
  });

  /**
   * **An answer the frames have outrun is dropped, and asks for nothing.**
   * Everything a frame can carry is in the record the frames carried forward -
   * one more encode would be outrun too (#1472) - so asking for it again is a
   * whole server encode apiece; the answer's three live-patched slices plus
   * the review-read diff are taken from the answer itself (#2563).
   */
  it('drops an answer the frames have outrun without asking again', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 } },
        { epoch: 'one', seq: 1 },
      ),
    );
    // The read goes out before the frame that carries the record forward.
    rereadSeat(connection, ORCHESTRATOR);
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('hello') } }, 1));
    paint();
    expect(page.read().wire?.conversation.turns, 'precondition: the frame landed').toHaveLength(1);
    const asked = page.reads();

    // An answer encoded before the frame that carried the record forward.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'stale' } },
        { epoch: 'one', seq: 1 },
      ),
    );
    paint();

    expect(page.read().wire?.work.branch, 'a stale answer reached the record').not.toBe('stale');
    expect(spoken(page), "the frames' rows were lost with the answer").toEqual(['hello']);
    expect(page.reads(), 'an outrun answer bought a whole re-read').toBe(asked);
    expect(connection.ranges, 'the drop asked for numbers it already held').toHaveLength(0);
    page.stop();
  });

  /**
   * **An outrun answer still hands over the slices no frame carries, and the
   * diff its review read took.** The server patches the three live-patched
   * slices - `reviews`, `tree_reviews` and `resume_sessions` - as their
   * movers land, but an ANSWER does not arrive as a delta - it is a whole
   * record, older than the frames it arrives beside. A drop that took nothing
   * would lose a review page's base and a review notice's strip while the
   * seat streamed, so the answer's three live-patched slices plus the
   * review-read diff are taken and the record the frames carried stays.
   */
  it('keeps the live-patched slices and the review diff of an answer the frames outran', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 } },
        { epoch: 'one', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('hello') } }, 1));
    paint();

    // The review page's own read goes out, and a frame carries the record
    // past the answer's encode point.
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    const asked = page.reads();
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('more', 'u2') } }, 2));
    paint();

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: { turns: [], compaction_count: 0 },
          diff: { truncated: true },
          reviews: { threads: { outcome: 'read', value: [] } },
          tree_reviews: { threads: { outcome: 'read', value: [] } },
          resume_sessions: ['a-session'],
        },
        { epoch: 'one', seq: 1 },
      ),
    );
    paint();

    expect(page.reads(), 'the outrun answer bought a whole re-read').toBe(asked);
    expect(spoken(page), "the frames' rows were lost to the answer").toEqual(['hello', 'more']);
    const held = page.read().wire;
    expect(held?.diff?.truncated, 'the diff slice was not taken').toBe(true);
    expect(held?.reviews.threads.outcome, 'the reviews slice was not taken').toBe('read');
    expect(held?.tree_reviews.threads.outcome, 'the tree reviews slice was not taken').toBe('read');
    expect(held?.resume_sessions, 'the resume list was not taken').toEqual(['a-session']);
    expect(page.read().review, 'the review read was not marked on the record').toBe(true);
    page.stop();
  });

  /**
   * **A swap's frame waits for the swap answer, and the answer replaces the
   * old record.** A numbered seal marks the previous occupant's record stale,
   * so the new epoch's first frame neither merges onto it nor opens an ask;
   * the answer lands, and the frame is delivered onto the new record once.
   */
  it('holds a swap frame out of the old record until the swap answer lands', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(ORCHESTRATOR, {
        conversation: { turns: [], compaction_count: 0 },
        work: { branch: 'old' },
      }),
    );
    page.land(frameOf(occupant('new'), 2));
    const asked = page.reads();

    // The new epoch's first frame lands while the answer is in flight.
    page.land(
      frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('the new row', 'n1') } }, 1),
    );
    paint();

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'new' } },
        { epoch: 'new', seq: 1 },
      ),
    );

    expect(
      page.read().wire?.work.branch,
      'the swap answer was dropped, so the previous record stood',
    ).toBe('new');
    expect(page.reads(), 'the swap answer bought a whole re-read').toBe(asked);
    expect(connection.ranges, 'the frozen swap frame opened a range ask').toEqual([]);

    page.land({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: 'new',
      ask: 0,
      frames: [
        {
          seq: 1,
          update: { chat_appended: { key: ORCHESTRATOR, msg: spoke('the new row', 'n1') } },
        },
      ],
    });
    paint();
    expect(spoken(page), 'the new epoch row was drawn twice or not at all').toEqual([
      'the new row',
    ]);
    page.stop();
  });

  /**
   * **Every outrun is dropped, and no re-ask follows** (#1472, #2563). A seat
   * framed faster than a round trip outruns every answer, so a re-ask per
   * answer was a full server encode apiece forever; the record the frames
   * carried forward IS the record, and one more encode would be outrun too.
   * Pinned on a named occupant, so the same-occupant id comparison is what
   * decides the drop.
   */
  it('drops every answer the frames have outrun without asking again', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 } },
        { epoch: 'one', seq: 1 },
      ),
    );

    for (let round = 1; round <= 4; round += 1) {
      rereadSeat(connection, ORCHESTRATOR);
      page.land(
        frameOf(
          { chat_appended: { key: ORCHESTRATOR, msg: spoke(`line ${round}`, `u${round}`) } },
          round,
        ),
      );
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 } },
          { epoch: 'one', seq: 1 },
        ),
      );
    }
    // Publishes are paint-gated: the frames' draws are still queued.
    paint();

    expect(page.reads(), 'an outrun answer bought a whole re-read').toBe(4);
    expect(
      page.read().wire?.conversation.turns,
      "a stale answer reached the record, or the frames' rows were lost",
    ).toHaveLength(4);
    page.stop();
  });

  /**
   * **An outrun answer is adopted when no record has landed yet.** A numbered
   * seal before the open's answer resets the run to the new occupant; the
   * open answer is pre-reset and buys the replacement read, which frames 1-2
   * outrun while the seat still holds no record. There is no record for those
   * frames to have carried forward, so the answer is adopted, the stretch
   * above its encode point is asked back, and the next frame draws after the
   * repair rather than the seat staying blank.
   */
  it('adopts an outrun answer when no record has landed yet', () => {
    const connection = drivable();
    const page = watch(connection);
    // A numbered connected arrives before the open's answer.
    page.land(frameOf(occupant('B'), 2));
    // The open's answer is pre-reset; the replacement read for B goes out.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'pre' } },
        { epoch: 'old', seq: 1 },
      ),
    );
    expect(connection.refreshes, 'precondition: the replacement read went out').toHaveLength(1);
    // Frames 1 and 2 arrive before any record exists.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('two', 'u2') } }, 2));
    paint();
    expect(page.read().wire, 'precondition: no record had landed').toBeNull();
    expect(spoken(page), 'precondition: nothing drew without a record').toEqual([]);
    expect(connection.ranges, 'precondition: no range ask went out').toEqual([]);

    // The replacement answer is outrun by those frames.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'B' } },
        { epoch: 'B', seq: 1 },
      ),
    );
    paint();
    expect(
      page.read().wire?.header.session_id,
      'the outrun answer was dropped and no record landed',
    ).toBe('B');
    expect(page.read().wire?.work.branch).toBe('B');
    expect(spoken(page), 'the outrun frames drew before the repair').toEqual([]);

    // The stretch the frames outran the answer on is asked back, and a
    // subsequent frame draws on the adopted record once the repair lands.
    expect(connection.ranges, 'the outrun frames were not asked back').toEqual([
      { slot: ORCHESTRATOR, epoch: 'B', from: 1, to: 2 },
    ]);
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    paint();
    expect(spoken(page), 'a frame drew above the unrepaired stretch').toEqual([]);
    page.land(
      repairOf(ORCHESTRATOR, [
        { seq: 1, update: { chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } } },
        { seq: 2, update: { chat_appended: { key: ORCHESTRATOR, msg: spoke('two', 'u2') } } },
      ]),
    );
    paint();
    expect(spoken(page), 'the repaired frames and successor did not draw').toEqual([
      'one',
      'two',
      'three',
    ]);
    expect(connection.ranges, 'the repaired run asked for more range').toHaveLength(1);
    page.stop();
  });

  /**
   * **A blank seat's outrun answer at the boundary still recovers its one
   * uncovered frame.** When the answer's encode point equals the highest
   * number seen (`reach.seq === seat.seen`), the answer covers the numbers
   * below it and asks back that single frame.
   */
  it('asks back the frame at a blank seat outrun answer boundary', () => {
    const connection = drivable();
    const page = watch(connection);
    // A numbered seal resets the run before the open's answer.
    page.land(frameOf(occupant('B'), 2));
    // The open's answer is pre-reset; the replacement read for B goes out.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'pre' } },
        { epoch: 'old', seq: 1 },
      ),
    );
    expect(connection.refreshes, 'precondition: the replacement read went out').toHaveLength(1);
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('two', 'u2') } }, 2));
    expect(page.read().wire, 'precondition: no record had landed').toBeNull();

    // The replacement answer's encode point equals the highest number seen:
    // it covers number 1 and the frame at 2 is owed back.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'a', messages: [spoke('one', 'u1')] }],
            compaction_count: 0,
          },
          work: { branch: 'B' },
        },
        { epoch: 'B', seq: 2 },
      ),
    );
    paint();
    expect(page.read().wire?.header.session_id, 'the boundary answer was not adopted').toBe('B');
    expect(connection.ranges, 'the frame at the boundary was not asked back').toEqual([
      { slot: ORCHESTRATOR, epoch: 'B', from: 2, to: 2 },
    ]);
    page.land(
      repairOf(ORCHESTRATOR, [
        { seq: 2, update: { chat_appended: { key: ORCHESTRATOR, msg: spoke('two', 'u2') } } },
      ]),
    );
    paint();
    expect(spoken(page), 'the repaired boundary frame did not draw').toEqual(['one', 'two']);
    page.stop();
  });

  /**
   * **A read wanted while an outrun answer was in flight is still served.**
   * The drop spends the ask, but a want latched behind it would be unserved
   * with no ask outstanding - the two-sources answer a review page's own read
   * exists to prevent - and would fire later as a stray read. Every path that
   * spends an ask funnels through the same want.
   */
  it('serves a read wanted while an outrun answer landed', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 } },
        { epoch: 'one', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one') } }, 1));

    // An ask goes out, and a review read is wanted behind it.
    rereadSeat(connection, ORCHESTRATOR);
    const asked = page.reads();
    rereadSeat(connection, ORCHESTRATOR, { review: true });

    // A frame carries the record past the answer's encode point.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('two', 'u2') } }, 2));
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 } },
        { epoch: 'one', seq: 1 },
      ),
    );

    expect(page.reads(), 'the want latched behind the dropped answer was never served').toBe(
      asked + 1,
    );
    expect(connection.refreshes.at(-1), 'the want was served as the scope it asked for').toEqual({
      review: true,
      ask: 'reread',
    });

    // A clean answer lands, and the want is NOT served a second time: it was
    // spent on the drop, not left latched for the next answer.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 } },
        { epoch: 'one', seq: 4 },
      ),
    );
    expect(page.reads(), 'the served want fired again behind the next answer').toBe(asked + 1);
    page.stop();
  });

  /**
   * **The swap's take is the other path a latched want rides** (#2276). A
   * review read wanted during a swap's whole-record flight is served by the
   * answer that lands, because the take spends the ask - left latched, it
   * would have no ask outstanding and would fire later as a stray read.
   */
  it('serves a read wanted while a swap answer the frames outran landed', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(ORCHESTRATOR, {
        conversation: { turns: [], compaction_count: 0 },
        work: { branch: 'old' },
      }),
    );
    // The swap asks for the whole record, and a review read is wanted behind
    // it.
    page.land(frameOf(occupant('new'), 2));
    const asked = page.reads();
    rereadSeat(connection, ORCHESTRATOR, { review: true });

    // The new epoch's first frame carries the record past the answer's
    // encode point.
    page.land(
      frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('the new row', 'n1') } }, 1),
    );
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'new' } },
        { epoch: 'new', seq: 1 },
      ),
    );

    expect(page.reads(), 'the want latched behind the swap answer was never served').toBe(
      asked + 1,
    );
    expect(connection.refreshes.at(-1), 'the want was served as the scope it asked for').toEqual({
      review: true,
      ask: 'reread',
    });
    page.stop();
  });

  /**
   * **The drop's premise is a record of the answer's OWN occupant, and a
   * swap's read is not one** (#2276). A wipe starts the count again without
   * clearing the record, so the new epoch's frames merge onto the PREVIOUS
   * occupant's conversation - and dropping the answer there leaves those rows
   * standing. The first outrun adopts the new record and fetches the frames
   * above it; the outruns that follow are same-occupant and drop.
   */
  it('adopts the new occupant on the first outrun, rather than keeping the previous one', () => {
    const connection = drivable();
    const page = watch(connection);
    // The seat's own occupant, with a row of its conversation.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 } },
        { epoch: 'old', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('before', 'u0') } }, 1));
    paint();
    expect(spoken(page), 'precondition: the old occupant has a row of its own').toEqual(['before']);

    // The seat takes a new occupant: the page asks for the whole record.
    page.land(frameOf(occupant('new'), 2));
    expect(page.reads(), 'precondition: the swap asked for a whole record').toBe(1);

    // The live loop: one frame, then the answer, four rounds, the answer every
    // time behind the frames. The answers carry a record of their own, so "the
    // new occupant's record was adopted" cannot read alike with "the old one
    // was left standing".
    for (let round = 1; round <= 4; round += 1) {
      page.land(
        frameOf(
          { chat_appended: { key: ORCHESTRATOR, msg: spoke(`line ${round}`, `u${round}`) } },
          round,
        ),
      );
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'new' } },
          { epoch: 'new', seq: 1 },
        ),
      );
    }
    paint();

    expect(
      page.read().wire?.work.branch,
      'the swap answer was dropped, so the new occupant record was never adopted',
    ).toBe('new');
    expect(
      spoken(page),
      "the previous occupant's rows stood where the new record's belong",
    ).toEqual([]);
    expect(page.reads(), 'the swap outruns bought a whole re-read apiece').toBe(1);
    page.stop();
  });

  /**
   * **A refusal names no subject, and this client now holds many seats.** The
   * socket hangs a refusal on the oldest ask the connection has outstanding,
   * and every held seat's listener is handed the error - so a seat whose own
   * store was not the refused one must leave its ask standing. Spent here, the
   * whole record a swap asked for is merged instead of taken, and the previous
   * occupant's conversation stands until the next replace or a reconnect.
   */
  it("does not spend another seat's refusal on its own whole-record ask", () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, { conversation: { turns: [], compaction_count: 0 } }));
    page.land(updateOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('hello') } }));
    paint();
    page.land(updateOf(occupant('new')));
    expect(page.reads(), 'precondition: the swap asked for a whole record').toBe(1);

    // Another seat's subscribe refused, while this page's ask is in flight.
    page.land({ kind: 'error', what: 'subscribe', why: NO_SESSION });

    page.land(snapshotOf(ORCHESTRATOR, { conversation: { turns: [], compaction_count: 0 } }));
    expect(
      page.read().wire?.conversation.turns,
      "another seat's refusal demoted the swap's whole record to a merge",
    ).toHaveLength(0);
    page.stop();
  });

  it('keeps a swap whole when an unrelated error lands before its answer', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, { conversation: { turns: [], compaction_count: 0 } }));
    page.land(updateOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('hello') } }));
    paint();

    page.land(updateOf(occupant('new')));
    // An error names no subject, so it is not this seat's record - and it must
    // not spend the answer the swap is waiting for.
    page.land({ kind: 'error', what: 'more', why: 'no page' });
    page.land(snapshotOf(ORCHESTRATOR, { conversation: { turns: [], compaction_count: 0 } }));

    expect(
      page.read().wire?.conversation.turns,
      'an error for something else let the swap answer be merged',
    ).toHaveLength(0);
    page.stop();
  });

  /**
   * **A frame that settles a swap waits for the swap record.** The numbered
   * seal makes the previous occupant's record stale, so the new epoch's
   * settle frame does not draw onto it and opens no range ask; the answer
   * lands, and a later delivery of the frame applies to the new record.
   */
  it('applies a swap settle to the new record once the swap answer lands', () => {
    const connection = drivable();
    const page = watch(connection);
    // The seat's record says a turn is running.
    page.land(snapshotOf(ORCHESTRATOR, { header: { turn_in_flight: true } }, { seq: 1 }));

    // A frame that replaces the record asks for a whole one, which is what a
    // reconnect or a swap does.
    page.land(frameOf(occupant('new'), 2));
    const asked = page.reads();

    // The turn settles while that answer is in flight - the new epoch's
    // first frame.
    page.land(frameOf({ turn_complete: { key: ORCHESTRATOR } }, 1));
    paint();

    // The answer lands, encoded before the settle: the swap's record.
    page.land(
      snapshotOf(ORCHESTRATOR, { header: { turn_in_flight: true } }, { seq: 1, epoch: 'new' }),
    );

    expect(page.read().wire?.header.session_id, 'the swap answer did not land').toBe('new');
    expect(connection.ranges, 'the frozen settle frame opened a range ask').toEqual([]);
    expect(page.reads(), 'the swap answer bought a whole re-read').toBe(asked);

    // The settle arrives once the record is fresh, and applies to it.
    page.land({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: 'new',
      ask: 0,
      frames: [{ seq: 1, update: { turn_complete: { key: ORCHESTRATOR } } }],
    });
    paint();
    expect(page.read().wire?.header.turn_in_flight, 'the settle was lost').toBe(false);
    page.stop();

    // The control: the same answer with nothing outrunning it is adopted
    // whole, and no range is asked for.
    const control = drivable();
    const other = watch(control);
    other.land(snapshotOf(ORCHESTRATOR, { header: { turn_in_flight: true } }, { seq: 1 }));
    other.land(frameOf(occupant('new'), 2));
    const askedOnce = other.reads();
    other.land(
      snapshotOf(
        ORCHESTRATOR,
        { header: { turn_in_flight: true }, work: { branch: 'new' } },
        { seq: 2, epoch: 'new' },
      ),
    );

    expect(other.read().wire?.work.branch, 'the control took the record').toBe('new');
    expect(other.reads(), 'a clean answer was asked for again').toBe(askedOnce);
    expect(control.ranges, 'a clean answer asked for numbers it carried').toHaveLength(0);
  });

  /**
   * **A take's frame draws on arrival while the seat's stream is at a gap.**
   * The family rides the connection's `dictate` subject and carries no seat
   * number - the server leaves it unnumbered - so it arrives between seat
   * frames that are still held for a hole, and it must draw anyway: held for
   * the gap it would wait out exactly the delay the subject exists to remove.
   */
  it('draws a take frame on arrival while the seat stream holds a gap', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR));
    // A seat frame above the stream's next number opens a hole and waits.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('above the hole') } }, 2));
    paint();
    expect(spoken(page), 'precondition: the seat frame is held').not.toContain('above the hole');

    page.land(updateOf({ dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 1 } }));
    paint();
    expect(page.read().wire?.composer.take, 'the take drew despite the gap').toMatchObject({
      phase: 'recording',
    });
    expect(connection.ranges, 'nothing about the take was read as a hole').toEqual([
      { slot: ORCHESTRATOR, epoch: null, from: 1, to: 1 },
    ]);

    // **The seat's run is undisturbed by the take.** A frame after it still
    // waits behind the same hole asking for nothing new - a take that moved
    // the seat's counter would show here - and the repair releases the run in
    // order with the take still standing.
    page.land(
      frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('after the take', 'u3') } }, 3),
    );
    paint();
    expect(connection.ranges, 'the seat frame after the take opened no second ask').toEqual([
      { slot: ORCHESTRATOR, epoch: null, from: 1, to: 1 },
    ]);

    page.land(
      repairOf(ORCHESTRATOR, [
        {
          seq: 1,
          update: { chat_appended: { key: ORCHESTRATOR, msg: spoke('the hole fills', 'u0') } },
        },
      ]),
    );
    paint();
    expect(spoken(page), 'the run resumes in order under the live take').toEqual([
      'the hole fills',
      'above the hole',
      'after the take',
    ]);
    expect(page.read().wire?.composer.take, 'and the take still stands').toMatchObject({
      phase: 'recording',
    });
    page.stop();
  });

  it('does not read a take off the record, and does read the notice', () => {
    const connection = drivable();
    const page = watch(connection);
    // A take belongs to the connection that started it, so the narrowing
    // reads none off a record and this client builds its own from that
    // connection's updates. **The notice it does read** (#1360): the seat
    // re-hands a landing nobody has sent, which is what brings the words
    // back to a page that reloaded in between - and the landing memory is
    // what decides whether a page may place them.
    page.land(
      snapshotOf(ORCHESTRATOR, {
        composer: {
          take: { phase: 'recording', floor_db: -50, levels: [], peak_db: -50 },
          notice: { kind: 'landed', text: 'the words', truncated: false },
          machine: null,
        },
      }),
    );

    expect(
      page.read().wire?.composer.take,
      "a record-carried take is not this client's",
    ).toBeNull();
    expect(
      page.read().wire?.composer.notice,
      "the record's unsent words are, and they are carried through as they came",
    ).toEqual({ kind: 'landed', text: 'the words', truncated: false });
    page.stop();
  });

  /**
   * **A whole-record answer carries no take, and the take the fold drew must
   * survive it.** The row is drawn off the record, so an answer that dropped
   * the take the page's own updates had drawn emptied the screen while the
   * recording stayed live - the vanishing recording of #1880.
   */
  it('keeps the take this connection started across a whole-record answer', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}));
    page.land(updateOf({ dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 1 } }));
    paint();
    expect(page.read().wire?.composer.take, 'precondition: the fold drew the take').not.toBeNull();

    // The seat is left and returned to: the return's subscribe is answered
    // with a whole record, and a take is not on one. The answer differs from
    // the first record in a field of its own, so "the take was carried" and
    // "the answer was ignored" cannot read alike.
    page.land(snapshotOf(ORCHESTRATOR, { work: { branch: 'returned' } }));

    expect(page.read().wire?.work.branch, 'the answer itself was not taken').toBe('returned');
    expect(
      page.read().wire?.composer.take,
      'the recording vanished from the record',
    ).not.toBeNull();
    page.stop();
  });

  /**
   * **An ending is this view's own observation, and a read carries none.**
   * A prompt queued when its process died leaves one dim line where its card
   * was - and the seat's own resume answers with a record whose queue is
   * empty, which states the same fact through a carrier that never saw the
   * ending. Dropped there, the words reach no surface at all: the card went
   * with the process, and the line goes with the read.
   */
  it('keeps the ending this view watched leave across a whole-record answer', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}));
    page.land(
      updateOf({
        prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'doomed words' },
      }),
    );
    page.land(
      updateOf({
        connection_failed: { key: ORCHESTRATOR, message: 'the process exited' },
      }),
    );
    paint();
    expect(page.read().wire?.queue_ended, 'precondition: the death wrote the ending').toEqual({
      text: 'doomed words',
      state: 'not_sent',
      reason: 'the session ended before this prompt ran',
      source: 'you',
    });

    // The seat resumes: the answer carries what is waiting, which is nothing,
    // and an ending is not on it. A field of its own moves, so "the ending was
    // carried" and "the answer was ignored" cannot read alike.
    page.land(snapshotOf(ORCHESTRATOR, { state: { scan_cwd: '/returned' } }));

    expect(page.read().wire?.state.scan_cwd, 'the answer itself was not taken').toBe('/returned');
    expect(
      page.read().wire?.queue_ended,
      'the ending vanished from the record, and its words draw nowhere',
    ).toEqual({
      text: 'doomed words',
      state: 'not_sent',
      reason: 'the session ended before this prompt ran',
      source: 'you',
    });
    page.stop();
  });

  /**
   * **When the read carries the ending, the read wins.** The core holds the
   * last line a seat drew, so a whole-record answer is the newer word than
   * anything this view watched - even when that word is that there is no
   * ending any more, which is what an occupant swap leaves.
   */
  it('takes the ending a whole-record read carries, and its clearing', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}));
    page.land(
      updateOf({
        prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'old words' },
      }),
    );
    page.land(
      updateOf({
        connection_failed: { key: ORCHESTRATOR, message: 'the process exited' },
      }),
    );
    paint();
    expect(page.read().wire?.queue_ended, 'precondition: the view holds a line').not.toBeNull();

    // The server's own line, newer than the one this view watched.
    page.land(
      snapshotOf(ORCHESTRATOR, {
        state: {
          queue_ended: {
            text: 'server words',
            reason: 'the CLI cancelled it before it ran',
            source: 'cron',
          },
        },
      }),
    );
    expect(page.read().wire?.queue_ended, "the read's line is the one drawn").toEqual({
      text: 'server words',
      state: 'not_sent',
      reason: 'the CLI cancelled it before it ran',
      source: 'cron',
    });

    // The occupant changed and the core cleared its ending: an explicit null
    // is the server saying so, and the old occupant's line must go.
    page.land(snapshotOf(ORCHESTRATOR, { state: { queue_ended: null } }));
    expect(
      page.read().wire?.queue_ended,
      "the previous occupant's ending does not outlive the read that cleared it",
    ).toBeNull();
    page.stop();
  });

  /**
   * **A read whose queue has rows is a queue that has moved on**, so the
   * ending it carries from before belongs to a card no longer on the record.
   * Carried anyway, the dim line stands beside a fresh row it has nothing to
   * do with.
   */
  it('drops the ending when the answer carries a queue', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}));
    page.land(
      updateOf({
        prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'doomed words' },
      }),
    );
    page.land(
      updateOf({
        connection_failed: { key: ORCHESTRATOR, message: 'the process exited' },
      }),
    );
    paint();
    expect(
      page.read().wire?.queue_ended,
      'precondition: the death wrote the ending',
    ).not.toBeNull();

    page.land(
      snapshotOf(ORCHESTRATOR, {
        state: {
          scan_cwd: '/returned',
          queue: [{ uuid: 'p2', text: 'next words', source: 'you' }],
        },
      }),
    );

    expect(page.read().wire?.queue, 'the answer itself was not taken').toHaveLength(1);
    expect(
      page.read().wire?.queue_ended,
      'an ending stood beside the queue that replaced it',
    ).toBeNull();
    page.stop();
  });

  /**
   * A socket that leaves `open` takes its take's ROW with it: a take still
   * capturing is dropped by the core, and a submitted one's transcript is
   * the seat's to re-hand while this connection's row is over - so a record
   * that kept drawing one would be a recording whose only offer is a
   * refusal, and one no later answer clears, because nothing about it will
   * ever be said again.
   *
   * `connecting` is the status a real drop reports (`socket.ts`'s close
   * handler), so it is the one this must not miss.
   */
  /**
   * **A socket drop clears the seat's outstanding asks.** Every subscribe
   * mark and range-ask entry died with the socket, so a pre-drop range
   * refusal is spent and a latched want is not blocked behind an ask whose
   * answer cannot arrive. A stale shell answer after the reconnect serves the
   * latched want once no mark or asking wait stands.
   */
  it('a socket drop clears the seat marks and range asks', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 1 }));
    // A subscribe ask is in flight and a read latches behind it.
    rereadSeat(connection, ORCHESTRATOR);
    expect(connection.refreshes, 'precondition: the read went out').toHaveLength(1);
    // A hole opens a range ask in the same run.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    const rangeAsk = connection.asks.filter((entry) => entry.kind === 'range').at(-1)?.ask;
    expect(rangeAsk, 'precondition: the hole asked for its range').toBeDefined();
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    expect(connection.refreshes, 'precondition: the want latched').toHaveLength(1);

    page.wentTo('connecting');

    // The range-ask entry went with the socket: its refusal is spent.
    const refreshes = connection.refreshes.length;
    page.land(rangeRefusal(rangeAsk));
    expect(connection.refreshes, 'a pre-drop range ask refusal bought a read').toHaveLength(
      refreshes,
    );

    // The reconnect leaves the seat held; a stale shell answer then serves the
    // latched want because the drop cleared both marks and asking.
    page.wentTo('open');
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'stale' } },
        { epoch: 'occ', seq: 1 },
        { provenance: { kind: 'replacement', fresh: false } },
      ),
    );
    expect(connection.refreshes, 'the latched want was not served after the drop').toHaveLength(
      refreshes + 1,
    );
    expect(connection.refreshes.at(-1)).toEqual({ review: true, ask: 'reread' });
    page.stop();
  });

  it('drops the folded take when the socket leaves open', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}));
    page.land(updateOf({ dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 1 } }));
    paint();
    expect(page.read().wire?.composer.take, 'precondition: a take is drawn').not.toBeNull();

    page.wentTo('connecting');
    paint();

    expect(
      page.read().wire?.composer.take,
      'a dropped socket left a phantom recording on the record',
    ).toBeNull();
    page.stop();
  });
});

/**
 * **The seat's frames are numbered, and the numbers are the rule.**
 *
 * Every numbered frame the workspace emits for a seat is numbered on that
 * seat's own counter (the `Dictate*` take family and `VoiceAudio` cross
 * unsequenced), and the number is what says what a frame IS to the record:
 * the successor of what it holds applies, one ahead of it is a hole to ask
 * for, and one behind it is a frame already drawn. A hole is repaired
 * silently - the reader keeps reading what arrived while the answer is on its
 * way, and the repaired frames fold through the same path a live frame does.
 */
describe('the seat sequence', () => {
  /**
   * A streamed row that joins the turn it lands in.
   *
   * The tests that push hundreds of rows use this for the filler: a user frame
   * opens a turn of its own, and the record keeps only its newest turns
   * (`SUBSCRIBE_TURNS`), so filler that opened turns would age the rows a test
   * asserts out of the window.
   */
  function joined(text: string, uuid: string): Record<string, unknown> {
    return {
      type: 'assistant',
      uuid,
      message: { role: 'assistant', content: [{ type: 'text', text }] },
      session_id: 's',
    };
  }

  /** One repaired stretch, as the server answers a range ask. */
  function repaired(...frames: { seq: number; text: string }[]): ServerMessage {
    return {
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: null,
      frames: frames.map((frame) => ({
        seq: frame.seq,
        update: { chat_appended: { key: ORCHESTRATOR, msg: spoke(frame.text, `u${frame.seq}`) } },
      })),
      ask: 0,
    };
  }

  /** One range of rows, as the server answers a range ask. */
  function rangeOf(from: number, to: number): ServerMessage {
    const frames = [];
    for (let at = from; at <= to; at += 1) {
      frames.push({
        seq: at,
        update: { chat_appended: { key: ORCHESTRATOR, msg: spoke(`row ${at}`, `u${at}`) } },
      });
    }
    return { kind: 'seat_frames', slot: ORCHESTRATOR, epoch: null, frames, ask: 0 };
  }

  it('applies the successor, asks for a hole, and folds the answer into it', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { seq: 1 }));

    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one') } }, 1));
    paint();
    expect(spoken(page), 'the successor applies').toContain('one');
    expect(connection.ranges, 'and nothing is asked for').toHaveLength(0);

    // Two ahead: the frame between is a hole. The ask is silent, and the
    // frame above the hole is HELD - drawn at once, a repaired user row would
    // land below it and open a turn of its own at the foot.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    paint();
    expect(spoken(page), 'a frame above a hole waits for the hole').not.toContain('three');
    expect(connection.ranges, 'and the hole is asked for').toEqual([
      { slot: ORCHESTRATOR, epoch: null, from: 2, to: 2 },
    ]);

    page.land(repaired({ seq: 2, text: 'two' }));
    paint();
    const landed = spoken(page);
    expect(landed, 'the repaired frame folds in underneath').toContain('two');
    expect(landed, 'and the frame that crossed the hole lands with it').toContain('three');
    expect(
      landed.indexOf('two') < landed.indexOf('three'),
      'in sequence: the repaired row above the frame that followed it',
    ).toBe(true);
    expect(connection.ranges, 'and nothing is asked for twice').toHaveLength(1);
    page.stop();
  });

  /**
   * **A frame the record already has is not a hole.** A repeat, a replay or a
   * reorder that lands behind the newest number is a frame already drawn -
   * asking for it would be a range ask for frames nobody missed, which is a
   * loop rather than a repair.
   */
  it('does not ask for a frame it already drew', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one') } }, 1));
    paint();

    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one again', 'u1x') } }, 1));
    paint();

    expect(connection.ranges, 'nothing is asked for a frame already in hand').toHaveLength(0);
    page.stop();
  });

  /**
   * **A repaired frame the record already carries is not drawn again**
   * (#2564). The gate and the seat can both ask for a range, and a stale
   * whole-read answer can rewind the gate's count, so a `seat_frames` answer
   * can carry numbers this record has already applied. A repaired frame is
   * exempt from the hold and the hole, never from the already-drawn rule.
   */
  it('does not draw a repaired frame the record already carries', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one') } }, 1));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('two', 'u2') } }, 2));
    paint();
    expect(spoken(page), 'precondition: both rows are drawn').toEqual(['one', 'two']);

    // A repair that starts below what the record holds.
    page.land(repaired({ seq: 1, text: 'one' }, { seq: 2, text: 'two' }));
    paint();

    expect(spoken(page), 'a repaired row was drawn a second time').toEqual(['one', 'two']);
    page.stop();
  });

  /**
   * **The hold cap must not swallow the hole it is waiting on** (#2564). The
   * frames above a hole draw unordered at the cap, which pushes the record's
   * newest number past the hole; the late answer's frames are the hole's own
   * and were never drawn, so the already-drawn rule must let them land or the
   * row vanishes with nothing left to ask for it.
   */
  it('draws the hole a hold-cap flush crossed, when its answer lands', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one') } }, 1));
    // Two ahead opens the hole [2,2]; the frame waits.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    expect(connection.ranges, 'the hole is asked for').toEqual([
      { slot: ORCHESTRATOR, epoch: null, from: 2, to: 2 },
    ]);

    // Enough frames above the hole to trip the hold cap: they draw unordered.
    for (let at = 4; at <= 4 + 300; at += 1) {
      page.land(
        frameOf({ chat_appended: { key: ORCHESTRATOR, msg: joined(`row ${at}`, `u${at}`) } }, at),
      );
    }
    paint();

    // The answer lands late, after the record was carried past it.
    page.land(repaired({ seq: 2, text: 'two' }));
    paint();

    const words = spoken(page);
    expect(words, 'the hole the cap crossed was never drawn').toContain('two');
    expect(
      words.filter((word) => word === 'two'),
      'the hole row was drawn twice',
    ).toHaveLength(1);
    expect(words, 'the frames the cap released were lost').toContain('three');
    page.stop();
  });

  /**
   * **Two owed ranges are both drawn, whichever answer lands first.** A frame
   * minted past a held run books the stretch between them, and an answer
   * fills only the range it carries; the other stays owed (#2564). The
   * single-hole model dropped the later answer as already drawn and the rows
   * vanished.
   */
  it('draws two owed ranges whichever answer lands first', () => {
    // Every row is a turn of its own here, so the record keeps the newest
    // `SUBSCRIBE_TURNS` of them - the ceiling a fresh read sends.
    const expected = Array.from({ length: 31 }, (_, at) => `row ${at + 1}`).slice(-SUBSCRIBE_TURNS);
    const orders = [
      [
        [2, 10],
        [20, 30],
        [12, 30],
      ],
      [
        [20, 30],
        [2, 10],
        [12, 30],
      ],
    ] as const;

    for (const order of orders) {
      const connection = drivable();
      const page = watch(connection);
      page.land(snapshotOf(ORCHESTRATOR, {}, { seq: 1 }));
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('row 1', 'u1') } }, 1));
      // Two frames minted past the drawn run: 2..10 and 12..30 are owed.
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('row 11', 'u11') } }, 11));
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('row 31', 'u31') } }, 31));
      expect(connection.ranges, 'both holes are asked for').toEqual([
        { slot: ORCHESTRATOR, epoch: null, from: 2, to: 10 },
        { slot: ORCHESTRATOR, epoch: null, from: 12, to: 30 },
      ]);

      for (const [from, to] of order) page.land(rangeOf(from, to));
      paint();

      expect(
        spoken(page),
        `the rows are not all drawn once, in order (answers ${order.map((range) => range.join('..')).join(', ')})`,
      ).toEqual(expected);
      page.stop();
    }
  });

  /**
   * **An answer fills the holes below its encode point** (#2564). The record
   * it carries holds every number under `seq - 1`, so a hole there is no
   * longer owed - and a live repeat inside that stretch must not draw a
   * second time through the owed-range exception.
   */
  it('does not draw a live repeat inside a hole the answer already filled', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'one', seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('row 1', 'u1') } }, 1));
    // A frame at 11 books [2,10] and waits.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('row 11', 'u11') } }, 11));
    expect(connection.ranges, 'precondition: the hole is asked for').toEqual([
      { slot: ORCHESTRATOR, epoch: 'one', from: 2, to: 10 },
    ]);

    // An accepted answer carrying 1..5: not outrun, and the same occupant.
    const carried = Array.from({ length: 5 }, (_, at) => spoke(`row ${at + 1}`, `u${at + 1}`));
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [{ key: 'streamed', messages: carried }], compaction_count: 0 } },
        { epoch: 'one', seq: 6 },
      ),
    );
    paint();

    // The same number lands again as a live frame.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('row 5', 'u5') } }, 5));
    paint();

    expect(
      spoken(page).filter((word) => word === 'row 5'),
      'a repeat inside the answer-filled stretch was drawn twice',
    ).toHaveLength(1);
    page.stop();
  });

  /**
   * **A cap release leaves every hole owed, and an answer fills only its own**
   * (#2564). What crossed the holes draws at the cap; the ranges stay owed, so
   * the later answer for the second range still lands its rows.
   */
  it('keeps the second range owed across a cap release and one answer', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('row 1', 'u1') } }, 1));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('row 11', 'u11') } }, 11));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('row 31', 'u31') } }, 31));
    // Enough frames above both holes to trip the hold cap.
    for (let at = 32; at <= 32 + 300; at += 1) {
      page.land(
        frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke(`row ${at}`, `u${at}`) } }, at),
      );
    }
    paint();

    // The first range's answer fills only that range.
    page.land(rangeOf(2, 10));
    paint();
    page.land(rangeOf(12, 30));
    paint();

    // The record keeps its newest turns, so the rows still inside the window
    // are the second answer's - which is the one this case is about.
    const words = spoken(page);
    for (let at = 12; at <= 30; at += 1) {
      expect(words, `row ${at} was lost after the cap`).toContain(`row ${at}`);
    }
    expect(
      words.filter((word) => word === 'row 12'),
      'row 12 was drawn twice',
    ).toHaveLength(1);
    page.stop();
  });

  /**
   * **A frame whose hole cannot be asked for draws rather than waits.** A
   * socket that closed between the frame and its ask has nothing coming: the
   * hold is released and the frame lands unordered, the fallback a closed
   * socket has always had.
   */
  it('draws the frame whose hole a closed socket cannot ask for', () => {
    const connection = drivable(false, true);
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one') } }, 1));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    paint();

    expect(spoken(page), 'the frame a closed socket could not repair was held forever').toContain(
      'three',
    );
    page.stop();
  });

  /**
   * **A held frame the accepted answer already carried is dropped.** The
   * answer's record holds every number below its encode point, so a held
   * frame under it is a row the record already has - and the closed-socket
   * fallback draws whatever is still held without the apply-time reach check,
   * so a frame left in the hold there draws a second time.
   */
  it('drops a held frame the accepted answer already carried', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'one', seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('row 1', 'u1') } }, 1));
    // A frame at 11 books [2,10] and waits.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('row 11', 'u11') } }, 11));
    expect(connection.ranges, 'precondition: the hole is asked for').toEqual([
      { slot: ORCHESTRATOR, epoch: 'one', from: 2, to: 10 },
    ]);

    // An accepted answer carrying 1..14: the held frame 11 is inside it.
    const carried = Array.from({ length: 14 }, (_, at) => spoke(`row ${at + 1}`, `u${at + 1}`));
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [{ key: 'streamed', messages: carried }], compaction_count: 0 } },
        { epoch: 'one', seq: 15 },
      ),
    );
    paint();

    // A later hole whose ask cannot go out: the fallback draws what is held.
    connection.failRanges();
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('row 20', 'u20') } }, 20));
    paint();

    expect(
      spoken(page).filter((word) => word === 'row 11'),
      'the answer-carried row was drawn again from the hold',
    ).toHaveLength(1);
    page.stop();
  });

  /**
   * **An occupant change is a new epoch, and the count starts again at 1.**
   * A `/new` or a `/resume` replays an old transcript under a new occupant, so
   * every number the record holds belongs to a stream that is gone: the record
   * is read afresh and numbered 1 is what applies next - never a merge, and
   * never a gap.
   */
  it('wipes on an occupant change and expects one again', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { seq: 5 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('the old occupant') } }, 5));
    paint();
    const reads = connection.reads();

    page.land(frameOf(occupant('a-new-occupant'), 6));
    paint();
    expect(connection.reads(), 'the new occupant is read afresh').toBeGreaterThan(reads);

    // The answer for the new occupant stands at 1, and the frame numbered 1
    // applies: a record still holding the old numbers would drop it.
    page.land(snapshotOf(ORCHESTRATOR, {}, { seq: 1, epoch: 'a-new-occupant' }));
    page.land(
      frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('the new one', 'n1') } }, 1),
    );
    paint();
    expect(spoken(page), 'the new epoch counts from one').toContain('the new one');
    page.stop();
  });

  /**
   * **A folded run is not a hole.** A storm of token appends crosses as the
   * single frame they draw as, and the frame's span is what says how many of
   * the seat's numbers it stands for - so a client that counted only its own
   * number would ask for numbers it had already drawn.
   */
  it('advances over every number a folded run stands for', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('a run, folded') } }, 1, 3));
    paint();

    page.land(
      frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('after the run', 'u4') } }, 4),
    );
    paint();

    expect(connection.ranges, 'a folded run is not a gap').toHaveLength(0);
    page.stop();
  });

  /**
   * **A stream that restarted under the client is not a stale answer.**
   *
   * A resume, or a server restart, rebuilds the seat's task with the count
   * from 1 again - under the SAME occupant, so the epoch does not move. A
   * client that read the lower number as an answer the frames had outrun
   * would refuse it and ask again, and the next answer says the same thing:
   * it would ask for the record forever. The restart is the one case where
   * the answer wins over the frames.
   */
  it('takes the answer when the seat restarted its count from one', () => {
    const connection = drivable();
    const page = watch(connection);
    const occupantId = 'the-same-occupant';
    page.land(snapshotOf(ORCHESTRATOR, {}, { seq: 1, epoch: occupantId }));
    for (let at = 1; at <= 5; at += 1) {
      page.land(
        frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke(`line ${at}`, `u${at}`) } }, at),
      );
    }
    paint();

    // The seat comes back: a `connected` under the same occupant, which asks
    // for the record without moving the numbers.
    page.land(frameOf(occupant(occupantId), null));
    const asked = page.reads();

    // The answer stands where the RESTARTED stream stands - 1.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { header: { turn_in_flight: false }, work: { branch: 'resumed' } },
        { seq: 1, epoch: occupantId },
      ),
    );

    expect(page.read().wire?.work.branch, 'the restarted answer is taken').toBe('resumed');
    expect(page.reads(), 'and the client is not asking for the record in a loop').toBe(asked);

    // And the restarted stream's own first frame applies, which a record still
    // holding the old numbers would drop.
    page.land(
      frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('the new first', 'n1') } }, 1),
    );
    paint();
    expect(spoken(page), 'the new count from one is followed').toContain('the new first');
    page.stop();
  });

  /**
   * **A refused repair means read the seat again.** The numbers the client
   * holds came from a seat whose occupant has moved on, so nothing in this
   * epoch can answer for them - and a client that retried the same range
   * forever would never learn where the new stream stands.
   */
  it('reads the seat again when a repair is refused', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { seq: 1 }));
    // A frame above a hole sends a range ask; the refusal answers that ask.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    expect(connection.ranges, 'precondition: the hole is asked for').toEqual([
      { slot: ORCHESTRATOR, epoch: null, from: 1, to: 2 },
    ]);
    const reads = connection.reads();

    page.land(rangeRefusal());

    expect(connection.reads(), 'the whole record is asked for again').toBeGreaterThan(reads);
    page.stop();
  });

  /**
   * **A live anchor clears the seat owe and applies the next frame in order.**
   * The desktop shell folded the parked stretch; once its anchor names where
   * the record stands, the seat resumes from there with no range ask.
   */
  it('a live anchor clears the seat owe and applies the next frame in order', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    expect(connection.ranges, 'precondition: the hole is asked for once').toEqual([
      { slot: ORCHESTRATOR, epoch: 'occ', from: 2, to: 2 },
    ]);

    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
    });
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));
    paint();

    expect(connection.ranges, 'the anchor opened a new ask').toHaveLength(1);
    expect(spoken(page), 'the anchored frame was not applied').toContain('six');
    expect(spoken(page), 'a pre-anchor held frame was drawn after the anchor').not.toContain(
      'three',
    );
    // A late repair for the pre-park owed range arrives after the anchor:
    // the anchor already folded that stretch into the record, so it is not
    // drawn a second time.
    page.land(repaired({ seq: 2, text: 'two' }));
    paint();
    expect(spoken(page), 'a late repair inside the anchored-away range was drawn').not.toContain(
      'two',
    );
    page.stop();
  });

  /**
   * **A stale snapshot behind an anchor does not rewind the seat.** The
   * answer was encoded before the park; the anchor names where the record
   * stands now, so the answer is dropped instead of walking the count back.
   */
  it('a stale snapshot behind an anchor does not rewind the seat', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    expect(connection.ranges, 'precondition: one ask went out').toEqual([
      { slot: ORCHESTRATOR, epoch: 'occ', from: 2, to: 2 },
    ]);
    // The answer was asked for before the anchor; its mark is pre-reset.
    rereadSeat(connection, ORCHESTRATOR);
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
    });
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 3 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));
    paint();

    expect(
      connection.ranges,
      'the stale answer asked for a range or rewound the seat',
    ).toHaveLength(1);
    expect(spoken(page), 'the anchored frame did not apply after the stale answer').toContain(
      'six',
    );
    page.stop();
  });

  /**
   * **An epoch-changing anchor resets the seen high-water.** The previous
   * occupant's numbers say nothing about the new stream; keeping them made a
   * jump above the new epoch's anchor read as already seen, so the hole
   * between was never asked for.
   */
  it('an epoch-changing anchor still detects holes in the new epoch', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'A', seq: 1 }));
    for (let at = 1; at <= 10; at += 1) {
      page.land(
        frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke(`a ${at}`, `u${at}`) } }, at),
      );
    }
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 3 }],
    });
    // The catch-up record for the new epoch lands in place of the stale one.
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'B', seq: 3 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));

    expect(connection.ranges, 'the hole above the new anchor was not asked for').toEqual([
      { slot: ORCHESTRATOR, epoch: 'B', from: 3, to: 5 },
    ]);
    page.stop();
  });

  /**
   * **An epoch-changing anchor clears the refusal mark.** A refusal already
   * bought a read for the old epoch; once the new epoch's record lands and a
   * real range ask goes out, the new epoch's own refusal buys its own read
   * rather than being suppressed by the old mark.
   */
  it('an epoch-changing anchor clears the refusal mark for the new epoch', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'A', seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    page.land(rangeRefusal());
    expect(connection.refreshes, 'precondition: the refusal bought a read').toHaveLength(1);
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }],
    });
    // The catch-up record lands and a real range ask goes out in the new epoch.
    page.land(
      snapshotOf(ORCHESTRATOR, {}, { epoch: 'B', seq: 5 }, { provenance: { kind: 'handoff' } }),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('seven', 'u7') } }, 7));
    expect(connection.ranges, 'precondition: the new epoch asked for its hole').toEqual([
      { slot: ORCHESTRATOR, epoch: 'A', from: 1, to: 2 },
      { slot: ORCHESTRATOR, epoch: 'B', from: 5, to: 6 },
    ]);
    page.land(rangeRefusal());
    expect(
      connection.refreshes,
      'the old epoch refusal mark suppressed the new epoch read',
    ).toHaveLength(2);
    page.stop();
  });

  /**
   * **A seat_range refusal that predates the anchor is spent.** The anchor
   * reset the run and cleared its range-ask entries, so the refusal is spent
   * and buys no read or reset; a pre-reset snapshot behind the anchor is
   * still dropped and the anchored successor applies.
   */
  it('ignores a seat_range refusal that predates the anchor', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'before' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    // A range ask goes out before the anchor; the anchor resets the run.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    expect(connection.ranges, 'precondition: the hole is asked for').toEqual([
      { slot: ORCHESTRATOR, epoch: 'occ', from: 1, to: 2 },
    ]);
    rereadSeat(connection, ORCHESTRATOR);
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
    });
    const refreshes = connection.refreshes.length;
    page.land(rangeRefusal());
    expect(connection.refreshes, 'a pre-anchor refusal bought a read').toHaveLength(refreshes);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'stale' } },
        { epoch: 'occ', seq: 2 },
      ),
    );
    expect(page.read().wire?.work.branch, 'the stale snapshot rewound the anchored seat').toBe(
      'before',
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));
    paint();
    expect(spoken(page), 'the anchored frame did not apply').toContain('six');
    expect(connection.ranges, 'the stale refusal or snapshot opened a range ask').toEqual([
      { slot: ORCHESTRATOR, epoch: 'occ', from: 1, to: 2 },
    ]);
    page.stop();
  });

  /**
   * **A refusal after a real post-anchor range ask still resets the seat.**
   * Once a range ask has gone out since the anchor, a seat_range refusal is
   * about this epoch and buys a whole read.
   */
  it('a refusal after a post-anchor range ask still rereads the seat', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
    });
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('nine', 'u9') } }, 9));
    expect(connection.ranges, 'precondition: the hole above the anchor was asked for').toEqual([
      { slot: ORCHESTRATOR, epoch: 'occ', from: 6, to: 8 },
    ]);
    const refreshes = connection.refreshes.length;
    page.land({
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed since those numbers were minted",
      seat: ORCHESTRATOR,
    });
    expect(connection.refreshes, 'the post-anchor refusal did not reread the seat').toHaveLength(
      refreshes + 1,
    );
    page.stop();
  });

  /**
   * **A range ask sent by either ordering layer counts for both.** The gate
   * and the seat store each send `seat_range` on the same connection, so the
   * refusal that follows an ask from one layer is current for the other too.
   */
  it('a range ask the gate sent makes a refusal current for the seat store', () => {
    const connection = drivable();
    const { gate, inbound } = gated(connection);
    const page = watch(connection);
    inbound(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'before' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    inbound(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    inbound({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
    });
    // The gate opens the hole above the anchor and sends its own ask.
    inbound(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('nine', 'u9') } }, 9));
    expect(connection.ranges, 'precondition: the gate asked for the hole').toEqual([
      { slot: ORCHESTRATOR, epoch: 'occ', from: 6, to: 8 },
    ]);
    const refreshes = connection.refreshes.length;
    inbound(rangeRefusal());
    expect(
      connection.refreshes,
      'the seat store ignored the refusal its own layer did not ask for',
    ).toHaveLength(refreshes + 1);
    expect(
      gate.inbound(
        frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('fifty', 'u50') } }, 50),
      ),
      'the gate kept the anchor the refusal answered',
    ).toHaveLength(1);
    page.stop();
  });

  it('a range ask the seat store sent makes a refusal current for the gate', () => {
    const connection = drivable();
    const { gate, inbound } = gated(connection);
    const page = watch(connection);
    inbound(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'before' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    inbound({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
    });
    // Land a frame directly to the seat, bypassing the gate, so the seat
    // store opens the hole and sends the only ask since the anchor.
    connection.land(
      frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('eight', 'u8') } }, 8),
    );
    expect(connection.ranges, 'precondition: the seat store asked for the hole').toEqual([
      { slot: ORCHESTRATOR, epoch: 'occ', from: 6, to: 7 },
    ]);
    const refreshes = connection.refreshes.length;
    inbound(rangeRefusal());
    expect(
      connection.refreshes,
      'the seat store ignored the refusal its own ask was answered by',
    ).toHaveLength(refreshes + 1);
    expect(
      gate.inbound(
        frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('fifty', 'u50') } }, 50),
      ),
      'the gate kept the anchor the refusal answered',
    ).toHaveLength(1);
    page.stop();
  });

  /**
   * **The transport is the single owner of the ask epoch.** One seat-store
   * range ask advances the shared epoch by exactly one; an extra note would
   * advance it by two, which an equality guard against a captured baseline
   * cannot distinguish from one, so this test asserts the delta of one
   * directly.
   */
  it('a seat-store range ask is recorded once by ask id', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    const before = connection.asks.filter((entry) => entry.kind === 'range').length;
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    expect(connection.ranges, 'the hole did not open a seat-store range ask').toEqual([
      { slot: ORCHESTRATOR, epoch: 'occ', from: 2, to: 2 },
    ]);
    expect(
      connection.asks.filter((entry) => entry.kind === 'range').length - before,
      'one seat-store range ask minted one ask id',
    ).toBe(1);
    page.stop();
  });

  it('a refusal with no ask on either layer since the anchor stays spent', () => {
    const connection = drivable();
    const { gate, inbound } = gated(connection);
    const page = watch(connection);
    inbound(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'before' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    inbound(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    rereadSeat(connection, ORCHESTRATOR);
    inbound({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
    });
    const refreshes = connection.refreshes.length;
    inbound(rangeRefusal());
    expect(connection.refreshes, 'the pre-anchor refusal bought a read').toHaveLength(refreshes);
    // The gate kept the anchor: the successor passes and the next jump holds.
    inbound(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));
    expect(
      gate.inbound(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('eight', 'u8') } }, 8)),
      'the spent refusal unanchored the gate',
    ).toHaveLength(0);
    expect(connection.ranges, 'the hole above the anchor was not asked exactly').toEqual([
      { slot: ORCHESTRATOR, epoch: 'occ', from: 7, to: 7 },
    ]);
    // The seat store kept its anchor baseline: a stale snapshot behind it is dropped.
    inbound(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'stale' } },
        { epoch: 'occ', seq: 2 },
      ),
    );
    expect(page.read().wire?.work.branch, 'the stale snapshot rewound the seat').toBe('before');
    page.stop();
  });

  /**
   * **New-epoch frames wait for the new occupant's record.** An anchor naming
   * another occupant leaves the page holding the previous record until the
   * catch-up snapshot lands; drawing the new stream's rows onto it would put
   * them in the old occupant's conversation.
   */
  it('holds new-epoch frames out of the previous occupant record until its snapshot lands', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'a', messages: [spoke('old row', 'ua')] }],
            compaction_count: 0,
          },
        },
        { epoch: 'A', seq: 1 },
      ),
    );
    paint();
    expect(spoken(page), 'precondition: the previous occupant row is drawn').toEqual(['old row']);

    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }],
    });
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('new row', 'ub') } }, 5));
    paint();
    expect(spoken(page), 'a new-epoch frame drew onto the previous occupant record').not.toContain(
      'new row',
    );
    expect(page.read().wire?.header.session_id, 'precondition: the old record still stands').toBe(
      'A',
    );

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'b', messages: [spoke('new row', 'ub')] }],
            compaction_count: 0,
          },
        },
        { epoch: 'B', seq: 6 },
      ),
    );
    paint();
    expect(spoken(page), 'the new occupant record never landed').toContain('new row');
    expect(page.read().wire?.header.session_id).toBe('B');
    page.stop();
  });

  /**
   * **A pre-reset answer behind the anchor's baseline is dropped.** The
   * shell's anchor resets the run to its record at 7; the read's mark
   * predates that reset, so its answer encoded at 1 is not adopted: it must
   * not rewind the seat or owe a range for numbers the anchor covers.
   */
  it('drops an answer that predates the anchor floor', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'A', seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('old', 'ua') } }, 1));
    rereadSeat(connection, ORCHESTRATOR);
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 7 }],
    });
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'B', seq: 1 }));
    expect(connection.ranges, 'the answer predating the anchor rewound or asked').toHaveLength(0);
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('seven', 'u7') } }, 7));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('eight', 'u8') } }, 8));
    paint();
    expect(connection.ranges, 'frames above the anchored floor opened a range ask').toEqual([]);
    expect(spoken(page), 'frames above the anchored floor drew over the old record').toEqual([
      'old',
    ]);
    page.stop();
  });

  /**
   * **A same-epoch answer behind a live anchor is dropped, not adopted.**
   * With no frame since the ask, the old rule read the lower number as a
   * restart and rewound; the anchor names the record's standing after the
   * park, so the lower answer is stale.
   */
  it('drops a same-epoch answer behind the anchor floor', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    rereadSeat(connection, ORCHESTRATOR);
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
    });
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 3 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));
    paint();
    expect(connection.ranges, 'the stale answer opened a range ask').toEqual([]);
    expect(spoken(page), 'the stale answer rewound the seat off its anchor').toContain('six');
    expect(spoken(page), 'precondition: the drawn row survived the dropped answer').toContain(
      'one',
    );
    page.stop();
  });

  /**
   * **The anchor's reset baseline is where the hole starts.** An anchor at 3
   * sets the record at numbers 1..2; a frame at 6 owes only 3..5.
   */
  it('opens only the hole above the anchored floor', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'A', seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 3 }],
    });
    // The catch-up record for the new epoch lands in place of the stale one.
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'B', seq: 3 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));
    expect(connection.ranges, 'the hole above the anchored floor was not asked exactly').toEqual([
      { slot: ORCHESTRATOR, epoch: 'B', from: 3, to: 5 },
    ]);
    page.stop();
  });

  /**
   * **One refusal burst buys one whole read.** Several asks in flight across
   * one occupant change all come back refused for the same epoch; the read
   * already on its way answers for the new one.
   */
  it('a burst of seat_range refusals buys one whole read', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    // Two in-flight range asks, each for its own hole.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('five', 'u5') } }, 5));
    expect(connection.ranges, 'precondition: two range asks went out').toHaveLength(2);

    page.land(rangeRefusal());
    page.land(rangeRefusal());
    expect(connection.refreshes, 'one refusal burst bought more than one read').toHaveLength(1);
    page.stop();
  });

  /**
   * **A refused seat is unanchored, not resequenced from zero.** The refusal
   * cannot know whether the numbers this seat holds still belong to its
   * stream, so a new occupant's first frame must not draw onto the previous
   * record and a later frame must open no range ask until a fresh answer
   * anchors the seat at its own occupant and count.
   */
  it('keeps a refused seat unanchored so a new-occupant frame draws onto no old record', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'a', messages: [spoke('old occupant row', 'ua')] }],
            compaction_count: 0,
          },
        },
        { epoch: 'A', seq: 1 },
      ),
    );
    paint();
    expect(spoken(page), 'precondition: the previous occupant row is drawn').toEqual([
      'old occupant row',
    ]);
    // A frame above a hole sends a range ask in the current run.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('two', 'u2') } }, 3));
    expect(connection.ranges, 'precondition: the hole asked for its range').toEqual([
      { slot: ORCHESTRATOR, epoch: 'A', from: 1, to: 2 },
    ]);
    const refreshes = connection.refreshes.length;

    // The occupant changed while the ask was in flight; the refusal resets
    // the run and asks for a whole read.
    page.land(rangeRefusal());
    expect(connection.refreshes, 'precondition: the refusal bought a read').toHaveLength(
      refreshes + 1,
    );

    // The new occupant's first frame must not draw onto the old record.
    page.land(
      frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('new occupant row', 'n1') } }, 1),
    );
    paint();
    expect(spoken(page), 'a new-occupant frame drew onto the old record').toEqual([
      'old occupant row',
    ]);

    // A later frame opens no range ask and leaves the seat unanchored.
    const ranges = connection.ranges.length;
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('seven', 'n7') } }, 8));
    paint();
    expect(connection.ranges, 'the unanchored seat opened a range ask').toHaveLength(ranges);
    expect(spoken(page), 'a frame above the hole drew while unanchored').toEqual([
      'old occupant row',
    ]);

    // The fresh answer anchors the seat at its own occupant and count.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'b', messages: [spoke('new occupant row', 'n1')] }],
            compaction_count: 0,
          },
          work: { branch: 'B' },
        },
        { epoch: 'B', seq: 9 },
      ),
    );
    paint();
    expect(page.read().wire?.header.session_id, 'the fresh answer did not adopt').toBe('B');
    expect(page.read().wire?.work.branch).toBe('B');
    expect(spoken(page), 'the fresh record did not land').toContain('new occupant row');

    // Re-anchored at 9: the next frame in sequence applies with no ask.
    page.land(
      frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('after anchor', 'n9') } }, 9),
    );
    paint();
    expect(spoken(page), 'the anchored successor did not apply').toContain('after anchor');
    expect(connection.ranges, 'the anchored seat opened a phantom ask').toHaveLength(ranges);
    page.stop();
  });

  /**
   * **A same-epoch answer after a refusal anchors at the answer's own count.**
   * The seat is not left sequencing from zero: frames are frozen until the
   * fresh answer lands, and the run then continues from the number it names.
   */
  it('anchors a refused seat at its own count when the fresh answer is the same epoch', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'A' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('two', 'u2') } }, 3));
    expect(connection.ranges, 'precondition: the hole asked for its range').toEqual([
      { slot: ORCHESTRATOR, epoch: 'A', from: 1, to: 2 },
    ]);
    page.land(rangeRefusal());
    // Frames while unanchored neither draw nor ask.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('ignored', 'x1') } }, 1));
    paint();
    expect(spoken(page), 'a frame drew while the refused seat was unanchored').toEqual([]);
    const ranges = connection.ranges.length;
    page.land(
      frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('ignored later', 'x2') } }, 6),
    );
    paint();
    expect(connection.ranges, 'the unanchored seat opened a range ask').toHaveLength(ranges);

    // The fresh answer in the same epoch anchors at seq 5.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'fresh' } },
        { epoch: 'A', seq: 5 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the same-epoch answer was not adopted').toBe('fresh');
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('five', 'u5') } }, 5));
    paint();
    expect(spoken(page), 'the anchored successor did not apply').toEqual(['five']);
    expect(connection.ranges, 'the frozen frames above the answer were not asked exactly').toEqual([
      { slot: ORCHESTRATOR, epoch: 'A', from: 1, to: 2 },
      { slot: ORCHESTRATOR, epoch: 'A', from: 5, to: 6 },
    ]);
    page.stop();
  });

  /**
   * **Frames seen while a refused seat was unanchored are owed back once a
   * same-epoch answer anchors it.** The refusal reset the run without knowing
   * where the stream stands, so a numbered frame froze without advancing the
   * record or its `seen` mark; the fresh answer names its encode point, and
   * the stretch above that point holds numbers the seat never drew.
   */
  it('asks for the frames frozen while a refused seat was unanchored once anchored', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'A' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    expect(connection.ranges, 'precondition: the hole asked for its range').toEqual([
      { slot: ORCHESTRATOR, epoch: 'A', from: 2, to: 2 },
    ]);
    page.land(rangeRefusal());
    expect(connection.refreshes, 'precondition: the refusal bought a read').toHaveLength(1);

    // Frame 4 lands while the seat is unanchored: frozen, not drawn, and it
    // does not advance the record's seen mark.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('four', 'u4') } }, 4));
    paint();
    expect(spoken(page), 'a frame drew while the seat was unanchored').toEqual(['one']);

    // The same-epoch fresh answer anchors at its encode point (seq 3 covers
    // numbers below 3, carrying the row frame 1 drew); numbers 3 and 4 above
    // it are owed back.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'a', messages: [spoke('one', 'u1')] }],
            compaction_count: 0,
          },
          work: { branch: 'A' },
        },
        { epoch: 'A', seq: 3 },
      ),
    );
    paint();
    expect(connection.ranges.at(-1), 'the frozen frames above the answer were not asked').toEqual({
      slot: ORCHESTRATOR,
      epoch: 'A',
      from: 3,
      to: 4,
    });
    expect(spoken(page), 'the unrepaired stretch drew before its repair').toEqual(['one']);

    page.land(
      repairOf(ORCHESTRATOR, [
        { seq: 3, update: { chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } } },
        { seq: 4, update: { chat_appended: { key: ORCHESTRATOR, msg: spoke('four', 'u4') } } },
      ]),
    );
    paint();
    expect(spoken(page), 'the repaired frames did not draw').toEqual(['one', 'three', 'four']);
    page.stop();
  });

  it('owes a frozen frame above the anchoring answer encode point', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    page.land(rangeRefusal());
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));

    // The answer says the stream stands at 5 (so it carries 1..4, including
    // the row frame 1 drew): the frozen frame 6 sits above that point and
    // 5..6 are asked back.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'a', messages: [spoke('one', 'u1')] }],
            compaction_count: 0,
          },
        },
        { epoch: 'A', seq: 5 },
      ),
    );
    paint();
    expect(connection.ranges.at(-1), 'the stretch above the encode point was not asked').toEqual({
      slot: ORCHESTRATOR,
      epoch: 'A',
      from: 5,
      to: 6,
    });
    page.land(
      repairOf(ORCHESTRATOR, [
        { seq: 5, update: { chat_appended: { key: ORCHESTRATOR, msg: spoke('five', 'u5') } } },
        { seq: 6, update: { chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } } },
      ]),
    );
    paint();
    expect(spoken(page), 'the frozen frame never drew after its repair').toEqual([
      'one',
      'five',
      'six',
    ]);
    page.stop();
  });

  it('a handoff on a refused seat owes the frozen stretch above its count', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'A' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    expect(connection.ranges, 'precondition: the hole asked for its range').toEqual([
      { slot: ORCHESTRATOR, epoch: 'A', from: 1, to: 2 },
    ]);
    page.land(rangeRefusal());
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'handoff' } },
        { epoch: 'A', seq: 3 },
        { provenance: { kind: 'handoff' } },
      ),
    );
    paint();
    expect(connection.ranges, 'the handoff did not owe the frozen stretch').toEqual([
      { slot: ORCHESTRATOR, epoch: 'A', from: 1, to: 2 },
      { slot: ORCHESTRATOR, epoch: 'A', from: 3, to: 6 },
    ]);
    expect(page.read().wire?.work.branch, 'the handoff record was not adopted').toBe('handoff');
    page.stop();
  });

  it('a fresh replacement or catch_up on a refused seat owes the frozen stretch', () => {
    for (const kind of ['replacement', 'catch_up'] as const) {
      const connection = drivable();
      const page = watch(connection);
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'A' } },
          { epoch: 'A', seq: 1 },
        ),
      );
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
      expect(connection.ranges, `${kind}: precondition`).toEqual([
        { slot: ORCHESTRATOR, epoch: 'A', from: 1, to: 2 },
      ]);
      page.land(rangeRefusal());
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));

      // A stale shell answer leaves the run alone and owes nothing.
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'stale' } },
          { epoch: 'A', seq: 2 },
          { provenance: { kind, fresh: false } },
        ),
      );
      paint();
      expect(connection.ranges, `${kind}: the stale answer owed a range`).toEqual([
        { slot: ORCHESTRATOR, epoch: 'A', from: 1, to: 2 },
      ]);

      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'fresh' } },
          { epoch: 'A', seq: 3 },
          { provenance: { kind, fresh: true } },
        ),
      );
      paint();
      expect(connection.ranges, `${kind}: the fresh answer did not owe the frozen stretch`).toEqual(
        [
          { slot: ORCHESTRATOR, epoch: 'A', from: 1, to: 2 },
          { slot: ORCHESTRATOR, epoch: 'A', from: 3, to: 6 },
        ],
      );
      expect(page.read().wire?.work.branch, `${kind}: the fresh record was not adopted`).toBe(
        'fresh',
      );
      page.stop();
    }
  });

  it('a seat anchor on a refused seat owes the frozen stretch unless the epoch changed', () => {
    const cases = [
      {
        name: 'same epoch',
        sessionId: 'A',
        ranges: [
          { slot: ORCHESTRATOR, epoch: 'A', from: 1, to: 2 },
          { slot: ORCHESTRATOR, epoch: 'A', from: 3, to: 6 },
        ],
      },
      {
        name: 'other epoch',
        sessionId: 'B',
        ranges: [{ slot: ORCHESTRATOR, epoch: 'A', from: 1, to: 2 }],
      },
    ] as const;
    for (const entry of cases) {
      const connection = drivable();
      const page = watch(connection);
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'A' } },
          { epoch: 'A', seq: 1 },
        ),
      );
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
      page.land(rangeRefusal());
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));

      page.land({
        kind: 'seat_anchors',
        seats: [{ slot: ORCHESTRATOR, session_id: entry.sessionId, seq: 3 }],
      });
      expect(connection.ranges, `${entry.name}: the anchor's owed range was wrong`).toEqual(
        entry.ranges,
      );
      page.stop();
    }
  });

  it('an anchoring answer naming another epoch drops the frozen stretch', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'A' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    page.land(rangeRefusal());
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));
    const ask = connection.asks.filter((entry) => entry.kind === 'subscribe').at(-1)?.ask;
    expect(ask, 'precondition: the refusal read ask went out').toBeDefined();

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'B' } },
        { epoch: 'B', seq: 3 },
        { ask: ask ?? 0 },
      ),
    );
    paint();
    expect(connection.ranges, 'the epoch-mismatched answer owed the old epoch frames').toEqual([
      { slot: ORCHESTRATOR, epoch: 'A', from: 1, to: 2 },
    ]);
    expect(page.read().wire?.work.branch, 'the new epoch answer was not adopted').toBe('B');
    page.stop();
  });

  /**
   * **Takes, moments and patches collected while a refused seat was
   * unanchored replay onto the same-epoch answer that anchors it.** They wait
   * for a record the answer can draw them onto rather than being abandoned
   * when the seat sequences again; a patch belonging to the anchoring record
   * is never silently dropped.
   */
  it('replays takes, moments and patches held while unanchored onto the anchoring answer', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('two', 'u2') } }, 3));
    page.land(rangeRefusal());
    expect(connection.refreshes, 'precondition: the refusal bought a read').toHaveLength(1);

    page.land(patchOf(ORCHESTRATOR, { work: { branch: 'un-arched' } }));
    page.land(updateOf({ dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 1 } }));
    page.land(
      frameOf(
        {
          mcp_operation_error: {
            key: ORCHESTRATOR,
            error: { server_name: 'github', operation: 'mcp_status', message: 'un-arched' },
          },
        },
        2,
      ),
    );
    page.land(
      updateOf({
        dictate_ended: {
          key: ORCHESTRATOR,
          outcome: { landed: { text: 'the words', truncated: false } },
          generation: 1,
          surface: 'review',
        },
      }),
    );
    paint();
    expect(page.read().wire?.work.branch, 'a patch touched the record while unanchored').toBe(
      'old',
    );
    expect(page.read().wire?.composer.take, 'a take drew while unanchored').toBeNull();
    expect(page.read().wire?.mcp_operation_error, 'a moment drew while unanchored').toBeNull();

    applyOrder.calls.length = 0;
    applyOrder.recording = true;
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
        { epoch: 'A', seq: 5 },
      ),
    );
    applyOrder.recording = false;
    paint();
    expect(
      applyOrder.calls,
      'the replay did not follow arrival order across takes and moments',
    ).toEqual(['take:dictate_started', 'moment:mcp_operation_error', 'take:dictate_ended']);
    expect(page.read().wire?.work.branch, 'the held patch did not replay').toBe('un-arched');
    expect(page.read().wire?.composer.take, 'the replayed take was left standing').toBeNull();
    expect(
      page.read().wire?.composer.notice,
      'the landing words never reached the composer',
    ).toEqual({
      kind: 'landed',
      text: 'the words',
      truncated: false,
      generation: 1,
      surface: 'review',
    });
    expect(page.read().wire?.mcp_operation_error, 'the held moment did not replay').toEqual({
      server_name: 'github',
      operation: 'mcp_status',
      message: 'un-arched',
    });

    // The holds were cleared by the replay, not left latent for a later
    // record to inherit.
    rereadSeat(connection, ORCHESTRATOR);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'clean' } },
        { epoch: 'A', seq: 6 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the later answer was not adopted').toBe('clean');
    expect(
      page.read().wire?.mcp_operation_error,
      'a held moment replayed a second time',
    ).toBeNull();
    page.stop();
  });

  /**
   * **Held entries for another epoch are cleared, not replayed.** A refused
   * seat whose anchoring answer names another occupant leaves the old
   * occupant's takes, moments and patches behind.
   */
  it('drops takes, moments and patches held while unanchored when the anchor changes epoch', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('two', 'u2') } }, 3));
    page.land(rangeRefusal());
    page.land(patchOf(ORCHESTRATOR, { work: { branch: 'old-epoch-patch' } }));
    page.land(updateOf({ dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 1 } }));
    page.land(
      updateOf({
        mcp_operation_error: {
          key: ORCHESTRATOR,
          error: { server_name: 'github', operation: 'mcp_status', message: 'old epoch' },
        },
      }),
    );

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'B' } },
        { epoch: 'B', seq: 1 },
      ),
    );
    paint();
    expect(page.read().wire?.header.session_id, 'the new epoch did not land').toBe('B');
    expect(page.read().wire?.work.branch, 'an old-epoch patch replayed').toBe('B');
    expect(page.read().wire?.composer.take, 'an old-epoch take replayed').toBeNull();
    expect(page.read().wire?.mcp_operation_error, 'an old-epoch moment replayed').toBeNull();
    page.stop();
  });

  /**
   * **A desktop page answer the shell judged stale never reverts the drawn
   * rows.** The shell does not seed the page store from a `fresh: false`
   * answer - it merges only the four read-only slices - so adopting it from
   * the store would republish the old record and walk the rows back. The seat
   * keeps its own record and takes the slices instead.
   */
  it('keeps the drawn rows when a shell-judged stale page answer lands', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'a', messages: [spoke('one', 'u1')] }],
            compaction_count: 0,
          },
        },
        { epoch: 'A', seq: 1 },
      ),
    );
    paint();
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('two', 'u2') } }, 1));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 2));
    paint();
    expect(spoken(page), 'precondition: the rows drew').toEqual(['one', 'two', 'three']);

    rereadSeat(connection, ORCHESTRATOR);
    const ask = connection.asks.at(-1)?.ask;
    expect(ask, 'precondition: the page ask went out').toBeDefined();
    const before = page.reads();

    // The shell's folded record has outrun this answer, so it forwards the
    // older record with `fresh: false` and seeds nothing.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'a', messages: [spoke('older', 'u0')] }],
            compaction_count: 0,
          },
          diff: { truncated: true },
          resume_sessions: ['a-session'],
        },
        { epoch: 'A', seq: 1 },
        { ask: ask ?? 0, provenance: { kind: 'page', fresh: false } },
      ),
    );
    paint();
    expect(spoken(page), 'the drawn rows were reverted by a stale shell answer').toEqual([
      'one',
      'two',
      'three',
    ]);
    expect(page.read().wire?.resume_sessions, 'the stale answer slices were not absorbed').toEqual([
      'a-session',
    ]);
    expect(page.reads(), 'a stale shell answer bought another read').toBe(before);
    page.stop();
  });

  /**
   * **A loading seat keeps its count and its empty record on a stale shell
   * page answer.** Adopting it would advance the seen mark to a record the
   * store never received; the seat waits for the fresh answer instead.
   */
  it('keeps a loading seat unadvanced on a stale shell page answer', () => {
    const connection = drivable();
    const page = watch(connection);
    expect(page.read().wire, 'precondition: the seat has no record').toBeNull();
    const ask = connection.asks.at(-1)?.ask;
    expect(ask, 'precondition: the open subscribe went out').toBeDefined();
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'a', messages: [spoke('ghost', 'u0')] }],
            compaction_count: 0,
          },
        },
        { epoch: 'A', seq: 5 },
        { ask: ask ?? 0, provenance: { kind: 'page', fresh: false } },
      ),
    );
    paint();
    expect(page.read().wire, 'a stale shell answer seeded a loading seat').toBeNull();
    expect(page.reads(), 'a stale shell answer bought a read').toBe(0);

    // The count did not advance to the stale answer's seq: a frame at 4 opens
    // the hole 1..3 rather than reading as already drawn.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('four', 'u4') } }, 4));
    expect(connection.ranges.at(-1), 'the stale answer advanced the seen mark').toEqual({
      slot: ORCHESTRATOR,
      epoch: 'A',
      from: 1,
      to: 3,
    });
    page.stop();
  });

  /**
   * **A refused seat keeps waiting on a stale shell page answer, and re-asks
   * on the beat instead of a tight loop.** The stale answer seeds nothing and
   * anchors nothing; the next fresh answer anchors it and the beat stops.
   */
  it('stays unanchored on a stale shell page answer and re-asks on a beat', () => {
    vi.useFakeTimers({
      toFake: ['requestAnimationFrame', 'cancelAnimationFrame', 'setTimeout', 'clearTimeout'],
    });
    try {
      const connection = drivable();
      const page = watch(connection);
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          {
            conversation: {
              turns: [{ key: 'a', messages: [spoke('one', 'u1')] }],
              compaction_count: 0,
            },
            work: { branch: 'A' },
          },
          { epoch: 'A', seq: 1 },
        ),
      );
      paint();
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
      expect(connection.ranges, 'precondition: the hole asked for its range').toHaveLength(1);
      page.land(rangeRefusal());
      const staleAsk = connection.asks.at(-1)?.ask;
      expect(staleAsk, 'precondition: the refusal read went out').toBeDefined();
      const asked = connection.reads();
      expect(asked, 'precondition: the refusal bought a read').toBe(1);

      // Streaming frames arrive while unanchored: frozen, no reads.
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('four', 'u4') } }, 4));
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('five', 'u5') } }, 5));
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          {
            conversation: {
              turns: [{ key: 'a', messages: [spoke('older', 'u0')] }],
              compaction_count: 0,
            },
            work: { branch: 'old' },
          },
          { epoch: 'A', seq: 1 },
          { ask: staleAsk ?? 0, provenance: { kind: 'page', fresh: false } },
        ),
      );
      paint();
      expect(connection.reads(), 'a stale page answer bought a read synchronously').toBe(asked);
      expect(spoken(page), 'the stale answer changed the drawn rows').toEqual(['one']);

      // The beat re-asks once; streaming frames do not multiply it.
      vi.advanceTimersByTime(1_900);
      expect(connection.reads(), 'the unanchored seat was asked before the beat').toBe(asked);
      vi.advanceTimersByTime(200);
      expect(connection.reads(), 'the unanchored seat was stranded with no next read').toBe(
        asked + 1,
      );
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('seven', 'u7') } }, 7));
      vi.advanceTimersByTime(1_000);
      expect(connection.reads(), 'streaming frames multiplied the read beat').toBe(asked + 1);

      // A fresh page answer anchors the seat and clears unanchored; the beat
      // stops.
      const freshAsk = connection.asks.at(-1)?.ask;
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          {
            conversation: {
              turns: [{ key: 'a', messages: [spoke('one', 'u1')] }],
              compaction_count: 0,
            },
            work: { branch: 'fresh' },
          },
          { epoch: 'A', seq: 8 },
          { ask: freshAsk ?? 0, provenance: { kind: 'page', fresh: true } },
        ),
      );
      paint();
      expect(page.read().wire?.work.branch, 'the fresh answer did not anchor').toBe('fresh');
      vi.advanceTimersByTime(10_000);
      expect(connection.reads(), 'the beat kept asking after the seat anchored').toBe(asked + 1);
      page.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **A stale page answer on a streaming seat serves a latched want once and
   * opens no loop.** The mark is consumed by the answer, the latched review
   * read goes out once at its own scope, and further frames keep folding into
   * the drawn record with no further ask.
   */
  it('serves a latched want once on a stale page answer without looping', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'start' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    paint();
    expect(spoken(page), 'precondition: the first row drew').toEqual(['one']);

    rereadSeat(connection, ORCHESTRATOR);
    const ask = connection.asks.filter((entry) => entry.kind === 'subscribe').at(-1)?.ask;
    expect(ask, 'precondition: the page ask went out').toBeDefined();
    const asked = connection.refreshes.length;
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    expect(connection.refreshes, 'precondition: the review want latched').toHaveLength(asked);

    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('two', 'u2') } }, 2));
    // The stale answer is ahead of the drawn count, so only the stale-page
    // branch itself can keep it out of the record.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'stale' } },
        { epoch: 'occ', seq: 3 },
        { ask: ask ?? 0, provenance: { kind: 'page', fresh: false } },
      ),
    );
    paint();
    expect(spoken(page), 'the stale page answer reverted the drawn rows').toEqual(['one', 'two']);
    expect(page.read().wire?.work.branch, 'the stale page answer was adopted').toBe('start');
    expect(connection.refreshes, 'the latched want was not served once').toHaveLength(asked + 1);
    expect(connection.refreshes.at(-1), 'the latched want lost its scope').toEqual({
      review: true,
      ask: 'reread',
    });

    // Frames keep folding, and nothing asks again: no tight loop.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('four', 'u4') } }, 4));
    paint();
    expect(spoken(page), 'a frame stopped drawing after the stale answer').toEqual([
      'one',
      'two',
      'three',
      'four',
    ]);
    expect(connection.refreshes, 'a streaming seat asked again on its own').toHaveLength(asked + 1);

    // The served read answers fresh and is adopted, without serving the want twice.
    const next = connection.asks.filter((entry) => entry.kind === 'subscribe').at(-1)?.ask;
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'fresh' } },
        { epoch: 'occ', seq: 5 },
        { ask: next ?? 0, provenance: { kind: 'page', fresh: true } },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the served want answer was not adopted').toBe('fresh');
    expect(connection.refreshes, 'the stale answer served the want twice').toHaveLength(asked + 1);
    page.stop();
  });

  /**
   * **A stale page answer on a refused seat serves its latched want.** The
   * refused seat stays unanchored, but the stale answer consumes its ask and
   * ends the wait; a review want latched behind that ask goes out at once
   * rather than waiting on the retry beat.
   */
  it('serves the latched want at once on a stale page answer for a refused seat', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'A' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    page.land(rangeRefusal());
    const staleAsk = connection.asks.filter((entry) => entry.kind === 'subscribe').at(-1)?.ask;
    expect(staleAsk, 'precondition: the refusal read ask went out').toBeDefined();
    const asked = connection.refreshes.length;
    expect(asked, 'precondition: the refusal bought a read').toBe(1);
    // A review want latches behind the refusal's read.
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    expect(connection.refreshes, 'precondition: the want latched').toHaveLength(asked);

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'stale' } },
        { epoch: 'A', seq: 2 },
        { ask: staleAsk ?? 0, provenance: { kind: 'page', fresh: false } },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the stale answer anchored the refused seat').toBe('A');
    expect(connection.refreshes, 'the refused seat did not serve its latched want').toHaveLength(
      asked + 1,
    );
    expect(connection.refreshes.at(-1), 'the served want lost its scope').toEqual({
      review: true,
      ask: 'reread',
    });
    page.stop();
  });

  /**
   * **A refused seat is not anchored by an untracked provenance-less
   * snapshot.** The snapshot names no tracked ask and no shell provenance, so
   * it is a cancelled or raced answer; the seat stays unanchored and opens no
   * range ask from it until a tracked fresh answer anchors it.
   */
  it('stays unanchored on an untracked snapshot until a tracked answer lands', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'a', messages: [spoke('one', 'u1')] }],
            compaction_count: 0,
          },
          work: { branch: 'A' },
        },
        { epoch: 'A', seq: 1 },
      ),
    );
    paint();
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    expect(connection.ranges, 'precondition: the hole asked for its range').toHaveLength(1);
    page.land(rangeRefusal());

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'untracked' } },
        { epoch: 'A', seq: 5 },
        { ask: 999 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the untracked snapshot anchored the seat').toBe('A');
    const ranges = connection.ranges.length;
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));
    paint();
    expect(connection.ranges, 'the untracked snapshot opened a range ask').toHaveLength(ranges);
    expect(spoken(page), 'an unanchored frame drew').toEqual(['one']);

    // The pending tracked ask is still in flight; a read wanted now latches
    // behind it rather than spending a second whole encode.
    const refreshes = connection.refreshes.length;
    rereadSeat(connection, ORCHESTRATOR);
    expect(connection.refreshes, 'the refused seat launched a second read').toHaveLength(refreshes);
    const ask = connection.asks.filter((entry) => entry.kind === 'subscribe').at(-1)?.ask;
    expect(ask, 'precondition: the tracked ask went out').toBeDefined();
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'fresh' } },
        { epoch: 'A', seq: 7 },
        { ask: ask ?? 0 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the tracked answer did not anchor').toBe('fresh');
    expect(connection.refreshes, 'the tracked answer did not serve the latched read').toHaveLength(
      refreshes + 1,
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('seven', 'u7') } }, 7));
    paint();
    expect(spoken(page), 'the anchored successor did not draw').toEqual(['seven']);
    page.stop();
  });

  /**
   * **An untracked snapshot does not spend a refused seat's asking wait.**
   * The wait's tracked ask is still in flight, so its mark and the wait stay
   * for the tracked answer that anchors the seat; taking the mark on the
   * untracked snapshot left the real answer unattributable and froze the
   * seat with the store ahead of the live record.
   */
  it('adopts the tracked answer after an untracked snapshot on a refused seat', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'A' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    expect(connection.ranges, 'precondition: the hole asked for its range').toEqual([
      { slot: ORCHESTRATOR, epoch: 'A', from: 1, to: 2 },
    ]);
    page.land(rangeRefusal());
    const ask = connection.asks.filter((entry) => entry.kind === 'subscribe').at(-1)?.ask;
    expect(ask, 'precondition: the refusal read ask went out').toBeDefined();
    const asked = connection.refreshes.length;
    expect(asked, 'precondition: the refusal bought a read').toBe(1);

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'untracked' } },
        { epoch: 'A', seq: 2 },
        { ask: 999 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the untracked snapshot anchored the refused seat').toBe(
      'A',
    );

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'answer22' } },
        { epoch: 'A', seq: 3 },
        { ask: ask ?? 0 },
      ),
    );
    paint();
    expect(
      page.read().wire?.work.branch,
      'the tracked answer was ignored after the untracked snapshot',
    ).toBe('answer22');
    expect(
      connection.refreshes,
      'a second whole read was spent for the tracked answer',
    ).toHaveLength(asked);
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    paint();
    expect(spoken(page), 'the anchored successor did not draw').toEqual(['three']);
    page.stop();
  });

  it('re-arms the read beat for a refused seat on an untracked snapshot with no pending ask', () => {
    vi.useFakeTimers({
      toFake: ['requestAnimationFrame', 'cancelAnimationFrame', 'setTimeout', 'clearTimeout'],
    });
    try {
      const connection = drivable();
      const page = watch(connection);
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'A' } },
          { epoch: 'A', seq: 1 },
        ),
      );
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
      page.land(rangeRefusal());
      const ask = connection.asks.filter((entry) => entry.kind === 'subscribe').at(-1)?.ask;
      expect(ask, 'precondition: the refusal read ask went out').toBeDefined();
      const asked = connection.refreshes.length;
      // The refusal's read ask is lost before any answer lands.
      connection.emitAsk({ seat: ORCHESTRATOR, ask: ask ?? 0, kind: 'subscribe', state: 'lost' });

      // An untracked snapshot cannot judge the wait; with no ask left it
      // re-arms the refused seat's read beat instead of stranding it.
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'untracked' } },
          { epoch: 'A', seq: 2 },
          { ask: 999 },
        ),
      );
      expect(
        connection.refreshes,
        'the untracked snapshot bought a read synchronously',
      ).toHaveLength(asked);
      vi.advanceTimersByTime(1_900);
      expect(connection.refreshes, 'the refused seat was asked before the beat').toHaveLength(
        asked,
      );
      vi.advanceTimersByTime(200);
      expect(connection.refreshes, 'the refused seat was stranded with no next read').toHaveLength(
        asked + 1,
      );
      page.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **A latched want is served at once on an untracked snapshot for a refused
   * seat with no pending ask.** The refused seat stays unanchored, but its
   * asking wait ended when the last pending mark was lost, so the untracked
   * answer finds a latched want and serves it immediately rather than waiting
   * on the retry beat.
   */
  it('serves a latched want at once on an untracked snapshot for a refused seat', () => {
    vi.useFakeTimers({
      toFake: ['requestAnimationFrame', 'cancelAnimationFrame', 'setTimeout', 'clearTimeout'],
    });
    try {
      const connection = drivable();
      const page = watch(connection);
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'A' } },
          { epoch: 'A', seq: 1 },
        ),
      );
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
      page.land(rangeRefusal());
      const askingAsk = connection.asks.filter((entry) => entry.kind === 'subscribe').at(-1)?.ask;
      expect(askingAsk, 'precondition: the refusal read ask went out').toBeDefined();
      const asked = connection.refreshes.length;
      expect(asked, 'precondition: the refusal bought a read').toBe(1);

      // A review want latches behind the refusal's read.
      rereadSeat(connection, ORCHESTRATOR, { review: true });
      expect(connection.refreshes, 'precondition: the want latched').toHaveLength(asked);

      // A renewal ask joins the wait; losing it ends the asking wait while the
      // refusal read's mark still stands, so the want stays latched.
      connection.emitAsk({ seat: ORCHESTRATOR, ask: 901, kind: 'subscribe', state: 'sent' });
      connection.emitAsk({ seat: ORCHESTRATOR, ask: 901, kind: 'subscribe', state: 'lost' });
      expect(connection.refreshes, 'the lost renewal served the want early').toHaveLength(asked);
      // Losing the last pending mark leaves nothing asking and the want latched.
      connection.emitAsk({
        seat: ORCHESTRATOR,
        ask: askingAsk ?? 0,
        kind: 'subscribe',
        state: 'lost',
      });
      expect(connection.refreshes, 'losing the last ask served the want').toHaveLength(asked);

      // The untracked snapshot cannot anchor the refused seat, so with nothing
      // pending it serves the latched want at once instead of re-arming the
      // beat.
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'untracked' } },
          { epoch: 'A', seq: 2 },
          { ask: 999 },
        ),
      );
      expect(
        connection.refreshes,
        'the untracked snapshot did not serve the latched want immediately',
      ).toHaveLength(asked + 1);
      expect(connection.refreshes.at(-1), 'the served want lost its scope').toEqual({
        review: true,
        ask: 'reread',
      });
      vi.advanceTimersByTime(10_000);
      expect(connection.refreshes, 'the retry beat fired another read').toHaveLength(asked + 1);
      paint();
      expect(
        page.read().wire?.work.branch,
        'the untracked snapshot anchored the refused seat',
      ).toBe('A');
      page.stop();
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **A numbered seal and a seat anchor both anchor a refused seat.** Each
   * runs the shared run reset anchored: the successor after it draws and a
   * later jump opens a range ask instead of the seat staying unanchored.
   */
  it('clears unanchored on a numbered seal or a seat anchor', () => {
    const cases = [
      {
        name: 'numbered seal',
        event: (page: Watching): void => page.land(frameOf(occupant('A'), 5)),
        successor: 1,
        row: 'first',
        uuid: 's1',
        jump: 3,
      },
      {
        name: 'seat anchor',
        event: (page: Watching): void =>
          page.land({
            kind: 'seat_anchors',
            seats: [{ slot: ORCHESTRATOR, session_id: 'A', seq: 5 }],
          }),
        successor: 5,
        row: 'five',
        uuid: 'u5',
        jump: 7,
      },
    ] as const;
    for (const entry of cases) {
      const connection = drivable();
      const page = watch(connection);
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'A' } },
          { epoch: 'A', seq: 1 },
        ),
      );
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
      page.land(rangeRefusal());
      // Frozen while unanchored: the frame opens no ask.
      const ranges = connection.ranges.length;
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('four', 'u4') } }, 4));
      expect(connection.ranges, `${entry.name}: an unanchored frame opened an ask`).toHaveLength(
        ranges,
      );

      entry.event(page);
      page.land(
        frameOf(
          { chat_appended: { key: ORCHESTRATOR, msg: spoke(entry.row, entry.uuid) } },
          entry.successor,
        ),
      );
      paint();
      expect(spoken(page), `${entry.name}: the anchored successor did not draw`).toContain(
        entry.row,
      );
      expect(connection.ranges, `${entry.name}: the successor opened an ask`).toHaveLength(ranges);

      page.land(
        frameOf(
          { chat_appended: { key: ORCHESTRATOR, msg: spoke('jump', entry.uuid + 'j') } },
          entry.jump,
        ),
      );
      expect(connection.ranges, `${entry.name}: the anchored seat opened no hole ask`).toEqual([
        ...connection.ranges.slice(0, ranges),
        {
          slot: ORCHESTRATOR,
          epoch: 'A',
          from: entry.successor + 1,
          to: entry.jump - 1,
        },
      ]);
      page.stop();
    }
  });

  /**
   * **A stale page answer leaves held takes and patches held on a refused
   * seat.** Neither guard opens while the seat is unanchored, and the fresh
   * anchoring answer replays both onto the record it lands.
   */
  it('keeps takes and patches held across a stale page answer on a refused seat', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    page.land(rangeRefusal());
    const staleAsk = connection.asks.at(-1)?.ask ?? 0;
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'stale' } },
        { epoch: 'A', seq: 1 },
        { ask: staleAsk, provenance: { kind: 'page', fresh: false } },
      ),
    );
    page.land(patchOf(ORCHESTRATOR, { work: { branch: 'held-patch' } }));
    page.land(updateOf({ dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 1 } }));
    paint();
    expect(page.read().wire?.work.branch, 'a patch applied over an unanchored seat').toBe('old');
    expect(page.read().wire?.composer.take, 'a take drew onto an unanchored seat').toBeNull();

    rereadSeat(connection, ORCHESTRATOR);
    const ask = connection.asks.filter((entry) => entry.kind === 'subscribe').at(-1)?.ask;
    expect(ask, 'precondition: a fresh read was asked').toBeDefined();
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'fresh' } },
        { epoch: 'A', seq: 2 },
        { ask: ask ?? 0, provenance: { kind: 'page', fresh: true } },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the held patch did not replay').toBe('held-patch');
    expect(page.read().wire?.composer.take, 'the held take did not replay').toMatchObject({
      phase: 'recording',
    });
    page.stop();
  });

  /**
   * **A refused seat hidden when the refusal lands waits for its deferred
   * read, and stays unanchored until that answer anchors it.** A frame that
   * arrives while it is hidden draws onto no old record.
   */
  it('keeps a hidden refused seat unanchored until its deferred read lands', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'a', messages: [spoke('old occupant row', 'ua')] }],
            compaction_count: 0,
          },
        },
        { epoch: 'A', seq: 1 },
      ),
    );
    paint();
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('two', 'u2') } }, 3));
    const before = connection.refreshes.length;
    hidePage();
    page.land(rangeRefusal());
    expect(connection.refreshes, 'a hidden page reread on an active refusal').toHaveLength(before);
    // A new-occupant frame while hidden must not draw onto the old record.
    page.land(
      frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('new occupant row', 'n1') } }, 1),
    );
    paint();
    expect(spoken(page), 'a hidden unanchored seat drew onto the old record').toEqual([
      'old occupant row',
    ]);
    delete (document as { hidden?: boolean }).hidden;
    document.dispatchEvent(new Event('visibilitychange'));
    expect(connection.refreshes, 'the return did not ask the deferred read').toHaveLength(
      before + 1,
    );
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'b', messages: [spoke('new occupant row', 'n1')] }],
            compaction_count: 0,
          },
        },
        { epoch: 'B', seq: 2 },
      ),
    );
    paint();
    expect(page.read().wire?.header.session_id, 'the deferred answer did not adopt').toBe('B');
    expect(spoken(page)).toContain('new occupant row');
    page.stop();
  });

  /**
   * **An active refusal on a hidden page waits for the return.** A hidden
   * page has no reader to redraw; the refusal reset is kept and the web
   * path asks its deferred whole read once the page returns.
   */
  it('a hidden active refusal waits for the page to return on the web path', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 1 }));
    // A hole opens a range ask in the current run.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    expect(connection.ranges, 'precondition: the hole asked for its range').toHaveLength(1);
    const before = connection.refreshes.length;
    hidePage();
    page.land(rangeRefusal());
    expect(connection.refreshes, 'a hidden page reread on an active refusal').toHaveLength(before);
    delete (document as { hidden?: boolean }).hidden;
    document.dispatchEvent(new Event('visibilitychange'));
    expect(
      connection.refreshes,
      'the returning web page did not ask the deferred read',
    ).toHaveLength(before + 1);
    page.stop();
  });

  /**
   * **A hidden refusal still issues its deferred read on the desktop shell's
   * return.** The shell's anchors and catch-up may cover the seat, but the
   * page cannot rely on the shell reconciling when it missed the hide; the
   * return serves the deferred want once, and a handoff or fresh answer that
   * landed first clears it.
   */
  it('a hidden active refusal on the desktop shell issues one deferred read on return', () => {
    const connection = drivable(false, false, true);
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    const before = connection.refreshes.length;
    hidePage();
    page.land(rangeRefusal());
    expect(connection.refreshes, 'a hidden page reread on an active refusal').toHaveLength(before);
    delete (document as { hidden?: boolean }).hidden;
    document.dispatchEvent(new Event('visibilitychange'));
    expect(
      connection.refreshes,
      'the desktop return did not issue the deferred refusal read',
    ).toHaveLength(before + 1);
    expect(connection.refreshes.at(-1)).toEqual({ review: false, ask: 'reread' });
    page.stop();
  });

  /**
   * **A handoff that lands before the return clears the deferred refusal
   * read.** The shell folded the seat and handed its record over while the
   * page was hidden, so the return asks nothing extra.
   */
  it('a handoff before the return clears the deferred refusal read', () => {
    const connection = drivable(false, false, true);
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    const before = connection.refreshes.length;
    hidePage();
    page.land(rangeRefusal());
    expect(connection.refreshes, 'a hidden page reread on an active refusal').toHaveLength(before);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'handoff' } },
        { epoch: 'occ', seq: 6 },
        { provenance: { kind: 'handoff' } },
      ),
    );
    delete (document as { hidden?: boolean }).hidden;
    document.dispatchEvent(new Event('visibilitychange'));
    expect(
      connection.refreshes,
      'the handoff did not clear the deferred refusal read',
    ).toHaveLength(before);
    page.stop();
  });

  /**
   * **A fresh answer clears a deferred hidden refusal read.** The answer
   * covers the seat while the page is hidden, so the return has nothing left
   * to ask for - for a replacement read and a catch-up hand-off alike.
   */
  it('a fresh answer clears a deferred hidden refusal read', () => {
    for (const kind of ['replacement', 'catch_up'] as const) {
      const connection = drivable();
      const page = watch(connection);
      page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 1 }));
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
      const before = connection.refreshes.length;
      hidePage();
      page.land(rangeRefusal());
      expect(connection.refreshes, 'a hidden page reread on an active refusal').toHaveLength(
        before,
      );
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'fresh' } },
          { epoch: 'occ', seq: 1 },
          { provenance: { kind, fresh: true } },
        ),
      );
      delete (document as { hidden?: boolean }).hidden;
      document.dispatchEvent(new Event('visibilitychange'));
      expect(
        connection.refreshes,
        `${kind}: the fresh answer did not clear the deferred refusal read`,
      ).toHaveLength(before);
      page.stop();
    }
  });

  /**
   * **An occupant-change frame starts a new run whose refusal buys its own
   * read.** The old epoch's active refusal bumped the generation; a numbered
   * seal and its fresh record reset the run again, so the new epoch's own
   * range ask is active and its refusal buys a second read.
   */
  it('an occupant-change frame clears the refusal mark for the new epoch', () => {
    const names = ['connected', 'session_replaced'] as const;
    for (const name of names) {
      const connection = drivable(false, false, true);
      const page = watch(connection);
      page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'A', seq: 1 }));
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
      page.land(rangeRefusal());
      expect(connection.refreshes, 'precondition: the first refusal bought a read').toHaveLength(1);
      const changed: SessionUpdate = {
        [name]: {
          key: ORCHESTRATOR,
          session_id: 'B',
          cwd: '/tmp',
          current_model: null,
          available_models: [],
          mode: null,
          history: [],
          compaction_count: 0,
        },
      };
      page.land(frameOf(changed, 1));
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          {},
          { epoch: 'B', seq: 1 },
          { provenance: { kind: 'replacement', fresh: true } },
        ),
      );
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
      expect(connection.ranges.at(-1), 'precondition: the new epoch asked for its hole').toEqual({
        slot: ORCHESTRATOR,
        epoch: 'B',
        from: 1,
        to: 2,
      });
      page.land(rangeRefusal());
      expect(
        connection.refreshes,
        `${name} left the old refusal mark suppressing the new epoch's read`,
      ).toHaveLength(2);
      page.stop();
    }
  });

  /**
   * **A same-occupant numbered seal clears the refusal mark.** The old run's
   * refusal read cannot answer for the restarted run, so the next refusal
   * must buy its own whole read rather than be suppressed by the last mark.
   */
  it('a same-occupant numbered seal clears the refusal mark', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    page.land(rangeRefusal());
    expect(connection.refreshes, 'precondition: the refusal bought a read').toHaveLength(1);

    // The same occupant restarts its count from one with a numbered seal.
    page.land(frameOf(occupant('occ'), 6));
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {},
        { epoch: 'occ', seq: 1 },
        { provenance: { kind: 'replacement', fresh: true } },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    page.land(rangeRefusal());
    expect(
      connection.refreshes,
      'the old refusal mark suppressed the restarted run read',
    ).toHaveLength(2);
    page.stop();
  });

  /**
   * **A live numbered seal restarts the run, whatever the occupant id says.**
   * The server resets its counter for every `Connected`/`SessionReplaced`, so
   * a same-occupant restart after an anchor counts from 1 again and the lower
   * snapshot is adopted instead of being read as stale.
   */
  it('a numbered seal restarts the run under the same occupant', () => {
    for (const name of ['connected', 'session_replaced'] as const) {
      const connection = drivable();
      const page = watch(connection);
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'before' } },
          { epoch: 'occ', seq: 1 },
        ),
      );
      for (let at = 1; at <= 5; at += 1) {
        page.land(
          frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke(`line ${at}`, `u${at}`) } }, at),
        );
      }
      paint();
      page.land({
        kind: 'seat_anchors',
        seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
      });

      page.land(frameOf({ [name]: Object.values(occupant('occ'))[0] }, 6));
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'restarted' } },
          { epoch: 'occ', seq: 1 },
        ),
      );
      paint();
      expect(page.read().wire?.work.branch, `${name} did not adopt the restarted record`).toBe(
        'restarted',
      );
      page.land(
        frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('new first', 'n1') } }, 1),
      );
      paint();
      expect(spoken(page), `${name} dropped a frame of the restarted run`).toEqual(['new first']);
      expect(connection.ranges, `${name} opened a range ask for the restarted run`).toEqual([]);
      page.stop();
    }
  });

  /**
   * **A seq-less seal is the parked shell copy, not a restart.** Its anchor
   * and records already hold where the stream stands, so it resets no count
   * and a low unmarked snapshot behind the anchor is still dropped.
   */
  it('a seq-less seal after an anchor does not reset the run', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'current' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    paint();
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
    });

    page.land(updateOf(occupant('occ')));
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'stale' } },
        { epoch: 'occ', seq: 3 },
        { ask: 999 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the low snapshot rewound the anchored seat').toBe(
      'current',
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));
    paint();
    expect(spoken(page), 'the anchored successor did not apply').toContain('six');
    expect(connection.ranges, 'the seq-less seal reset the count, opening an ask').toEqual([]);
    page.stop();
  });

  /**
   * **A fresh shell snapshot is authority for its epoch and count.** A
   * `replacement` or `catch_up` answer with `fresh: true` runs the shared run
   * reset to its epoch and count, lowering the anchored count and landing the
   * record.
   */
  it('a fresh snapshot after an anchor adopts a lowered count', () => {
    for (const kind of ['replacement', 'catch_up'] as const) {
      const connection = drivable();
      const page = watch(connection);
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'before' } },
          { epoch: 'occ', seq: 1 },
        ),
      );
      for (let at = 1; at <= 5; at += 1) {
        page.land(
          frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke(`line ${at}`, `u${at}`) } }, at),
        );
      }
      paint();
      page.land({
        kind: 'seat_anchors',
        seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
      });
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: kind } },
          { epoch: 'occ', seq: 1 },
          { provenance: { kind, fresh: true } },
        ),
      );
      paint();
      expect(page.read().wire?.work.branch, `${kind} fresh snapshot was not adopted`).toBe(kind);
      page.land(
        frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('new first', 'n1') } }, 1),
      );
      paint();
      expect(spoken(page), `${kind} fresh snapshot left the restarted count wrong`).toEqual([
        'new first',
      ]);
      expect(connection.ranges, `${kind} fresh snapshot opened a range ask`).toEqual([]);
      page.stop();
    }
  });

  /**
   * **A snapshot of the previous occupant behind an epoch-changing anchor is
   * dropped.** Taking it would revert the epoch and merge the old record back
   * over the anchored seat.
   */
  it('drops a snapshot of the previous occupant after an epoch-changing anchor', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('old row', 'u1') } }, 1));
    paint();
    expect(spoken(page), 'precondition: the old record drew').toEqual(['old row']);

    rereadSeat(connection, ORCHESTRATOR);
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'stale' } },
        { epoch: 'A', seq: 2 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the stale snapshot replaced the old record').toBe('old');
    expect(spoken(page), 'the stale snapshot changed the conversation').toEqual(['old row']);

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'b', messages: [spoke('new row', 'ub')] }],
            compaction_count: 0,
          },
          work: { branch: 'new' },
        },
        { epoch: 'B', seq: 6 },
      ),
    );
    paint();
    expect(page.read().wire?.header.session_id, 'the new epoch record did not land').toBe('B');
    expect(page.read().wire?.work.branch).toBe('new');
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('new six', 'u6') } }, 6));
    paint();
    expect(spoken(page), 'the new epoch rows are drawn').toEqual(['new row', 'new six']);
    expect(connection.ranges, 'the stale snapshot opened a range ask').toEqual([]);
    page.stop();
  });

  /**
   * **A null-occupant anchor leaves the old record stale too.** Patches wait
   * for the fresh record, a take is held and replays onto that record, and a
   * patch the shell folded is present on the fresh record when it lands.
   */
  it('holds patches and takes off a record a null-occupant anchor made stale', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old-branch' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('old row', 'u1') } }, 1));
    paint();
    expect(spoken(page), 'precondition: the old record drew').toEqual(['old row']);

    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: null, seq: 1 }] });
    page.land(patchOf(ORCHESTRATOR, { work: { branch: 'stale-patch' } }));
    page.land(updateOf({ dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 1 } }));
    paint();
    expect(page.read().wire?.work.branch, 'a patch touched the stale record').toBe('old-branch');
    expect(page.read().wire?.composer.take, 'a take drew on the stale record').toBeNull();
    expect(spoken(page), 'the old record stayed').toEqual(['old row']);

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'n', messages: [spoke('new row', 'un')] }],
            compaction_count: 0,
          },
          work: { branch: 'stale-patch' },
        },
        { epoch: null, seq: 2 },
      ),
    );
    paint();
    expect(page.read().wire?.header.session_id, 'the null-occupant record did not land').toBeNull();
    expect(page.read().wire?.work.branch, 'the fresh record patch did not land').toBe(
      'stale-patch',
    );
    expect(
      page.read().wire?.composer.take,
      'the held take was not applied to the fresh record',
    ).toMatchObject({ phase: 'recording' });
    expect(spoken(page), 'the fresh record did not replace the old one').toEqual(['new row']);
    page.stop();
  });

  /**
   * **A null-occupant anchor at a higher number makes the previous record
   * stale.** Its frames are neither drawn onto the old record nor allowed to
   * advance the sequence, and the fresh null-epoch record clears the stale
   * mark so the next frame draws.
   */
  it('a null-occupant anchor freezes frames until the fresh null-epoch record lands', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'a', messages: [spoke('old row', 'ua')] }],
            compaction_count: 0,
          },
          work: { branch: 'old' },
        },
        { epoch: 'A', seq: 1 },
      ),
    );
    paint();
    expect(spoken(page), 'precondition: the old record drew').toEqual(['old row']);

    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: null, seq: 5 }] });
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('five', 'u5') } }, 5));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('seven', 'u7') } }, 7));
    paint();
    expect(spoken(page), 'a new-epoch frame drew onto the stale record').toEqual(['old row']);
    expect(page.read().wire?.header.session_id, 'the old record was replaced early').toBe('A');
    expect(connection.ranges, 'a stale frame opened a range ask').toEqual([]);

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'n', messages: [spoke('new row', 'un')] }],
            compaction_count: 0,
          },
          work: { branch: 'new' },
        },
        { epoch: null, seq: 6 },
      ),
    );
    paint();
    expect(page.read().wire?.header.session_id, 'the null-epoch record did not land').toBeNull();
    expect(page.read().wire?.work.branch).toBe('new');
    expect(spoken(page), 'the fresh record did not replace the old one').toEqual(['new row']);

    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));
    paint();
    expect(spoken(page), 'the stale mark did not clear for the next frame').toEqual([
      'new row',
      'six',
    ]);
    expect(connection.ranges, 'the fresh record or its successor opened a range ask').toEqual([]);
    page.stop();
  });

  /**
   * **A fresh null-epoch snapshot is authority below the anchor baseline too.**
   * The shell's fresh `replacement` or `catch_up` snapshot runs the run reset
   * to the null epoch and its count, replaces the stale previous occupant
   * record and clears the stale mark so the count from one draws on it.
   */
  it('a fresh null-epoch snapshot clears the stale record below the anchor floor', () => {
    for (const kind of ['replacement', 'catch_up'] as const) {
      const connection = drivable();
      const page = watch(connection);
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          {
            conversation: {
              turns: [{ key: 'a', messages: [spoke('old row', 'ua')] }],
              compaction_count: 0,
            },
            work: { branch: 'old' },
          },
          { epoch: 'A', seq: 1 },
        ),
      );
      page.land({
        kind: 'seat_anchors',
        seats: [{ slot: ORCHESTRATOR, session_id: null, seq: 5 }],
      });

      page.land(
        snapshotOf(
          ORCHESTRATOR,
          {
            conversation: {
              turns: [{ key: 'n', messages: [spoke('new row', 'un')] }],
              compaction_count: 0,
            },
            work: { branch: kind },
          },
          { epoch: null, seq: 1 },
          { provenance: { kind, fresh: true } },
        ),
      );
      paint();
      expect(page.read().wire?.work.branch, `${kind} null-epoch snapshot was not adopted`).toBe(
        kind,
      );
      expect(page.read().wire?.header.session_id).toBeNull();
      expect(spoken(page), `${kind} null-epoch snapshot did not replace the old record`).toEqual([
        'new row',
      ]);
      page.land(
        frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('new first', 'n1') } }, 1),
      );
      paint();
      expect(spoken(page), `${kind} left the stale mark set`).toEqual(['new row', 'new first']);
      expect(connection.ranges, `${kind} opened a range ask`).toEqual([]);
      page.stop();
    }
  });

  /**
   * **The sequence is frozen while the record is stale.** A new-epoch frame
   * arriving before the catch-up record opens no hole and advances nothing;
   * the record lands and the next frame draws on it.
   */
  it('freezes the sequence while the record is stale', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });

    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('folded row', 'u6') } }, 6));
    paint();
    expect(connection.ranges, 'a stale frame opened a range ask').toEqual([]);
    expect(spoken(page), 'a stale frame drew onto the old record').toEqual([]);
    expect(page.read().wire?.work.branch, 'the old record was replaced early').toBe('old');

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'b', messages: [spoke('folded row', 'u6')] }],
            compaction_count: 0,
          },
          work: { branch: 'new' },
        },
        { epoch: 'B', seq: 7 },
      ),
    );
    paint();
    expect(page.read().wire?.header.session_id, 'the catch-up record did not land').toBe('B');
    expect(page.read().wire?.work.branch).toBe('new');
    expect(spoken(page)).toEqual(['folded row']);
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('next row', 'u7') } }, 7));
    paint();
    expect(spoken(page), 'the next frame after the catch-up did not draw').toEqual([
      'folded row',
      'next row',
    ]);
    expect(connection.ranges, 'the catch-up record opened a range ask').toEqual([]);
    page.stop();
  });

  /**
   * **A same-epoch catch-up record lands even at the drawn count.** With the
   * sequence frozen while stale, a record at the anchored number is the
   * shell's copy of the new epoch, not an answer the frames outran; landing
   * it replaces the old record and lets the successor draw.
   */
  it('takes a same-epoch catch-up record at the anchored number', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('five', 'u5') } }, 5));
    paint();
    expect(spoken(page), 'the stale record drew the new epoch frame').toEqual([]);

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'b', messages: [spoke('catch-up', 'u5')] }],
            compaction_count: 0,
          },
          work: { branch: 'new' },
        },
        { epoch: 'B', seq: 5 },
      ),
    );
    paint();
    expect(page.read().wire?.header.session_id, 'the catch-up record was dropped').toBe('B');
    expect(page.read().wire?.work.branch).toBe('new');
    expect(spoken(page)).toEqual(['catch-up']);
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('successor', 'u5b') } }, 5));
    paint();
    expect(spoken(page), 'the successor frame did not draw on the catch-up record').toEqual([
      'catch-up',
      'successor',
    ]);
    expect(connection.ranges, 'the catch-up record opened a range ask').toEqual([]);
    page.stop();
  });

  /**
   * **A lowering same-epoch anchor is a restart, so `seen` drops with it.**
   * Keeping the old high-water mark made a jump above the lowered anchor read
   * as already seen, so the hole between was never asked for.
   */
  it('a lowering same-epoch anchor resets the seen high-water', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 1 }));
    for (let at = 1; at <= 5; at += 1) {
      page.land(
        frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke(`line ${at}`, `u${at}`) } }, at),
      );
    }
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 1 }],
    });
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'v1') } }, 1));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'v3') } }, 3));
    expect(connection.ranges, 'the hole in the lowered run was not asked for').toEqual([
      { slot: ORCHESTRATOR, epoch: 'occ', from: 2, to: 2 },
    ]);
    page.stop();
  });

  /**
   * **A same-epoch answer the frames outran is stale.** Frames delivered past
   * its number mean the answer was encoded before them; adopting it rewinds
   * `lastSeq` and opens a phantom ask.
   */
  it('a same-epoch restarted snapshot outrun by frames does not rewind the seat', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'start' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    paint();
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
    });
    // The read goes out before the frames that move the record forward.
    rereadSeat(connection, ORCHESTRATOR);
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('seven', 'u7') } }, 7));
    paint();

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'outrun-restart' } },
        { epoch: 'occ', seq: 6 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the outrun restarted answer rewound the record').toBe(
      'start',
    );
    expect(spoken(page), 'the outrun restarted answer replaced the conversation').toEqual([
      'one',
      'six',
      'seven',
    ]);
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('eight', 'u8') } }, 8));
    paint();
    expect(spoken(page), 'the successor did not apply after the dropped answer').toEqual([
      'one',
      'six',
      'seven',
      'eight',
    ]);
    expect(connection.ranges, 'the outrun restarted answer opened a phantom ask').toEqual([]);
    page.stop();
  });

  it('a restarted snapshot answering an ask the frames outran falls to stale judgement', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'start' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    paint();
    rereadSeat(connection, ORCHESTRATOR);
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('two', 'u2') } }, 2));
    paint();

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'stale-restart' } },
        { epoch: 'occ', seq: 2 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the stale restarted answer was adopted').toBe('start');
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    paint();
    expect(spoken(page), 'the stale restarted answer broke the drawn run').toEqual([
      'one',
      'two',
      'three',
    ]);
    expect(connection.ranges, 'the stale restarted answer opened a phantom ask').toEqual([]);
    page.stop();
  });

  /**
   * **An answer to an ask that predates an anchor is not adopted.** The
   * anchor reset the run while the subscribe ask was in flight; its mark is
   * pre-reset, so the answer cannot judge the new run: the seat keeps the
   * anchor's count and asks for the real hole above it.
   */
  it('does not adopt a restarted snapshot answering an ask that predates an anchor', () => {
    const connection = drivable();
    const page = watch(connection);
    // The subscribe ask is in flight: the seat is asking.
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
    });
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'restarted' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    expect(page.read().wire, 'the pre-reset answer was adopted as a record').toBeNull();
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('nine', 'u9') } }, 9));
    expect(connection.ranges, 'the pre-reset answer rewound the count below the anchor').toEqual([
      { slot: ORCHESTRATOR, epoch: 'occ', from: 6, to: 8 },
    ]);
    page.stop();
  });

  /**
   * **A pre-reset answer above the anchor's baseline is still not adopted.**
   * On a fresh seat the anchor resets the run at 6 and the pre-reset answer
   * carries seq 10, ahead of the record's count of 5. Nothing in the seq
   * check refuses an answer above the record, so without the pre-reset mark
   * judgment it would fall to ordinary adoption and hide the new run's
   * frames.
   */
  it('does not adopt a restarted snapshot above the anchor floor answering a pre-reset ask', () => {
    const connection = drivable();
    const page = watch(connection);
    // The subscribe ask is in flight: the seat is asking.
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
    });
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'restarted' } },
        { epoch: 'occ', seq: 10 },
      ),
    );
    expect(page.read().wire, 'the pre-reset answer was adopted as a record').toBeNull();
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));
    expect(connection.ranges, 'the successor above the anchor opened a hole').toEqual([]);
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('eleven', 'u11') } }, 11));
    expect(connection.ranges, 'the dropped answer hid the hole above the anchor').toEqual([
      { slot: ORCHESTRATOR, epoch: 'occ', from: 7, to: 10 },
    ]);
    page.stop();
  });

  /**
   * **A dropped pre-reset answer still hands over its read-only slices and
   * serves a wanted read.** The record stays on the anchor's count, while the
   * answer's read-only slices are absorbed (an ordinary answer installs no
   * diff) and a read latched while the ask was in flight goes out once the
   * answer is dropped.
   */
  it('absorbs read-only slices and serves a wanted read when a pre-reset answer is dropped', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'before' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    paint();
    // A read goes out, then a continuing same-epoch anchor at 6 resets the
    // run under it: the in-flight ask predates the anchor.
    rereadSeat(connection, ORCHESTRATOR);
    const sent = connection.refreshes.length;
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
    });
    // A read wanted while the ask is still in flight latches, not launches.
    rereadSeat(connection, ORCHESTRATOR);
    expect(connection.refreshes, 'precondition: the wanted read latched').toHaveLength(sent);
    // The pre-reset answer carries read-only slices and a later seq.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: { turns: [], compaction_count: 0 },
          work: { branch: 'restarted' },
          diff: { truncated: true },
          reviews: { threads: { outcome: 'read', value: [] } },
          tree_reviews: { threads: { outcome: 'read', value: [] } },
          resume_sessions: ['a-session'],
        },
        { epoch: 'occ', seq: 10 },
      ),
    );
    paint();
    const held = page.read().wire;
    expect(held?.work.branch, 'the pre-reset answer was adopted').toBe('before');
    expect(held?.diff, 'an ordinary pre-reset answer installed a diff').toBeNull();
    expect(held?.reviews.threads.outcome, 'the reviews slice was not absorbed').toBe('read');
    expect(held?.tree_reviews.threads.outcome, 'the tree reviews slice was not absorbed').toBe(
      'read',
    );
    expect(held?.resume_sessions, 'the resume list was not absorbed').toEqual(['a-session']);
    expect(connection.refreshes, 'the wanted read was not served after the drop').toHaveLength(
      sent + 1,
    );
    expect(connection.refreshes.at(-1), 'the wanted read was not sent').toEqual({
      review: false,
      ask: 'reread',
    });
    // The anchor's count did not move to the dropped answer's: the successor
    // at the anchor baseline applies.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));
    paint();
    expect(spoken(page), 'the dropped answer moved the count').toContain('six');
    page.stop();
  });

  /**
   * **A pre-reset answer after a numbered seal is not adopted.** The seal
   * resets the run at 1; an answer to the pre-seal ask carrying a higher
   * number than the old run must not skip the new run's first frames.
   */
  it('does not adopt a restarted snapshot above the seal count answering a pre-reset ask', () => {
    for (const name of ['connected', 'session_replaced'] as const) {
      const connection = drivable();
      const page = watch(connection);
      // The subscribe ask is in flight: the seat is asking.
      page.land(frameOf({ [name]: Object.values(occupant('occ'))[0] }, 1));
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'restarted' } },
          { epoch: 'occ', seq: 10 },
        ),
      );
      expect(page.read().wire, `${name}: the pre-reset answer was adopted`).toBeNull();
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
      expect(connection.ranges, `${name}: the new run's first frame opened a hole`).toEqual([]);
      page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('ten', 'u10') } }, 10));
      expect(connection.ranges, `${name}: the pre-reset answer hid the new run's hole`).toEqual([
        { slot: ORCHESTRATOR, epoch: 'occ', from: 2, to: 9 },
      ]);
      page.stop();
    }
  });

  /**
   * **A numbered seal marks an ask already in flight as pre-reset.** The
   * same-epoch answer to that ask was encoded for the run the seal ended,
   * so it is not adopted fresh over the restarted run.
   */
  it('a numbered seal refuses a restarted answer to an ask already in flight', () => {
    for (const name of ['connected', 'session_replaced'] as const) {
      const connection = drivable();
      const page = watch(connection);
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'before' } },
          { epoch: 'occ', seq: 1 },
        ),
      );
      paint();
      // A read goes out, then the seal restarts the run under it.
      rereadSeat(connection, ORCHESTRATOR);
      page.land(frameOf({ [name]: Object.values(occupant('occ'))[0] }, 2));
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'restarted' } },
          { epoch: 'occ', seq: 1 },
        ),
      );
      paint();
      expect(page.read().wire?.work.branch, `${name}: the pre-reset answer was adopted`).toBe(
        'before',
      );
      page.stop();
    }
  });

  /**
   * **A desktop shell's replacement answer is not pre-reset.** The shell
   * answers a replacement itself and forwards it with `replacement`
   * provenance and `fresh: true`; a page read ask in flight when the
   * numbered seal landed does not make that answer the page ask's pre-reset
   * answer, so the replacement snapshot is adopted fresh instead of leaving
   * the seat stale on its old occupant.
   */
  it('adopts a desktop shell replacement snapshot after a numbered seal with a read ask in flight', () => {
    const connection = drivable(false, false, true);
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'before' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    paint();
    // A page read ask is in flight when the numbered seal lands.
    rereadSeat(connection, ORCHESTRATOR);
    const sent = connection.refreshes.length;
    page.land(frameOf(occupant('B'), 2));
    // The shell answers the replacement itself: no second page read goes out.
    expect(connection.refreshes, 'the shell path sent its own replacement read').toHaveLength(sent);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'after' } },
        { epoch: 'B', seq: 3 },
        { provenance: { kind: 'replacement', fresh: true, occupant: 'B' } },
      ),
    );
    paint();
    expect(page.read().wire?.header.session_id, 'the replacement record did not land').toBe('B');
    expect(page.read().wire?.work.branch, 'the shell replacement was dropped as pre-reset').toBe(
      'after',
    );
    // The snapshot's count and baseline moved: the successor at 3 applies with
    // no phantom hole.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    paint();
    expect(spoken(page), 'the replacement snapshot count did not move').toEqual(['three']);
    expect(connection.ranges, 'the dropped replacement opened a phantom ask').toEqual([]);
    page.stop();
  });

  /**
   * **An ask-ending refusal ends the pre-reset mark.** The anchor reset the
   * run past the subscribe ask; the refusal's lost event drops its mark, so
   * a later answer on the current generation is judged normally and admitted
   * fresh rather than treated as predating a reset.
   */
  it('a refusal ends the pre-reset ask so a later restarted answer is admitted', () => {
    const connection = drivable();
    const page = watch(connection);
    // The subscribe ask is in flight when the anchor resets the run.
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
    });
    // The refusal ends that ask without an answer.
    refuseSeat(connection);
    expect(page.read().refused, 'precondition: the refusal was published').toBe(NO_SESSION);
    connection.ready();
    // A same-epoch answer is admitted fresh: the dropped pre-reset mark did
    // not survive the refusal.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'restarted' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the restarted answer was refused as pre-reset').toBe(
      'restarted',
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('new first', 'n1') } }, 1));
    paint();
    expect(spoken(page), 'the restarted run dropped its first frame').toEqual(['new first']);
    page.stop();
  });

  it('a numbered seal then a restarted snapshot adopts the restarted run', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'before' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    for (let at = 1; at <= 5; at += 1) {
      page.land(
        frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke(`line ${at}`, `u${at}`) } }, at),
      );
    }
    paint();
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
    });
    page.land(frameOf(occupant('occ'), 6));
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'restarted' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the restarted answer was not adopted').toBe('restarted');
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('new first', 'n1') } }, 1));
    paint();
    expect(spoken(page), 'the restarted run dropped its first frame').toEqual(['new first']);
    expect(connection.ranges, 'the restarted run opened a range ask').toEqual([]);
    page.stop();
  });

  it('a seq-less parked seal lets a restarted snapshot below the anchor adopt', () => {
    const connection = drivable(false, false, true);
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'before' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
    });
    // A frame after the anchor moves the stream past the anchor baseline.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));
    // The shell stripped the parked seal's number; it folded the reset.
    page.land(updateOf(occupant('occ')));
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'restarted' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    paint();
    expect(
      page.read().wire?.work.branch,
      'the restarted answer behind the anchor was dropped',
    ).toBe('restarted');
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('new first', 'n1') } }, 1));
    paint();
    expect(spoken(page), 'the restarted run dropped its first frame').toContain('new first');
    expect(connection.ranges, 'the restarted run opened a range ask').toEqual([]);
    page.stop();
  });

  /**
   * **A fresh adoption re-baselines the stale-answer guard.** After the
   * seq-less parked seal and its snapshot land, the next ask's mark records
   * the adopted `seen` baseline, so frames moving the restored run read as
   * movement: a second outrun answer is stale and dropped rather than
   * rewinding the record.
   */
  it('adopting a seq-less seal restarted snapshot re-baselines the stale-answer guard', () => {
    const connection = drivable(false, false, true);
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'before' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    for (let at = 1; at <= 5; at += 1) {
      page.land(
        frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke(`line ${at}`, `u${at}`) } }, at),
      );
    }
    paint();
    // A read at the drawn count records its mark with seen at 5; the
    // restarting answer resets seen to 0, and the read after it records its
    // mark there, so the restarted frames read as movement.
    rereadSeat(connection, ORCHESTRATOR);
    page.land(updateOf(occupant('occ')));
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'restarted' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the restarted answer was not adopted').toBe('restarted');
    // A read goes out before the restarted run's frames move the record.
    rereadSeat(connection, ORCHESTRATOR);
    for (let at = 1; at <= 5; at += 1) {
      page.land(
        frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke(`new ${at}`, `n${at}`) } }, at),
      );
    }
    paint();
    expect(spoken(page), 'precondition: the restarted frames drew').toEqual([
      'new 1',
      'new 2',
      'new 3',
      'new 4',
      'new 5',
    ]);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'stale-restart' } },
        { epoch: 'occ', seq: 3 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the outrun restarted snapshot rewound the seat').toBe(
      'restarted',
    );
    expect(spoken(page), 'the outrun restarted snapshot replaced the conversation').toEqual([
      'new 1',
      'new 2',
      'new 3',
      'new 4',
      'new 5',
    ]);
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('new 6', 'n6') } }, 6));
    paint();
    expect(spoken(page), 'the successor did not apply cleanly').toEqual([
      'new 1',
      'new 2',
      'new 3',
      'new 4',
      'new 5',
      'new 6',
    ]);
    expect(connection.ranges, 'the outrun restarted snapshot opened a phantom ask').toEqual([]);
    page.stop();
  });

  /**
   * **A fresh adoption behind an anchor re-baselines the guard off the anchor.**
   * The anchor resets the run at 6; the answer at 1 adopts through the restart
   * reset to seen 0, and the read after it records its mark there, so frames
   * 1..5 read as movement rather than a stale answer matching the old baseline.
   */
  it('a fresh restarted adoption re-baselines the stale-answer guard against the anchor', () => {
    const connection = drivable(false, false, true);
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'before' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    for (let at = 1; at <= 5; at += 1) {
      page.land(
        frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke(`line ${at}`, `u${at}`) } }, at),
      );
    }
    paint();
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
    });
    page.land(updateOf(occupant('occ')));
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'restarted' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the restarted answer was not adopted').toBe('restarted');
    // A read goes out before the restarted run's frames move the record.
    rereadSeat(connection, ORCHESTRATOR);
    for (let at = 1; at <= 5; at += 1) {
      page.land(
        frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke(`new ${at}`, `n${at}`) } }, at),
      );
    }
    paint();
    expect(spoken(page), 'precondition: the restarted frames drew').toEqual([
      'new 1',
      'new 2',
      'new 3',
      'new 4',
      'new 5',
    ]);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'stale-restart' } },
        { epoch: 'occ', seq: 3 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the stale restarted snapshot rewound the seat').toBe(
      'restarted',
    );
    expect(spoken(page), 'the stale restarted snapshot replaced the conversation').toEqual([
      'new 1',
      'new 2',
      'new 3',
      'new 4',
      'new 5',
    ]);
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('new 6', 'n6') } }, 6));
    paint();
    expect(spoken(page), 'the successor did not apply cleanly').toEqual([
      'new 1',
      'new 2',
      'new 3',
      'new 4',
      'new 5',
      'new 6',
    ]);
    expect(connection.ranges, 'the stale restarted snapshot opened a phantom ask').toEqual([]);
    page.stop();
  });

  /**
   * **An ordinary snapshot adoption does not make a later outrun answer
   * fresh.** A tracked answer the frames have outrun is stale whatever an
   * earlier adoption did.
   */
  it('an ordinary snapshot adoption does not admit a later outrun answer', () => {
    const connection = drivable(false, false, true);
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'start' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'adopted' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the ordinary snapshot was not adopted').toBe('adopted');
    rereadSeat(connection, ORCHESTRATOR);
    for (let at = 1; at <= 5; at += 1) {
      page.land(
        frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke(`line ${at}`, `u${at}`) } }, at),
      );
    }
    paint();
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'stale-restart' } },
        { epoch: 'occ', seq: 3 },
      ),
    );
    paint();
    expect(
      page.read().wire?.work.branch,
      'the lingering restart witness adopted an outrun snapshot',
    ).toBe('adopted');
    expect(connection.ranges, 'the outrun restarted snapshot opened a phantom ask').toEqual([]);
    page.stop();
  });

  it('an epoch-changing restarted snapshot stays fresh after frames were delivered', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'A' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('a1', 'ua1') } }, 1));
    paint();
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'A', seq: 6 }] });
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('a6', 'ua6') } }, 6));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('a7', 'ua7') } }, 7));
    paint();

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'B' } },
        { epoch: 'B', seq: 1 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the new epoch answer was dropped').toBe('B');
    expect(page.read().wire?.header.session_id).toBe('B');
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('b1', 'ub1') } }, 1));
    paint();
    expect(spoken(page), 'the new epoch dropped its first frame').toEqual(['b1']);
    expect(connection.ranges, 'the new epoch opened a phantom ask').toEqual([]);
    page.stop();
  });

  it('a handoff snapshot stays fresh after frames were delivered', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'before' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    paint();
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
    });
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('seven', 'u7') } }, 7));
    paint();

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'handoff' } },
        { epoch: 'occ', seq: 1 },
        { provenance: { kind: 'handoff' } },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the handoff answer was dropped').toBe('handoff');
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('new first', 'n1') } }, 1));
    paint();
    expect(spoken(page), 'the handoff run dropped its first frame').toEqual(['new first']);
    expect(connection.ranges, 'the handoff answer opened a phantom ask').toEqual([]);
    page.stop();
  });

  /**
   * **A handoff snapshot ends the pending wait.** It is the shell's own
   * folded record, so the seat is no longer asking and a later read goes out
   * rather than latching behind an ask that is no longer coming. The ask it
   * supplanted keeps its older-generation mark: its late answer is not
   * adopted and does not rewind the seat.
   */
  it('a handoff snapshot ends the pending wait and marks its late answer pre-reset', () => {
    const connection = drivable();
    const page = watch(connection);
    // The subscribe ask is in flight when the shell's handoff lands.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'catch-up' } },
        { epoch: 'occ', seq: 5 },
        { provenance: { kind: 'handoff' } },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the handoff catch-up was not adopted').toBe('catch-up');
    // The pending ask's real answer carries a lower count for the run the handoff replaced.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'restarted' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the pre-reset restarted answer rewound the seat').toBe(
      'catch-up',
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('five', 'u5') } }, 5));
    paint();
    expect(spoken(page), 'the catch-up successor did not apply after the dropped answer').toEqual([
      'five',
    ]);
    expect(connection.ranges, 'the dropped answer rewound the count into a phantom ask').toEqual(
      [],
    );
    page.stop();

    // The catch-up cleared `asking`, so a read wanted after it goes out
    // instead of latching behind an answer that will never come.
    const next = drivable();
    const fresh = watch(next);
    fresh.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'catch-up' } },
        { epoch: 'occ', seq: 5 },
        { provenance: { kind: 'handoff' } },
      ),
    );
    paint();
    const sent = next.refreshes.length;
    rereadSeat(next, ORCHESTRATOR);
    expect(
      next.refreshes,
      'the handoff catch-up left the seat asking so the read latched',
    ).toHaveLength(sent + 1);
    fresh.stop();
  });

  /**
   * **A stale wire freezes record-backed updates by variant, not by number.**
   * The fresh record rebuilds `connection_failed`'s ending and every other
   * record-backed variant whatever envelope number it carried, while
   * non-record-backed page-only moments are held and replayed onto it - rule
   * 25: nothing the record does not rebuild is dropped.
   */
  it('freezes record-backed updates by variant and replays page-only moments across a stale record', () => {
    const connection = drivable();
    git.show(ORCHESTRATOR);
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'a', messages: [spoke('old row', 'ua')] }],
            compaction_count: 0,
          },
          work: { branch: 'old' },
        },
        { epoch: 'A', seq: 1 },
      ),
    );
    paint();
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }],
    });

    // Record-backed frames are frozen regardless of their number: numbered
    // chat, unnumbered work_changed, the forged delivery-turn row and the
    // connection_failed ending the fresh record carries.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('stale row', 'us') } }, 5));
    page.land(
      updateOf({
        work_changed: {
          key: ORCHESTRATOR,
          work: { branch: 'stale-work', changed: 0, gate: 'in_repo' },
          git: {},
          pr: null,
          closes: [],
        },
      }),
    );
    page.land(
      frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('forged row', 'uf') } }, null, 0),
    );
    page.land(
      updateOf({ connection_failed: { key: ORCHESTRATOR, message: 'the process exited' } }),
    );
    // Non-record-backed moments: a numbered page-only failure and an
    // unnumbered one replay onto the fresh record.
    page.land(
      frameOf(
        {
          mcp_operation_error: {
            key: ORCHESTRATOR,
            error: { server_name: 'github', operation: 'mcp_status', message: 'first' },
          },
        },
        5,
      ),
    );
    page.land(
      updateOf({
        mcp_operation_error: {
          key: ORCHESTRATOR,
          error: { server_name: 'github', operation: 'mcp_status', message: 'timed out' },
        },
      }),
    );
    paint();
    // Nothing touched the old occupant's record while stale.
    expect(page.read().wire?.work.branch, 'a moment touched the stale record').toBe('old');
    expect(page.read().wire?.queue_ended, 'a moment touched the stale record').toBeNull();
    expect(page.read().wire?.mcp_operation_error).toBeNull();
    expect(spoken(page), 'a stale frame drew onto the old record').toEqual(['old row']);

    const ending = {
      text: 'queued words',
      state: 'not_sent',
      reason: 'the session ended before this prompt ran',
      source: 'you',
    };
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          state: { scan_cwd: '/tmp', queue_ended: ending },
          conversation: {
            turns: [{ key: 'b', messages: [spoke('fresh row', 'ub')] }],
            compaction_count: 0,
          },
          work: { branch: 'new' },
        },
        { epoch: 'B', seq: 5 },
      ),
    );
    paint();
    expect(page.read().wire?.header.session_id, 'the fresh record did not land').toBe('B');
    expect(page.read().wire?.work.branch, 'an unnumbered record-backed frame replayed').toBe('new');
    expect(page.read().wire?.queue_ended, 'the fresh record carries its own ending').toEqual(
      ending,
    );
    expect(page.read().wire?.mcp_operation_error, 'the held mcp failure did not replay').toEqual({
      server_name: 'github',
      operation: 'mcp_status',
      message: 'timed out',
    });
    expect(spoken(page), 'the forged row was replayed or the stale row drawn').toEqual([
      'fresh row',
    ]);
    expect(connection.ranges, 'the stale window opened a range ask').toEqual([]);
    page.stop();
  });

  it('replays numbered and unnumbered non-record-backed moments from a stale window', () => {
    for (const numbered of [true, false]) {
      const connection = drivable();
      const page = watch(connection);
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
          { epoch: 'A', seq: 1 },
        ),
      );
      page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });
      const message = numbered ? 'numbered failure' : 'unnumbered failure';
      const failure: SessionUpdate = {
        mcp_operation_error: {
          key: ORCHESTRATOR,
          error: { server_name: 'github', operation: 'mcp_status', message },
        },
      };
      page.land(numbered ? frameOf(failure, 5) : updateOf(failure));
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'new' } },
          { epoch: 'B', seq: 5 },
        ),
      );
      paint();
      expect(
        page.read().wire?.mcp_operation_error,
        `${numbered ? 'numbered' : 'unnumbered'} moment did not replay`,
      ).toEqual({ server_name: 'github', operation: 'mcp_status', message });
      page.stop();
    }
  });

  /**
   * **Record-ignored variants do not occupy the held-moment cap.** They are
   * skipped unconditionally while stale - other listeners on the connection
   * receive frames from the connection fanout independently - so a burst of
   * them cannot fill the cap or evict a non-record-backed moment.
   */
  it('skips record-ignored variants while stale without filling the moment cap', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });

    page.land(
      updateOf({
        mcp_operation_error: {
          key: ORCHESTRATOR,
          error: { server_name: 'github', operation: 'mcp_status', message: 'kept' },
        },
      }),
    );
    const ignored: SessionUpdate[] = [
      { notice: { key: ORCHESTRATOR } },
      { tasks_changed: { key: ORCHESTRATOR } },
      { releasing: { key: ORCHESTRATOR } },
    ];
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    for (let at = 0; at < 300; at += 1) {
      const update = ignored[at % ignored.length];
      if (update !== undefined) page.land(updateOf(update));
    }
    expect(
      warn.mock.calls.filter((call) => String(call[0]).includes('held moment')),
      'an ignored variant was held and reported past the cap',
    ).toEqual([]);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'new' } },
        { epoch: 'B', seq: 5 },
      ),
    );
    paint();
    expect(page.read().wire?.header.session_id, 'the fresh record did not land').toBe('B');
    expect(page.read().wire?.work.branch).toBe('new');
    expect(
      page.read().wire?.mcp_operation_error,
      'an ignored variant evicted the held failure past the cap',
    ).toEqual({ server_name: 'github', operation: 'mcp_status', message: 'kept' });
    expect(
      warn.mock.calls.filter((call) => String(call[0]).includes('stale seat')),
      'an overflow report was emitted for ignored variants',
    ).toEqual([]);
    warn.mockRestore();
    page.stop();
  });

  /**
   * **A held-cap overflow is reported once per kind per episode, with the
   * seat identity.** A long stale window must not flood the console frame
   * by frame, and a fresh record starts a new episode that reports again.
   */
  it('reports each held-cap overflow once per stale episode with the seat identity', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});

    const overflow = (prefix: string): void => {
      for (let at = 0; at < 300; at += 1) {
        page.land(
          updateOf({
            mcp_operation_error: {
              key: ORCHESTRATOR,
              error: { server_name: 'github', operation: 'mcp_status', message: `${prefix} ${at}` },
            },
          }),
        );
      }
      // Ten distinct lifecycles past the four-take cap force repeated
      // evictions, so the single report has to be the latch itself.
      for (let generation = 1; generation <= 10; generation += 1) {
        page.land(updateOf({ dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation } }));
        page.land(
          updateOf({
            dictate_ended: {
              key: ORCHESTRATOR,
              outcome: { landed: { text: `${prefix} take ${generation}`, truncated: false } },
              generation,
              surface: 'review',
            },
          }),
        );
      }
    };
    const momentWarns = () =>
      warn.mock.calls.filter((call) => String(call[0]).includes('held moments past the cap'));
    const takeWarns = () =>
      warn.mock.calls.filter((call) => String(call[0]).includes('held takes past the cap'));

    overflow('first');
    expect(momentWarns(), 'the moments cap reported more than once in one episode').toHaveLength(1);
    expect(takeWarns(), 'the takes cap reported more than once in one episode').toHaveLength(1);
    expect(momentWarns()[0]?.[0]).toBe(
      'forge client: a stale seat dropped held moments past the cap',
    );
    expect(momentWarns()[0]?.[1]).toEqual({ slot: ORCHESTRATOR, cap: 256 });
    expect(takeWarns()[0]?.[0]).toBe('forge client: a stale seat dropped held takes past the cap');
    expect(takeWarns()[0]?.[1]).toEqual({ slot: ORCHESTRATOR, cap: 4 });

    // The fresh record lands and resets the episode; a second stale episode
    // reports each overflow again.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'new' } },
        { epoch: 'B', seq: 5 },
      ),
    );
    paint();
    expect(page.read().wire?.header.session_id, 'the fresh record did not land').toBe('B');
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'C', seq: 5 }],
    });
    overflow('second');
    expect(
      momentWarns(),
      'the second stale episode did not report the moments overflow again',
    ).toHaveLength(2);
    expect(
      takeWarns(),
      'the second stale episode did not report the takes overflow again',
    ).toHaveLength(2);
    warn.mockRestore();
    page.stop();
  });

  /**
   * **A frozen `connection_failed` never clears the fresh record's queue.**
   * The shell's catch-up record rebuilds the ending itself; replaying the
   * frame onto a fresh record with a non-empty queue would wipe its rows and
   * invent an ending from them.
   */
  it('keeps the fresh record queue when connection_failed arrives while stale', () => {
    for (const numbered of [true, false]) {
      const connection = drivable();
      const page = watch(connection);
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
          { epoch: 'A', seq: 1 },
        ),
      );
      page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });
      const update: SessionUpdate = {
        connection_failed: { key: ORCHESTRATOR, message: 'the process exited' },
      };
      page.land(numbered ? frameOf(update, 5) : updateOf(update));
      const queued = [
        { uuid: 'q1', source: 'you', text: 'queued one' },
        { uuid: 'q2', source: 'cron', text: 'queued two' },
      ];
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          {
            state: { scan_cwd: '/tmp', queue: queued, queue_ended: null },
            conversation: { turns: [], compaction_count: 0 },
            work: { branch: 'new' },
          },
          { epoch: 'B', seq: 5 },
        ),
      );
      paint();
      expect(
        page.read().wire?.header.session_id,
        `${numbered ? 'numbered' : 'unnumbered'} fresh record did not land`,
      ).toBe('B');
      expect(
        page.read().wire?.queue,
        `${numbered ? 'numbered' : 'unnumbered'} connection_failed wiped the fresh queue`,
      ).toEqual(queued);
      expect(
        page.read().wire?.queue_ended,
        `${numbered ? 'numbered' : 'unnumbered'} connection_failed invented an ending`,
      ).toBeNull();
      page.stop();
    }
  });

  it('freezes seq-less record-backed frames instead of replaying them', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'a', messages: [spoke('old row', 'ua')] }],
            compaction_count: 0,
          },
          work: { branch: 'old' },
        },
        { epoch: 'A', seq: 1 },
      ),
    );
    paint();
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });
    // Neither a seq-less record-backed update nor a forged delivery row may
    // replay over the fresh record that already carries them.
    page.land(
      updateOf({
        work_changed: {
          key: ORCHESTRATOR,
          work: { branch: 'stale-work', changed: 0, gate: 'in_repo' },
          git: {},
          pr: null,
          closes: [],
        },
      }),
    );
    page.land(
      frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('forged row', 'uf') } }, null, 0),
    );
    paint();
    expect(page.read().wire?.work.branch, 'a stale frame touched the old record').toBe('old');
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: {
            turns: [{ key: 'b', messages: [spoke('fresh row', 'ub')] }],
            compaction_count: 0,
          },
          work: { branch: 'new' },
        },
        { epoch: 'B', seq: 5 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'a seq-less record-backed frame replayed').toBe('new');
    expect(spoken(page), 'a forged row was replayed').toEqual(['fresh row']);
    page.stop();
  });

  it('updates the strip from a numbered repository event frozen while stale', () => {
    for (const event of [
      {
        msg: {
          type: 'system',
          subtype: 'vcs_state_changed',
          kind: 'commit',
          branch: 'main',
          uuid: 'v1',
        },
        line: 'committed on main',
      },
      {
        msg: {
          type: 'system',
          subtype: 'code_change_published',
          provider: 'github',
          identifier: '42',
          action: 'ready',
          repo: 'forge',
          uuid: 'v2',
        },
        line: 'PR #42 marked ready in forge',
      },
    ]) {
      const connection = drivable();
      git.show(ORCHESTRATOR);
      const page = watch(connection);
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
          { epoch: 'A', seq: 1 },
        ),
      );
      paint();
      page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });
      const note = vi.spyOn(git, 'note');
      const frozen = frameOf({ chat_appended: { key: ORCHESTRATOR, msg: event.msg } }, 5);
      page.land(frozen);
      expect(git.noteNow()?.line, 'the frozen repository event missed the strip').toBe(event.line);
      expect(note, 'the repository event was noted more than once').toHaveBeenCalledTimes(1);
      // A duplicate numbered answer for the same range does not note again.
      page.land(frozen);
      expect(note, 'a duplicate numbered event was noted again').toHaveBeenCalledTimes(1);
      // A later distinct numbered event still notes.
      const push: SessionUpdate = {
        chat_appended: {
          key: ORCHESTRATOR,
          msg: {
            type: 'system',
            subtype: 'vcs_state_changed',
            kind: 'push',
            branch: 'main',
            uuid: 'v3',
          },
        },
      };
      page.land(frameOf(push, 6));
      expect(note, 'a later distinct numbered event was not noted').toHaveBeenCalledTimes(2);
      expect(git.noteNow()?.line, 'the later event did not reach the strip').toBe('pushed main');
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'new' } },
          { epoch: 'B', seq: 5 },
        ),
      );
      paint();
      expect(
        note,
        'replaying the fresh record noted the repository event again',
      ).toHaveBeenCalledTimes(2);
      // The catch-up snapshot sits below the events already noted while
      // stale; repairs for those numbers must not note them again.
      page.land(
        repairOf(ORCHESTRATOR, [
          { seq: 5, update: { chat_appended: { key: ORCHESTRATOR, msg: event.msg } } },
          { seq: 6, update: push },
        ]),
      );
      expect(
        note,
        'a repair for an event already noted while stale noted it again',
      ).toHaveBeenCalledTimes(2);
      expect(git.noteNow()?.line, 'the earlier repair overwrote the newer event').toBe(
        'pushed main',
      );
      expect(connection.ranges, 'the repairs opened a range ask').toEqual([]);
      note.mockRestore();
      page.stop();
    }
  });

  it('notes an unnumbered frozen repository event while the wire is stale', () => {
    for (const explicitNull of [false, true]) {
      const connection = drivable();
      git.show(ORCHESTRATOR);
      const page = watch(connection);
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
          { epoch: 'A', seq: 1 },
        ),
      );
      paint();
      page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });
      const note = vi.spyOn(git, 'note');
      const update: SessionUpdate = {
        chat_appended: {
          key: ORCHESTRATOR,
          msg: {
            type: 'system',
            subtype: 'vcs_state_changed',
            kind: 'commit',
            branch: 'main',
            uuid: 'v1',
          },
        },
      };
      page.land(explicitNull ? frameOf(update, null) : updateOf(update));
      expect(git.noteNow()?.line, 'the unnumbered frozen event missed the strip').toBe(
        'committed on main',
      );
      expect(note, 'the unnumbered frozen event was not noted once').toHaveBeenCalledTimes(1);
      note.mockRestore();
      page.stop();
    }
  });

  it('skips a duplicate numbered repository event inside a noted span', () => {
    const connection = drivable();
    git.show(ORCHESTRATOR);
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    paint();
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });
    const note = vi.spyOn(git, 'note');
    const commit: SessionUpdate = {
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'system',
          subtype: 'vcs_state_changed',
          kind: 'commit',
          branch: 'main',
          uuid: 'v1',
        },
      },
    };
    // seq 5 with span 2 covers 5 and 6, recording the span.
    page.land(frameOf(commit, 5, 2));
    expect(note, 'the spanned frozen event was not noted').toHaveBeenCalledTimes(1);
    expect(git.noteNow()?.line, 'the spanned event did not reach the strip').toBe(
      'committed on main',
    );
    // A following seq 6 duplicate of the same range is skipped.
    page.land(frameOf(commit, 6));
    expect(note, 'a duplicate inside the spanned range was noted again').toHaveBeenCalledTimes(1);
    // A seq 7 event is past the noted span and notes.
    const push: SessionUpdate = {
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'system',
          subtype: 'vcs_state_changed',
          kind: 'push',
          branch: 'main',
          uuid: 'v2',
        },
      },
    };
    page.land(frameOf(push, 7));
    expect(note, 'the event past the noted span was not noted').toHaveBeenCalledTimes(2);
    expect(git.noteNow()?.line, 'the event past the noted span did not reach the strip').toBe(
      'pushed main',
    );
    note.mockRestore();
    page.stop();
  });

  /**
   * **An ordinary numbered chat row does not suppress a repository event.**
   * Only repository events join the noted spans; a frozen ordinary row at a
   * higher number must not swallow a lower-numbered event that was never
   * noted.
   */
  it('an ordinary numbered chat row does not suppress a lower repository event', () => {
    const connection = drivable();
    git.show(ORCHESTRATOR);
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    paint();
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });
    const note = vi.spyOn(git, 'note');
    // A frozen ordinary chat row at a higher number: no repository note.
    page.land(
      frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('ordinary row', 'u7') } }, 7),
    );
    expect(note, 'an ordinary chat row noted the strip').not.toHaveBeenCalled();
    // The snapshot for the same epoch lands at the anchor's reset baseline.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'new' } },
        { epoch: 'B', seq: 5 },
      ),
    );
    paint();
    const commit: SessionUpdate = {
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'system',
          subtype: 'vcs_state_changed',
          kind: 'commit',
          branch: 'main',
          uuid: 'v1',
        },
      },
    };
    // The repair fills the hole with a repository event at the lower number.
    page.land(
      repairOf(ORCHESTRATOR, [
        {
          seq: 5,
          update: { chat_appended: { key: ORCHESTRATOR, msg: spoke('row five', 'u5') } },
        },
        { seq: 6, update: commit },
      ]),
    );
    expect(
      note,
      'the lower repository event was suppressed by the ordinary row',
    ).toHaveBeenCalledTimes(1);
    expect(git.noteNow()?.line, 'the repaired repository event missed the strip').toBe(
      'committed on main',
    );
    note.mockRestore();
    page.stop();
  });

  /**
   * **An ordinary numbered chat row with a span records no noted span.**
   * Only repository events join `notedRepoEvents`, so an ordinary row
   * spanning 5..6 must not suppress a repository event at seq 6 delivered
   * after it.
   */
  it('an ordinary numbered chat row with a span does not suppress a repository event', () => {
    const connection = drivable();
    git.show(ORCHESTRATOR);
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });
    const note = vi.spyOn(git, 'note');
    // An ordinary numbered chat row spanning 5..6 notes nothing.
    page.land(
      frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('ordinary', 'u5') } }, 5, 2),
    );
    expect(note, 'an ordinary spanned chat row noted the strip').not.toHaveBeenCalled();
    // A repository event at seq 6 inside that span still reaches the strip.
    const commit: SessionUpdate = {
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'system',
          subtype: 'vcs_state_changed',
          kind: 'commit',
          branch: 'main',
          uuid: 'v1',
        },
      },
    };
    page.land(frameOf(commit, 6));
    expect(
      note,
      'the repository event inside an ordinary span was suppressed',
    ).toHaveBeenCalledTimes(1);
    expect(git.noteNow()?.line, 'the repository event did not reach the strip').toBe(
      'committed on main',
    );
    note.mockRestore();
    page.stop();
  });

  /**
   * **A lower-numbered repository event notes after higher frames drew.** A
   * hold-cap release draws frames past their numbers unordered; the later
   * repair for the hole is not suppressed by the higher numbers already
   * noted.
   */
  it('notes a lower repository event repaired after higher frames drew', () => {
    const connection = drivable();
    git.show(ORCHESTRATOR);
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    const repairEvent: SessionUpdate = {
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'system',
          subtype: 'vcs_state_changed',
          kind: 'push',
          branch: 'main',
          uuid: 'v2',
        },
      },
    };
    // Two ahead opens the hole [2,2]; the frame waits above it.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    const note = vi.spyOn(git, 'note');
    // Enough frames above the hole to trip the hold cap, one a repository
    // event at a higher number.
    for (let at = 4; at <= 4 + 300; at += 1) {
      const update: SessionUpdate =
        at === 10
          ? {
              chat_appended: {
                key: ORCHESTRATOR,
                msg: {
                  type: 'system',
                  subtype: 'vcs_state_changed',
                  kind: 'commit',
                  branch: 'main',
                  uuid: 'v1',
                },
              },
            }
          : { chat_appended: { key: ORCHESTRATOR, msg: spoke(`row ${at}`, `u${at}`) } };
      page.land(frameOf(update, at));
    }
    paint();
    expect(note, 'the higher repository event did not note').toHaveBeenCalledTimes(1);
    page.land(repairOf(ORCHESTRATOR, [{ seq: 2, update: repairEvent }]));
    paint();
    expect(note, 'the lower repaired repository event was suppressed').toHaveBeenCalledTimes(2);
    expect(git.noteNow()?.line, 'the repaired event did not reach the strip').toBe('pushed main');
    note.mockRestore();
    page.stop();
  });

  /**
   * **A continuing run keeps its noted repository events.** A non-restart
   * snapshot - an ordinary adoption or a stale catch-up - does not reset the
   * run, so a repository event overlapping one already noted is skipped.
   */
  it('keeps noted repository events across non-restart snapshots', () => {
    const commit: SessionUpdate = {
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'system',
          subtype: 'vcs_state_changed',
          kind: 'commit',
          branch: 'main',
          uuid: 'v1',
        },
      },
    };
    for (const step of ['ordinary adoption', 'stale catch_up'] as const) {
      const connection = drivable();
      git.show(ORCHESTRATOR);
      const page = watch(connection);
      page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 1 }));
      const note = vi.spyOn(git, 'note');
      // seq 1 with span 3 covers 1..3; the event is noted once.
      page.land(frameOf(commit, 1, 3));
      expect(note, `${step}: precondition: the spanned event noted`).toHaveBeenCalledTimes(1);
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: step } },
          { epoch: 'occ', seq: 4 },
          step === 'stale catch_up' ? { provenance: { kind: 'catch_up', fresh: false } } : {},
        ),
      );
      paint();
      // A numbered event whose span overlaps 1..3 is a duplicate.
      page.land(frameOf(commit, 3, 2));
      expect(note, `${step}: the overlapping event noted again`).toHaveBeenCalledTimes(1);
      note.mockRestore();
      page.stop();
    }
  });

  /**
   * **A handoff catch-up that rewinds the count is a run reset.** The run's
   * noted repository events belong to the run it replaced, so a repository
   * event in the restarted numbering notes again.
   */
  it('resets noted repository events when a handoff snapshot rewinds the count', () => {
    const connection = drivable();
    git.show(ORCHESTRATOR);
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 1 }));
    const note = vi.spyOn(git, 'note');
    const commit: SessionUpdate = {
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'system',
          subtype: 'vcs_state_changed',
          kind: 'commit',
          branch: 'main',
          uuid: 'v1',
        },
      },
    };
    // The first run notes a repository event across 1..7.
    page.land(frameOf(commit, 1, 7));
    expect(note, 'precondition: the first run event did not note').toHaveBeenCalledTimes(1);
    // The shell's handoff rewinds the count to the start of a new run.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'rewound' } },
        { epoch: 'occ', seq: 1 },
        { provenance: { kind: 'handoff' } },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the handoff rewind was not adopted').toBe('rewound');
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    const push: SessionUpdate = {
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'system',
          subtype: 'vcs_state_changed',
          kind: 'push',
          branch: 'main',
          uuid: 'v2',
        },
      },
    };
    page.land(frameOf(push, 2));
    expect(note, 'the restarted run repository event was suppressed').toHaveBeenCalledTimes(2);
    expect(git.noteNow()?.line, 'the restarted run event did not reach the strip').toBe(
      'pushed main',
    );
    note.mockRestore();
    page.stop();
  });

  /**
   * **An ordinary lowering snapshot is a run restart.** With no frame since
   * the ask, a same-epoch plain snapshot that lowers the count is the stream
   * restarting under the client: the old run's noted repository events and
   * held frames belong to the run it replaced.
   */
  it('resets noted repository events when an ordinary snapshot lowers the count', () => {
    const connection = drivable();
    git.show(ORCHESTRATOR);
    const page = watch(connection);
    const commit: SessionUpdate = {
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'system',
          subtype: 'vcs_state_changed',
          kind: 'commit',
          branch: 'main',
          uuid: 'v1',
        },
      },
    };
    const push: SessionUpdate = {
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'system',
          subtype: 'vcs_state_changed',
          kind: 'push',
          branch: 'main',
          uuid: 'v2',
        },
      },
    };
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 1 }));
    const note = vi.spyOn(git, 'note');
    // The old run reaches seq 5 and notes a repository event there.
    for (let at = 1; at <= 4; at += 1) {
      page.land(
        frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke(`row ${at}`, `u${at}`) } }, at),
      );
    }
    page.land(frameOf(commit, 5));
    expect(note, 'precondition: the old run event did not note').toHaveBeenCalledTimes(1);
    // A read goes out and its answer lowers the count to 2.
    rereadSeat(connection, ORCHESTRATOR);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'restarted' } },
        { epoch: 'occ', seq: 2 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the lowering snapshot was not adopted').toBe(
      'restarted',
    );
    // The new run reaches seq 5 and notes a repository event there again.
    for (let at = 2; at <= 4; at += 1) {
      page.land(
        frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke(`new ${at}`, `n${at}`) } }, at),
      );
    }
    page.land(frameOf(push, 5));
    expect(note, 'the new run event at the same number was suppressed').toHaveBeenCalledTimes(2);
    expect(git.noteNow()?.line, 'the new run event did not reach the strip').toBe('pushed main');
    note.mockRestore();
    page.stop();
  });

  /**
   * **Every run restart clears the noted repository events.** A repository
   * event in the new run at a number the old run already noted reaches the
   * strip again after a numbered seal, an epoch-changing or lowering anchor,
   * an epoch wipe, or a fresh restarted snapshot clears the list.
   */
  it('resets noted repository events on every run restart', () => {
    const event = (kind: string, uuid: string): SessionUpdate => ({
      chat_appended: {
        key: ORCHESTRATOR,
        msg: { type: 'system', subtype: 'vcs_state_changed', kind, branch: 'main', uuid },
      },
    });
    const steps = [
      'numbered seal',
      'epoch-changing anchor',
      'lowering anchor',
      'epoch wipe',
      'fresh restarted snapshot',
    ] as const;
    for (const step of steps) {
      const connection = drivable();
      git.show(ORCHESTRATOR);
      const page = watch(connection);
      const note = vi.spyOn(git, 'note');
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
          { epoch: 'A', seq: 1 },
        ),
      );
      // The old run notes a repository event at seq 1.
      page.land(frameOf(event('commit', 'v1'), 1));
      expect(note, `${step}: precondition: the old run event noted`).toHaveBeenCalledTimes(1);
      if (step === 'numbered seal') {
        page.land(frameOf(occupant('A'), 2));
      } else if (step === 'epoch-changing anchor') {
        page.land({
          kind: 'seat_anchors',
          seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 1 }],
        });
      } else if (step === 'lowering anchor') {
        page.land({
          kind: 'seat_anchors',
          seats: [{ slot: ORCHESTRATOR, session_id: 'A', seq: 1 }],
        });
      } else if (step === 'epoch wipe') {
        page.land(
          snapshotOf(
            ORCHESTRATOR,
            { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'new' } },
            { epoch: 'B', seq: 1 },
          ),
        );
      } else {
        // A read goes out so the restarted snapshot is fresh at the unchanged
        // frames count.
        rereadSeat(connection, ORCHESTRATOR);
        page.land(
          snapshotOf(
            ORCHESTRATOR,
            { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'new' } },
            { epoch: 'A', seq: 1 },
          ),
        );
      }
      paint();
      // The new run notes a repository event at the same seq 1 again.
      page.land(frameOf(event('push', 'v2'), 1));
      expect(note, `${step}: the new run event was suppressed`).toHaveBeenCalledTimes(2);
      expect(git.noteNow()?.line, `${step}: the new run event missed the strip`).toBe(
        'pushed main',
      );
      note.mockRestore();
      page.stop();
    }
  });

  /**
   * **The noted repository-event list is bounded to the newest spans.** Past
   * the cap the oldest span drops, so an ancient duplicate notes once more
   * while a recent duplicate is still skipped.
   */
  it('drops the oldest noted repository-event span past the cap', () => {
    const connection = drivable();
    git.show(ORCHESTRATOR);
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });
    const note = vi.spyOn(git, 'note');
    const commit = (uuid: string): SessionUpdate => ({
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'system',
          subtype: 'vcs_state_changed',
          kind: 'commit',
          branch: 'main',
          uuid,
        },
      },
    });
    // 260 distinct events at odd numbers: each span is separated by one
    // number, so coverRanges keeps 260 separate entries and the list drops
    // its oldest past the 256 cap.
    const events = 260;
    for (let at = 0; at < events; at += 1) {
      page.land(frameOf(commit(`v${at}`), at * 2 + 1));
    }
    expect(note, 'precondition: every distinct event was noted').toHaveBeenCalledTimes(events);
    // The oldest span (seq 1) dropped past the cap, so its event notes again.
    page.land(frameOf(commit('old-duplicate'), 1));
    expect(note, 'the dropped oldest span did not note again').toHaveBeenCalledTimes(events + 1);
    // The newest span (seq 519) is still held, so its duplicate is skipped.
    page.land(frameOf(commit('recent-duplicate'), events * 2 - 1));
    expect(note, 'the recent duplicate was noted again').toHaveBeenCalledTimes(events + 1);
    note.mockRestore();
    page.stop();
  });

  /**
   * **A hold-cap release records the repository events it draws.** A
   * numbered repository event drawn to the strip from the release notes once
   * per span, so a second event inside the same span is not noted again.
   */
  it('dedupes a numbered repository event drawn from a hold-cap release', () => {
    const connection = drivable();
    git.show(ORCHESTRATOR);
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    const note = vi.spyOn(git, 'note');
    const event = (kind: string, uuid: string): SessionUpdate => ({
      chat_appended: {
        key: ORCHESTRATOR,
        msg: { type: 'system', subtype: 'vcs_state_changed', kind, branch: 'main', uuid },
      },
    });
    // A jump past the drawn run opens hole [2,2]; the frame waits above it
    // and spans 3..5.
    page.land(frameOf(event('commit', 'v1'), 3, 3));
    expect(connection.ranges, 'precondition: the hole was asked for').toEqual([
      { slot: ORCHESTRATOR, epoch: null, from: 2, to: 2 },
    ]);
    // A second repository event inside the first's span, also held.
    page.land(frameOf(event('push', 'v2'), 4));
    // Enough frames above the hole to trip the hold cap: the release draws
    // them unordered, in number order.
    for (let at = 5; at <= 5 + 300; at += 1) {
      page.land(
        frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke(`row ${at}`, `u${at}`) } }, at),
      );
    }
    paint();
    expect(note, 'the spanned release event was not noted').toHaveBeenCalledTimes(1);
    expect(git.noteNow()?.line, 'the duplicate in the span reached the strip').toBe(
      'committed on main',
    );
    note.mockRestore();
    page.stop();
  });

  /**
   * **A closed-socket release records the repository events it draws.** The
   * fallback draws the held frames unordered; numbered repository events in
   * that release obey the same noted-span duplicate guard.
   */
  it('dedupes a numbered repository event drawn from a closed-socket release', () => {
    const connection = drivable();
    git.show(ORCHESTRATOR);
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    const note = vi.spyOn(git, 'note');
    const event = (kind: string, uuid: string): SessionUpdate => ({
      chat_appended: {
        key: ORCHESTRATOR,
        msg: { type: 'system', subtype: 'vcs_state_changed', kind, branch: 'main', uuid },
      },
    });
    // A jump past the drawn run opens hole [2,2]; the frame waits above it
    // and spans 3..5.
    page.land(frameOf(event('commit', 'v1'), 3, 3));
    expect(connection.ranges, 'precondition: the hole was asked for').toEqual([
      { slot: ORCHESTRATOR, epoch: null, from: 2, to: 2 },
    ]);
    // A second repository event inside the first's span, also held.
    page.land(frameOf(event('push', 'v2'), 4));
    // The socket closes before the next hole's ask can go out: the hold is
    // released unasked.
    connection.failRanges();
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('far', 'uf') } }, 7));
    paint();
    expect(note, 'the spanned release event was not noted').toHaveBeenCalledTimes(1);
    expect(git.noteNow()?.line, 'the duplicate in the span reached the strip').toBe(
      'committed on main',
    );
    note.mockRestore();
    page.stop();
  });

  /**
   * **A take's whole lifecycle survives a stale record.** A live take
   * streams `dictate_level` at 20Hz; a raw frame cap evicted
   * `dictate_started`, so the replayed tail landed on a record with no take
   * and the notice vanished. Repeated levels coalesce to the newest and the
   * start and end ride together.
   */
  it('coalesces a take lifecycle while stale and lands its notice on the fresh record', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });

    page.land(updateOf({ dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 1 } }));
    for (let peak = -49; peak <= -38; peak += 1) {
      page.land(updateOf({ dictate_level: { key: ORCHESTRATOR, peak_db: peak, generation: 1 } }));
    }
    page.land(
      updateOf({
        dictate_ended: {
          key: ORCHESTRATOR,
          outcome: { landed: { text: 'the words', truncated: false } },
          generation: 1,
          surface: 'review',
        },
      }),
    );
    paint();
    expect(page.read().wire?.composer.take, 'the take drew on the stale record').toBeNull();

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'new' } },
        { epoch: 'B', seq: 5 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the fresh record did not land').toBe('new');
    expect(page.read().wire?.composer.take, 'the replayed take was left standing').toBeNull();
    expect(page.read().wire?.composer.notice, 'the coalesced take did not land its notice').toEqual(
      {
        kind: 'landed',
        text: 'the words',
        truncated: false,
        generation: 1,
        surface: 'review',
      },
    );
    page.stop();
  });

  /**
   * **Held takes and moments replay in arrival order across both kinds.** A
   * page-only moment that arrived between take frames replays between them
   * rather than after the whole take, while repeated `dictate_level` frames
   * still coalesce to the newest of its take.
   */
  it('replays held takes and moments in arrival order', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });
    page.land(updateOf({ dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 1 } }));
    page.land(updateOf({ dictate_level: { key: ORCHESTRATOR, peak_db: -45, generation: 1 } }));
    page.land(
      updateOf({
        mcp_operation_error: {
          key: ORCHESTRATOR,
          error: { server_name: 'github', operation: 'mcp_status', message: 'mid-take' },
        },
      }),
    );
    page.land(updateOf({ dictate_level: { key: ORCHESTRATOR, peak_db: -40, generation: 1 } }));
    page.land(
      updateOf({
        dictate_ended: {
          key: ORCHESTRATOR,
          outcome: { landed: { text: 'the words', truncated: false } },
          generation: 1,
          surface: 'review',
        },
      }),
    );
    applyOrder.calls.length = 0;
    applyOrder.recording = true;
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'new' } },
        { epoch: 'B', seq: 5 },
      ),
    );
    applyOrder.recording = false;
    paint();
    expect(page.read().wire?.work.branch, 'the fresh record did not land').toBe('new');
    expect(
      applyOrder.calls,
      'the replay did not follow arrival order across takes and moments',
    ).toEqual([
      'take:dictate_started',
      'moment:mcp_operation_error',
      'take:dictate_level',
      'take:dictate_ended',
    ]);
    expect(page.read().wire?.mcp_operation_error, 'the mid-take moment did not land').toEqual({
      server_name: 'github',
      operation: 'mcp_status',
      message: 'mid-take',
    });
    page.stop();
  });

  /**
   * **Held moments and takes are epoch-bound.** A page-only moment parked
   * while the record is stale replays only onto a fresh record of the same
   * epoch; an epoch-changing anchor or a numbered-seal restart moves the seat
   * to another run, and the old moment is dropped rather than drawn onto it.
   */
  it('drops a held moment when another epoch-changing anchor replaces the stale epoch', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'A' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });
    page.land(
      updateOf({
        mcp_operation_error: {
          key: ORCHESTRATOR,
          error: { server_name: 'github', operation: 'mcp_status', message: 'old-epoch moment' },
        },
      }),
    );
    // A second epoch change: the moment tagged B is no longer this seat's.
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'C', seq: 5 }] });
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'C' } },
        { epoch: 'C', seq: 5 },
      ),
    );
    paint();
    expect(page.read().wire?.header.session_id, 'the fresh C record did not land').toBe('C');
    expect(page.read().wire?.mcp_operation_error, 'an old-epoch moment replayed').toBeNull();
    page.stop();
  });

  it('drops held moments and takes when a numbered seal restarts the run', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'A' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });
    page.land(
      updateOf({
        mcp_operation_error: {
          key: ORCHESTRATOR,
          error: { server_name: 'github', operation: 'mcp_status', message: 'old-run moment' },
        },
      }),
    );
    page.land(updateOf({ dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 1 } }));
    // The numbered seal restarts the run under the same occupant: the held
    // moment and take are tagged with this epoch too, so only the clear
    // keeps them off the restarted record.
    page.land(frameOf(occupant('B'), 6));
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'restarted' } },
        { epoch: 'B', seq: 1 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the restarted record did not land').toBe('restarted');
    expect(page.read().wire?.mcp_operation_error, 'a pre-restart moment replayed').toBeNull();
    expect(page.read().wire?.composer.take, 'a pre-restart take replayed').toBeNull();
    page.stop();
  });

  /**
   * **A lowering same-epoch anchor is a run restart too.** Held takes and
   * moments tagged with that same epoch belonged to the run that restarted,
   * so they are cleared rather than replayed onto its fresh record.
   */
  it('drops held moments when a same-epoch lowering anchor restarts the run', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'A' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 10 }] });
    page.land(
      updateOf({
        mcp_operation_error: {
          key: ORCHESTRATOR,
          error: { server_name: 'github', operation: 'mcp_status', message: 'pre-restart moment' },
        },
      }),
    );
    // The same epoch comes back lowered: a run restart, not a high-water mark.
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 4 }] });
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'B' } },
        { epoch: 'B', seq: 4 },
      ),
    );
    paint();
    expect(page.read().wire?.header.session_id, 'the fresh B record did not land').toBe('B');
    expect(page.read().wire?.work.branch).toBe('B');
    expect(page.read().wire?.mcp_operation_error, 'a pre-restart moment replayed').toBeNull();
    page.stop();
  });

  it('replays held page-only moments for a same-epoch stale fresh record', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'A' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });
    page.land(
      updateOf({
        mcp_operation_error: {
          key: ORCHESTRATOR,
          error: { server_name: 'github', operation: 'mcp_status', message: 'same-epoch moment' },
        },
      }),
    );
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'B' } },
        { epoch: 'B', seq: 5 },
      ),
    );
    paint();
    expect(page.read().wire?.header.session_id, 'the fresh B record did not land').toBe('B');
    expect(page.read().wire?.mcp_operation_error, 'the same-epoch moment did not replay').toEqual({
      server_name: 'github',
      operation: 'mcp_status',
      message: 'same-epoch moment',
    });
    page.stop();
  });

  /**
   * **A FRESH same-epoch replacement snapshot clears held moments.** The run
   * reset to its epoch and count does not inherit moments tagged with the
   * epoch it replaced; a stale outrun answer does not clear them.
   */
  it('clears held moments when a fresh same-epoch restarted snapshot lands', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'A' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });
    page.land(
      updateOf({
        mcp_operation_error: {
          key: ORCHESTRATOR,
          error: { server_name: 'github', operation: 'mcp_status', message: 'pre-restart moment' },
        },
      }),
    );
    // A fresh replacement snapshot is a run reset and clears what was held
    // under the epoch it replaces.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'restarted' } },
        { epoch: 'B', seq: 5 },
        { provenance: { kind: 'replacement', fresh: true, occupant: 'B' } },
      ),
    );
    paint();
    expect(page.read().wire?.header.session_id, 'the restarted record did not land').toBe('B');
    expect(page.read().wire?.work.branch).toBe('restarted');
    expect(page.read().wire?.mcp_operation_error, 'a pre-restart moment replayed').toBeNull();
    page.stop();
  });

  /**
   * **A null-epoch snapshot behind a named anchor cannot revert it.**
   * The anchor names the occupant whose stream the record stands on; an
   * unmarked null-occupant answer behind it is stale and dropped.
   */
  it('a null-epoch snapshot behind a named anchor keeps the epoch', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'occ-branch' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    paint();
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
    });

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'null-stale' } },
        { epoch: null, seq: 2 },
        { provenance: { kind: 'catch_up', fresh: false } },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the null-epoch snapshot was adopted').toBe('occ-branch');
    expect(page.read().wire?.header.session_id, 'the null-epoch snapshot reverted the epoch').toBe(
      'occ',
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('eight', 'u8') } }, 8));
    paint();
    expect(spoken(page), 'the anchor kept its count').toEqual(['one', 'six']);
    expect(connection.ranges, 'the null-epoch snapshot opened a phantom ask').toEqual([
      { slot: ORCHESTRATOR, epoch: 'occ', from: 7, to: 7 },
    ]);
    page.stop();
  });

  /**
   * **A null-epoch snapshot behind a null anchor baseline is dropped.** The
   * anchor resets the record to 5; a stale catch_up at 2 predates it and must
   * not rewind the count or open a phantom ask.
   */
  it('a null-epoch snapshot behind a null anchor floor is dropped', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'null-start' } },
        { epoch: null, seq: 1 },
      ),
    );
    paint();
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: null, seq: 5 }],
    });

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'below-floor' } },
        { epoch: null, seq: 2 },
        { provenance: { kind: 'catch_up', fresh: false } },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the below-floor snapshot was adopted').toBe(
      'null-start',
    );

    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('five', 'u5') } }, 5));
    paint();
    expect(spoken(page), 'the anchored count did not continue').toEqual(['five']);
    expect(connection.ranges, 'the below-floor snapshot opened a phantom ask').toEqual([]);
    page.stop();
  });

  it('the generation bumps on each of the seven run-reset events', () => {
    const cases: { name: string; run: (connection: Driveable, page: Watching) => void }[] = [
      {
        name: 'numbered seal',
        run: (_connection, page) => {
          page.land(frameOf(occupant('occ'), 2));
        },
      },
      {
        name: 'seat_anchors entry',
        run: (_connection, page) => {
          page.land({
            kind: 'seat_anchors',
            seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 5 }],
          });
        },
      },
      {
        name: 'handoff snapshot',
        run: (_connection, page) => {
          page.land(
            snapshotOf(
              ORCHESTRATOR,
              { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'event' } },
              { epoch: 'occ', seq: 5 },
              { provenance: { kind: 'handoff' } },
            ),
          );
        },
      },
      {
        name: 'fresh replacement snapshot',
        run: (_connection, page) => {
          page.land(
            snapshotOf(
              ORCHESTRATOR,
              { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'event' } },
              { epoch: 'occ', seq: 5 },
              { provenance: { kind: 'replacement', fresh: true } },
            ),
          );
        },
      },
      {
        name: 'fresh catch_up snapshot',
        run: (_connection, page) => {
          page.land(
            snapshotOf(
              ORCHESTRATOR,
              { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'event' } },
              { epoch: 'occ', seq: 5 },
              { provenance: { kind: 'catch_up', fresh: true } },
            ),
          );
        },
      },
      {
        name: 'occupant-changing answer',
        run: (connection, page) => {
          connection.emitAsk({ seat: ORCHESTRATOR, ask: 901, kind: 'subscribe', state: 'sent' });
          page.land(
            snapshotOf(
              ORCHESTRATOR,
              { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'event' } },
              { epoch: 'other', seq: 1 },
              { ask: 901 },
            ),
          );
        },
      },
      {
        name: 'restarting answer',
        run: (connection, page) => {
          connection.emitAsk({ seat: ORCHESTRATOR, ask: 902, kind: 'subscribe', state: 'sent' });
          page.land(
            snapshotOf(
              ORCHESTRATOR,
              { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'event' } },
              { epoch: 'occ', seq: 1 },
              { ask: 902 },
            ),
          );
        },
      },
      {
        name: 'active seat_range refusal',
        run: (connection, page) => {
          for (let at = 1; at <= 5; at += 1) {
            page.land(
              frameOf(
                { chat_appended: { key: ORCHESTRATOR, msg: spoke(`line ${at}`, `u${at}`) } },
                at,
              ),
            );
          }
          page.land(
            frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('seven', 'u7') } }, 7),
          );
          connection.emitAsk({ seat: ORCHESTRATOR, ask: 903, kind: 'range', state: 'sent' });
          page.land(rangeRefusal());
          page.land(rangeRefusal(903));
        },
      },
    ];
    for (const entry of cases) {
      const connection = drivable();
      const page = watch(connection);
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'before' } },
          { epoch: 'occ', seq: 1 },
        ),
      );
      // The restarting answer needs a drawn count above its lower seq while
      // no frame moves after the ask.
      if (entry.name === 'restarting answer') {
        page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
      }
      // A mark taken before the event must be pre-reset after it.
      connection.emitAsk({ seat: ORCHESTRATOR, ask: 900, kind: 'subscribe', state: 'sent' });
      entry.run(connection, page);
      paint();
      const refreshes = connection.refreshes.length;
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'late' } },
          { epoch: 'occ', seq: 9 },
          { ask: 900 },
        ),
      );
      paint();
      expect(page.read().wire?.work.branch, `${entry.name}: the pre-reset mark adopted`).not.toBe(
        'late',
      );
      if (entry.name === 'active seat_range refusal') {
        expect(refreshes, `${entry.name}: the first refusal bought one read`).toBe(1);
        expect(
          connection.refreshes,
          `${entry.name}: the second in-flight refusal was not spent`,
        ).toHaveLength(1);
        // **The refusal leaves the seat unanchored**: a new-run frame draws
        // nothing until a fresh answer anchors the run.
        page.land(
          frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('new first', 'n1') } }, 1),
        );
        paint();
        expect(
          spoken(page),
          `${entry.name}: a frame drew while the refused seat was unanchored`,
        ).not.toContain('new first');
        // The fresh answer anchors the run; its successor applies.
        page.land(
          snapshotOf(
            ORCHESTRATOR,
            { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'anchored' } },
            { epoch: 'occ', seq: 1 },
          ),
        );
        paint();
        expect(
          page.read().wire?.work.branch,
          `${entry.name}: the fresh answer did not anchor`,
        ).toBe('anchored');
        page.land(
          frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('new first', 'n1') } }, 1),
        );
        paint();
        expect(spoken(page), `${entry.name}: the anchored run did not apply`).toContain(
          'new first',
        );
      }
      page.stop();
    }
  });

  /**
   * **An active seat_range refusal resets the whole run and leaves it
   * unanchored.** It is one of the seven run-reset events: generation, held,
   * owed, noted and range-ask state clear, so a repository event in the
   * restarted run notes again; the count stays unanchored until a fresh
   * answer names where the stream stands, and only then does the successor
   * apply rather than drop as already drawn.
   */
  it('an active seat_range refusal resets the whole run to the baseline', () => {
    const connection = drivable();
    git.show(ORCHESTRATOR);
    const page = watch(connection);
    const note = vi.spyOn(git, 'note');
    const commit: SessionUpdate = {
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'system',
          subtype: 'vcs_state_changed',
          kind: 'commit',
          branch: 'main',
          uuid: 'v1',
        },
      },
    };
    const push: SessionUpdate = {
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'system',
          subtype: 'vcs_state_changed',
          kind: 'push',
          branch: 'main',
          uuid: 'v2',
        },
      },
    };
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 1 }));
    page.land(frameOf(commit, 1));
    expect(note, 'precondition: the old run event noted').toHaveBeenCalledTimes(1);
    connection.emitAsk({ seat: ORCHESTRATOR, ask: 77, kind: 'range', state: 'sent' });
    page.land(rangeRefusal(77));
    paint();
    expect(connection.refreshes, 'the active refusal did not ask for a whole read').toHaveLength(1);

    // The run is reset: the noted span cleared, so the same low number notes
    // again; the seat stays unanchored, so the frame draws nothing onto the
    // old record until a fresh answer anchors the run.
    page.land(frameOf(push, 1));
    paint();
    expect(note, 'the pre-refusal noted span survived the active refusal').toHaveBeenCalledTimes(2);
    expect(git.noteNow()?.line, 'the restarted run event missed the strip').toBe('pushed main');
    expect(spoken(page), 'an unanchored frame drew onto the old record').toEqual([]);

    // The fresh answer anchors at its own count; its successor applies.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'anchored' } },
        { epoch: 'occ', seq: 2 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the fresh answer did not anchor').toBe('anchored');
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('new two', 'n2') } }, 2));
    paint();
    expect(spoken(page), 'the new-run frame after the anchor was dropped').toContain('new two');
    note.mockRestore();
    page.stop();
  });

  it('a lowering restart resets seen, lastSeq, owed, repairHeld and noted to the baseline', () => {
    const connection = drivable();
    git.show(ORCHESTRATOR);
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'start' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    const note = vi.spyOn(git, 'note');
    const commit: SessionUpdate = {
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'system',
          subtype: 'vcs_state_changed',
          kind: 'commit',
          branch: 'main',
          uuid: 'v1',
        },
      },
    };
    // The old run notes a span across 1..5, then holds a frame above a hole.
    page.land(frameOf(commit, 1, 5));
    expect(note, 'precondition: the old run noted its event').toHaveBeenCalledTimes(1);
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('eight', 'u8') } }, 8));
    expect(connection.ranges, 'precondition: the hole from 6..7 is owed').toEqual([
      { slot: ORCHESTRATOR, epoch: 'occ', from: 6, to: 7 },
    ]);
    // A read goes out and no frame moves after it: the lowering answer is a
    // server restart and resets the whole run.
    rereadSeat(connection, ORCHESTRATOR);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'restarted' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the restarting answer was not adopted').toBe(
      'restarted',
    );
    // The restarted run notes an overlapping span again: noted state reset.
    page.land(frameOf(commit, 1));
    expect(note, 'the pre-restart noted span suppressed the new run').toHaveBeenCalledTimes(2);
    // Seen reset to the baseline, not a high-water mark: a frame at 3 opens
    // the restarted run's own hole from 2, not none at all.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    expect(connection.ranges.at(-1), 'seen did not reset to the restart baseline').toEqual({
      slot: ORCHESTRATOR,
      epoch: 'occ',
      from: 2,
      to: 2,
    });
    paint();
    expect(spoken(page), 'a pre-restart held frame was drawn').not.toContain('eight');
    note.mockRestore();
    page.stop();
  });

  it('a lowering restart answer clears held takes and moments', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
        { epoch: 'A', seq: 1 },
      ),
    );
    page.land({ kind: 'seat_anchors', seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }] });
    page.land(
      updateOf({
        mcp_operation_error: {
          key: ORCHESTRATOR,
          error: { server_name: 'github', operation: 'mcp_status', message: 'pre-restart' },
        },
      }),
    );
    page.land(updateOf({ dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 1 } }));
    rereadSeat(connection, ORCHESTRATOR);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'restarted' } },
        { epoch: 'B', seq: 2 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the restarting answer was not adopted').toBe(
      'restarted',
    );
    expect(page.read().wire?.mcp_operation_error, 'a pre-restart moment replayed').toBeNull();
    expect(page.read().wire?.composer.take, 'a pre-restart take replayed').toBeNull();
    page.stop();
  });

  it('a new ask does not clear an older pre-reset mark judgment', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, { work: { branch: 'start' } }, { epoch: 'occ', seq: 1 }));
    connection.emitAsk({ seat: ORCHESTRATOR, ask: 10, kind: 'subscribe', state: 'sent' });
    page.land(frameOf(occupant('occ'), 5)); // bumps the generation
    connection.emitAsk({ seat: ORCHESTRATOR, ask: 11, kind: 'subscribe', state: 'sent' });
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('two', 'u2') } }, 2));
    // The older mark's answer is pre-reset even though a newer ask is out.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { work: { branch: 'old-ask' } },
        { epoch: 'occ', seq: 9 },
        { ask: 10 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the pre-reset answer was adopted').toBe('start');
    // The newer mark is current generation and adopts.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { work: { branch: 'new-ask' } },
        { epoch: 'occ', seq: 4 },
        { ask: 11 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the current answer was not adopted').toBe('new-ask');
    page.stop();
  });

  it('a handoff snapshot ends the pending wait and serves a latched want', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, { work: { branch: 'before' } }, { epoch: 'occ', seq: 1 }));
    rereadSeat(connection, ORCHESTRATOR);
    expect(connection.refreshes, 'precondition: the read went out').toHaveLength(1);
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    expect(connection.refreshes, 'precondition: the want latched behind the read').toHaveLength(1);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'handoff' } },
        { epoch: 'occ', seq: 5 },
        { provenance: { kind: 'handoff' } },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the handoff record was not adopted').toBe('handoff');
    expect(connection.refreshes, 'the handoff did not serve the latched want').toHaveLength(2);
    expect(connection.refreshes.at(-1), 'the served want lost its scope').toEqual({
      review: true,
      ask: 'reread',
    });
    page.stop();
  });

  /**
   * **An unattributable answer ends the asking ask so a latched want is
   * served.** A snapshot naming an ask the page never tracked cannot be
   * adopted, but it is the answer that reached this seat's outstanding ask;
   * leaving `asking` true with its mark orphaned keeps a wanted read latched
   * forever.
   */
  it('an unattributable snapshot ends the asking ask and serves a latched want', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 1 }));
    rereadSeat(connection, ORCHESTRATOR);
    const sent = connection.refreshes.length;
    expect(sent, 'precondition: the read went out').toBeGreaterThan(0);
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    expect(connection.refreshes, 'precondition: the want latched').toHaveLength(sent);

    // The answer to that ask arrives naming an ask this page never tracked.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'unattributable' } },
        { epoch: 'occ', seq: 2 },
        { ask: 999 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the unattributable answer was adopted').not.toBe(
      'unattributable',
    );
    expect(connection.refreshes, 'the latched want stayed behind a stuck asking').toHaveLength(
      sent + 1,
    );
    expect(connection.refreshes.at(-1)).toEqual({ review: true, ask: 'reread' });
    page.stop();
  });

  /**
   * **A pre-reset orphan mark does not block a latched want.** A handoff
   * leaves the in-flight ask's mark behind at an older generation; when the
   * newer ask is lost, the wait ends and the latched want must be served
   * rather than blocked forever behind the old mark.
   */
  it('a pre-reset orphan mark does not block a latched want after a lost ask', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 1 }));
    // An ask in flight whose answer is never forwarded: the handoff resets
    // past its mark, leaving it pre-reset.
    rereadSeat(connection, ORCHESTRATOR);
    const orphan = connection.asks.at(-1)?.ask;
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'handoff' } },
        { epoch: 'occ', seq: 5 },
        { provenance: { kind: 'handoff' } },
      ),
    );
    expect(orphan, 'precondition: the first ask went out').toBeDefined();
    // A new ask goes out and a read latches behind it.
    rereadSeat(connection, ORCHESTRATOR);
    const live = connection.asks.at(-1)?.ask;
    const sent = connection.refreshes.length;
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    expect(connection.refreshes, 'precondition: the want latched').toHaveLength(sent);

    connection.emitAsk({
      seat: ORCHESTRATOR,
      ask: live ?? 0,
      kind: 'subscribe',
      state: 'lost',
    });
    expect(
      connection.refreshes,
      'the orphaned pre-reset mark blocked the latched want',
    ).toHaveLength(sent + 1);
    expect(connection.refreshes.at(-1)).toEqual({ review: true, ask: 'reread' });
    page.stop();
  });

  /**
   * **An old ask lost after a reset ends the wait when no current-generation
   * mark remains.** The wait's tracked ask belonged to a newer run than the
   * lost ask, so that loss leaves no answer coming and a latched want must
   * be served rather than stuck behind the asking flag.
   */
  it('ends the asking wait when an old ask is lost with no current-generation mark', () => {
    const connection = drivable();
    const page = watch(connection);
    const openAsk = connection.asks.at(-1)?.ask;
    expect(openAsk, 'precondition: the open ask went out').toBeDefined();

    // A renewal ask is in flight when the run resets under it.
    connection.refresh({ session: ORCHESTRATOR });
    const renewal = connection.asks.at(-1)?.ask ?? 0;
    expect(renewal, 'precondition: the renewal ask went out').not.toBe(openAsk);
    const refreshes = connection.refreshes.length;
    page.land(frameOf(occupant('occ'), 5));
    expect(connection.refreshes, 'precondition: the reset sent no read').toHaveLength(refreshes);

    // A read wanted while the wait is open latches behind it.
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    expect(connection.refreshes, 'precondition: the want latched').toHaveLength(refreshes);

    // The old ask's release lands: the reset left no current-generation mark
    // pending, so the wait ends and the latched want goes out.
    connection.emitAsk({
      seat: ORCHESTRATOR,
      ask: openAsk ?? 0,
      kind: 'subscribe',
      state: 'lost',
    });
    expect(connection.refreshes, 'the lost old ask left the want latched forever').toHaveLength(
      refreshes + 1,
    );
    expect(connection.refreshes.at(-1), 'the served want lost its scope').toEqual({
      review: true,
      ask: 'reread',
    });
    page.stop();
  });

  /**
   * **An older ask's pre-reset answer leaves the newer ask's wait alone.** A
   * handoff resets and serves a latched want, sending ask B while old ask A
   * is still in flight; A's answer is pre-reset and must not clear the
   * asking flag that belongs to B, or a read in that window would send a
   * second concurrent whole read.
   */
  it('a pre-reset answer to an older ask leaves the newer ask asking', () => {
    const connection = drivable();
    const page = watch(connection);
    // The open's ask A is in flight; a read wanted behind it latches.
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    expect(connection.refreshes, 'precondition: the wanted read latched').toHaveLength(0);

    // The handoff resets the run and serves the latched want: ask B goes out
    // while A is still in flight.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'handoff' } },
        { epoch: 'occ', seq: 5 },
        { provenance: { kind: 'handoff' } },
      ),
    );
    paint();
    expect(connection.refreshes, 'the handoff did not serve the latched want').toHaveLength(1);
    const sent = connection.refreshes.length;

    // A's answer arrives with the pre-reset mark; B is still outstanding.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'old' } },
        { epoch: 'occ', seq: 6 },
        { ask: 1 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the pre-reset answer was adopted').toBe('handoff');

    // A read wanted in this window latches behind B instead of launching a
    // second concurrent whole read.
    rereadSeat(connection, ORCHESTRATOR);
    expect(
      connection.refreshes,
      'the pre-reset answer cleared the newer ask so a second whole read went out',
    ).toHaveLength(sent);

    // B's answer lands, clears the asking wait, and serves the latched read.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'B' } },
        { epoch: 'occ', seq: 6 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'B answer was not adopted').toBe('B');
    expect(connection.refreshes, 'B answer did not serve the latched read').toHaveLength(sent + 1);
    page.stop();
  });

  /**
   * **A lost ask ends the seat's asking wait so a latched want is served.**
   * The transport cancels an ask when it is superseded or released; without
   * clearing the asking flag for that ask, a wanted read stays latched
   * forever behind an answer that is never coming.
   */
  it('a lost subscribe ask clears asking and serves a latched want', () => {
    const connection = drivable();
    const page = watch(connection);
    const ask = connection.asks.at(-1)?.ask;
    expect(ask, 'precondition: the open ask went out').toBeDefined();
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    expect(connection.refreshes, 'precondition: the want latched behind the ask').toHaveLength(0);

    connection.emitAsk({
      seat: ORCHESTRATOR,
      ask: ask ?? 0,
      kind: 'subscribe',
      state: 'lost',
    });

    expect(connection.refreshes, 'the lost ask left the want latched forever').toHaveLength(1);
    expect(connection.refreshes.at(-1)).toEqual({ review: true, ask: 'reread' });
    page.stop();
  });

  /**
   * **A renewal subscribe ask carries the asking wait.** The read bound
   * re-asks a loading seat with a replacement subscribe ask; when that ask is
   * sent the wait moves to it, so its answer ends the wait and serves a
   * latched want, and a later read goes out rather than latching behind a
   * stuck asking flag.
   */
  it('a renewal subscribe ask ends the asking wait and serves a latched want', () => {
    const connection = drivable();
    const page = watch(connection);
    const openAsk = connection.asks.at(-1)?.ask;
    expect(openAsk, 'precondition: the open ask went out').toBeDefined();

    // The first answer is lost; the bound re-asks through the connection with
    // a replacement subscribe ask.
    connection.refresh({ session: ORCHESTRATOR });
    const renewal = connection.asks.at(-1)?.ask ?? 0;
    expect(renewal, 'precondition: the renewal ask went out').not.toBe(openAsk);
    const refreshes = connection.refreshes.length;

    // A read wanted while the renewal is out latches behind it.
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    expect(connection.refreshes, 'precondition: the want latched').toHaveLength(refreshes);

    // The renewal's answer lands and ends the wait, serving the latched want.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'renewed' } },
        { epoch: 'occ', seq: 1 },
        { ask: renewal },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the renewal answer was not adopted').toBe('renewed');
    expect(connection.refreshes, 'the latched want was not served').toHaveLength(refreshes + 1);
    expect(connection.refreshes.at(-1)).toEqual({ review: true, ask: 'reread' });

    // A later read goes out at once rather than latching behind a stuck asking.
    const live = connection.asks.at(-1)?.ask ?? 0;
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'again' } },
        { epoch: 'occ', seq: 2 },
        { ask: live },
      ),
    );
    paint();
    const sent = connection.refreshes.length;
    rereadSeat(connection, ORCHESTRATOR);
    expect(connection.refreshes, 'asking stayed true after the renewal answer').toHaveLength(
      sent + 1,
    );
    page.stop();
  });

  /**
   * **A superseded ask's release does not end the renewal's wait.** The
   * transport cancels the old subscribe when the bound re-asks; the lost
   * event for the old ask must not clear an asking wait the renewal now
   * holds.
   */
  it('a superseded subscribe ask lost after a renewal leaves the wait on the renewal', () => {
    const connection = drivable();
    const page = watch(connection);
    const openAsk = connection.asks.at(-1)?.ask;
    expect(openAsk, 'precondition: the open ask went out').toBeDefined();

    connection.refresh({ session: ORCHESTRATOR });
    const renewal = connection.asks.at(-1)?.ask ?? 0;
    expect(renewal, 'precondition: the renewal ask went out').not.toBe(openAsk);
    const refreshes = connection.refreshes.length;

    // A read wanted behind the renewal latches, and the old ask's release
    // must leave that wait standing: a read wanted now latches too rather
    // than launching a second concurrent ask.
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    connection.emitAsk({
      seat: ORCHESTRATOR,
      ask: openAsk ?? 0,
      kind: 'subscribe',
      state: 'lost',
    });
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    expect(connection.refreshes, 'the old ask ended the renewal wait').toHaveLength(refreshes);

    // The renewal's answer lands and serves the latched want.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'renewed' } },
        { epoch: 'occ', seq: 1 },
        { ask: renewal },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the renewal answer was not adopted').toBe('renewed');
    expect(connection.refreshes, 'the latched want was not served').toHaveLength(refreshes + 1);
    expect(connection.refreshes.at(-1)).toEqual({ review: true, ask: 'reread' });
    page.stop();
  });

  /**
   * **An older answer landing while a newer subscribe ask is pending
   * retargets the asking wait and serves a latched want when the newer ask
   * answers.** A transport reports an ask's id asynchronously, so a page
   * read can be waiting with no `askingAsk` yet while an earlier answer
   * lands; the wait moves to the pending mark instead of ending or blocking.
   */
  it('retargets the asking wait to the pending renewal when an older answer lands', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'start' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    // Two subscribe asks reported while no asking wait is open: an older
    // answer can land on either of them.
    connection.emitAsk({ seat: ORCHESTRATOR, ask: 10, kind: 'subscribe', state: 'sent' });
    connection.emitAsk({ seat: ORCHESTRATOR, ask: 11, kind: 'subscribe', state: 'sent' });
    // The page's next read waits for its own ask id, which a transport
    // reports later: simulate the gap by suppressing the ask mint on the
    // one refresh.
    const refresh = connection.refresh.bind(connection);
    let suppress = true;
    connection.refresh = (what, options) => {
      if (suppress) {
        suppress = false;
        return true;
      }
      return refresh(what, options);
    };
    const refreshes = connection.refreshes.length;
    rereadSeat(connection, ORCHESTRATOR);
    expect(connection.refreshes, 'precondition: the read waits for its ask').toHaveLength(
      refreshes,
    );
    // A review read wanted behind the wait latches.
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    expect(connection.refreshes, 'precondition: the review want latched').toHaveLength(refreshes);

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'older' } },
        { epoch: 'occ', seq: 2 },
        { ask: 10 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the older answer was not adopted').toBe('older');
    expect(
      connection.refreshes,
      'the older answer served the want while the newer ask waited',
    ).toHaveLength(refreshes);

    // The newer ask's answer ends the retargeted wait and serves the want.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'newer' } },
        { epoch: 'occ', seq: 3 },
        { ask: 11 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the newer answer was not adopted').toBe('newer');
    expect(connection.refreshes, 'the retargeted wait did not serve the latched want').toHaveLength(
      refreshes + 1,
    );
    expect(connection.refreshes.at(-1), 'the served want lost its scope').toEqual({
      review: true,
      ask: 'reread',
    });
    page.stop();
  });

  /**
   * **A pre-reset answer for the retargeted ask ends the asking wait.** After
   * an older answer retargets the wait to the newest pending mark, a run
   * reset makes that mark pre-reset; its answer must clear the wait so the
   * latched want is served rather than re-latched behind a stuck asking flag.
   */
  it('a pre-reset answer for the retargeted ask ends the wait and serves the want', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'start' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    // Two subscribe asks reported while no asking wait is open; the wait's
    // own ask id is reported later, so `askingAsk` starts null.
    connection.emitAsk({ seat: ORCHESTRATOR, ask: 10, kind: 'subscribe', state: 'sent' });
    connection.emitAsk({ seat: ORCHESTRATOR, ask: 11, kind: 'subscribe', state: 'sent' });
    const refresh = connection.refresh.bind(connection);
    let suppress = true;
    connection.refresh = (what, options) => {
      if (suppress) {
        suppress = false;
        return true;
      }
      return refresh(what, options);
    };
    const refreshes = connection.refreshes.length;
    rereadSeat(connection, ORCHESTRATOR);
    expect(connection.refreshes, 'precondition: the read waits for its ask').toHaveLength(
      refreshes,
    );
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    expect(connection.refreshes, 'precondition: the review want latched').toHaveLength(refreshes);

    // The older answer retargets the wait to ask 11.
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'older' } },
        { epoch: 'occ', seq: 2 },
        { ask: 10 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the older answer was not adopted').toBe('older');
    expect(connection.refreshes, 'the older answer served the want').toHaveLength(refreshes);

    // A run reset makes ask 11's mark pre-reset; its answer cannot be adopted
    // but must end the retargeted wait and serve the latched want.
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 5 }],
    });
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'pre-reset' } },
        { epoch: 'occ', seq: 6 },
        { ask: 11 },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the pre-reset answer was adopted').toBe('older');
    expect(
      connection.refreshes,
      'the pre-reset answer left the retargeted wait stuck with the want latched',
    ).toHaveLength(refreshes + 1);
    expect(connection.refreshes.at(-1), 'the served want lost its scope').toEqual({
      review: true,
      ask: 'reread',
    });
    page.stop();
  });

  /**
   * **A stale page answer retargets the asking wait the same way.** It
   * consumes its own mark and moves the wait to the newest pending mark, so
   * a pre-reset answer to that mark ends the wait and serves the latched want.
   */
  it('a stale page answer retargets the asking wait to the pending mark', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'start' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    connection.emitAsk({ seat: ORCHESTRATOR, ask: 10, kind: 'subscribe', state: 'sent' });
    connection.emitAsk({ seat: ORCHESTRATOR, ask: 11, kind: 'subscribe', state: 'sent' });
    const refresh = connection.refresh.bind(connection);
    let suppress = true;
    connection.refresh = (what, options) => {
      if (suppress) {
        suppress = false;
        return true;
      }
      return refresh(what, options);
    };
    const refreshes = connection.refreshes.length;
    rereadSeat(connection, ORCHESTRATOR);
    expect(connection.refreshes, 'precondition: the read waits for its ask').toHaveLength(
      refreshes,
    );
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    expect(connection.refreshes, 'precondition: the review want latched').toHaveLength(refreshes);

    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'stale' } },
        { epoch: 'occ', seq: 2 },
        { ask: 10, provenance: { kind: 'page', fresh: false } },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the stale answer was adopted').toBe('start');
    expect(connection.refreshes, 'the stale answer served the want early').toHaveLength(refreshes);

    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 5 }],
    });
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'pre-reset' } },
        { epoch: 'occ', seq: 6 },
        { ask: 11 },
      ),
    );
    paint();
    expect(
      connection.refreshes,
      'the stale-page retarget did not serve the latched want',
    ).toHaveLength(refreshes + 1);
    expect(connection.refreshes.at(-1), 'the served want lost its scope').toEqual({
      review: true,
      ask: 'reread',
    });
    page.stop();
  });

  /**
   * **A range ask from before the anchor is spent.** The anchor reset the run
   * and cleared its range-ask entries, so the refusal answering the pre-anchor
   * ask is ignored and buys no read. The echoed `epoch` is the anchor's own
   * and the client never consults it: the spent judgment is the range-ask
   * entry's generation.
   */
  it("a pre-anchor range ask's refusal is spent", () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'occ', seq: 1 }));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    const rangeAsk = connection.asks.find((entry) => entry.kind === 'range')?.ask;
    expect(rangeAsk, 'precondition: a range ask went out').toBeDefined();
    page.land({
      kind: 'seat_anchors',
      seats: [{ slot: ORCHESTRATOR, session_id: 'occ', seq: 6 }],
    });
    const refreshes = connection.refreshes.length;
    const refusal: ServerMessage = {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed since those numbers were minted",
      seat: ORCHESTRATOR,
      ask: rangeAsk ?? 0,
      epoch: 'occ',
    };
    page.land(refusal);
    expect(connection.refreshes, 'a pre-anchor range ask refusal bought a read').toHaveLength(
      refreshes,
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('six', 'u6') } }, 6));
    paint();
    expect(spoken(page), 'the anchor was kept').toContain('six');
    page.stop();
  });

  /**
   * **A tracked answer whose header names no occupant does not wipe the seat's
   * epoch.** The occupant-change reset is for a different non-null occupant;
   * a null header keeps the epoch the seat holds, so a later range ask still
   * names it.
   */
  it('a null-occupant answer does not reset the seat epoch', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'occ' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    connection.emitAsk({ seat: ORCHESTRATOR, ask: 50, kind: 'subscribe', state: 'sent' });
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'null-answer' } },
        { epoch: null, seq: 2 },
        { ask: 50 },
      ),
    );
    paint();
    // The successor range ask names the epoch the seat held.
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('four', 'u4') } }, 4));
    expect(connection.ranges.at(-1), 'the null-occupant answer reset the seat epoch').toEqual({
      slot: ORCHESTRATOR,
      epoch: 'occ',
      from: 2,
      to: 3,
    });
    page.stop();
  });

  it('a stale replacement snapshot leaves the run and absorbs read-only slices', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'start' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('two', 'u2') } }, 2));
    paint();
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: { turns: [], compaction_count: 0 },
          work: { branch: 'stale' },
          diff: { truncated: true },
          reviews: { threads: { outcome: 'read', value: [] } },
          tree_reviews: { threads: { outcome: 'read', value: [] } },
          resume_sessions: ['a-session'],
        },
        { epoch: 'occ', seq: 1 },
        { provenance: { kind: 'replacement', fresh: false, occupant: 'occ' } },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the stale replacement was adopted').toBe('start');
    expect(spoken(page), 'the stale replacement replaced the conversation').toEqual(['one', 'two']);
    expect(page.read().wire?.resume_sessions, 'the read-only slices were not absorbed').toEqual([
      'a-session',
    ]);
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    paint();
    expect(spoken(page), 'the successor did not apply after the stale replacement').toEqual([
      'one',
      'two',
      'three',
    ]);
    expect(connection.ranges, 'the stale replacement opened a phantom ask').toEqual([]);
    expect(connection.refreshes, 'a same-occupant stale replacement armed a read').toEqual([]);
    page.stop();
  });

  /**
   * **A stale catch_up snapshot leaves the run alone and absorbs read-only
   * slices.** Like a stale replacement, it is a shell-origin answer the
   * frames outran: the frames' record stands, the four frame-less slices are
   * taken when the epoch matches and the wire is not stale, and the successor
   * applies.
   */
  it('a stale catch_up snapshot leaves the run and absorbs read-only slices', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'start' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('one', 'u1') } }, 1));
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('two', 'u2') } }, 2));
    paint();
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        {
          conversation: { turns: [], compaction_count: 0 },
          work: { branch: 'stale' },
          diff: { truncated: true },
          reviews: { threads: { outcome: 'read', value: [] } },
          tree_reviews: { threads: { outcome: 'read', value: [] } },
          resume_sessions: ['a-session'],
        },
        { epoch: 'occ', seq: 1 },
        { provenance: { kind: 'catch_up', fresh: false } },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the stale catch_up was adopted').toBe('start');
    expect(spoken(page), 'the stale catch_up replaced the conversation').toEqual(['one', 'two']);
    expect(page.read().wire?.resume_sessions, 'the read-only slices were not absorbed').toEqual([
      'a-session',
    ]);
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('three', 'u3') } }, 3));
    paint();
    expect(spoken(page), 'the successor did not apply after the stale catch_up').toEqual([
      'one',
      'two',
      'three',
    ]);
    expect(connection.ranges, 'the stale catch_up opened a phantom ask').toEqual([]);
    expect(connection.refreshes, 'a same-occupant stale catch_up armed a read').toEqual([]);
    page.stop();
  });

  /**
   * **A stale shell answer naming the live new occupant is the swap a dropped
   * frame announced.** The shell's anchor already moved the seat to B while
   * the record still holds A; a stale over-bound catch-up (or replacement)
   * answer naming B must not be adopted across occupants, but it arms one
   * fresh whole read so the new occupant's record can land.
   */
  it('a stale shell answer naming the live new occupant arms a fresh whole read', () => {
    for (const kind of ['catch_up', 'replacement'] as const) {
      const connection = drivable(false, false, true);
      const page = watch(connection);
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          {
            conversation: {
              turns: [{ key: 'a', messages: [spoke('old occupant row', 'ua')] }],
              compaction_count: 0,
            },
            work: { branch: 'A' },
          },
          { epoch: 'A', seq: 1 },
        ),
      );
      paint();
      expect(spoken(page), 'precondition: the old occupant record is drawn').toEqual([
        'old occupant row',
      ]);
      // The park dropped the successive session_replaced: the shell's anchor
      // names the new occupant while the record still holds the old one.
      page.land({
        kind: 'seat_anchors',
        seats: [{ slot: ORCHESTRATOR, session_id: 'B', seq: 5 }],
      });
      const refreshes = connection.refreshes.length;
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          {
            conversation: {
              turns: [{ key: 'b', messages: [spoke('stale new row', 'sb')] }],
              compaction_count: 0,
            },
            work: { branch: 'stale' },
            diff: { truncated: true },
            reviews: { threads: { outcome: 'read', value: [] } },
            tree_reviews: { threads: { outcome: 'read', value: [] } },
            resume_sessions: ['a-session'],
          },
          { epoch: 'B', seq: 2 },
          { provenance: { kind, fresh: false } },
        ),
      );
      paint();
      expect(
        page.read().wire?.header.session_id,
        `${kind}: the stale record moved the seat occupant`,
      ).toBe('A');
      expect(page.read().wire?.work.branch, `${kind}: the stale record was adopted`).toBe('A');
      expect(page.read().wire?.diff?.truncated, `${kind}: slices crossed occupants`).not.toBe(true);
      expect(page.read().wire?.resume_sessions, `${kind}: slices crossed occupants`).toBeNull();
      expect(spoken(page), `${kind}: the stale record replaced the conversation`).toEqual([
        'old occupant row',
      ]);
      expect(
        connection.refreshes,
        `${kind}: no fresh whole read was armed for the new occupant`,
      ).toHaveLength(refreshes + 1);
      expect(connection.refreshes.at(-1)).toEqual({ review: false, ask: 'reread' });

      // The armed read's answer lands and adopts the new occupant.
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          {
            conversation: {
              turns: [{ key: 'b', messages: [spoke('new occupant row', 'nb')] }],
              compaction_count: 0,
            },
            work: { branch: 'B' },
          },
          { epoch: 'B', seq: 6 },
        ),
      );
      paint();
      expect(page.read().wire?.header.session_id, `${kind}: the fresh record did not land`).toBe(
        'B',
      );
      expect(spoken(page), `${kind}: the new occupant row did not draw`).toContain(
        'new occupant row',
      );
      page.stop();
    }
  });

  /**
   * **A stale shell answer naming an occupant the seat already left stays
   * ignored.** The record stands, nothing is adopted, and no fresh read is
   * armed for a conversation the seat has moved past.
   */
  it('a stale shell answer naming an old occupant arms no read', () => {
    for (const kind of ['catch_up', 'replacement'] as const) {
      const connection = drivable(false, false, true);
      const page = watch(connection);
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          {
            conversation: {
              turns: [{ key: 'a', messages: [spoke('old occupant row', 'ua')] }],
              compaction_count: 0,
            },
            work: { branch: 'A' },
          },
          { epoch: 'A', seq: 1 },
        ),
      );
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          {
            conversation: {
              turns: [{ key: 'b', messages: [spoke('current occupant row', 'ub')] }],
              compaction_count: 0,
            },
            work: { branch: 'B' },
          },
          { epoch: 'B', seq: 1 },
        ),
      );
      paint();
      expect(page.read().wire?.header.session_id, 'precondition: the seat moved to B').toBe('B');
      const refreshes = connection.refreshes.length;
      page.land(
        snapshotOf(
          ORCHESTRATOR,
          {
            conversation: { turns: [], compaction_count: 0 },
            work: { branch: 'stale old' },
            diff: { truncated: true },
            resume_sessions: ['a-session'],
          },
          { epoch: 'A', seq: 2 },
          { provenance: { kind, fresh: false } },
        ),
      );
      paint();
      expect(
        connection.refreshes,
        `${kind}: an old occupant stale answer armed a read`,
      ).toHaveLength(refreshes);
      expect(page.read().wire?.header.session_id, `${kind}: the old occupant moved the seat`).toBe(
        'B',
      );
      expect(page.read().wire?.work.branch, `${kind}: the old occupant record was adopted`).toBe(
        'B',
      );
      expect(page.read().wire?.diff?.truncated, `${kind}: slices crossed occupants`).not.toBe(true);
      expect(page.read().wire?.resume_sessions, `${kind}: slices crossed occupants`).toBeNull();
      page.stop();
    }
  });

  /**
   * **A fresh catch_up snapshot resets the run to its count.** The shell's own
   * current catch-up read is authority for its epoch and count: the lower
   * count lands and the restarted run's first frame applies with no hole.
   */
  it('a fresh catch_up snapshot resets the run', () => {
    const connection = drivable();
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'start' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    for (let at = 1; at <= 5; at += 1) {
      page.land(
        frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke(`line ${at}`, `u${at}`) } }, at),
      );
    }
    paint();
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'fresh' } },
        { epoch: 'occ', seq: 1 },
        { provenance: { kind: 'catch_up', fresh: true } },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'the fresh catch_up was not adopted').toBe('fresh');
    page.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('new first', 'n1') } }, 1));
    paint();
    expect(spoken(page), 'the fresh catch_up did not reset the run').toEqual(['new first']);
    expect(connection.ranges, 'the fresh catch_up opened a phantom ask').toEqual([]);
    page.stop();
  });

  /**
   * **A provenance `page` answer still takes the tracked-ask mark path.** The
   * desktop shell stamps every forwarded seat answer with provenance; `page`
   * names the answer to a page ask and carries its wire ask id, so the mark is
   * consumed and the answer adopted on its generation, while a pre-reset page
   * answer is still dropped rather than early-returned as a shell answer.
   */
  it('a provenance page answer takes the tracked-ask mark path', () => {
    const connection = drivable(false, false, true);
    const page = watch(connection);
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'start' } },
        { epoch: 'occ', seq: 1 },
      ),
    );
    rereadSeat(connection, ORCHESTRATOR);
    const ask = connection.asks.filter((entry) => entry.kind === 'subscribe').at(-1)?.ask;
    expect(ask, 'precondition: the page read ask went out').toBeDefined();
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'page-answer' } },
        { epoch: 'occ', seq: 2 },
        { ask: ask ?? 0, provenance: { kind: 'page' } },
      ),
    );
    paint();
    expect(
      page.read().wire?.work.branch,
      'a provenance page answer did not take the mark path',
    ).toBe('page-answer');

    // A page answer to a pre-reset ask is dropped by its mark, not adopted.
    connection.emitAsk({ seat: ORCHESTRATOR, ask: 77, kind: 'subscribe', state: 'sent' });
    page.land(frameOf(occupant('occ'), 5));
    page.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, work: { branch: 'pre-reset' } },
        { epoch: 'occ', seq: 9 },
        { ask: 77, provenance: { kind: 'page' } },
      ),
    );
    paint();
    expect(page.read().wire?.work.branch, 'a pre-reset page answer bypassed its mark').toBe(
      'page-answer',
    );
    page.stop();
  });
});

describe('the review read', () => {
  const reviewDiff = {
    worktree: 'clean',
    branch_ahead: { populated: [] },
    base: 'local',
    base_error: null,
    truncated: false,
  };

  /**
   * **The review scope belongs to the seat, not to one ask.** A read dropped
   * for one in flight, a want served when an answer lands, a replacement
   * frame and a reconnect are all asks the page did not choose; each must
   * carry the scope the page holds, or the diff is answered `unverified` for
   * a refresh nobody asked for.
   */
  it('rides every re-ask the page did not choose, and goes when the page lets it go', () => {
    const connection = drivable();
    const view = watchSession(connection, ORCHESTRATOR, true, { review: true });
    const stop = view.subscribe(() => {});

    expect(connection.opens, 'the seat opens as the review read').toEqual([
      { answering: true, review: true, ask: 'open' },
    ]);

    // The open's answer lands, so the next ask is a fresh one.
    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'e1', seq: 1 }));

    // A replacement frame is a read nobody planned: the occupant changed.
    connection.land(updateOf(occupant('e2')));
    expect(connection.refreshes.at(-1), 'the replacement frame re-asks as a review read').toEqual({
      review: true,
      ask: 'reread',
    });
    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'e2', seq: 1 }));

    // The page lets the seat go: the next ask is an ordinary record.
    clearReview(connection, ORCHESTRATOR);
    connection.land(updateOf(occupant('e3')));
    expect(connection.refreshes.at(-1), 'a released intent asks an ordinary read').toEqual({
      review: false,
      ask: 'reread',
    });
    stop();
  });

  /**
   * **A read wanted while one is in flight is served by the next ask.** The
   * answer on its way was encoded before the want, so it cannot serve it;
   * dropping the want left a review page drawing a record it never asked for.
   */
  it('asks a read wanted mid-flight once the answer lands', () => {
    const connection = drivable();
    const view = watchSession(connection, ORCHESTRATOR, true, { review: true });
    const stop = view.subscribe(() => {});

    // The open's answer is still on its way; the page asks for its own read.
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    expect(connection.refreshes, 'nothing is asked behind the ask in flight').toEqual([]);

    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'e1', seq: 1 }));
    expect(connection.refreshes, 'the want is asked the moment the answer lands').toEqual([
      { review: true, ask: 'reread' },
    ]);
    stop();
  });

  /**
   * **A review page opening a seat another page visited asks its own read.**
   * The normal session-to-review navigation: the seat is already open and was
   * read as an ordinary record, so the page's first sight of it must still be
   * a review read.
   */
  it('asks its own read when it opens a seat another page is holding', () => {
    const connection = drivable();
    const visited = watchSession(connection, ORCHESTRATOR, true);
    const stop = visited.subscribe(() => {});
    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'e1', seq: 1 }));
    expect(connection.refreshes, 'the ordinary page has asked nothing').toEqual([]);

    const review = watchSession(connection, ORCHESTRATOR, false, { review: true });
    const reviewStop = review.subscribe(() => {});
    expect(connection.refreshes.at(-1), 'the visited seat is re-read as a review read').toEqual({
      review: true,
      ask: 'reread',
    });
    reviewStop();
    stop();
  });

  /**
   * **Only an answer to a review ask is drawn as a review read.** The page
   * uses this to say nothing about a base no read checked; a seat that kept
   * the flag from an earlier review visit must not make an ordinary answer
   * look like one.
   */
  it('marks a record with the scope of the ask that produced it', () => {
    const connection = drivable();
    const view = watchSession(connection, ORCHESTRATOR, true);
    const seen: { read: SessionRead | null } = { read: null };
    const stop = view.subscribe((next) => {
      seen.read = next;
    });

    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'e1', seq: 1 }));
    expect(seen.read?.review, 'an ordinary answer is not a review read').toBe(false);

    rereadSeat(connection, ORCHESTRATOR, { review: true });
    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'e1', seq: 2 }));
    expect(seen.read?.review, 'the review answer is').toBe(true);

    rereadSeat(connection, ORCHESTRATOR, { review: false });
    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'e1', seq: 3 }));
    expect(seen.read?.review, 'and the ordinary answer after it is not').toBe(false);
    stop();
  });

  /**
   * **An outrun-absorbed record says its diff came from an outrun absorb.**
   * The absorb keeps the frames' newer record and takes the answer's diff, so
   * the diff can be older than the stamp beside it; the page needs that told
   * so it asks once for a fresh review read instead of baselining on it.
   */
  it('marks an outrun-absorbed record as outran, and clears it on a fresh answer', () => {
    const connection = drivable();
    const view = watchSession(connection, ORCHESTRATOR, true, { review: true });
    const seen: { read: SessionRead | null } = { read: null };
    const stop = view.subscribe((next) => {
      seen.read = next;
    });
    connection.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 } },
        { epoch: 'one', seq: 1 },
      ),
    );
    expect(seen.read?.outran, 'a normal answer is not marked outran').toBe(false);

    // The review read goes out and a frame carries the record past its encode
    // point, so the answer is absorbed for its slices and diff only.
    connection.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('hello') } }, 1));
    paint();
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    connection.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('more', 'u2') } }, 2));
    paint();
    connection.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, diff: reviewDiff },
        { epoch: 'one', seq: 1 },
      ),
    );
    paint();
    expect(seen.read?.outran, 'the absorbed outrun answer is marked outran').toBe(true);
    expect(seen.read?.review, 'and still marked as the review read').toBe(true);

    // A fresh review answer lands and clears the mark.
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    connection.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, diff: reviewDiff },
        { epoch: 'one', seq: 3 },
      ),
    );
    paint();
    expect(seen.read?.outran, 'a fresh answer is not marked outran').toBe(false);
    stop();
  });

  /**
   * **A later review answer's diff replaces the one held.** The fold keeps
   * the held diff only for an answer that carries none; a review-scoped
   * answer carrying a changed diff and base replaces both.
   */
  it('replaces the held diff with a later review-scoped answer', () => {
    const connection = drivable();
    const view = watchSession(connection, ORCHESTRATOR, true, { review: true });
    const stop = view.subscribe(() => {});
    connection.land(snapshotOf(ORCHESTRATOR, { diff: reviewDiff }, { epoch: 'e1', seq: 1 }));
    expect(get(view).wire?.diff?.base, 'precondition: the first diff is held').toEqual({
      state: 'local',
    });

    const next = {
      worktree: 'clean',
      branch_ahead: { populated: [] },
      base: 'unverified',
      base_error: 'fetch failed',
      truncated: true,
    };
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    connection.land(snapshotOf(ORCHESTRATOR, { diff: next }, { epoch: 'e1', seq: 2 }));

    expect(get(view).wire?.diff?.base, 'the later review answer did not replace the base').toEqual({
      state: 'unverified',
    });
    expect(get(view).wire?.diff?.baseError, 'nor its base error').toBe('fetch failed');
    expect(get(view).wire?.diff?.truncated, 'nor the diff beside it').toBe(true);
    stop();
  });

  /**
   * **An outrun review answer's diff replaces the held one too.** The absorb
   * takes the answer's diff over the held diff, so a changed diff lands rather
   * than the hold winning.
   */
  it('replaces the held diff when an outrun review answer carries a changed one', () => {
    const connection = drivable();
    const view = watchSession(connection, ORCHESTRATOR, true, { review: true });
    const stop = view.subscribe(() => {});
    connection.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, diff: reviewDiff },
        { epoch: 'one', seq: 1 },
      ),
    );
    expect(get(view).wire?.diff?.base, 'precondition: the first diff is held').toEqual({
      state: 'local',
    });
    connection.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('hello') } }, 1));
    paint();

    rereadSeat(connection, ORCHESTRATOR, { review: true });
    connection.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('more', 'u2') } }, 2));
    paint();
    const next = {
      worktree: 'clean',
      branch_ahead: { populated: [] },
      base: 'unverified',
      base_error: 'fetch failed',
      truncated: true,
    };
    connection.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, diff: next },
        { epoch: 'one', seq: 1 },
      ),
    );
    paint();

    expect(get(view).wire?.diff?.base, 'the outrun review answer did not replace the base').toEqual(
      {
        state: 'unverified',
      },
    );
    expect(get(view).wire?.diff?.baseError, 'nor its base error').toBe('fetch failed');
    expect(get(view).wire?.diff?.truncated, 'nor the diff beside it').toBe(true);
    stop();
  });

  /**
   * **Letting the seat go crosses the transport, and it is not a read.** Left
   * unsaid, the transport's held scope would keep re-asking the review read
   * on every reconnect for a seat nobody is reviewing.
   */
  it('tells the transport when the page lets the seat go', () => {
    const connection = drivable();
    const view = watchSession(connection, ORCHESTRATOR, true, { review: true });
    const stop = view.subscribe(() => {});
    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'e1', seq: 1 }));

    clearReview(connection, ORCHESTRATOR);
    expect(connection.declarations, 'the release crosses as a declaration').toEqual([
      { review: false },
    ]);
    expect(connection.refreshes, 'and nothing is asked for').toEqual([]);
    stop();
  });

  /** **One review read per open of a visited seat**, not one per mount and
   *  one for the record it was already holding. */
  it('asks one review read when it opens a seat it visited before', () => {
    const connection = drivable();
    const first = watchSession(connection, ORCHESTRATOR, true, { review: true });
    const stopFirst = first.subscribe(() => {});
    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'e1', seq: 1 }));
    stopFirst();
    clearReview(connection, ORCHESTRATOR);
    connection.refreshes.splice(0);

    const again = watchSession(connection, ORCHESTRATOR, true, { review: true });
    const stopAgain = again.subscribe(() => {});
    expect(connection.refreshes, 'the second open asks one read').toEqual([
      { review: true, ask: 'reread' },
    ]);

    // The answer lands and the held record moves on without another ask.
    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'e1', seq: 2 }));
    expect(connection.refreshes, 'and the answer asks nothing more').toEqual([
      { review: true, ask: 'reread' },
    ]);
    stopAgain();
  });

  /** **The intent is the seat's own**, so one seat's release leaves another's
   *  review read standing. */
  it("keeps one seat's intent out of another's", () => {
    const connection = drivable();
    const other: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'thread' };
    const first = watchSession(connection, ORCHESTRATOR, true, { review: true });
    const firstStop = first.subscribe(() => {});
    const second = watchSession(connection, other, true, { review: true });
    const secondStop = second.subscribe(() => {});
    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'orchestrator', seq: 1 }));
    connection.land(snapshotOf(other, {}, { epoch: 'thread', seq: 1 }));

    clearReview(connection, ORCHESTRATOR);
    rereadSeat(connection, other);
    expect(connection.refreshes.at(-1), 'the other seat keeps its own review scope').toEqual({
      review: true,
      ask: 'reread',
    });
    rereadSeat(connection, ORCHESTRATOR);
    expect(connection.refreshes.at(-1), 'and the seat it let go asks an ordinary read').toEqual({
      review: false,
      ask: 'reread',
    });
    firstStop();
    secondStop();
  });

  /**
   * **A review answer that lands after the page let the seat go installs no
   * diff and marks no review read.** The answer was asked by a page that is
   * gone, so the dropped diff must stay dropped rather than be reinstalled
   * behind the ordinary record.
   */
  it('drops a late review answer after the review page lets the seat go', () => {
    const connection = drivable();
    const view = watchSession(connection, ORCHESTRATOR, true, { review: true });
    const stop = view.subscribe(() => {});

    // The review open is still in flight when the page lets the seat go.
    clearReview(connection, ORCHESTRATOR);
    connection.land(snapshotOf(ORCHESTRATOR, { diff: reviewDiff }, { epoch: 'e1', seq: 1 }));

    expect(get(view).wire?.diff, 'a late review answer reinstalled the dropped diff').toBeNull();
    expect(get(view).review, 'a late review answer marked the record as a review read').toBe(false);
    stop();
  });

  /**
   * **A review read wanted mid-flight does not fire after the page let the
   * seat go.** The latched want is downgraded to an ordinary read, so the
   * answer landing for the page that left cannot ask a review read for nobody.
   */
  it('does not ask a review read latched before the review page lets the seat go', () => {
    const connection = drivable();
    const view = watchSession(connection, ORCHESTRATOR, true, { review: true });
    const stop = view.subscribe(() => {});

    rereadSeat(connection, ORCHESTRATOR, { review: true });
    expect(connection.refreshes, 'nothing is asked behind the ask in flight').toEqual([]);

    clearReview(connection, ORCHESTRATOR);
    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'e1', seq: 1 }));

    expect(
      connection.refreshes.some((ask) => ask.review === true),
      'a review read fired after the page let the seat go',
    ).toBe(false);
    stop();
  });

  /**
   * **Clearing the review scope keeps the rest of a latched want.** A review
   * want inherits a replacement a prior want latched, and clearReview
   * downgrades only the review flag: dropping the replacement lets a frame
   * naming that occupant buy a second read behind the one already carrying
   * it.
   */
  it('keeps a latched replacement when clearReview drops the review scope', () => {
    const connection = drivable();
    const view = watchSession(connection, ORCHESTRATOR, true);
    const stop = view.subscribe(() => {});

    // The open ask is still in flight when a replacement frame latches the
    // replace want and the page asks its own review read behind it; then the
    // page lets the seat go.
    connection.land(updateOf(occupant('e2')));
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    clearReview(connection, ORCHESTRATOR);

    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'e1', seq: 1 }));
    expect(connection.refreshes, 'the downgraded want asked one ordinary read').toEqual([
      { review: false, ask: 'reread' },
    ]);

    // The follow-up ask still carries the replacement, so the frame naming
    // that occupant joins it rather than buying a second read behind it.
    connection.land(updateOf(occupant('e2')));
    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'e2', seq: 1 }));
    expect(connection.refreshes, 'the covered replacement asked a second read').toEqual([
      { review: false, ask: 'reread' },
    ]);
    stop();
  });

  /**
   * **An outrun review answer after the page let the seat go keeps the diff
   * dropped.** A frame carried the record past the answer's encode point, so
   * the answer is absorbed for its slices only, and its diff belongs to the
   * review page that left.
   */
  it('keeps the diff dropped when an outrun review answer lands after clearReview', () => {
    const connection = drivable();
    const view = watchSession(connection, ORCHESTRATOR, true, { review: true });
    const stop = view.subscribe(() => {});
    connection.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, diff: reviewDiff },
        { epoch: 'one', seq: 1 },
      ),
    );
    expect(get(view).wire?.diff?.base, 'precondition: the diff is held').toEqual({
      state: 'local',
    });
    connection.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('hello') } }, 1));
    paint();

    // The review read is in flight when a frame carries the record past its
    // encode point and the page lets the seat go.
    rereadSeat(connection, ORCHESTRATOR, { review: true });
    connection.land(frameOf({ chat_appended: { key: ORCHESTRATOR, msg: spoke('more', 'u2') } }, 2));
    paint();
    clearReview(connection, ORCHESTRATOR);
    connection.land(
      snapshotOf(
        ORCHESTRATOR,
        { conversation: { turns: [], compaction_count: 0 }, diff: reviewDiff },
        { epoch: 'one', seq: 1 },
      ),
    );
    paint();

    expect(
      get(view).wire?.diff,
      'a late outrun review answer reinstalled the dropped diff',
    ).toBeNull();
    expect(get(view).review, 'a late outrun review answer marked the record as a review read').toBe(
      false,
    );
    stop();
  });

  /**
   * **Letting go of a review page before any record landed is safe.** The
   * seat holds no record yet, so there is no diff to drop and nothing throws.
   */
  it('lets a review page go before a record ever lands', () => {
    const connection = drivable();
    const view = watchSession(connection, ORCHESTRATOR, true, { review: true });
    const stop = view.subscribe(() => {});

    expect(
      () => clearReview(connection, ORCHESTRATOR),
      'clearReview threw on a seat with no record',
    ).not.toThrow();
    expect(get(view).wire, 'a record materialised from no answer').toBeNull();
    stop();
  });

  /**
   * **A record that carries no diff is left alone.** Letting the review page
   * go drops only a held diff; with none held the record keeps its identity
   * and nothing throws.
   */
  it('leaves a record with no diff intact when the review page lets the seat go', () => {
    const connection = drivable();
    const view = watchSession(connection, ORCHESTRATOR, true, { review: true });
    const stop = view.subscribe(() => {});
    connection.land(snapshotOf(ORCHESTRATOR, { diff: null }, { epoch: 'e1', seq: 1 }));
    const before = get(view).wire;
    expect(before, 'precondition: the record landed without a diff').not.toBeNull();
    expect(before?.diff, 'precondition: the record has no diff').toBeNull();

    expect(
      () => clearReview(connection, ORCHESTRATOR),
      'clearReview threw on a record with no diff',
    ).not.toThrow();
    expect(get(view).wire, 'a record with no diff was rebuilt').toBe(before);
    expect(get(view).wire?.diff, 'the record lost its diff field').toBeNull();
    stop();
  });
});

describe('an occupant change settles a saved place with no live Chat', () => {
  const key = subjectKey({ session: ORCHESTRATOR });
  const anchor = { key: 'turn-1', into: 4 };
  const pageOf = (): ServerMessage => ({
    kind: 'page',
    conversation: ORCHESTRATOR,
    turns: [],
    cursor: null,
  });
  const liveChat = (connection: Driveable): (() => void) => {
    // A real Chat, left unstarted: a started Chat would hear the frame and run
    // the abandon itself, while these cases observe that the live-stream path
    // leaves the abandon to the live Chat.
    const chat = new Chat(connection, ORCHESTRATOR);
    conversationsFor(connection).live.set(key, {
      connection,
      chat,
      stop: () => undefined,
    });
    return () => {
      conversationsFor(connection).live.delete(key);
    };
  };

  afterEach(() => {
    places.forget(key);
  });

  it('drops a place recorded before any occupant id when a session_replaced names one', () => {
    const connection = drivable();
    const seat = watch(connection);
    places.keep(key, null, anchor);

    connection.land(updateOf({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } }));

    expect(places.of(key), 'the null-session place goes with the announcement').toBeUndefined();
    seat.stop();
  });

  it('keeps a place recorded with the same id when a same-id re-spawn announces it', () => {
    const connection = drivable();
    const seat = watch(connection);
    places.keep(key, 'same', anchor);

    connection.land(updateOf({ session_replaced: { key: ORCHESTRATOR, session_id: 'same' } }));

    expect(places.of(key), 'the same occupant keeps its place').toBeDefined();
    seat.stop();
  });

  it('drops a place recorded before any id when a snapshot moves the seat epoch', () => {
    const connection = drivable();
    const seat = watch(connection);
    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'first', seq: 1 }));
    places.keep(key, null, anchor);

    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'second', seq: 1 }));

    expect(places.of(key), 'the new epoch is another conversation').toBeUndefined();
    seat.stop();
  });

  it('keeps a place recorded before any id when the first snapshot names the occupant', () => {
    const connection = drivable();
    const seat = watch(connection);
    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: null, seq: 1 }));
    places.keep(key, null, anchor);

    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'first', seq: 1 }));

    expect(places.of(key)?.session, 'the place stays unassigned until a real change').toBeNull();
    expect(places.of(key), 'the first identified epoch is not an occupant change').toMatchObject({
      session: null,
      anchor,
    });

    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'second', seq: 1 }));
    expect(places.of(key), 'a later real replacement still settles it').toBeUndefined();
    seat.stop();
  });

  it('keeps the place when a snapshot names no occupant id', () => {
    const connection = drivable();
    const seat = watch(connection);
    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'first', seq: 1 }));
    places.keep(key, 'first', anchor);

    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: null, seq: 1 }));

    expect(places.of(key), 'a snapshot with no id cannot settle the place').toBeDefined();
    seat.stop();
  });

  it('abandons an evicted seat asks when session_replaced announces a new occupant', () => {
    const connection = drivable();
    const seat = watch(connection);
    const superseded = noteAsk(connection, key);
    forgetAsk(connection, key, superseded, { direction: 'older', before: 'c0' });
    const live = noteAsk(connection, key);

    connection.land(updateOf({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } }));

    expect(conversationsFor(connection).live.has(key), 'precondition: no live Chat').toBe(false);
    expect(retireFor(connection, pageOf()), 'the superseded tombstone is forgotten').toEqual({
      token: superseded,
      state: 'forgotten',
      meta: null,
    });
    expect(retireFor(connection, pageOf()), 'the live ask is forgotten too').toEqual({
      token: live,
      state: 'forgotten',
      meta: null,
    });
    seat.stop();
  });

  it('abandons an evicted seat asks when a snapshot moves the epoch', () => {
    const connection = drivable();
    const seat = watch(connection);
    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'first', seq: 1 }));
    const superseded = noteAsk(connection, key);
    forgetAsk(connection, key, superseded, { direction: 'older', before: 'c0' });
    const live = noteAsk(connection, key);

    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'second', seq: 1 }));

    expect(retireFor(connection, pageOf()), 'the superseded tombstone is forgotten').toEqual({
      token: superseded,
      state: 'forgotten',
      meta: null,
    });
    expect(retireFor(connection, pageOf()), 'the live ask is forgotten too').toEqual({
      token: live,
      state: 'forgotten',
      meta: null,
    });
    seat.stop();
  });

  it('keeps an evicted seat asks when the first snapshot names the epoch', () => {
    const connection = drivable();
    const seat = watch(connection);
    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: null, seq: 1 }));
    const superseded = noteAsk(connection, key);
    forgetAsk(connection, key, superseded, { direction: 'older', before: 'c0' });

    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'first', seq: 1 }));

    expect(
      retireFor(connection, pageOf()),
      'the first identification is no occupant change',
    ).toEqual({
      token: superseded,
      state: 'superseded',
      meta: { direction: 'older', before: 'c0' },
    });
    seat.stop();
  });

  it('leaves the abandon to a live Chat on session_replaced', () => {
    const connection = drivable();
    const seat = watch(connection);
    const token = noteAsk(connection, key);
    forgetAsk(connection, key, token, { direction: 'older', before: 'c0' });
    const stopChat = liveChat(connection);

    try {
      connection.land(updateOf({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } }));
      expect(retireFor(connection, pageOf()), 'the live Chat owns the abandon').toEqual({
        token,
        state: 'superseded',
        meta: { direction: 'older', before: 'c0' },
      });
    } finally {
      stopChat();
      seat.stop();
    }
  });

  it('leaves the abandon to a live Chat when a snapshot moves the epoch', () => {
    const connection = drivable();
    const seat = watch(connection);
    connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'first', seq: 1 }));
    const token = noteAsk(connection, key);
    forgetAsk(connection, key, token, { direction: 'newest', before: null });
    const stopChat = liveChat(connection);

    try {
      connection.land(snapshotOf(ORCHESTRATOR, {}, { epoch: 'second', seq: 1 }));
      expect(retireFor(connection, pageOf()), 'the live Chat owns the abandon').toEqual({
        token,
        state: 'superseded',
        meta: { direction: 'newest', before: null },
      });
    } finally {
      stopChat();
      seat.stop();
    }
  });
});

describe("the file's own waits", () => {
  /**
   * **A wait that expires fails by name.** Its 60 x 5 ms predecessor returned
   * silently, so a load-induced miss surfaced later as an unexplained
   * assertion that named nothing about what never arrived - the shape
   * `socket.test.ts`'s waits were already fixed out of.
   */
  it('names what it waited for when the budget runs out', async () => {
    await expect(until(() => false, 'a condition that never holds', 20)).rejects.toThrow(
      'timed out waiting for a condition that never holds',
    );
    await expect(settle(20)).rejects.toThrow("timed out waiting for the seat's record to draw");
  });
});
