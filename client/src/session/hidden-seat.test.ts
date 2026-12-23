// @vitest-environment jsdom
/**
 * The hidden-seat loop, reproduced over the real page connection.
 *
 * A page that hid before its seat snapshot landed was re-asked on a timer for
 * as long as the store stayed loading. The subscription promise removes the
 * timer: the page asks once and waits for the server answer. This also pins
 * the recovery path: killing the socket reconnects and the shown seat
 * re-subscribes and anchors on the fresh snapshot with no user action.
 */
import { createRequire } from 'node:module';

import type { AddressInfo, RawData, WebSocket as PeerSocket, WebSocketServer as Server } from 'ws';
import { get } from 'svelte/store';
import { afterEach, describe, expect, it, vi } from 'vitest';

/**
 * `ws` by its CommonJS entry, because this file runs in jsdom and the
 * package's `browser` field resolves the import to a client-only shim with no
 * server in it. The page needs a DOM and a real socket, and this is the one
 * line that gets both.
 */
const { WebSocketServer, WebSocket: ClientSocket } = createRequire(import.meta.url)('ws') as {
  WebSocketServer: typeof Server;
  WebSocket: unknown;
};
(globalThis as { WebSocket?: unknown }).WebSocket = ClientSocket;

import sessionFixture from '../dev/fixtures/session.json';
import { clearAsks } from '../perf';
import { subjectKey, type ClientMessage, type ServerMessage, type Subject } from '../protocol';
import { connect, RETRY_MS, type Connection } from '../socket';
import { DEFAULT_SETTINGS, type SessionSlot } from '../wire/types';
import { watchSession, type SessionRead } from './live';

const slot: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
const subject: Subject = { session: slot };

// A case advances the fake clock 185 s, so the file's deadline is the real
// socket hops plus a generous belt.
vi.setConfig({ testTimeout: 20_000 });

const realSetTimeout = globalThis.setTimeout.bind(globalThis);

function realSleep(ms: number): Promise<void> {
  return new Promise((resolve) => realSetTimeout(resolve, ms));
}

/** Wait until `ok` holds, on the real clock rather than the fake one. */
async function realUntil(ok: () => boolean, what: string): Promise<void> {
  for (let tries = 0; tries < 1_000; tries += 1) {
    if (ok()) return;
    await realSleep(5);
  }
  throw new Error(`timed out waiting for ${what}`);
}

function text(data: RawData): string {
  if (Array.isArray(data)) return Buffer.concat(data).toString('utf8');
  if (data instanceof ArrayBuffer) return Buffer.from(data).toString('utf8');
  return data.toString('utf8');
}

/**
 * A forge that greets, answers dictate, and holds every seat subscribe open.
 *
 * **The greeting names a low protocol on purpose.** The case advances the
 * fake clock 185 s while the seat subscribe stays unanswered, so the quiet
 * liveness beat fires every 15 s; the server below answers each `ping` with
 * `pong` so the link stays open. Keeping the old version number means a
 * reintroduced protocol gate would leave the liveness timer unarmed and fail
 * the timer assertion. The probe is not the subject here; the timed seat
 * re-ask is.
 */
async function seatServer() {
  const server = new WebSocketServer({ host: '127.0.0.1', port: 0 });
  await new Promise((resolve) => server.once('listening', resolve));
  const { port } = server.address() as AddressInfo;
  const received: ClientMessage[] = [];
  const sockets = new Set<PeerSocket>();
  server.on('connection', (socket) => {
    sockets.add(socket);
    socket.on('close', () => sockets.delete(socket));
    socket.send(
      JSON.stringify({
        kind: 'greeting',
        version: 19,
        settings: DEFAULT_SETTINGS,
      } satisfies ServerMessage),
    );
    socket.on('message', (data: RawData) => {
      const message = JSON.parse(text(data)) as ClientMessage;
      received.push(message);
      if (message.kind === 'ping') {
        socket.send(JSON.stringify({ kind: 'pong' } satisfies ServerMessage));
        return;
      }
      // The connection's own dictation subscription is answered so it holds
      // no store waiting; the seat is never answered here.
      if (message.kind === 'subscribe' && message.what === 'dictate') {
        socket.send(
          JSON.stringify({
            kind: 'snapshot',
            subject: 'dictate',
            ask: message.ask,
            data: null,
          } satisfies ServerMessage),
        );
      }
    });
  });
  return {
    url: `ws://127.0.0.1:${port}/socket`,
    received,
    /** Say one frame to whichever socket is live now. */
    send(message: ServerMessage) {
      for (const socket of sockets) {
        if (socket.readyState === 1) socket.send(JSON.stringify(message));
      }
    },
    /** Drop every socket, as a lost network would. */
    drop() {
      for (const socket of sockets) socket.terminate();
      sockets.clear();
    },
    async close() {
      for (const socket of sockets) socket.terminate();
      await new Promise((resolve) => server.close(resolve));
    },
  };
}

const opened: Connection[] = [];
const servers: Awaited<ReturnType<typeof seatServer>>[] = [];
const stops: (() => void)[] = [];

afterEach(async () => {
  vi.useRealTimers();
  for (const stop of stops.splice(0)) stop();
  for (const connection of opened.splice(0)) connection.close();
  for (const server of servers.splice(0)) await server.close();
  clearAsks();
  delete (document as { hidden?: unknown }).hidden;
});

describe('a hidden seat waiting for its first record', () => {
  it('makes no whole-seat read across four slow beats, then re-subscribes on reconnect', async () => {
    const server = await seatServer();
    servers.push(server);
    // Fake timers before the connection opens, so every client timer the
    // subscribe and reconnect arm is on the test clock.
    vi.useFakeTimers();
    const connection = connect(server.url);
    opened.push(connection);
    await realUntil(() => connection.status() === 'open', 'the socket to open');
    await realUntil(() => connection.serverProtocol() !== null, 'the greeting');
    await realUntil(
      () => connection.store('dictate')?.state().kind === 'ready',
      'the dictate subscription to be answered',
    );

    const want = subjectKey(subject);
    const seatAsks = (): Extract<ClientMessage, { kind: 'subscribe' }>[] =>
      server.received.filter(
        (message): message is Extract<ClientMessage, { kind: 'subscribe' }> =>
          message.kind === 'subscribe' && subjectKey(message.what) === want,
      );
    const seatUnsubscribes = (): Extract<ClientMessage, { kind: 'unsubscribe' }>[] =>
      server.received.filter(
        (message): message is Extract<ClientMessage, { kind: 'unsubscribe' }> =>
          message.kind === 'unsubscribe' && subjectKey(message.what) === want,
      );
    const seatMores = (): Extract<ClientMessage, { kind: 'more' }>[] =>
      server.received.filter(
        (message): message is Extract<ClientMessage, { kind: 'more' }> =>
          message.kind === 'more' &&
          message.conversation.org === slot.org &&
          message.conversation.project === slot.project &&
          message.conversation.label === slot.label,
      );

    expect(seatAsks(), 'precondition: no seat ask yet').toHaveLength(0);

    const view = watchSession(connection, slot, false);
    const seen: SessionRead[] = [];
    const stop = view.subscribe((read) => seen.push(read));
    stops.push(stop);
    await realUntil(() => seatAsks().length === 1, 'the seat subscribe');
    expect(seatAsks(), 'the seat subscribed once').toHaveLength(1);
    expect(get(view).wire, 'nothing has answered the seat').toBeNull();
    expect(connection.store(subject)?.state().kind, 'the stored seat is loading').toBe('loading');

    // The page hides before an answer would have arrived.
    Object.defineProperty(document, 'hidden', { configurable: true, value: true });

    // **Count the pongs, not a timestamp.** Every ping's pong must be read
    // before the next advance: the liveness beat re-arms on each inbound
    // frame, so one 60 s advance can complete several ping/pong round trips,
    // and the last ping's 65 s deadline would otherwise reach the next
    // advance. Only the pongs reply during this loop.
    let heardFrames = 0;
    stops.push(
      connection.onHeard(() => {
        heardFrames += 1;
      }),
    );

    // The beats land at 5 s, 65 s, 125 s and 185 s on the test clock.
    for (const beat of [5_000, 60_000, 60_000, 60_000]) {
      const pingsBefore = server.received.filter((message) => message.kind === 'ping').length;
      const heardBefore = heardFrames;
      await vi.advanceTimersByTimeAsync(beat);
      // A frame-ordered barrier: the server receiving this showing proves any
      // frame a timer sent earlier already reached it on the same socket.
      const barriers = server.received.filter((message) => message.kind === 'showing').length;
      connection.showing(null);
      await realUntil(
        () =>
          server.received.filter((message) => message.kind === 'showing').length === barriers + 1,
        'the barrier frame',
      );
      const pingsNow = server.received.filter((message) => message.kind === 'ping').length;
      if (pingsNow > pingsBefore) {
        const pongs = pingsNow - pingsBefore;
        await realUntil(() => heardFrames >= heardBefore + pongs, 'the pongs to be read');
      }
      expect(seatAsks(), 'a hidden loading seat re-asked the whole seat').toHaveLength(1);
      expect(seatUnsubscribes(), 'a hidden loading seat gave up its subscription').toEqual([]);
      expect(seatMores(), 'a hidden loading seat asked for a page').toEqual([]);
      expect(get(view).wire, 'nothing answered while hidden').toBeNull();
      expect(connection.store(subject)?.state().kind, 'the stored seat is still loading').toBe(
        'loading',
      );
      expect(vi.getTimerCount(), 'only the liveness beat is armed, not a timed seat re-ask').toBe(
        1,
      );
    }

    // The snapshot lands: the store is ready and the record is drawn.
    const firstAsk = seatAsks()[0]?.ask;
    if (typeof firstAsk !== 'number') throw new Error('the seat subscribe carried no ask id');
    const firstRecord = {
      ...sessionFixture,
      header: { ...sessionFixture.header, session_id: 'occ-1', seq: 1 },
    };
    server.send({ kind: 'snapshot', subject, ask: firstAsk, data: firstRecord });
    await realUntil(() => get(view).wire?.header.session_id === 'occ-1', 'the first record');
    expect(connection.store(subject)?.state().kind, 'the seat store is ready').toBe('ready');
    expect(get(view).loading, 'the seat is no longer loading').toBe(false);
    expect(get(view).refused, 'no refusal is drawn').toBeNull();
    expect(get(view).wire?.header.seq, 'the record is the one the snapshot named').toBe(1);
    expect(seen.length, 'the page was handed the record').toBeGreaterThan(0);

    // Kill the socket: the page reconnects and the shown seat re-subscribes
    // and anchors on the fresh snapshot with no user action.
    server.drop();
    await realUntil(() => connection.status() !== 'open', 'the drop to be seen');
    expect(connection.status(), 'the dropped link is reconnecting').toBe('connecting');
    await vi.advanceTimersByTimeAsync(RETRY_MS);
    await realUntil(() => connection.status() === 'open', 'the reconnect');
    await realUntil(() => seatAsks().length === 2, 'the shown seat to re-subscribe');
    const secondAsk = seatAsks()[1]?.ask;
    if (typeof secondAsk !== 'number') throw new Error('the re-subscribe carried no ask id');
    const fresh = {
      ...sessionFixture,
      header: { ...sessionFixture.header, session_id: 'occ-2', seq: 3 },
    };
    server.send({ kind: 'snapshot', subject, ask: secondAsk, data: fresh });
    await realUntil(() => get(view).wire?.header.session_id === 'occ-2', 'the fresh record');
    expect(get(view).wire?.header.seq, 'the fresh snapshot anchored the seat').toBe(3);
    expect(connection.store(subject)?.state().kind, 'the reconnected seat is ready').toBe('ready');
    expect(get(view).loading, 'the reconnected seat is no longer loading').toBe(false);
  });
});
