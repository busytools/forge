// Bare, because this file runs in the node environment: under jsdom the same
// import lands on ws's browser shim, which throws, which is why the shell's
// test requires it through node instead. Do not set this file's environment
// to jsdom, and do not write the directive that would: that breaks this line.
import { gzipSync } from 'node:zlib';

import { type AddressInfo, type RawData, WebSocketServer } from 'ws';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { get } from 'svelte/store';

import { clearAsks, noteSnapshot, noteSubscribe, peekAsk } from './perf';
import { noteAsk } from './ask-ledger';
import { pendingAsksFor } from './ask-ledger.testing';
import { ownSettingsFrame, settingsFrame } from './shell/settings-frame';
import {
  browserAudioFrame,
  ChunkDrainTimeout,
  connect,
  DIAL_BOUND_MS,
  inflate,
  LIVENESS_DEAD_MS,
  LIVENESS_EVERY_MS,
  MAX_INFLATED_BYTES,
  RETRY_MS,
  type BrowserFrame,
  type Connection,
  type ConnectionStatus,
} from './socket';
import { onRefusal, NOT_SENT, type Refusal } from './refusals';
import { openJournal, takeJournal } from './eviction-journal';
import {
  PROTOCOL_VERSION,
  RELEASED_BEFORE_ANSWER,
  slotOf,
  subjectKey,
  type AskEvent,
  type ClientMessage,
  type ServerMessage,
  type Subject,
} from './protocol';
import { DEFAULT_AXES } from './session/wire';
import { DEFAULT_SETTINGS, type SessionSlot } from './wire/types';

/**
 * **The perf log is the shell's file (#2513).** The switch gap's marks are
 * taken in this module, and their wiring is asserted without a running probe:
 * the probe itself only starts under the shell.
 */
vi.mock('./perf', async (importOriginal) => {
  const real = await importOriginal<typeof import('./perf')>();
  return { ...real, noteSubscribe: vi.fn(), noteSnapshot: vi.fn() };
});

const mockSubscribe = vi.mocked(noteSubscribe);
const mockSnapshot = vi.mocked(noteSnapshot);

/** The page's sound, captured: the socket's job is the decoding, not the audio. */
const audio = vi.hoisted(() => ({ playSamples: vi.fn() }));
vi.mock('./browser/audio', () => ({ playSamples: audio.playSamples }));

/** A forge that speaks the protocol and nothing else. */
async function stubServer() {
  // **A `::` listener can share a port with a v4 one**, and the page's v4 dial
  // then lands on that process; bind the address the page dials.
  const server = new WebSocketServer({ host: '127.0.0.1', port: 0 });
  await new Promise((resolve) => server.once('listening', resolve));
  const { port } = server.address() as AddressInfo;

  const sockets = new Set<import('ws').WebSocket>();
  /** The URL each dial carried, so a test can read what the page declared. */
  const dials: string[] = [];
  server.on('connection', (socket, request) => {
    dials.push(request.url ?? '');
    sockets.add(socket);
    socket.on('close', () => sockets.delete(socket));
  });

  /** Everything the client has sent, in order. */
  const received: ClientMessage[] = [];
  /** How many times the page took its own dictate subscription. */
  let dictateSubscribes = 0;
  /** Every binary frame the client sent, in order - the dictation's audio. */
  const binary: Buffer[] = [];
  /** Both kinds in ONE log, in arrival order. */
  const arrivals: ({ kind: 'json'; message: ClientMessage } | { kind: 'frame'; bytes: Buffer })[] =
    [];
  server.on('connection', (socket) => {
    socket.on('message', (data: RawData, isBinary: boolean) => {
      if (isBinary) {
        const bytes = Buffer.isBuffer(data) ? data : Buffer.from(data as ArrayBuffer);
        binary.push(bytes);
        arrivals.push({ kind: 'frame', bytes });
        return;
      }
      const message = JSON.parse(frame(data)) as ClientMessage;
      // **The page's automatic dictate subscription is answered here, and
      // kept out of the logs.** The connection takes it when the socket
      // opens, ahead of whatever a case subscribes; every case below counts
      // the messages ITS asks produce, so mixing this one in would move every
      // count by one. Its own behaviour is pinned by its own case, which
      // reads `dictateSubscribes`.
      if (message.kind === 'subscribe' && message.what === 'dictate') {
        dictateSubscribes += 1;
        socket.send(
          JSON.stringify({ kind: 'snapshot', subject: 'dictate', ask: message.ask, data: null }),
        );
        return;
      }
      received.push(message);
      arrivals.push({ kind: 'json', message });
    });
  });

  return {
    url: `ws://127.0.0.1:${port}/socket`,
    received,
    binary,
    arrivals,
    dials,
    dictateSubscribes: () => dictateSubscribes,
    /** Say something to every client attached. */
    send(message: ServerMessage) {
      for (const socket of sockets) socket.send(JSON.stringify(message));
    },
    /** One relayed browser frame, as the server sends it: kind tag, the
     *  host's 18-byte header, then the encoded pixels. */
    sendFrame(frame: {
      profile: number;
      tab: number;
      seq: number;
      width: number;
      height: number;
      key: boolean;
      page_width: number;
      page_height: number;
      bytes: Uint8Array;
    }) {
      const bytes = Buffer.alloc(19 + frame.bytes.length);
      bytes[0] = 1;
      bytes.writeUInt16LE(frame.profile, 1);
      bytes.writeUInt16LE(frame.tab, 3);
      bytes.writeUInt32LE(frame.seq, 5);
      bytes.writeUInt16LE(frame.width, 9);
      bytes.writeUInt16LE(frame.height, 11);
      bytes[13] = 1;
      bytes[14] = frame.key ? 1 : 0;
      bytes.writeUInt16LE(frame.page_width, 15);
      bytes.writeUInt16LE(frame.page_height, 17);
      Buffer.from(frame.bytes).copy(bytes, 19);
      for (const socket of sockets) socket.send(bytes);
    },
    /** One frame exactly as given, for a frame that is not JSON at all. */
    raw(text: string) {
      for (const socket of sockets) socket.send(text);
    },
    /** A binary frame exactly as given, for one this page cannot read. */
    sendBinary(bytes: Buffer) {
      for (const socket of sockets) socket.send(bytes);
    },
    /** Drop every client, as a server restart or a lost network would. */
    drop() {
      for (const socket of sockets) socket.terminate();
    },
    async close() {
      for (const socket of sockets) socket.terminate();
      await new Promise((resolve) => server.close(resolve));
    },
  };
}

/** One frame as text. Everything here is JSON, which `ws` hands over as a Buffer. */
function frame(data: RawData): string {
  if (Array.isArray(data)) return Buffer.concat(data).toString('utf8');
  if (data instanceof ArrayBuffer) return Buffer.from(data).toString('utf8');
  return data.toString('utf8');
}

/**
 * One browser audio packet as the server sends it: kind 2, the 13-byte
 * profile/tab/sequence/rate/channels header, then interleaved i16 samples.
 */
function audioFrame(packet: {
  profile: number;
  tab: number;
  seq: number;
  rate: number;
  channels: number;
  samples: number[];
}): Buffer {
  const bytes = Buffer.alloc(14 + packet.samples.length * 2);
  bytes[0] = 2;
  bytes.writeUInt16LE(packet.profile, 1);
  bytes.writeUInt16LE(packet.tab, 3);
  bytes.writeUInt32LE(packet.seq, 5);
  bytes.writeUInt32LE(packet.rate, 9);
  bytes[13] = packet.channels;
  packet.samples.forEach((sample, index) => bytes.writeInt16LE(sample, 14 + index * 2));
  return bytes;
}

/** The commands among what the server received, which is where `reply_to` is decided. */
function commands(received: ClientMessage[]) {
  return received.filter(
    (message): message is Extract<ClientMessage, { kind: 'command' }> => message.kind === 'command',
  );
}

/** A condition's poll budget: the round trips a check waits on, over loopback. */
const POLL_MS = 3_000;

/**
 * The worst a socket open has measured on a saturated machine: about 19 s,
 * under five concurrent threads (#2273). `MAX_RETRY_MS` bounds the backoff
 * BETWEEN attempts, not how long one open takes on a machine like that.
 */
const OBSERVED_OPEN_MS = 19_000;

/**
 * The belt on an open: that sighting with the margin the oversized-frame
 * bound in the desktop half takes (26 s over the same 19 s). It stays well
 * above `POLL_MS`, or the status wait would fail a live connection whose
 * reconnect simply outlasted the poll budget.
 */
const OPEN_BELT_MS = OBSERVED_OPEN_MS + 7_000;

// A test here can carry six polls behind its connect's open, so the file's own
// deadline is that sum rather than vitest's five-second default, which leaves
// nothing for the test's own work once two of them run long.
vi.setConfig({ testTimeout: OPEN_BELT_MS + POLL_MS * 6 + 5_000 });

/** Wait until `check` holds, or fail rather than hang. */
async function until(check: () => boolean, what: string) {
  const deadline = Date.now() + POLL_MS;
  while (Date.now() < deadline) {
    if (check()) return;
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  throw new Error(`timed out waiting for ${what}`);
}

/**
 * Hold a window open, for a claim that nothing happened.
 *
 * **This waits on nothing drawing**: the case has already seen what it wants,
 * and what the window buys is the span in which a stray re-ask, a second
 * delivery or a warning would land. Only an absence needs it; anything that
 * can be waited for is waited for with `until`.
 */
async function quiet(ms: number): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, ms));
}

/**
 * Wait for the connection to report `wanted`, from the connection's own status
 * stream rather than from polls.
 *
 * A wait on an open can ride a drop: the socket reconnects on a backoff
 * (`RETRY_MS` doubling to `MAX_RETRY_MS`), which outlasts any budget a
 * saturated machine is read with - and then a healthy reconnect is reported as
 * a timeout. The status is the connection's own answer, and `closed` is the one
 * it will not come back from, so that fails by name. The deadline is the belt
 * for a connection that goes quiet without reporting a status at all.
 */
function untilStatus(conn: Connection, wanted: ConnectionStatus, what: string): Promise<void> {
  return new Promise((resolve, reject) => {
    let settled = false;
    let off = (): void => {};
    const settle = (why?: string): void => {
      if (settled) return;
      settled = true;
      off();
      if (why === undefined) resolve();
      else reject(new Error(why));
    };
    off = conn.onStatus((status) => {
      if (status !== wanted && status !== 'closed') return;
      settle(status === wanted ? undefined : `${what}: the connection reported ${status}`);
    });
    // Read AFTER the subscribe: a status that landed between the two would
    // otherwise be waited for forever.
    const now = conn.status();
    if (now === wanted) settle();
    else if (now === 'closed') settle(`${what}: the connection reported closed`);
    // The belt for a connection that goes quiet without reporting a status -
    // generous on purpose: a reconnect on a saturated machine has been
    // measured past nine seconds and is still healthy, so a tighter one would
    // report a live connection as a timeout, which is the whole shape here.
    setTimeout(() => settle(`timed out waiting for ${what}`), OPEN_BELT_MS);
  });
}

/**
 * The span an absence is claimed over: two of the connection's own retry
 * beats, which is where a re-ask after a drop would arrive.
 */
const ABSENCE_MS = RETRY_MS * 2;

/** A short reply bound, injected: the shipping figure is ten seconds. */
const SHORT_REPLY_BOUND_MS = 40;

const HOME: Subject = 'home';
const BOARD: Subject = { board: { org: 'TestOrg', name: 'proj' } };
const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

const opened: Connection[] = [];
const servers: Awaited<ReturnType<typeof stubServer>>[] = [];

afterEach(async () => {
  vi.restoreAllMocks();
  // The ask registry is one page's run; a case must not inherit another's
  // outstanding read (#aa9ff6bf).
  clearAsks();
  for (const conn of opened.splice(0)) conn.close();
  for (const server of servers.splice(0)) await server.close();
});

async function connected() {
  const server = await stubServer();
  servers.push(server);
  const conn = connect(server.url);
  opened.push(conn);
  await untilStatus(conn, 'open', 'the socket to open');
  // **The connection's own dictate answer is read before the case starts.**
  // It is taken at open, and a snapshot still in flight would land as a
  // second frame inside every listener the case registers - moving each
  // count this file reads by one.
  await until(
    () => conn.store('dictate')?.state().kind === 'ready',
    'the dictate subscription to be answered',
  );
  return { server, conn };
}

describe('the connection', () => {
  /**
   * A store holds the snapshot it was answered with AND the updates that
   * followed, because a view redraws from either: the snapshot is the whole
   * subject and an update is one change to it. Both updates, in order - a
   * store that replaced would hold one and read as complete.
   */
  it('holds a snapshot per subject and appends the updates that follow', async () => {
    const { server, conn } = await connected();
    conn.subscribe(HOME);
    await until(() => server.received.length === 1, 'the subscribe to arrive');

    server.send({ kind: 'snapshot', subject: HOME, ask: 2, data: { projects: [] } });
    // Unit variants cross as their name alone, not as a `kind` field.
    server.send({ kind: 'update', update: 'catalog_loaded' });
    server.send({ kind: 'update', update: 'dictate_availability' });

    const store = conn.store(HOME);
    await until(() => (store?.updates().length ?? 0) === 2, 'both updates');
    expect(store?.snapshot()).toEqual({ projects: [] });
    expect(store?.updates()).toEqual(['catalog_loaded', 'dictate_availability']);
    expect(store?.state()).toEqual({ kind: 'ready' });
  });

  /**
   * **A pushed snapshot is the server's current full record.** It answers no
   * ask, spends no awaiting entry and raises no unknown-ask report; the store
   * is seeded and the perf record marks it a push.
   */
  it('accepts a pushed snapshot without an ask and seeds the store', async () => {
    const { server, conn } = await connected();
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      mockSnapshot.mockClear();
      const store = conn.subscribe(HOME); // ask 2
      await until(() => server.received.length === 1, 'the subscribe');
      server.send({
        kind: 'snapshot',
        subject: HOME,
        push: 'session',
        data: { projects: ['pushed'] },
      });
      await until(() => store.state().kind === 'ready', 'the pushed snapshot to seed the store');
      expect(store.snapshot()).toEqual({ projects: ['pushed'] });
      expect(
        warned.mock.calls.flat().join(' '),
        'a push is not an ask this client cannot account for',
      ).not.toContain('cannot account');
      const mark = mockSnapshot.mock.calls.find(([subject]) => subject === HOME);
      expect(mark?.[3], 'a pushed snapshot crossed the wire').toBe('wire');
      expect(mark?.[4], 'and says it is a snapshot').toBe('snapshot');
      expect(mark?.[5], 'with the push label').toBe(true);

      // The ask the push did not answer is still outstanding: its own
      // refusal still lands on this store.
      server.send({ kind: 'error', what: 'subscribe', why: 'gone now', ask: 2 });
      await until(() => store.state().kind === 'refused', 'the ask to still be tracked');
    } finally {
      warned.mockRestore();
    }
  });

  /**
   * **A wire snapshot carries exactly one of `ask` and `push`.** One with
   * both, or with neither, is reported and dropped: it seeds nothing, reaches
   * no listener, and consumes no awaiting ask.
   */
  it('reports and drops a snapshot with both or neither identity', async () => {
    const { server, conn } = await connected();
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      const store = conn.subscribe(HOME); // ask 2
      await until(() => server.received.length === 1, 'the subscribe');
      const seen: ServerMessage[] = [];
      conn.onMessage((message) => seen.push(message));

      server.send({
        kind: 'snapshot',
        subject: HOME,
        ask: 2,
        push: 'replacement',
        data: { projects: ['both'] },
      });
      await until(
        () => warned.mock.calls.some((call) => String(call[0]).includes('both')),
        'the both-identity report',
      );
      server.send({ kind: 'snapshot', subject: HOME, data: { projects: ['neither'] } });
      await until(
        () => warned.mock.calls.some((call) => String(call[0]).includes('neither')),
        'the neither-identity report',
      );

      expect(
        seen.filter((message) => message.kind === 'snapshot'),
        'a dropped snapshot reached a listener',
      ).toEqual([]);
      expect(store.state(), 'the store was seeded by a dropped snapshot').toEqual({
        kind: 'loading',
      });
      // The ask the both frame named was not consumed either.
      server.send({ kind: 'error', what: 'subscribe', why: 'gone now', ask: 2 });
      await until(() => store.state().kind === 'refused', 'the ask to stay outstanding');
    } finally {
      warned.mockRestore();
    }
  });

  /**
   * **A wire snapshot's push marker is one of the two sources this client
   * knows.** A frame carrying an unknown value or a null push is reported and
   * dropped: it seeds nothing and reaches no listener.
   */
  it('reports and drops a snapshot with an unknown or null push marker', async () => {
    const { server, conn } = await connected();
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      const store = conn.subscribe(HOME); // ask 2
      await until(() => server.received.length === 1, 'the subscribe');
      const seen: ServerMessage[] = [];
      conn.onMessage((message) => seen.push(message));
      mockSnapshot.mockClear();

      server.send({
        kind: 'snapshot',
        subject: HOME,
        push: 'bogus',
        data: { projects: ['bogus'] },
      } as unknown as ServerMessage);
      server.send({
        kind: 'snapshot',
        subject: HOME,
        push: null,
        data: { projects: ['null'] },
      } as unknown as ServerMessage);
      await until(
        () =>
          warned.mock.calls.length >= 2 ||
          seen.some((message) => message.kind === 'snapshot') ||
          store.state().kind === 'ready',
        'the invalid pushes to be handled',
      );

      const reports = warned.mock.calls.filter(
        (call) => String(call[0]) === 'forge client: a snapshot carried an unknown push marker',
      );
      expect(reports.length, 'both invalid pushes were reported').toBe(2);
      expect(
        reports.map((call) => (call[1] as { push?: unknown }).push),
        'each report named the push marker it dropped',
      ).toEqual(['bogus', null]);
      expect(
        seen.filter((message) => message.kind === 'snapshot'),
        'a snapshot with an invalid push reached a listener',
      ).toEqual([]);
      expect(store.state(), 'the store was seeded by a snapshot with an invalid push').toEqual({
        kind: 'loading',
      });
      expect(
        mockSnapshot,
        'a snapshot with an invalid push wrote a perf mark',
      ).not.toHaveBeenCalled();
    } finally {
      warned.mockRestore();
    }
  });

  /**
   * **A compressed frame is inflated in the inbound queue, and the frames
   * behind it keep the socket's order** (#2560). A frame over the server's
   * threshold crosses as binary kind 3 carrying a gzipped JSON body; the page
   * declares the capability on its dial, before it can receive one.
   */
  it('inflates a compressed frame before the frames behind it', async () => {
    const { server, conn } = await connected();
    expect(server.dials, 'the dial declared the capability').toEqual(['/socket?deflate=1']);

    const seen: { kind: string; projects: string[] | undefined }[] = [];
    conn.onMessage((message) => {
      if (message.kind === 'snapshot') {
        seen.push({
          kind: 'snapshot',
          projects: (message.data as { projects?: string[] }).projects,
        });
      } else if (message.kind === 'update') {
        seen.push({ kind: 'update', projects: undefined });
      }
    });

    server.send({ kind: 'snapshot', subject: HOME, ask: 1, data: { projects: ['one'] } });
    const body = JSON.stringify({
      kind: 'snapshot',
      subject: HOME,
      ask: 1,
      data: { projects: ['two'] },
    });
    server.sendBinary(Buffer.concat([Buffer.from([3]), gzipSync(Buffer.from(body))]));
    server.send({ kind: 'update', update: 'catalog_loaded' });

    await until(() => seen.length === 3, 'all three frames');
    expect(seen, 'the compressed frame was delivered where the socket put it').toEqual([
      { kind: 'snapshot', projects: ['one'] },
      { kind: 'snapshot', projects: ['two'] },
      { kind: 'update' },
    ]);
  });

  /**
   * **The inflate is bounded exactly as the shell's is** (#2560): a gzip body
   * can inflate past the socket's frame bound, and a page that reads the
   * decoder without a stop is the unbounded read the shell refuses.
   */
  it('bounds what a compressed frame may inflate to', async () => {
    expect(MAX_INFLATED_BYTES, 'the bound the shell documents').toBe(256 << 20);
    const body = gzipSync(Buffer.from('0123456789'));
    await expect(inflate(new Uint8Array(body), 10)).resolves.toBe('0123456789');
    await expect(inflate(new Uint8Array(body), 9)).rejects.toThrow(
      'past the 9 byte bound this socket documents',
    );
  });

  /**
   * **A browser without `DecompressionStream` must not declare the
   * capability** (#2560): it could not honour it, every large frame would
   * fail to inflate, and the seat would load forever. The dial carries no
   * query at all.
   */
  it('declares compression only where the platform can inflate it', async () => {
    const held = globalThis.DecompressionStream;
    try {
      Object.defineProperty(globalThis, 'DecompressionStream', {
        value: undefined,
        configurable: true,
      });
      const { server } = await connected();
      expect(server.dials, 'a browser that cannot inflate declared it anyway').toEqual(['/socket']);
    } finally {
      Object.defineProperty(globalThis, 'DecompressionStream', {
        value: held,
        configurable: true,
        writable: true,
      });
    }
  });

  /**
   * **A compressed frame that will not inflate drops the socket** (#2560):
   * whatever asked for it would wait on an answer that died in the decoder,
   * so the connection is re-dialled and every ask re-made. A seat left
   * loading forever is the failure this prevents.
   */
  it('drops the socket when a compressed frame will not inflate', async () => {
    const { server } = await connected();
    expect(server.dials, 'precondition: one dial so far').toHaveLength(1);
    server.sendBinary(Buffer.from([3, 0, 1, 2, 3, 4]));
    await until(() => server.dials.length === 2, 'the reconnect dial');
    expect(server.dials, 'a broken compressed frame left the socket standing').toHaveLength(2);
  });

  /**
   * **A compressed frame and the frames queued behind it belong to the
   * connection that carried them** (#2560): the inflate is the one async
   * step on the inbound path, so a reconnect can land while it and a text
   * frame behind it still wait. Both are the old socket's to lose.
   */
  it('drops the frames queued behind a compressed frame whose socket was replaced', async () => {
    const held = globalThis.DecompressionStream;
    let began: () => void = () => {};
    const started = new Promise<void>((resolve) => {
      began = resolve;
    });
    let release: () => void = () => {};
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    const encoder = new TextEncoder();
    class SlowDecompressionStream {
      constructor() {
        return new TransformStream<Uint8Array, Uint8Array>({
          async transform(_chunk, controller) {
            began();
            await gate;
            controller.enqueue(
              encoder.encode(JSON.stringify({ kind: 'update', update: 'catalog_loaded' })),
            );
          },
        });
      }
    }
    try {
      Object.defineProperty(globalThis, 'DecompressionStream', {
        value: SlowDecompressionStream,
        configurable: true,
      });
      const { server, conn } = await connected();
      let updates = 0;
      conn.onMessage((message) => {
        if (message.kind === 'update') updates += 1;
      });
      server.sendBinary(Buffer.from([3, 9, 9, 9]));
      await started;
      // A text frame that arrived while the inflate was pending: the queue
      // holds it behind the same socket, not the next connection's.
      server.send({ kind: 'update', update: 'catalog_loaded' });
      await quiet(20);
      server.drop();
      await until(() => server.dials.length === 2, 'the reconnect dial');
      release();
      await quiet(50);
      expect(updates, 'the replaced socket delivered a frame nobody asked for').toBe(0);
    } finally {
      Object.defineProperty(globalThis, 'DecompressionStream', {
        value: held,
        configurable: true,
        writable: true,
      });
    }
  });

  /**
   * **The review page's own read carries its flag to the server.** It is the
   * subscribe whose read checks the base, so the flag has to ride the ask
   * rather than be inferred from the subject.
   */
  it('asks a review-scoped read when the page says so', async () => {
    const { server, conn } = await connected();
    const seat: Subject = { session: ORCHESTRATOR };
    conn.subscribe(seat);
    await until(() => server.received.length === 1, 'the subscribe');

    conn.refresh(seat, { review: true });
    await until(() => server.received.length === 3, 'the refresh pair');
    expect(server.received[1], 'the unsubscribe comes first').toEqual({
      kind: 'unsubscribe',
      what: seat,
    });
    expect(server.received[2]).toEqual({
      kind: 'subscribe',
      what: seat,
      answering: false,
      review: true,
      ask: 3,
    });
  });

  /**
   * **The review scope rides every ask, not just a refresh.** A page's first
   * open, a relink and the reconnect's own re-ask are frames the page did not
   * choose; a socket that dropped the flag would turn them into ordinary
   * reads that label their base unverified.
   */
  it('carries the review scope on subscribe, relist and the reconnect', async () => {
    const { server, conn } = await connected();
    conn.subscribe(HOME, { review: true });
    await until(() => server.received.length === 1, 'the subscribe');
    expect(server.received[0]).toEqual({
      kind: 'subscribe',
      what: HOME,
      answering: false,
      review: true,
      ask: 2,
    });

    conn.relist(HOME, { review: true });
    await until(() => server.received.length === 2, 'the relist');
    expect(server.received[1]).toEqual({
      kind: 'subscribe',
      what: HOME,
      answering: false,
      review: true,
      ask: 3,
    });

    server.drop();
    await until(() => server.received.length >= 3, 'the reconnect');
    expect(server.received[2]).toEqual({
      kind: 'subscribe',
      what: HOME,
      answering: false,
      review: true,
      ask: 4,
    });
  });

  /**
   * **A declaration moves the held scope with nothing on the wire.** The page
   * letting its seat go is not a read, and the reconnect after it must ask
   * an ordinary record.
   */
  it('takes a declaration without asking for anything', async () => {
    const { server, conn } = await connected();
    conn.subscribe(HOME, { review: true });
    await until(() => server.received.length === 1, 'the subscribe');

    conn.declare(HOME, { review: false });
    await quiet(ABSENCE_MS);
    expect(server.received.slice(1), 'a declaration sends nothing').toEqual([]);

    server.drop();
    await until(() => server.received.length >= 2, 'the reconnect');
    expect(server.received[1], 'and the reconnect asks the declared scope').toEqual({
      kind: 'subscribe',
      what: HOME,
      answering: false,
      review: false,
      ask: 3,
    });
  });

  /**
   * The declaration decides whether the core parks a turn on this client's
   * reply. Sending it as `false` on a client that draws a dock would make
   * every prompt it shows resolve `Cancelled` - the turn fails rather than
   * waiting for the person looking at it.
   */
  it('declares whether it can answer, on the first subscribe', async () => {
    const { server, conn } = await connected();

    conn.subscribe(HOME, { answering: true });
    await until(() => server.received.length === 1, 'the subscribe to arrive');
    expect(server.received[0]).toEqual({
      kind: 'subscribe',
      what: HOME,
      answering: true,
      review: false,
      ask: 2,
    });

    // Off unless said otherwise, so a read-only client cannot hang a turn.
    conn.subscribe('archived');
    await until(() => server.received.length === 2, 'the second subscribe');
    expect(server.received[1]).toEqual({
      kind: 'subscribe',
      what: 'archived',
      answering: false,
      review: false,
      ask: 3,
    });
  });

  /**
   * **The socket marks its own write and its own parse (#2513).** The switch
   * gap is measured between the click and the subscribe leaving this side, and
   * a large snapshot is parsed here - so both marks have to be taken here,
   * with the frame's length and the time its parse took.
   */
  it('marks each subscribe it writes and each snapshot it parses', async () => {
    const { server, conn } = await connected();
    mockSubscribe.mockClear();
    mockSnapshot.mockClear();
    const subject: Subject = { session: ORCHESTRATOR };

    conn.subscribe(subject);
    await until(() => server.received.length === 1, 'the subscribe to arrive');
    expect(mockSubscribe).toHaveBeenCalledWith(subject, false);

    server.send({ kind: 'snapshot', subject, ask: 2, data: { conversation: null } });
    await until(() => mockSnapshot.mock.calls.length === 1, 'the snapshot mark');
    const [parsed, chars, parseMs, via, frameKind] = mockSnapshot.mock.calls[0] ?? [];
    expect(parsed).toEqual(subject);
    expect(chars).toBeGreaterThan(0);
    expect(parseMs).toBeGreaterThanOrEqual(0);
    // **The web transport's frame is a wire snapshot, and says so** (row
    // 193d9eac): this branch runs only for a kind-'snapshot' message.
    expect(via, 'a parsed frame crossed the wire').toBe('wire');
    expect(frameKind, 'and every frame this branch logs is a snapshot').toBe('snapshot');
  });

  /**
   * **Every whole read this transport sends names why it went** (row
   * aa9ff6bf): the ask is recorded where the subscribe leaves, so the
   * snapshot that answers it can be attributed to the page call that asked.
   * `perf.ts` carries the registry; this pins that the send path uses it.
   */
  it('records why each whole read it sends went', async () => {
    const { server, conn } = await connected();
    const subject: Subject = { session: ORCHESTRATOR };

    conn.subscribe(subject);
    await until(() => server.received.length === 1, 'the subscribe to arrive');
    expect(peekAsk(subjectKey(subject)), 'an open names itself').toBe('open');

    conn.refresh(subject);
    await until(() => server.received.length === 3, 'the refresh pair to arrive');
    expect(peekAsk(subjectKey(subject)), 'a refresh names itself').toBe('refresh');

    conn.relist(subject);
    await until(() => server.received.length === 4, 'the relist to arrive');
    expect(peekAsk(subjectKey(subject)), 'a relist names itself').toBe('resubscribe');
  });

  /**
   * **Every ask carries a minted wire id, and the transport reports its
   * lifecycle.** The gate's own range ask and a caller's direct `seatRange`
   * each send one `seat_range` frame carrying the next ask id, and `onAsk`
   * reports each subscribe and range ask as sent.
   */
  it('mints a wire ask id for each seat_range ask and reports it on onAsk', async () => {
    const { server, conn } = await connected();
    const subject: Subject = { session: ORCHESTRATOR };
    const asks: AskEvent[] = [];
    conn.onAsk((event) => asks.push(event));
    const chat = (seq: number): ServerMessage => ({
      kind: 'update',
      seq,
      span: 1,
      update: {
        chat_appended: {
          key: ORCHESTRATOR,
          msg: { type: 'user', uuid: `u${seq}`, message: { role: 'user', content: `m${seq}` } },
        },
      },
    });
    conn.subscribe(subject);
    await until(() => server.received.length === 1, 'the subscribe to arrive');
    expect(server.received[0], 'the subscribe carried the first seat ask id').toMatchObject({
      kind: 'subscribe',
      ask: 2,
    });
    server.send({
      kind: 'snapshot',
      subject,
      ask: 2,
      data: { header: { session_id: 'occ', seq: 1 } },
    });
    server.send(chat(1));
    server.send(chat(3));
    await until(
      () => server.received.some((message) => message.kind === 'seat_range'),
      'the gate range ask to arrive',
    );
    expect(
      server.received.filter((message) => message.kind === 'seat_range'),
      'the gate ask did not go out as one seat_range frame with its own ask id',
    ).toEqual([{ kind: 'seat_range', slot: ORCHESTRATOR, epoch: 'occ', from: 2, to: 2, ask: 3 }]);
    expect(conn.seatRange(ORCHESTRATOR, 'occ', 2, 5)).toBe(true);
    await until(
      () => server.received.filter((message) => message.kind === 'seat_range').length === 2,
      'the direct range ask to arrive',
    );
    expect(
      server.received.filter((message) => message.kind === 'seat_range'),
      'a direct seatRange call minted its own ask id',
    ).toEqual([
      { kind: 'seat_range', slot: ORCHESTRATOR, epoch: 'occ', from: 2, to: 2, ask: 3 },
      { kind: 'seat_range', slot: ORCHESTRATOR, epoch: 'occ', from: 2, to: 5, ask: 4 },
    ]);
    expect(asks, 'the page was told of each ask as it went out').toEqual([
      { seat: ORCHESTRATOR, ask: 2, kind: 'subscribe', state: 'sent' },
      { seat: ORCHESTRATOR, ask: 3, kind: 'range', state: 'sent' },
      { seat: ORCHESTRATOR, ask: 4, kind: 'range', state: 'sent' },
    ]);
  });

  /**
   * **Two asks for one range in flight share one `seat_range` frame.** The
   * ordering gate and the seat store can both ask for the identical stretch;
   * the second request rides the first frame's answer and mints no ask of
   * its own, and the same range goes out again once that answer lands.
   */
  it('coalesces an identical range ask in flight and asks again after its answer', async () => {
    const { server, conn } = await connected();
    const asks: AskEvent[] = [];
    conn.onAsk((event) => asks.push(event));
    const seen: ServerMessage[] = [];
    conn.onMessage((message) => seen.push(message));
    const rangeFrames = () => server.received.filter((message) => message.kind === 'seat_range');

    expect(conn.seatRange(ORCHESTRATOR, 'occ', 3, 4)).toBe(true);
    expect(
      conn.seatRange(ORCHESTRATOR, 'occ', 3, 4),
      'the identical range ask in flight was refused',
    ).toBe(true);
    await until(() => rangeFrames().length === 1, 'the range ask to arrive');
    await quiet(ABSENCE_MS);
    expect(rangeFrames(), 'two identical range asks in flight put two frames on the wire').toEqual([
      { kind: 'seat_range', slot: ORCHESTRATOR, epoch: 'occ', from: 3, to: 4, ask: 2 },
    ]);
    expect(asks, 'the coalesced ask emitted a second ask event').toEqual([
      { seat: ORCHESTRATOR, ask: 2, kind: 'range', state: 'sent' },
    ]);

    // An answer for a different ask on the seat settles nothing.
    server.send({ kind: 'seat_frames', slot: ORCHESTRATOR, epoch: 'occ', frames: [], ask: 99 });
    await until(
      () => seen.some((message) => message.kind === 'seat_frames'),
      'the unrelated answer to land',
    );
    expect(conn.seatRange(ORCHESTRATOR, 'occ', 3, 4)).toBe(true);
    await quiet(ABSENCE_MS);
    expect(rangeFrames(), 'an answer for another ask cleared the in-flight range').toHaveLength(1);

    // The matching answer settles the ask, so the range goes out again.
    server.send({ kind: 'seat_frames', slot: ORCHESTRATOR, epoch: 'occ', frames: [], ask: 2 });
    await until(
      () => seen.filter((message) => message.kind === 'seat_frames').length === 2,
      'the matching answer to land',
    );
    expect(conn.seatRange(ORCHESTRATOR, 'occ', 3, 4)).toBe(true);
    await until(() => rangeFrames().length === 2, 'the range to be asked again');
    expect(rangeFrames()[1]).toEqual({
      kind: 'seat_range',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      from: 3,
      to: 4,
      ask: 3,
    });
  });

  /**
   * **The gate's repair ask and the seat store's ask for the same stretch
   * share one frame.** Both layers ask the connection for the range the
   * hole opened at; the second call rides the gate's in-flight frame and
   * emits no ask event of its own.
   */
  it('coalesces the gate and a direct range ask for the same stretch', async () => {
    const { server, conn } = await connected();
    const subject: Subject = { session: ORCHESTRATOR };
    const asks: AskEvent[] = [];
    conn.onAsk((event) => asks.push(event));
    const chat = (seq: number): ServerMessage => ({
      kind: 'update',
      seq,
      span: 1,
      update: {
        chat_appended: {
          key: ORCHESTRATOR,
          msg: { type: 'user', uuid: `u${seq}`, message: { role: 'user', content: `m${seq}` } },
        },
      },
    });
    conn.subscribe(subject); // ask 2
    await until(() => server.received.length === 1, 'the subscribe to arrive');
    server.send({
      kind: 'snapshot',
      subject,
      ask: 2,
      data: { header: { session_id: 'occ', seq: 1 } },
    });
    server.send(chat(1));
    server.send(chat(3));
    await until(
      () => server.received.some((message) => message.kind === 'seat_range'),
      'the gate range ask to arrive',
    );
    const gateAsk = {
      kind: 'seat_range',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      from: 2,
      to: 2,
      ask: 3,
    };
    expect(
      server.received.filter((message) => message.kind === 'seat_range'),
      'the gate ask did not go out as expected',
    ).toEqual([gateAsk]);

    // The seat store's own ask for the identical stretch, while the gate's
    // is in flight: it rides the gate's frame instead of sending a second.
    expect(conn.seatRange(ORCHESTRATOR, 'occ', 2, 2)).toBe(true);
    await quiet(ABSENCE_MS);
    expect(
      server.received.filter((message) => message.kind === 'seat_range'),
      'the same range went out a second time while the first was in flight',
    ).toEqual([gateAsk]);
    expect(
      asks.filter((event) => event.kind === 'range'),
      'the coalesced ask was reported as sent',
    ).toEqual([{ seat: ORCHESTRATOR, ask: 3, kind: 'range', state: 'sent' }]);
  });

  /**
   * **A refused or dropped range ask stops coalescing.** A `seat_range`
   * error or a socket drop spends the in-flight entry, so a later ask for
   * the same stretch goes out on the wire again.
   */
  it('clears a coalesced range ask when the repair is refused or the socket drops', async () => {
    const { server, conn } = await connected();
    const seen: ServerMessage[] = [];
    conn.onMessage((message) => seen.push(message));
    const statuses: ConnectionStatus[] = [];
    conn.onStatus((status) => statuses.push(status));
    const rangeFrames = () => server.received.filter((message) => message.kind === 'seat_range');

    expect(conn.seatRange(ORCHESTRATOR, 'occ', 3, 4)).toBe(true);
    await until(() => rangeFrames().length === 1, 'the first range ask');
    expect(rangeFrames()[0]).toEqual({
      kind: 'seat_range',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      from: 3,
      to: 4,
      ask: 2,
    });
    server.send({
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed since those numbers were minted",
      seat: ORCHESTRATOR,
      ask: 2,
    });
    await until(
      () => seen.some((message) => message.kind === 'error' && message.what === 'seat_range'),
      'the refusal to land',
    );
    expect(conn.seatRange(ORCHESTRATOR, 'occ', 3, 4)).toBe(true);
    await until(() => rangeFrames().length === 2, 'the range ask after the refusal');
    expect(rangeFrames()[1]).toEqual({
      kind: 'seat_range',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      from: 3,
      to: 4,
      ask: 3,
    });

    // The second ask is still in flight when the socket drops: the entry
    // goes with the socket, so the reconnect may ask the range again.
    server.drop();
    await until(() => statuses.includes('connecting'), 'the drop to be reported');
    await until(() => statuses.at(-1) === 'open', 'the socket to reconnect');
    expect(conn.seatRange(ORCHESTRATOR, 'occ', 3, 4)).toBe(true);
    await until(() => rangeFrames().length === 3, 'the range ask after the reconnect');
    expect(rangeFrames()[2]).toMatchObject({
      kind: 'seat_range',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      from: 3,
      to: 4,
    });
  });

  /**
   * The app's first move: `connect` returns before the socket is up, so a
   * subscribe made in that window reached no server and has to be replayed
   * when one answers. Recording it only once open would drop it entirely.
   */
  it('asks for a subject subscribed before the socket opened', async () => {
    const server = await stubServer();
    servers.push(server);
    const conn = connect(server.url);
    opened.push(conn);
    expect(conn.status()).toBe('connecting');

    conn.subscribe(HOME);
    await until(() => server.received.length === 1, 'the subscribe to arrive');
    expect(server.received[0]).toEqual({
      kind: 'subscribe',
      what: HOME,
      answering: false,
      review: false,
      ask: 1,
    });
  });

  /**
   * **A held want is one this connection will keep asking for**, which is what
   * a page reads before it counts a seat as opened (#3002). A want asked for
   * while the socket is down is re-asked on open, so it is held; a seat's is
   * the page's own to re-attach, so a drop ends this side's claim with the
   * server's; and a closed connection holds nothing at all.
   */
  it('holds a subject only while a reconnect could still carry it', async () => {
    const server = await stubServer();
    servers.push(server);
    const conn = connect(server.url);
    opened.push(conn);
    expect(conn.status()).toBe('connecting');

    conn.subscribe(HOME);
    expect(conn.holds(HOME), 'a want asked for while the socket was down was not held').toBe(true);
    await until(() => server.received.length === 1, 'the subscribe to arrive');
    expect(peekAsk('home'), 'the ask is recorded when it finally crosses').toBe('open');

    const seat: Subject = { session: ORCHESTRATOR };
    conn.subscribe(seat);
    await until(() => server.received.length === 2, 'the seat subscribe to arrive');
    expect(conn.holds(seat), 'a seat whose ask was on the wire was not held').toBe(true);

    // **The drop AND its reconnect**, read off the status stream: the status
    // is already `open` at the instant the drop is asked for, so a wait on
    // that alone would pass before the close was even delivered.
    const seen: ConnectionStatus[] = [];
    conn.onStatus((status) => seen.push(status));
    server.drop();
    await until(
      () => seen.includes('connecting') && seen.includes('open'),
      'the drop and its reconnect',
    );
    expect(conn.holds(HOME), 'a reconnect that re-asks the home did not hold it').toBe(true);
    expect(conn.holds(seat), "a seat's want outlived the socket that carried it").toBe(false);
  });

  /** The greeting is what configures the client before it draws anything. */
  it('keeps the settings the greeting carried', async () => {
    const { server, conn } = await connected();

    server.send({
      kind: 'greeting',
      version: PROTOCOL_VERSION,
      settings: { mark: 'klin', theme: null, font: null, dictate: DEFAULT_AXES },
    });
    await until(() => conn.settings() !== null, 'the greeting to land');
    expect(conn.settings()).toEqual({
      mark: 'klin',
      theme: null,
      font: null,
      dictate: DEFAULT_AXES,
    });
  });

  /**
   * The skew is checked on EVERY greeting rather than the first: a page left
   * open across a forge upgrade reconnects with a different pair, and the
   * surfaces redraw the notice from here. Nothing stops the connection.
   */
  it('records a later greeting that speaks another protocol, and keeps reading', async () => {
    const { server, conn } = await connected();
    conn.subscribe(HOME);
    await until(() => server.received.length === 1, 'the subscribe');

    server.send({
      kind: 'greeting',
      version: PROTOCOL_VERSION + 1,
      settings: DEFAULT_SETTINGS,
    });

    await until(() => conn.skew() !== null, 'the skew to be recorded');
    expect(conn.status(), 'a version difference stopped the connection').toBe('open');
  });

  /**
   * A server a version behind connects like any other, the skew records the
   * pair, and the socket is genuinely still working.
   */
  it('keeps reading a server a version behind, and says so', async () => {
    const { server, conn } = await connected();

    server.send({ kind: 'greeting', version: PROTOCOL_VERSION - 1, settings: DEFAULT_SETTINGS });

    await until(() => conn.skew() !== null, 'the skew to be recorded');
    expect(conn.status(), 'a version difference stopped the connection').toBe('open');
    expect(conn.skew()).toEqual({ serverProtocol: PROTOCOL_VERSION - 1, serverVersion: null });

    // And the socket is genuinely still working, not merely not closed.
    conn.subscribe(HOME);
    await until(() => server.received.length === 1, 'the subscribe to reach the server');
  });

  /**
   * A version far from this client's own connects like any other: the skew
   * is recorded for the surfaces to draw, and nothing here refuses.
   */
  it("records a skew for a server far from this client's own, and keeps reading", async () => {
    const { server, conn } = await connected();

    server.send({ kind: 'greeting', version: 3, settings: DEFAULT_SETTINGS });

    await until(() => conn.skew() !== null, 'the skew to be recorded');
    expect(conn.status(), 'a version difference stopped the connection').toBe('open');
    // And the socket is genuinely still working, not merely not closed.
    conn.subscribe(HOME);
    await until(() => server.received.length === 1, 'the subscribe to reach the server');
  });

  /**
   * The release identity the greeting carries is what lets the notice name a
   * build rather than a number, so the socket hands it on rather than
   * keeping it to itself.
   */
  it('carries the release a skewed greeting named', async () => {
    const { server, conn } = await connected();

    server.send({
      kind: 'greeting',
      version: PROTOCOL_VERSION + 1,
      forge_version: '1.0.116+abc1234',
      forge_version_short: '1.0.116+abc1234',
      settings: DEFAULT_SETTINGS,
    });

    await until(() => conn.skew() !== null, 'the skew to be recorded');
    expect(conn.skew()).toEqual({
      serverProtocol: PROTOCOL_VERSION + 1,
      serverVersion: '1.0.116+abc1234',
    });
  });

  /** This client's own protocol is not a skew, and says nothing. */
  it('shows no skew for a greeting that agrees', async () => {
    const { server, conn } = await connected();

    server.send({ kind: 'greeting', version: PROTOCOL_VERSION, settings: DEFAULT_SETTINGS });

    await until(() => conn.settings() !== null, 'the greeting to land');
    expect(conn.skew()).toBeNull();
    // The number is kept whether or not it skews: the footer draws both
    // sides of the pair, so a match is a fact to show.
    expect(conn.serverProtocol()).toBe(PROTOCOL_VERSION);
  });

  /**
   * The skew is what the LAST greeting said rather than a latch: a forge
   * swapped underneath a running client reconnects to one that agrees, and
   * a notice left standing would accuse a build that is current.
   */
  it('clears the skew when a later greeting agrees', async () => {
    const { server, conn } = await connected();

    server.send({ kind: 'greeting', version: PROTOCOL_VERSION - 1, settings: DEFAULT_SETTINGS });
    await until(() => conn.skew() !== null, 'the skew to be recorded');

    server.send({ kind: 'greeting', version: PROTOCOL_VERSION, settings: DEFAULT_SETTINGS });

    await until(() => conn.skew() === null, 'the skew to clear');
    expect(conn.status(), 'the live connection was disturbed by a later greeting').toBe('open');
    expect(conn.serverProtocol(), 'the pair followed the later greeting').toBe(PROTOCOL_VERSION);
  });

  /**
   * A command is the core's own enum, passed through rather than rebuilt:
   * the variant's name around its own fields, which is what the core's
   * externally-tagged enum decodes and what a `kind` field is not.
   *
   * Which of the two envelope shapes it takes is the client's to decide, not
   * the caller's, because the server refuses both mismatches - and it refuses
   * them before dispatching, so getting this wrong is a command that silently
   * never runs rather than one that reports an error. **Every name is
   * dispatched by hand rather than read from the set**: a name that fell out
   * of the set would otherwise keep this test green while the command crossed
   * with no reply channel at all.
   */
  it('sets reply_to from the command, and only for the names that answer', async () => {
    const { server, conn } = await connected();

    const plain = [
      conn.dispatch({ cancel: { key: ORCHESTRATOR } }),
      conn.dispatch({ set_mode: { key: ORCHESTRATOR, mode: 'default' } }),
    ];
    const asks = [
      conn.dispatch({ spawn_thread: { project_key: 'proj', label: 'w1' } }),
      conn.dispatch({ despawn_thread: { project_key: 'proj', label: 'w1', force: false } }),
      conn.dispatch({ upsert_review_thread: { project: 'proj', branch: 'main' } }),
      conn.dispatch({ delete_review_thread: { project: 'proj', branch: 'main', thread_id: 't1' } }),
      conn.dispatch({ submit_review: { project: 'proj', branch: 'main' } }),
      // The vault's two, which the page writes by hand and the server
      // refuses reply-less.
      conn.dispatch({ biometric_release: { enrolment: 'device-1', purpose: 'vault' } }),
      conn.dispatch({
        biometric_rewrite: { enrolment: 'device-1', purpose: 'vault', blob: 'c2VhbGVk' },
      }),
    ];
    await until(() => commands(server.received).length === 9, 'all nine commands');

    const sent = commands(server.received);
    // **The same answer the desktop gives**: a no-reply command promises the
    // crossing, so a caller cannot tell which transport it holds. Here the
    // frame is written inside the call, so the promise is already resolved.
    for (const crossed of plain) {
      expect(crossed, 'a no-reply command answers with a promise').toBeInstanceOf(Promise);
    }
    await expect(Promise.all(plain)).resolves.toEqual([null, null]);
    expect(sent.slice(0, 2).map((command) => command.reply_to)).toEqual([null, null]);

    const ids = sent.slice(2).map((command) => command.reply_to);
    for (const id of ids) expect(typeof id).toBe('number');
    // Seven asks, seven channels: a shared id hands a caller another's answer.
    expect(new Set(ids).size).toBe(7);

    // Nothing here answers them, so they are settled rather than left to
    // reject unhandled when the connection closes.
    conn.close();
    await Promise.allSettled(asks.filter((ask) => ask !== null));
  });

  /** The three file-upload commands answer through a reply too. */
  it('sends reply_to for the file upload commands', async () => {
    const { server, conn } = await connected();

    const asks = [
      conn.dispatch({ file_upload_begin: { key: ORCHESTRATOR, files: [] } }),
      conn.dispatch({ file_upload_resume: { key: ORCHESTRATOR, upload_id: 1 } }),
      conn.dispatch({ file_upload_end: { key: ORCHESTRATOR, upload_id: 1 } }),
    ];
    await until(() => commands(server.received).length === 3, 'the upload commands');
    const ids = commands(server.received).map((command) => command.reply_to);
    for (const id of ids) expect(typeof id).toBe('number');
    expect(new Set(ids).size, 'each upload ask gets its own channel').toBe(3);

    conn.close();
    await Promise.allSettled(asks);
  });

  /**
   * **A unit variant is its name alone.** The core's externally-tagged enum
   * writes `DictateCatalogueCheck` as the string `"dictate_catalogue_check"`,
   * and a client that wrapped it in a field bag would send a shape the server
   * decodes as an unknown command - refused rather than run, with nothing on
   * this side saying so.
   */
  it('sends a unit variant as its own name, with no reply channel', async () => {
    const { server, conn } = await connected();

    await expect(
      conn.dispatch('dictate_catalogue_check'),
      'a unit variant promises the crossing like any other no-reply command',
    ).resolves.toBeNull();
    await until(() => commands(server.received).length === 1, 'the check command');

    const [sent] = commands(server.received);
    expect(sent?.command).toBe('dictate_catalogue_check');
    expect(sent?.reply_to).toBeNull();
  });

  /** A command the server never hears is a command that never ran, and nothing else says so. */
  it('refuses a command and a page-ask rather than send them nowhere', async () => {
    const { conn } = await connected();
    conn.close();

    expect(() => conn.dispatch({ cancel: { key: ORCHESTRATOR } })).toThrow(
      'the socket is not open',
    );
    expect(() => conn.dispatch({ despawn_thread: { project_key: 'p', label: 'w' } })).toThrow(
      'the socket is not open',
    );
    expect(conn.more(ORCHESTRATOR), 'a page-ask that went nowhere read as one that went').toBe(
      false,
    );
    expect(
      conn.readDocument(ORCHESTRATOR, 'docs/readme.md', false),
      'a read that went nowhere read as one that went',
    ).toBe(false);
  });

  /**
   * A refused command draws where the click was made, not only in the console
   * (#1638): the caller hands over the seat the reader was in, and the line is
   * noted for that seat - not for the command's own payload, which names
   * another seat whenever the rail's close targets one.
   */
  it('notes a refused command for the seat the caller names', async () => {
    const { conn } = await connected();
    const lines: Refusal[] = [];
    const off = onRefusal((line) => lines.push(line));
    conn.close();

    expect(() => conn.dispatch({ cancel: { key: ORCHESTRATOR } }, ORCHESTRATOR)).toThrow(
      'the socket is not open',
    );
    // A dispatch no caller handed a seat for - a command no column sent -
    // notes nothing: there is no column to draw its refusal in.
    expect(() => conn.dispatch('dictate_catalogue_check')).toThrow('the socket is not open');
    // The seat STATED, not the one the command targets: the rail's close
    // names another project's seat, and the reader is looking at their own.
    const other: SessionSlot = { org: 'Busytools', project: 'architect', label: 'orchestrator' };
    expect(() => conn.dispatch({ close_session: { session_key: other } }, ORCHESTRATOR)).toThrow(
      'the socket is not open',
    );
    off();

    expect(lines, 'one line per dispatch the caller seated').toHaveLength(2);
    expect(lines[0]?.seat, 'keyed by the seat the caller named').toBe(
      subjectKey({ session: ORCHESTRATOR }),
    );
    expect(lines[1]?.seat, 'not by the command target').toBe(subjectKey({ session: ORCHESTRATOR }));
    expect(lines[0]?.text, 'plain words, not the throw phrasing').toBe(
      'Not sent - the connection is down.',
    );
  });

  it('journals a live-only update and a refused dispatch for an evicted seat', async () => {
    const { server, conn } = await connected();
    const key = subjectKey({ session: ORCHESTRATOR });
    openJournal(conn, key);
    let seen = 0;
    const off = conn.onMessage((message) => {
      if (message.kind === 'update') seen += 1;
    });
    const queued = {
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', text: 'words', source: 'you' },
    };
    const status = { service_status: { severity: 'warning', message: 'slow' } };
    server.send({ kind: 'update', update: queued });
    server.send({ kind: 'update', update: status });
    await until(() => seen === 2, 'both updates');
    off();
    conn.close();
    expect(() => conn.dispatch({ cancel: { key: ORCHESTRATOR } }, ORCHESTRATOR)).toThrow(
      'the socket is not open',
    );

    expect(takeJournal(conn, key)).toEqual({
      frames: [queued, status, { notice: { severity: 'warning', text: NOT_SENT } }],
      carry: undefined,
    });
  });

  it('journals a closed dispatch refusal only while the seat journal is open', async () => {
    const { server, conn } = await connected();
    const key = subjectKey({ session: ORCHESTRATOR });

    // An ordinary dispatch on an open socket leaves no notice in the journal.
    openJournal(conn, key);
    await expect(conn.dispatch({ cancel: { key: ORCHESTRATOR } })).resolves.toBeNull();
    await until(() => commands(server.received).length === 1, 'the command to cross');
    expect(takeJournal(conn, key), 'an open socket journals no refusal').toEqual({
      frames: [],
      carry: undefined,
    });

    // The closed socket's refused dispatch leaves the NOT_SENT notice.
    openJournal(conn, key);
    conn.close();
    expect(() => conn.dispatch({ cancel: { key: ORCHESTRATOR } }, ORCHESTRATOR)).toThrow(
      'the socket is not open',
    );
    expect(takeJournal(conn, key)).toEqual({
      frames: [{ notice: { severity: 'warning', text: NOT_SENT } }],
      carry: undefined,
    });
  });

  it('adds no journal notice for a closed dispatch when the seat has no journal', async () => {
    const { conn } = await connected();
    const key = subjectKey({ session: ORCHESTRATOR });
    const store = conn.subscribe({ session: ORCHESTRATOR });
    const routed: string[] = [];
    const off = conn.onMessage((message) => {
      if (message.kind === 'update') routed.push(JSON.stringify(message.update));
    });
    conn.close();
    expect(() => conn.dispatch({ cancel: { key: ORCHESTRATOR } }, ORCHESTRATOR)).toThrow(
      'the socket is not open',
    );
    off();

    expect(takeJournal(conn, key), 'no journal was opened for the seat').toEqual({
      frames: [],
      carry: undefined,
    });
    expect(store.updates(), 'no store update was pushed').toEqual([]);
    expect(routed.filter((update) => update.includes(NOT_SENT))).toEqual([]);
  });

  it('asks for more turns of one conversation', async () => {
    const { server, conn } = await connected();

    expect(conn.more(ORCHESTRATOR, 'cursor-1', 20)).toBe(true);
    conn.more(ORCHESTRATOR);
    await until(() => server.received.length === 2, 'both asks');
    expect(server.received[0]).toEqual({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: 'cursor-1',
      turns: 20,
    });
    expect(server.received[1]).toEqual({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: null,
      turns: 20,
    });
  });

  /**
   * One document read crosses with the seat whose tree its path resolves
   * against, the path and the reviewable flag. The answer arrives as a
   * `document_read` frame or an error carrying the seat back, so a page
   * holding two seats routes each answer to its own viewer.
   */
  it('asks for one document with its seat and reviewable flag', async () => {
    const { server, conn } = await connected();

    expect(conn.readDocument(ORCHESTRATOR, 'docs/readme.md', true)).toBe(true);
    await until(() => server.received.length === 1, 'the read');
    expect(server.received[0]).toEqual({
      kind: 'document_read',
      session: ORCHESTRATOR,
      path: 'docs/readme.md',
      reviewable: true,
    });
  });

  /**
   * A `reply` carries the answer to a command that asked for one, and a
   * refusal arrives as a reply rather than as an error - so a client
   * awaiting one is never left watching a channel that stays empty.
   */
  it('hands a reply to the caller that asked, by its own id', async () => {
    const { server, conn } = await connected();

    const answer = conn.dispatch({ despawn_thread: { project_key: 'proj', label: 'w1' } });
    await until(() => commands(server.received).length === 1, 'the command to arrive');
    const [sent] = commands(server.received);
    // The reply is answered on the id the command itself asked to hear it on.
    if (answer === null || sent === undefined || sent.reply_to === null) {
      throw new Error('a despawn is one of the five that answer through a reply');
    }

    // A refusal is the server's own words in the body, which for this answer
    // is a bare string rather than an object.
    server.send({ kind: 'reply', reply_to: sent.reply_to, body: 'no such thread' });

    await expect(answer).resolves.toBe('no such thread');
  });

  /**
   * A command in flight when the socket goes has no answer coming, and a
   * promise that never settles is a button that never returns. Resolving
   * instead of rejecting would read to the caller as a successful spawn.
   */
  it('rejects what a command was holding when the socket drops', async () => {
    const { server, conn } = await connected();
    const answer = conn.dispatch({ spawn_thread: { project_key: 'proj', label: 'w1' } });
    await until(() => commands(server.received).length === 1, 'the command to arrive');

    server.drop();

    await expect(answer).rejects.toThrow('the socket dropped before answering');
  });

  it('rejects what a command was holding when the connection closes', async () => {
    const { server, conn } = await connected();
    const answer = conn.dispatch({ spawn_thread: { project_key: 'proj', label: 'w1' } });
    await until(() => commands(server.received).length === 1, 'the command to arrive');

    conn.close();

    await expect(answer).rejects.toThrow('the connection was closed');
  });

  /**
   * **A socket the connection has let go of reports nothing.** `close()` on a
   * socket still connecting aborts it, and `ws` answers that abort with an
   * error; without the guard it would be reported against a connection the
   * reader already closed, and it is the socket a retry lands on when a shell
   * is torn down between attempts.
   */
  it('reports nothing from a socket the connection dropped before it opened', async () => {
    const server = await stubServer();
    servers.push(server);
    const warned: string[] = [];
    const spy = vi.spyOn(console, 'warn').mockImplementation((...args) => {
      warned.push(String(args[0]));
    });
    try {
      const conn = connect(server.url);
      opened.push(conn);
      conn.close();
      await quiet(ABSENCE_MS);
    } finally {
      spy.mockRestore();
    }

    expect(
      warned.filter((line) => line.includes('the socket to')),
      'a socket the connection let go of still reported',
    ).toEqual([]);
  });

  /**
   * **A reply the server never sends is not a caller parked forever.** An
   * older server answers a command it does not know with an `error` frame
   * that names no reply, so nothing resolves the pending entry; the dispatch
   * gives up on its own bound instead of waiting for the socket to drop.
   */
  it('gives up on a reply the server never answers', async () => {
    const server = await stubServer();
    servers.push(server);
    // The shipping bound is ten seconds; the rule is the bound, not the number.
    const conn = connect(server.url, undefined, SHORT_REPLY_BOUND_MS);
    opened.push(conn);
    await untilStatus(conn, 'open', 'the socket to open');

    const started = Date.now();
    const answer = conn.dispatch({ spawn_thread: { project_key: 'proj', label: 'w1' } });
    // Attached before anything else awaits, so a fast rejection is never an
    // unhandled one.
    const failed = expect(answer).rejects.toThrow('did not answer');
    await until(() => commands(server.received).length === 1, 'the command to arrive');
    // The version-skew refusal, exactly as an older server writes it: it
    // names no reply, because the frame it could not read named none to it.
    server.send({
      kind: 'error',
      what: 'client_message',
      why: 'that is not a message this server knows',
      seat: null,
      dispatch_id: null,
    });

    await failed;
    // **The injected bound is the one in force.** The shipping ten seconds
    // would satisfy the rejection too, so only the clock pins the seam.
    expect(Date.now() - started, 'the injected bound, not the shipping one').toBeLessThan(2_000);
  });

  /**
   * **A despawn is exempt from the bound.** Its server path removes a
   * worktree and reaps a branch before it answers, and that removal can run
   * for minutes (#1922 measured 5-23 s, #1113 minutes); a bound would report
   * a failure while the server is still deleting.
   */
  it('does not bound a despawn whose reply is slow', async () => {
    const server = await stubServer();
    servers.push(server);
    // The shipping bound is ten seconds; the rule is the bound, not the number.
    const conn = connect(server.url, undefined, SHORT_REPLY_BOUND_MS);
    opened.push(conn);
    await untilStatus(conn, 'open', 'the socket to open');

    const answer = conn.dispatch({
      despawn_thread: { project_key: 'proj', label: 'w1', force: false },
    });
    await until(() => commands(server.received).length === 1, 'the command to arrive');
    const [sent] = commands(server.received);
    if (answer === null || sent === undefined || sent.reply_to === null) {
      throw new Error('a despawn is one of the commands that answer through a reply');
    }
    let settled = false;
    void answer.then(
      () => {
        settled = true;
      },
      () => {
        settled = true;
      },
    );
    // Several times the injected bound: it must still be waiting.
    await quiet(SHORT_REPLY_BOUND_MS * 5);
    expect(settled, 'the despawn waits past the reply bound').toBe(false);

    server.send({ kind: 'reply', reply_to: sent.reply_to, body: 'gone' });
    await expect(answer).resolves.toBe('gone');
  });

  /**
   * **The browser's own messages are client messages, not core commands.**
   * An attach answers through its own reply with the profile and tab the
   * server actually took, which is what the page's Done lowers.
   */
  it('attaches to a browser tab and answers the profile and tab it took', async () => {
    const { server, conn } = await connected();
    const answer = conn.browserView(ORCHESTRATOR, 3);
    await until(() => server.received.length === 1, 'the attach');
    const [sent] = server.received;
    if (sent?.kind !== 'browser_view' || typeof sent.reply_to !== 'number') {
      throw new Error('an attach is its own client message with a reply channel');
    }
    expect(sent.seat).toEqual(ORCHESTRATOR);
    expect(sent.tab).toBe(3);
    server.send({
      kind: 'reply',
      reply_to: sent.reply_to,
      body: { ok: true, profile: 'Busytools/proj', tab: 3 },
    });
    await expect(answer).resolves.toEqual({ profile: 'Busytools/proj', tab: 3 });
  });

  /// **A refused attach is the server's own sentence**, not a made-up one.
  it('answers a refused attach with the reason the server sent', async () => {
    const { server, conn } = await connected();
    const answer = conn.browserView(ORCHESTRATOR, null);
    await until(() => server.received.length === 1, 'the attach');
    const [sent] = server.received;
    if (sent?.kind !== 'browser_view' || typeof sent.reply_to !== 'number') {
      throw new Error('an attach is its own client message with a reply channel');
    }
    server.send({ kind: 'reply', reply_to: sent.reply_to, body: { ok: false, why: 'no tab 9' } });
    await expect(answer).rejects.toThrow('no tab 9');
  });

  /// **The ask is the subscription**: one read of a profile's tabs, answered
  /// on the ask's reply, and every change pushed afterwards.
  it('reads a profile tabs through the reply its ask is answered with', async () => {
    const { server, conn } = await connected();
    const answer = conn.browserTabs(ORCHESTRATOR);
    await until(() => server.received.length === 1, 'the tabs ask');
    const [sent] = server.received;
    if (sent?.kind !== 'browser_tabs' || typeof sent.reply_to !== 'number') {
      throw new Error('a tabs ask is its own client message with a reply channel');
    }
    const tabs = {
      profile: 'Busytools/proj',
      id: 2,
      up: true,
      connected: true,
      closing_at_ms: null,
      rows: [],
    };
    server.send({ kind: 'reply', reply_to: sent.reply_to, body: { ok: true, tabs } });
    await expect(answer).resolves.toEqual(tabs);
  });

  /// **Every browser gesture rides its own client message**, with no reply:
  /// a detach, the role, a history move and a layout.
  it('sends the browser gestures as their own client messages', async () => {
    const { server, conn } = await connected();
    conn.browserDetach();
    conn.browserControl(true);
    conn.browserNav(false);
    conn.browserResize(800, 600, 2);
    await until(() => server.received.length === 4, 'all four messages');
    expect(server.received).toEqual([
      { kind: 'browser_detach' },
      { kind: 'browser_control', take: true },
      { kind: 'browser_nav', back: false },
      { kind: 'browser_resize', width: 800, height: 600, scale: 2 },
    ]);
  });

  /// **A call-output watch is a set assertion on the connection**, sent for a
  /// call id and ignored while the socket is down.
  it('sends a call-output watch frame, and nothing while the socket is down', async () => {
    const { server, conn } = await connected();
    conn.watchCallOutput(ORCHESTRATOR, 'toolu_1', true);
    conn.watchCallOutput(ORCHESTRATOR, 'toolu_1', false);
    await until(() => server.received.length === 2, 'both watch frames');
    expect(server.received).toEqual([
      { kind: 'call_output_watch', session: ORCHESTRATOR, call_id: 'toolu_1', watch: true },
      { kind: 'call_output_watch', session: ORCHESTRATOR, call_id: 'toolu_1', watch: false },
    ]);
    conn.close();
    const before = server.received.length;
    expect(() => conn.watchCallOutput(ORCHESTRATOR, 'toolu_1', true)).not.toThrow();
    await quiet(50);
    expect(server.received.length, 'a closed socket sent a watch frame').toBe(before);
  });

  /// **The page's perf records ride its own socket**, and a socket that is
  /// down answers `false` so its sink drops the batch rather than queueing it.
  it('carries a perf batch over the socket', async () => {
    const { server, conn } = await connected();
    const mark = { schema: 'forge-perf/v1', kind: 'frame' as const, run_id: 'r', ts_ms: 3 };
    const perf = conn.clientPerf?.bind(conn);
    if (perf === undefined) throw new Error('a socket connection carries the perf batch');
    expect(perf([mark])).toBe(true);
    await until(() => server.received.length === 1, 'the perf batch');
    expect(server.received[0]).toEqual({ kind: 'client_perf', records: [mark] });
    conn.close();
    expect(perf([mark]), 'a batch with no socket is dropped, not queued').toBe(false);
  });

  /**
   * The socket carries no history, so a reconnect re-asks. The store keeps
   * what it had until the fresh snapshot arrives, or the reader watches the
   * page empty and refill.
   */
  it('re-subscribes after the socket drops without blanking the page', async () => {
    const { server, conn } = await connected();
    conn.subscribe(HOME);
    await until(() => server.received.length === 1, 'the first subscribe');
    server.send({ kind: 'snapshot', subject: HOME, ask: 2, data: { projects: ['a'] } });
    await until(() => conn.store(HOME)?.snapshot() !== null, 'the first snapshot');

    server.drop();
    await until(() => server.received.length >= 2, 'the re-subscribe');
    // The re-ask carries the same subject and the same declaration.
    expect(server.received[1]).toEqual({
      kind: 'subscribe',
      what: HOME,
      answering: false,
      review: false,
      ask: 3,
    });
    // And the store is still holding what it had while the server answers.
    expect(conn.store(HOME)?.snapshot()).toEqual({ projects: ['a'] });

    server.send({ kind: 'snapshot', subject: HOME, ask: 3, data: { projects: ['a', 'b'] } });
    await until(
      () =>
        JSON.stringify(conn.store(HOME)?.snapshot()) === JSON.stringify({ projects: ['a', 'b'] }),
      'the fresh snapshot',
    );
  });

  /**
   * **A reconnect asks the held home before the other subjects it re-asks.**
   * The home answer names the server run a stored take is proved against,
   * and a reconnect's seat answer placed against an unknown run is refused
   * with nothing to retry it. Answers keep ask order, so the home's ask must
   * come first however late it was subscribed - insertion order is not good
   * enough.
   */
  it('asks the held home before the other subjects a reconnect re-asks', async () => {
    const { server, conn } = await connected();
    conn.subscribe(BOARD);
    conn.subscribe(HOME);
    await until(() => server.received.length === 2, 'both subscribes');

    server.drop();
    await until(() => server.received.length >= 4, 'the re-asks');
    expect(server.received[2], 'the home answer names the run, so its ask is first').toEqual({
      kind: 'subscribe',
      what: HOME,
      answering: false,
      review: false,
      ask: 4,
    });
    expect(server.received[3]).toEqual({
      kind: 'subscribe',
      what: BOARD,
      answering: false,
      review: false,
      ask: 6,
    });

    // And the home is asked once, not twice: the loop counts the early ask.
    await quiet(ABSENCE_MS);
    expect(server.received.slice(4)).toEqual([]);
  });

  /**
   * **The dictate subscription is taken when the socket opens, and again
   * after a drop.** The server emits `dictate_started` the moment a take
   * begins, so a subscription racing the first press would miss the frame and
   * the take's row would never draw; one subscription per connection is free,
   * and the reconnect's own re-ask list is what re-takes it.
   */
  it('takes its dictate subscription at open and again after a drop', async () => {
    const { server, conn } = await connected();
    await until(() => server.dictateSubscribes() === 1, 'the dictate subscription at open');

    server.drop();
    await until(() => server.dictateSubscribes() === 2, 'the dictate subscription re-taken');
    expect(conn.store('dictate')?.state().kind, 'and it holds a store like any subject').toBe(
      'ready',
    );
  });

  /**
   * A reconnect re-asks as many times as the subject was subscribed, and with
   * the declaration the connection holds.
   *
   * One unsubscribe drops one of the server's entries, so a subject held
   * twice that was re-asked once leaves the two sides out of step: the next
   * unsubscribe takes it away from a caller still drawing it. And a re-ask
   * that dropped `answering` to the default would turn a client that draws a
   * dock into a read-only observer after every blip.
   */
  it('re-asks once per subscription, carrying the declaration it made', async () => {
    const { server, conn } = await connected();
    conn.subscribe(HOME, { answering: true });
    conn.subscribe(HOME);
    conn.unsubscribe(HOME);
    await until(() => server.received.length === 3, 'both subscribes and the unsubscribe');

    server.drop();
    await until(() => server.received.length >= 4, 'the re-ask');
    expect(server.received[3]).toEqual({
      kind: 'subscribe',
      what: HOME,
      answering: true,
      review: false,
      ask: 4,
    });

    // One entry is left, so exactly one re-ask: a second would mean the count
    // came back as two.
    await quiet(ABSENCE_MS);
    expect(server.received.slice(4)).toEqual([]);
  });

  /**
   * Two subscriptions to one subject are two re-asks, which is the count the
   * server holds: one unsubscribe drops one of its entries, so a reconnect
   * that re-asked once for a subject held twice would leave the server's
   * count lower than this side's, and the next unsubscribe would take the
   * subject away from a caller still drawing it.
   */
  it('re-asks once per subscription, not once per subject', async () => {
    const { server, conn } = await connected();
    conn.subscribe(HOME);
    conn.subscribe(HOME);
    await until(() => server.received.length === 2, 'both subscribes');

    server.drop();
    await until(() => server.received.length >= 4, 'both re-asks');

    await quiet(ABSENCE_MS);
    expect(server.received.length, 'a subject held twice was re-asked for once').toBe(4);
  });

  /**
   * **The shown seat is remembered and re-sent on every reconnect**, because
   * the server's showing is per connection and a drop ends it. `null` is
   * "nothing of mine is on screen", so it is re-sent as itself rather than
   * treated as nothing to say.
   */
  it('sends the shown seat, and re-sends it after a reconnect', async () => {
    const { server, conn } = await connected();
    const seat: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
    const showings = (): Extract<ClientMessage, { kind: 'showing' }>[] =>
      server.received.filter(
        (message): message is Extract<ClientMessage, { kind: 'showing' }> =>
          message.kind === 'showing',
      );

    conn.showing(seat);
    await until(() => showings().length === 1, 'the showing to arrive');
    conn.showing(null);
    await until(() => showings().length === 2, 'the clearing showing to arrive');
    conn.showing(seat);
    await until(() => showings().length === 3, 'the seat to be shown again');

    server.drop();
    await untilStatus(conn, 'open', 'the reconnect');
    await until(() => showings().length === 4, 'the reconnect to re-send the shown seat');
    expect(showings().at(-1), 'the reconnect did not re-send the shown seat').toEqual({
      kind: 'showing',
      seat,
    });
  });

  /**
   * **A rotation claim is remembered and re-sent on every reconnect**, because
   * the server's claim is per connection: a device that holds an enrolment
   * states it once, and a drop must not silently stop its rotations arriving.
   */
  it('holds the enrolment claim for a v40 greeting, and re-sends it after a reconnect', async () => {
    const { server, conn } = await connected();
    const claims = (): Extract<ClientMessage, { kind: 'vault_enrolment_claim' }>[] =>
      server.received.filter(
        (message): message is Extract<ClientMessage, { kind: 'vault_enrolment_claim' }> =>
          message.kind === 'vault_enrolment_claim',
      );

    conn.claimVaultEnrolment('0192e1c0-0000-7000-8000-0000000000cc', 'vault');
    // **A v39 server does not speak the claim**, and sending it would book a
    // refusal on a subscription still waiting for its own answer.
    server.send({
      kind: 'greeting',
      // Hardcoded rather than derived from the constant under test: the
      // server on the other end is 39, and the test proves the hold.
      version: 39,
      settings: DEFAULT_SETTINGS,
    });
    await quiet(ABSENCE_MS);
    expect(claims(), 'a v39 server was sent a claim').toHaveLength(0);

    // The v40 greeting is what sends it.
    server.send({ kind: 'greeting', version: PROTOCOL_VERSION, settings: DEFAULT_SETTINGS });
    await until(() => claims().length === 1, 'the claim to arrive');

    server.drop();
    await untilStatus(conn, 'open', 'the reconnect');
    // **The server has the new socket before the greeting goes out**: a
    // status of `open` can beat the server's own connection handler.
    await until(() => server.dials.length === 2, 'the second dial');
    // **A reconnect starts ungreeted**: the claim waits for the new greeting.
    server.send({ kind: 'greeting', version: PROTOCOL_VERSION, settings: DEFAULT_SETTINGS });
    await until(() => claims().length === 2, 'the reconnect to re-send the claim');
    expect(claims().at(-1), 'the reconnect did not re-send the claim').toEqual({
      kind: 'vault_enrolment_claim',
      enrolment: '0192e1c0-0000-7000-8000-0000000000cc',
      purpose: 'vault',
    });
  });

  /**
   * **A seat is the client's own to re-open.** A reconnect re-asks the
   * subjects whose stores this client still holds, but a seat subject is left
   * out: only the shown seat re-attaches (through `session/live.ts`), and the
   * rest re-attach on their next click.
   */
  it('re-asks the subjects it holds on a reconnect, but never a seat', async () => {
    const { server, conn } = await connected();
    const seat: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
    conn.subscribe(HOME);
    conn.subscribe({ session: seat });
    await until(() => server.received.length === 2, 'both subscribes to arrive');

    const before = server.received.length;
    server.drop();
    await untilStatus(conn, 'open', 'the reconnect');
    await until(() => server.received.length > before, 'the reconnect to re-ask');
    const after = server.received.slice(before);
    expect(
      after.some((message) => message.kind === 'subscribe' && message.what === HOME),
      'the reconnect stopped re-asking the home',
    ).toBe(true);
    // The loop is synchronous, so by the home's own ask a seat ask would be
    // in the log already.
    expect(
      after.some((message) => message.kind === 'subscribe' && typeof message.what === 'object'),
      'a seat re-attached itself on resume instead of waiting for a click',
    ).toBe(false);
  });

  /**
   * A refusal names no subject, so it belongs to the ask whose id it echoes -
   * never to whichever ask happens to be oldest. A refusal for the newer ask
   * must leave the older one waiting on its own answer.
   */
  it('gives a refusal to the ask id the error echoes', async () => {
    const { server, conn } = await connected();
    const orchestrator: Subject = { session: ORCHESTRATOR };
    const w1: Subject = { session: { org: 'TestOrg', project: 'proj', label: 'w1' } };
    const first = conn.subscribe(orchestrator); // ask 2
    const second = conn.subscribe(w1); // ask 3
    await until(() => server.received.length === 2, 'both subscribes');

    server.send({
      kind: 'error',
      what: 'subscribe',
      why: 'forge holds no session for that seat',
      ask: 3,
    });

    await until(() => second.state().kind === 'refused', 'the refusal to land');
    expect(second.state()).toEqual({
      kind: 'refused',
      why: 'forge holds no session for that seat',
    });
    expect(first.state(), 'the refusal went to the older subscription').toEqual({
      kind: 'loading',
    });
    // The older ask's own answer still lands, named by its own id.
    server.send({ kind: 'snapshot', subject: orchestrator, ask: 2, data: { who: 'ok' } });
    await until(() => first.state().kind === 'ready', 'the older answer to land');
    expect(first.snapshot()).toEqual({ who: 'ok' });
  });

  /**
   * **A refused seat ask will get no snapshot**, so its pending mark goes by
   * its ask id: an orphan mark would judge a later answer. Here the first
   * answer anchors the run, a refresh asks after it, and the refusal names
   * the refresh's ask - so a snapshot carrying that id is untracked and
   * ignored on the anchored run.
   */
  it('drops a refused seat ask mark by its ask id', async () => {
    const { server, conn } = await connected();
    const seat: Subject = { session: ORCHESTRATOR };
    const store = conn.subscribe(seat); // ask 2
    await until(() => server.received.length === 1, 'the seat subscribe');
    server.send({
      kind: 'snapshot',
      subject: seat,
      ask: 2,
      data: { header: { session_id: 'occ', seq: 6 } },
    });
    await until(() => store.state().kind === 'ready', 'the first answer to land');
    const asks: AskEvent[] = [];
    conn.onAsk((event) => asks.push(event));
    conn.refresh(seat); // unsubscribe + subscribe ask 3
    await until(() => server.received.length === 3, 'the refresh pair');
    server.send({
      kind: 'error',
      what: 'subscribe',
      why: 'forge holds no session for that seat',
      ask: 3,
    });
    await until(() => store.state().kind === 'refused', 'the refusal to land');
    expect(asks, 'the refused ask was not marked lost by its id').toEqual([
      { seat: ORCHESTRATOR, ask: 3, kind: 'subscribe', state: 'sent' },
      { seat: ORCHESTRATOR, ask: 3, kind: 'subscribe', state: 'lost' },
    ]);
    // The refused ask's mark is gone: its answer is untracked and ignored on
    // the anchored run, so a following frame opens no hole.
    server.send({
      kind: 'snapshot',
      subject: seat,
      ask: 3,
      data: { header: { session_id: 'occ', seq: 1 } },
    });
    server.send({
      kind: 'update',
      seq: 2,
      span: 1,
      update: {
        chat_appended: {
          key: ORCHESTRATOR,
          msg: { type: 'user', uuid: 'u2', message: { role: 'user', content: 'm2' } },
        },
      },
    });
    await quiet(ABSENCE_MS);
    expect(
      server.received.filter((message) => message.kind === 'seat_range'),
      'the refused ask mark still judged a later answer',
    ).toEqual([]);
  });

  /**
   * **A subscribe refusal is applied before the ask is reported lost.** A
   * page's lost handler serves a latched want; if the loss is reported first
   * the store still reads loading and the want is served into a seat the
   * server just refused. The error frame reaches the page with the refused
   * store already in place, and the ask_lost event follows it.
   */
  it('applies a subscribe refusal before reporting its ask lost', async () => {
    const { server, conn } = await connected();
    const seat: Subject = { session: ORCHESTRATOR };
    const store = conn.subscribe(seat); // ask 2
    await until(() => server.received.length === 1, 'the subscribe');
    const order: string[] = [];
    conn.onMessage((message) => {
      if (message.kind === 'error') order.push(`error:${store.state().kind}`);
    });
    conn.onAsk((event) => {
      if (event.state === 'lost') order.push(`lost:${store.state().kind}`);
    });
    server.send({
      kind: 'error',
      what: 'subscribe',
      why: 'forge holds no session for that seat',
      ask: 2,
    });
    await until(() => order.length === 2, 'the refusal frame and the lost event');
    expect(order, 'the loss was reported before the refusal landed').toEqual([
      'error:refused',
      'lost:refused',
    ]);
  });

  /**
   * **A released ask is still reported lost without refusing the seat.** The
   * released-before-answer sentence marks only its own ask lost; the store
   * stays loading and the fresh ask's mark is untouched.
   */
  it('still reports a released ask lost without refusing its seat', async () => {
    const { server, conn } = await connected();
    const seat: Subject = { session: ORCHESTRATOR };
    const store = conn.subscribe(seat); // ask 2
    await until(() => server.received.length === 1, 'the subscribe');
    conn.refresh(seat); // unsubscribe + ask 3
    await until(() => server.received.length === 3, 'the refresh pair');
    const asks: AskEvent[] = [];
    conn.onAsk((event) => asks.push(event));
    server.send({
      kind: 'error',
      what: 'subscribe',
      why: RELEASED_BEFORE_ANSWER,
      seat: ORCHESTRATOR,
      ask: 2,
    });
    await until(
      () => asks.some((event) => event.state === 'lost'),
      'the released ask to be marked lost',
    );
    expect(store.state(), 'a released ask refused its seat').toEqual({ kind: 'loading' });
    expect(asks.at(-1)).toEqual({ seat: ORCHESTRATOR, ask: 2, kind: 'subscribe', state: 'lost' });
  });

  /**
   * **A released read's sentence is bookkeeping, not the seat's refusal.** A
   * page refresh replaces the read outstanding on a seat, and the server
   * answers the superseded read with the released-before-answer sentence,
   * naming that ask's id, while the fresh read's answer is still on its way.
   * The released ask is marked lost by its id and nothing is refused: the
   * store stays loading and the fresh ask's mark is untouched.
   */
  it('treats a released-before-answer error as bookkeeping, not a seat refusal', async () => {
    const { server, conn } = await connected();
    const seat: Subject = { session: ORCHESTRATOR };
    const store = conn.subscribe(seat); // ask 2
    await until(() => server.received.length === 1, 'the seat subscribe');

    const asks: AskEvent[] = [];
    conn.onAsk((event) => asks.push(event));
    // The page refreshes: unsubscribe + subscribe asks again (ask 3) while
    // the superseded ask (ask 2) is still outstanding.
    conn.refresh(seat);
    await until(() => server.received.length === 3, 'the refresh pair');
    expect(peekAsk(subjectKey(seat)), 'the refresh noted its ask once').toBe('refresh');

    // The server answers the superseded read with the released sentence: the
    // page's store stays loading and the refresh's ask keeps its mark.
    let stateAtReleased: string | null = null;
    conn.onMessage((message) => {
      if (message.kind === 'error' && message.why === RELEASED_BEFORE_ANSWER) {
        stateAtReleased = store.state().kind;
      }
    });
    server.send({
      kind: 'error',
      what: 'subscribe',
      why: RELEASED_BEFORE_ANSWER,
      seat: ORCHESTRATOR,
      ask: 2,
    });
    await until(() => stateAtReleased !== null, 'the released error to reach the page');
    expect(stateAtReleased, 'the released error refused the seat').toBe('loading');
    expect(asks, 'the released ask was not marked lost by its id').toEqual([
      { seat: ORCHESTRATOR, ask: 3, kind: 'subscribe', state: 'sent' },
      { seat: ORCHESTRATOR, ask: 2, kind: 'subscribe', state: 'lost' },
    ]);

    // The snapshot answering the refresh lands, carrying the refresh's ask id.
    // The first answer anchors the run at its count.
    server.send({
      kind: 'snapshot',
      subject: seat,
      ask: 3,
      data: { header: { session_id: 'occ', seq: 1 } },
    });
    await until(() => store.state().kind === 'ready', 'the refresh answer to land');
    expect(store.snapshot(), 'the new answer landed').toEqual({
      header: { session_id: 'occ', seq: 1 },
    });
    server.send({
      kind: 'update',
      seq: 2,
      span: 1,
      update: {
        chat_appended: {
          key: ORCHESTRATOR,
          msg: { type: 'user', uuid: 'u2', message: { role: 'user', content: 'm2' } },
        },
      },
    });
    await until(
      () => server.received.some((message) => message.kind === 'seat_range'),
      'the lowered count range ask',
    );
    expect(
      server.received.filter((message) => message.kind === 'seat_range'),
      'the refresh snapshot was not adopted fresh',
    ).toEqual([{ kind: 'seat_range', slot: ORCHESTRATOR, epoch: 'occ', from: 1, to: 1, ask: 4 }]);
    expect(asks.at(-1), 'the range ask reported its own wire id').toEqual({
      seat: ORCHESTRATOR,
      ask: 4,
      kind: 'range',
      state: 'sent',
    });
  });

  /**
   * **A v8 server cannot read a `board` subscribe at all**, so it answers
   * `client_message` rather than a subscribe refusal. The refused
   * subscription is still the oldest ask, and the page is told which subject
   * it was - otherwise the board waits for an answer that never comes
   * (#2517).
   */
  it("gives an unknown-message error to the board's ask, as its refusal", async () => {
    const { server, conn } = await connected();
    const board = conn.subscribe(BOARD);
    await until(() => server.received.length === 1, 'the board subscribe');
    const seen: ServerMessage[] = [];
    conn.onMessage((message) => seen.push(message));

    server.send({
      kind: 'error',
      what: 'client_message',
      why: 'that is not a message this server knows',
    });

    await until(() => board.state().kind === 'refused', 'the refusal to land');
    expect(board.state()).toEqual({
      kind: 'refused',
      why: 'that is not a message this server knows',
    });
    expect(seen.at(-1), 'the refusal did not name its subject to the page').toMatchObject({
      kind: 'error',
      what: 'client_message',
      subject: BOARD,
    });
  });

  /**
   * A refresh over a store that is already ready is refused with no store in
   * `loading` to find, so attribution is a queue of asks rather than a scan
   * of states. Without it the store keeps a `ready` state and a full
   * snapshot while the server has dropped the subscription, and nothing for
   * that subject ever arrives again with nothing saying so.
   */
  it('refuses a store that was already answered and then re-asked', async () => {
    const { server, conn } = await connected();
    const seat: Subject = { session: ORCHESTRATOR };
    const store = conn.subscribe(seat);
    await until(() => server.received.length === 1, 'the subscribe');
    server.send({ kind: 'snapshot', subject: seat, ask: 2, data: { who: 'orchestrator' } });
    await until(() => store.state().kind === 'ready', 'the snapshot');

    conn.refresh(seat);
    await until(() => server.received.length === 3, 'the refresh pair');
    server.send({
      kind: 'error',
      what: 'subscribe',
      why: 'forge holds no session for that seat',
      ask: 3,
    });

    await until(() => store.state().kind === 'refused', 'the refusal to land');
  });

  /**
   * Every ask outstanding when the socket dropped died with it, and the
   * reconnect asks again. Leaving the dead ones queued puts stale keys in
   * front of the live ones, and a refusal pops the oldest - so it lands on a
   * store the server had already answered while the genuinely refused one
   * reads as loading for the life of the connection.
   */
  it('forgets the asks a drop killed, so a later refusal finds its own', async () => {
    const { server, conn } = await connected();
    // The subjects a resume re-asks: a seat is the page's own to re-open, and
    // a visited one is not re-asked by the connection at all.
    const first: Subject = 'home';
    const second: Subject = 'dictate_models';
    const third: Subject = 'archived';

    const home = conn.subscribe(first); // ask 2
    const models = conn.subscribe(second); // ask 3
    await until(() => server.received.length === 2, 'both subscribes');
    server.send({ kind: 'snapshot', subject: first, ask: 2, data: { who: 'home' } });
    await until(() => home.state().kind === 'ready', 'the home to be answered');

    // `dictate_models` is still outstanding when the socket goes.
    server.drop();
    await until(() => server.received.length >= 4, 'both re-asks');
    // The reconnect re-asks the home (ask 4) and dictate_models (ask 6);
    // dictate itself is the stub's own intercepted ask 5.
    server.send({ kind: 'snapshot', subject: first, ask: 4, data: { who: 'home' } });
    server.send({ kind: 'snapshot', subject: second, ask: 6, data: { who: 'dictate_models' } });
    await until(() => models.state().kind === 'ready', 'the models read to be answered');

    const archived = conn.subscribe(third); // ask 7
    await until(() => server.received.length >= 5, 'the third subscribe');
    server.send({
      kind: 'error',
      what: 'subscribe',
      why: 'no archived read here',
      ask: 7,
    });

    await until(() => archived.state().kind === 'refused', 'the refusal to land on archived');
    expect(models.state(), 'the refusal went to a subscription already answered').toEqual({
      kind: 'ready',
    });
  });

  /**
   * **The transport owns the `more` ask ledger.** A dropped socket takes every
   * ask answer with it, so the ledger's pending asks go with the link, and an
   * answer landing for a seat with no Chat listener still retires its token
   * before any listener reads the message.
   */
  it('drops the ledger asks a connection had when it leaves open', async () => {
    const { conn } = await connected();
    const key = subjectKey({ session: ORCHESTRATOR });
    noteAsk(conn, key);
    noteAsk(conn, key);
    expect(pendingAsksFor(conn, key), 'precondition: two asks pending').toBe(2);

    conn.close();

    expect(pendingAsksFor(conn, key), 'the closed connection kept its pending asks').toBe(0);
  });

  it('retires a seat ask on a page and a more refusal without a chat listener', async () => {
    const { server, conn } = await connected();
    const key = subjectKey({ session: ORCHESTRATOR });

    noteAsk(conn, key);
    server.send({ kind: 'page', conversation: ORCHESTRATOR, turns: [], cursor: null });
    await until(() => pendingAsksFor(conn, key) === 0, 'the page to retire the ask');

    noteAsk(conn, key);
    server.send({ kind: 'error', what: 'more', why: 'gone', seat: ORCHESTRATOR });
    await until(() => pendingAsksFor(conn, key) === 0, 'the refusal to retire the ask');
  });

  /**
   * **A re-ask that states no scope keeps the review read's.** The refresh
   * falls back to the scope the seat was last asked with, so a fallback that
   * dropped it would turn a review read's retry into an ordinary record.
   */
  it('keeps the held review scope on a re-ask that states none', async () => {
    const { server, conn } = await connected();
    const seat: Subject = { session: ORCHESTRATOR };
    conn.subscribe(seat, { review: true });
    await until(() => server.received.length === 1, 'the review subscribe');

    expect(conn.refresh(seat), 'the re-ask went').toBe(true);
    await until(() => server.received.length >= 3, 'the refresh pair');
    expect(server.received[2], 'the re-ask kept the held review scope').toEqual({
      kind: 'subscribe',
      what: seat,
      answering: false,
      review: true,
      ask: 3,
    });
  });

  /**
   * **A re-ask supersedes the ask it replaces.** A lost answer leaves its
   * entry in the outstanding queue; the refresh adds another, and `refuse` -
   * which carries no subject and takes the OLDEST key - would then hand a
   * later refusal to the subject of the lost ask rather than to the
   * subscription the server actually refused. The refresh pair is net-zero
   * on the wire, so the bookkeeping is net-zero too.
   */
  it('sends a later refusal to the subscription the server refused', async () => {
    const { server, conn } = await connected();
    const seats = { org: 'TestOrg', project: 'proj' };
    const w1: Subject = { session: { ...seats, label: 'w1' } };
    const w2: Subject = { session: { ...seats, label: 'w2' } };

    const recovered = conn.subscribe(w1); // ask 2
    await until(() => server.received.length >= 1, 'the first subscribe');
    // The first answer is lost, so a refresh supersedes it (ask 3); that
    // answer lands, named by the refresh's ask id.
    expect(conn.refresh(w1)).toBe(true);
    await until(() => server.received.length >= 3, 'the refresh pair');
    server.send({ kind: 'snapshot', subject: w1, ask: 3, data: { who: 'w1' } });
    await until(() => recovered.state().kind === 'ready', 'the refresh to answer');

    // A second subscription, still loading, and then the refusal: it is w2's,
    // named by the ask id the second subscribe minted (ask 4).
    const second = conn.subscribe(w2);
    await until(() => server.received.length >= 4, 'the second subscribe');
    server.send({
      kind: 'error',
      what: 'subscribe',
      why: 'forge holds no session for that seat',
      ask: 4,
    });

    await until(() => second.state().kind === 'refused', 'the refusal to land on w2');
    expect(recovered.state(), 'the recovered seat keeps its answer').toEqual({ kind: 'ready' });
  });

  /**
   * One unsubscribe drops one entry: a second subscribe to one subject adds
   * a second entry rather than replacing the first, because two
   * subscriptions to one seat are one seat still being shown.
   */
  it('drops one subscription per unsubscribe', async () => {
    const { server, conn } = await connected();

    conn.subscribe(HOME);
    conn.subscribe(HOME);
    conn.unsubscribe(HOME);
    await until(() => server.received.length === 3, 'all three messages');
    expect(server.received[2]).toEqual({ kind: 'unsubscribe', what: HOME });
    // Still held: one of the two is still open.
    expect(conn.store(HOME)).toBeDefined();

    conn.unsubscribe(HOME);
    await until(() => server.received.length === 4, 'the second unsubscribe');
    expect(conn.store(HOME)).toBeUndefined();
  });

  /** A seat is addressed by its slot, so two seats are two stores. */
  it('keeps one store per seat, keyed by the slot', async () => {
    const { server, conn } = await connected();
    const orchestrator: Subject = { session: ORCHESTRATOR };
    const w1: Subject = { session: { org: 'TestOrg', project: 'proj', label: 'w1' } };

    conn.subscribe(orchestrator);
    conn.subscribe(w1);
    await until(() => server.received.length === 2, 'both subscribes');
    server.send({ kind: 'snapshot', subject: orchestrator, ask: 2, data: { who: 'orchestrator' } });
    server.send({ kind: 'snapshot', subject: w1, ask: 3, data: { who: 'w1' } });

    await until(() => conn.store(w1)?.snapshot() !== null, 'the second snapshot');
    expect(conn.store(orchestrator)?.snapshot()).toEqual({ who: 'orchestrator' });
    expect(conn.store(w1)?.snapshot()).toEqual({ who: 'w1' });
  });

  /**
   * An update carrying a seat goes to that seat's store, which is what makes
   * a subscription a seat: routing everything to the home store would leave a
   * session page's store holding its snapshot and never a word after it.
   *
   * And the home gets it only when the fleet classification says so. A turn's
   * own words are the bulk of the stream and no row shows one, so a home
   * store fed every frame a watched seat emitted would hold the conversation
   * the server deliberately withholds from a home subscriber.
   */
  it('routes an update to its seat, and to the home only when the fleet cares', async () => {
    const { server, conn } = await connected();
    const orchestrator: Subject = { session: ORCHESTRATOR };
    conn.subscribe(orchestrator);
    conn.subscribe(HOME);
    await until(() => server.received.length === 2, 'both subscribes');

    server.send({ kind: 'update', update: { turn_cancelled: { key: ORCHESTRATOR } } });
    const seat = conn.store(orchestrator);
    await until(() => (seat?.updates().length ?? 0) === 1, 'the seat to hear it');
    expect(conn.store(HOME)?.updates()).toEqual([{ turn_cancelled: { key: ORCHESTRATOR } }]);

    server.send({
      kind: 'update',
      update: { chat_appended: { key: ORCHESTRATOR, msg: { type: 'assistant' } } },
    });
    await until(() => (seat?.updates().length ?? 0) === 2, 'the second update');
    expect(conn.store(HOME)?.updates(), "a turn's own words reached the home store").toHaveLength(
      1,
    );
  });

  /**
   * A refused subscribe is an answer rather than a silence - the server sends
   * one for a seat nobody has started, so a page can say why instead of
   * drawing an empty snapshot as a broken page. `snapshot: null` cannot carry
   * that, so the store carries the refusal itself.
   */
  it('gives a refused subscribe a store that says so', async () => {
    const { server, conn } = await connected();
    const seat: Subject = { session: ORCHESTRATOR };
    const store = conn.subscribe(seat);
    await until(() => server.received.length === 1, 'the subscribe to arrive');

    server.send({
      kind: 'error',
      what: 'subscribe',
      why: 'forge holds no session for that seat',
      ask: 2,
    });

    await until(() => store.state().kind === 'refused', 'the refusal to land');
    expect(store.state()).toEqual({
      kind: 'refused',
      why: 'forge holds no session for that seat',
    });
    expect(store.snapshot()).toBeNull();
  });

  /**
   * **A repeated refusal is reported once.** A page asks a refused seat again
   * on a beat, and every ask meets the same words; a warning per retry would
   * flood the console with nothing new. The first refusal is news, and so is
   * one whose words changed.
   */
  it('reports a repeated refusal once, and a changed one again', async () => {
    const warned: string[] = [];
    const spy = vi.spyOn(console, 'warn').mockImplementation((...args) => {
      warned.push(String(args[0]));
    });
    try {
      const { server, conn } = await connected();
      const seat: Subject = { session: ORCHESTRATOR };
      const store = conn.subscribe(seat);
      // The retry's own shape: the same subject asked again.
      conn.subscribe(seat);
      conn.subscribe(seat);
      await until(() => server.received.length === 3, 'the asks to arrive');

      const why = 'forge holds no session for that seat';
      server.send({ kind: 'error', what: 'subscribe', why, ask: 2 });
      server.send({ kind: 'error', what: 'subscribe', why, ask: 3 });
      server.send({ kind: 'error', what: 'subscribe', why: 'a different reason', ask: 4 });

      await until(() => {
        const state = store.state();
        return state.kind === 'refused' && state.why === 'a different reason';
      }, 'the changed refusal to land');
    } finally {
      spy.mockRestore();
    }

    expect(
      warned.filter((line) => line.includes('was refused')),
      'a repeated refusal was reported again',
    ).toHaveLength(2);
  });

  /**
   * **A close ends what the connection held, and nothing replays an ask made
   * after it.** Both halves matter: a want held before the close must stop
   * being held, or a page goes on believing a subscription is coming; and a
   * subscribe after it answers a refused store rather than a live one.
   */
  it('refuses a subscribe on a closed connection, and holds nothing it held', async () => {
    const { server, conn } = await connected();
    conn.subscribe(HOME);
    await until(() => server.received.length === 1, 'the subscribe to arrive');
    expect(conn.holds(HOME), 'precondition: the want was held').toBe(true);

    conn.close();
    expect(conn.holds(HOME), 'a closed connection went on holding its wants').toBe(false);

    const store = conn.subscribe(HOME);
    expect(store.state()).toEqual({ kind: 'refused', why: 'this connection is closed' });
    expect(conn.holds(HOME), 'a closed connection held a subscription it refused').toBe(false);
  });

  /**
   * A page keeps its contents across a drop, which is right, and has to be
   * able to say it is reconnecting, which is the other half: without it a
   * page draws pre-drop data as though it were live.
   */
  it('says where the connection is, and when it drops', async () => {
    const { server, conn } = await connected();
    const seen: string[] = [];
    conn.onStatus((next) => seen.push(next));

    server.drop();
    await until(() => seen.includes('connecting'), 'the drop to be reported');
    expect(conn.status()).toBe('connecting');

    conn.close();
    expect(conn.status()).toBe('closed');
  });

  /**
   * The status-bound wait fails a connection that will not come back by name,
   * not by clock: the words are what a red run has to be triaged by.
   */
  it('names a closed connection rather than running the wait out', async () => {
    const { conn } = await connected();
    conn.close();

    await expect(untilStatus(conn, 'open', 'the socket to open')).rejects.toThrow(
      'the socket to open: the connection reported closed',
    );
  });

  /**
   * The listener side of the same: a connection that closes WHILE the wait is
   * out fails it by name too, rather than the wait running its deadline out.
   */
  it('names a connection closed under a wait already in flight', async () => {
    const server = await stubServer();
    servers.push(server);
    const conn = connect(server.url);
    opened.push(conn);

    const waited = untilStatus(conn, 'open', 'the socket to open');
    conn.close();

    await expect(waited).rejects.toThrow('the socket to open: the connection reported closed');
  });

  /**
   * The wait rides the connection's own transitions, not a poll budget: a
   * reconnect that outlasts the budget still lands. That is the class a
   * saturated machine was reported as a false failure through.
   */
  it('rides a reconnect that outlasts the poll budget', async () => {
    // The holder is an object because a bare `let` reads as still-null to the
    // compiler here: the assignment happens inside the listener it never sees.
    const listener: { report?: ((status: ConnectionStatus) => void) | undefined } = {};
    let status: ConnectionStatus = 'connecting';
    // Two verbs of a connection, so the test drives the transition itself
    // rather than waiting on a real socket's timing - the cast is what lets a
    // partial stand in for the whole here.
    const conn = {
      status: () => status,
      onStatus: (fn: (next: ConnectionStatus) => void) => {
        listener.report = fn;
        return () => {
          listener.report = undefined;
        };
      },
    } as unknown as Connection;

    const waited = untilStatus(conn, 'open', 'the socket to open');
    await new Promise((resolve) => setTimeout(resolve, POLL_MS + 100));
    status = 'open';
    listener.report?.('open');

    await expect(waited).resolves.toBeUndefined();
  });

  /**
   * The core's own `slot()`, read off the wire: the 41 variants carrying a
   * `key: SessionSlot` have a seat, and the rest have none at all.
   */
  it('reads a seat off the update that carries one, and none off the rest', () => {
    expect(slotOf({ turn_cancelled: { key: ORCHESTRATOR } })).toEqual(ORCHESTRATOR);
    expect(slotOf('catalog_loaded')).toBeNull();
    expect(slotOf({ service_status: { state: 'ok' } })).toBeNull();
  });

  /** An error names what failed and why, and reaches a listener rather than being dropped. */
  it('reports an error the core sent', async () => {
    const { server, conn } = await connected();
    const seen: ServerMessage[] = [];
    conn.onMessage((message) => seen.push(message));

    server.send({ kind: 'error', what: 'dispatch', why: 'that seat is gone' });
    await until(() => seen.length === 1, 'the error to arrive');
    expect(seen[0]).toEqual({ kind: 'error', what: 'dispatch', why: 'that seat is gone' });
  });

  /**
   * A frame that is not JSON is reported and dropped rather than thrown, and
   * the frame after it still arrives. This is the one boundary the client's
   * whole surface is narrowed at.
   *
   * The second half is not what the guard buys: `ws` swallows a handler's
   * throw and emits `error` instead, so deleting the try/catch leaves the next
   * frame arriving anyway and only the report below fails. It is here for the
   * change that makes a decode failure fatal, by closing the connection or by
   * rethrowing, and that is the shape it catches.
   */
  it('reports a frame that does not parse and keeps reading the ones after it', async () => {
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const { server, conn } = await connected();
    const seen: ServerMessage[] = [];
    conn.onMessage((message) => seen.push(message));

    server.raw('not a frame at all');
    server.send({ kind: 'update', update: 'catalog_loaded' });

    await until(() => seen.length === 1, 'the frame after the unreadable one');
    expect(seen[0], 'the frame after an unreadable one did not arrive').toEqual({
      kind: 'update',
      update: 'catalog_loaded',
    });
    expect(
      warned.mock.calls.flat().join(' '),
      'a frame that does not parse was dropped without a word',
    ).toContain('a frame this client could not read');
  });

  /**
   * One page's listener throwing must not silence the pages after it: a throw
   * out of the loop leaves every listener behind it with the last frame it had
   * and nothing saying why.
   */
  it('gives a frame to every listener when one of them throws', async () => {
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const { server, conn } = await connected();
    const threw: ServerMessage[] = [];
    const behind: ServerMessage[] = [];
    conn.onMessage((message) => {
      threw.push(message);
      throw new Error('this page is broken');
    });
    conn.onMessage((message) => behind.push(message));

    server.send({ kind: 'update', update: 'catalog_loaded' });

    // The throwing listener is the one that runs first, so it hears the frame
    // in either case; waiting on it is waiting for the delivery, not for the
    // outcome.
    await until(() => threw.length === 1, 'the frame to be delivered');
    await quiet(ABSENCE_MS);
    expect(threw).toHaveLength(1);
    expect(behind, 'a listener that threw silenced the listener behind it').toEqual([
      { kind: 'update', update: 'catalog_loaded' },
    ]);
    expect(
      warned.mock.calls.flat().join(' '),
      'a listener that threw was silenced without a word',
    ).toContain('a message listener threw');
  });
});

describe('ask identity and the awaiting ledger', () => {
  /**
   * **A released error names its own ask and touches nothing else.** The
   * superseded ask is marked lost by its id and removed from the ledger; no
   * store is refused, the live ask stays loading, and the released frame
   * still reaches the page's listeners.
   */
  it('removes only the released ask, leaving the live ask loading', async () => {
    const { server, conn } = await connected();
    const seat: Subject = { session: ORCHESTRATOR };
    const other: Subject = { session: { org: 'TestOrg', project: 'proj', label: 'w1' } };
    const events: AskEvent[] = [];
    conn.onAsk((event) => events.push(event));
    const seen: ServerMessage[] = [];
    conn.onMessage((message) => seen.push(message));
    const first = conn.subscribe(seat); // ask 2
    const second = conn.subscribe(other); // ask 3
    await until(() => server.received.length === 2, 'both subscribes');

    server.send({
      kind: 'error',
      what: 'subscribe',
      why: RELEASED_BEFORE_ANSWER,
      ask: 2,
    });
    await until(
      () => events.some((event) => event.state === 'lost'),
      'the released ask to be marked lost',
    );
    expect(events.filter((event) => event.state === 'lost')).toEqual([
      { seat: ORCHESTRATOR, ask: 2, kind: 'subscribe', state: 'lost' },
    ]);
    expect(
      seen.some((message) => message.kind === 'error' && message.why === RELEASED_BEFORE_ANSWER),
      'the released frame did not reach the listeners',
    ).toBe(true);
    expect(first.state(), 'the released ask refused its store').toEqual({ kind: 'loading' });
    expect(second.state(), 'the live ask was disturbed').toEqual({ kind: 'loading' });

    // The live ask's answer still lands, named by its own id; the released
    // store keeps waiting.
    server.send({ kind: 'snapshot', subject: other, ask: 3, data: { who: 'w1' } });
    await until(() => second.state().kind === 'ready', 'the live answer to land');
    expect(second.snapshot()).toEqual({ who: 'w1' });
    expect(first.state(), 'the released store is still waiting').toEqual({ kind: 'loading' });
  });

  /**
   * **A released error for the newer ask leaves the older ask outstanding.**
   * Releasing by position would pop the oldest entry instead: that would
   * report the wrong ask lost, leave the older store unaccounted for its own
   * answer, and let an ask-less `client_message` fallback land on the newer
   * store.
   */
  it('releases the newer ask by its id, leaving the older ask outstanding', async () => {
    const { server, conn } = await connected();
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      const seat: Subject = { session: ORCHESTRATOR };
      const other: Subject = { session: { org: 'TestOrg', project: 'proj', label: 'w1' } };
      const events: AskEvent[] = [];
      conn.onAsk((event) => events.push(event));
      const first = conn.subscribe(seat); // ask 2
      const second = conn.subscribe(other); // ask 3
      await until(() => server.received.length === 2, 'both subscribes');

      server.send({
        kind: 'error',
        what: 'subscribe',
        why: RELEASED_BEFORE_ANSWER,
        ask: 3,
      });
      await until(
        () => events.some((event) => event.state === 'lost'),
        'the released ask to be marked lost',
      );
      expect(events.filter((event) => event.state === 'lost')).toEqual([
        {
          seat: { org: 'TestOrg', project: 'proj', label: 'w1' },
          ask: 3,
          kind: 'subscribe',
          state: 'lost',
        },
      ]);
      expect(second.state(), 'the released newer ask refused its store').toEqual({
        kind: 'loading',
      });
      expect(first.state(), 'the older ask was disturbed').toEqual({ kind: 'loading' });

      // The older ask is still in the ledger: its own answer lands, accounted.
      server.send({ kind: 'snapshot', subject: seat, ask: 2, data: { who: 'seat' } });
      await until(() => first.state().kind === 'ready', 'the older answer to land');
      expect(first.snapshot()).toEqual({ who: 'seat' });
      expect(
        warned.mock.calls.some((call) => String(call[0]).includes('cannot account')),
        'the older ask was no longer tracked',
      ).toBe(false);
      expect(second.state(), 'the released store was disturbed').toEqual({ kind: 'loading' });

      // The released ask is gone from the ledger too: an ask-less
      // client_message fallback finds nothing left and refuses nothing.
      server.send({
        kind: 'error',
        what: 'client_message',
        why: 'that is not a message this server knows',
      });
      await until(
        () => warned.mock.calls.some((call) => String(call[0]).includes('cannot account')),
        'the ask-less refusal to find no awaiting ask',
      );
      expect(second.state(), 'the ask-less refusal popped the released ask').toEqual({
        kind: 'loading',
      });
    } finally {
      warned.mockRestore();
    }
  });

  /**
   * **A snapshot names the ask it answers.** One carrying an unknown ask is
   * reported and pops no awaiting entry: the oldest ask still falls back to
   * the next ask-less `client_message` error.
   */
  it('reports a snapshot with an unknown ask and leaves the awaiting ask alone', async () => {
    const { server, conn } = await connected();
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      const first = conn.subscribe({ session: ORCHESTRATOR }); // ask 2
      const second = conn.subscribe({ session: { org: 'TestOrg', project: 'proj', label: 'w1' } }); // ask 3
      await until(() => server.received.length === 2, 'both subscribes');
      server.send({
        kind: 'snapshot',
        subject: { session: ORCHESTRATOR },
        ask: 999,
        data: { who: 'stray' },
      });
      await until(
        () => warned.mock.calls.some((call) => String(call[0]).includes('cannot account')),
        'the unknown ask to be reported',
      );
      // The oldest awaiting entry was not popped: an error without an ask
      // falls back to ask 2, never to ask 3.
      server.send({
        kind: 'error',
        what: 'client_message',
        why: 'that is not a message this server knows',
      });
      await until(() => first.state().kind === 'refused', 'the oldest ask to be refused');
      expect(second.state(), 'the unknown snapshot popped the oldest awaiting ask').toEqual({
        kind: 'loading',
      });
    } finally {
      warned.mockRestore();
    }
  });

  /**
   * **A subscribe refusal without an ask is reported and ignored.** Under
   * the wire shape every subscribe refusal echoes its ask; one that names
   * none is a shape mismatch and must not refuse whichever store is oldest.
   */
  it('reports a subscribe refusal that names no ask and refuses nothing', async () => {
    const { server, conn } = await connected();
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      const store = conn.subscribe({ session: ORCHESTRATOR }); // ask 2
      await until(() => server.received.length === 1, 'the subscribe');
      server.send({
        kind: 'error',
        what: 'subscribe',
        why: 'forge holds no session for that seat',
      });
      await until(
        () => warned.mock.calls.some((call) => String(call[0]).includes('cannot account')),
        'the ask-less refusal to be reported',
      );
      await quiet(ABSENCE_MS);
      expect(store.state(), 'an ask-less subscribe refusal refused a store').toEqual({
        kind: 'loading',
      });
    } finally {
      warned.mockRestore();
    }
  });

  /**
   * **Every ask carries a minted wire id and reports its lifecycle.** A seat
   * subscribe and a `seat_range` ask each report `sent` with their own id;
   * a removed listener hears nothing more; a non-seat subscribe reports no
   * ask event.
   */
  it('reports ask lifecycle events and stops for a removed listener', async () => {
    const { server, conn } = await connected();
    const events: AskEvent[] = [];
    const stop = conn.onAsk((event) => events.push(event));
    conn.subscribe({ session: ORCHESTRATOR }); // ask 2
    await until(() => server.received.length === 1, 'the subscribe');
    expect(events).toEqual([{ seat: ORCHESTRATOR, ask: 2, kind: 'subscribe', state: 'sent' }]);
    stop();
    expect(conn.seatRange(ORCHESTRATOR, 'occ', 1, 2)).toBe(true);
    await until(() => server.received.length === 2, 'the range ask');
    expect(events, 'a removed listener heard the range ask').toHaveLength(1);
    expect(server.received[1]).toEqual({
      kind: 'seat_range',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      from: 1,
      to: 2,
      ask: 3,
    });
    const more: AskEvent[] = [];
    conn.onAsk((event) => more.push(event));
    conn.subscribe(HOME); // ask 4
    await until(() => server.received.length === 3, 'the home subscribe');
    expect(more, 'a non-seat subscribe emitted an ask event').toEqual([]);
    expect(server.received[2]).toMatchObject({ kind: 'subscribe', what: HOME, ask: 4 });
  });

  /**
   * **A drop loses every outstanding ask.** Each seat ask is reported lost by
   * its id and the awaiting ledger is cleared, so a later ask-less error
   * falls back to the reconnect's own ask and never to a pre-drop one.
   */
  it('marks every outstanding seat ask lost when the socket drops', async () => {
    const { server, conn } = await connected();
    const events: AskEvent[] = [];
    conn.onAsk((event) => events.push(event));
    const seatA: Subject = { session: ORCHESTRATOR };
    const seatB: Subject = { session: { org: 'TestOrg', project: 'proj', label: 'w1' } };
    const first = conn.subscribe(seatA); // ask 2
    conn.subscribe(seatB); // ask 3
    conn.subscribe(HOME); // ask 4
    await until(() => server.received.length === 3, 'all three subscribes');
    events.length = 0;

    server.drop();
    await until(
      () => events.filter((event) => event.state === 'lost').length === 2,
      'both seat asks to be marked lost',
    );
    expect(events.filter((event) => event.state === 'lost')).toEqual([
      { seat: ORCHESTRATOR, ask: 2, kind: 'subscribe', state: 'lost' },
      { seat: seatB.session, ask: 3, kind: 'subscribe', state: 'lost' },
    ]);

    // The awaiting ledger was cleared: the reconnect re-asks the home (ask 5)
    // and an ask-less `client_message` error falls back to that ask, never
    // to a pre-drop seat ask.
    await until(() => server.received.length >= 4, 'the home re-ask');
    server.send({
      kind: 'error',
      what: 'client_message',
      why: 'that is not a message this server knows',
    });
    await until(() => conn.store(HOME)?.state().kind === 'refused', 'the re-ask to be refused');
    expect(first.state(), 'a pre-drop ask entry outlived the drop').toEqual({ kind: 'loading' });
  });
});

describe('the browser viewer', () => {
  /**
   * **A gesture crosses as itself, with its own sequence.** The server
   * drops an event at or below the last one the role carried, so the
   * sequence is the wire's own ordering.
   */
  it('sends a gesture with its own sequence', async () => {
    const { server, conn } = await connected();
    conn.browserInput({ kind: 'text', text: 'hello' });
    conn.browserInput({
      kind: 'wheel',
      x: 1,
      y: 2,
      delta_x: 0,
      delta_y: 40,
      modifiers: {
        alt: false,
        control: false,
        meta: false,
        shift: false,
      },
    });
    await until(() => server.received.length === 2, 'both gestures to arrive');
    expect(server.received[0]).toMatchObject({ kind: 'browser_input', seq: 1 });
    expect(server.received[1]).toMatchObject({ kind: 'browser_input', seq: 2 });
  });

  /**
   * **A relayed frame is the host's own bytes.** The tag names the kind, the
   * header states the size it was painted at, and the page's viewer gets one
   * object with the header read and the payload untouched.
   */
  it("hands a relayed frame to the page's viewer", async () => {
    const { server, conn } = await connected();
    const heard: BrowserFrame[] = [];
    conn.onBrowserFrame((frame) => heard.push(frame));

    server.sendFrame({
      profile: 5,
      tab: 2,
      seq: 7,
      width: 800,
      height: 600,
      key: true,
      page_width: 400,
      page_height: 300,
      bytes: new Uint8Array([0x52, 0x49, 0x46, 0x46]),
    });
    await until(() => heard.length === 1, 'the frame to arrive');
    const frame = heard[0];
    expect(frame?.profile).toBe(5);
    expect(frame?.tab).toBe(2);
    expect(frame?.seq).toBe(7);
    expect([frame?.width, frame?.height]).toEqual([800, 600]);
    expect(frame?.key).toBe(true);
    expect(
      [frame?.page_width, frame?.page_height],
      'the page the pixels were painted from',
    ).toEqual([400, 300]);
    expect([...(frame?.bytes ?? [])]).toEqual([0x52, 0x49, 0x46, 0x46]);
  });

  /** **A binary frame this page cannot read is said, not dropped.** A short
   *  header or an unknown kind used to vanish without a trace. */
  it('says a binary frame it cannot read', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const { server, conn } = await connected();
    const heard: BrowserFrame[] = [];
    conn.onBrowserFrame((frame) => heard.push(frame));

    server.sendBinary(Buffer.from([9, 1, 2]));
    await until(
      () => warn.mock.calls.some((call) => String(call[0]).includes('not a browser frame')),
      'the refusal to be said',
    );
    expect(heard, 'nothing is drawn from it').toHaveLength(0);
    warn.mockRestore();
  });

  /** A viewer call while the socket is down goes nowhere and says so. */
  it('refuses a viewer call while the socket is down', async () => {
    const { server, conn } = await connected();
    conn.close();
    expect(conn.browserInput({ kind: 'text', text: 'x' })).toBe(false);
    expect(server.received).toEqual([]);
  });

  /** One answered chooser goes under its dialog id, and none crosses closed. */
  it('answers a file dialog and refuses while closed', async () => {
    const { server, conn } = await connected();
    const files = [{ name: 'cv.pdf', data: 'AAEC' }];
    expect(conn.browserFileAnswer(7, files)).toBe(true);
    await until(() => server.received.length === 1, 'the file answer to arrive');
    expect(server.received[0]).toEqual({ kind: 'browser_file_answer', id: 7, files });
    conn.close();
    expect(conn.browserFileAnswer(8, [])).toBe(false);
  });

  /**
   * **The page's sound is raw PCM on the binary channel.** The kind-2 header
   * names the packet's identity, rate and channels; the tail is the
   * interleaved i16 samples themselves.
   */
  it('hands a browser audio packet to playSamples', async () => {
    audio.playSamples.mockClear();
    const { server } = await connected();
    server.sendBinary(
      audioFrame({
        profile: 5,
        tab: 2,
        seq: 7,
        rate: 48000,
        channels: 2,
        samples: [0, 16384, -16384, 32767],
      }),
    );
    await until(() => audio.playSamples.mock.calls.length > 0, 'the audio frame to play');
    const call = audio.playSamples.mock.calls[0] as [Int16Array, number, number] | undefined;
    expect(call?.[0]).toBeInstanceOf(Int16Array);
    expect([...(call?.[0] ?? [])]).toEqual([0, 16384, -16384, 32767]);
    expect(call?.[1]).toBe(48000);
    expect(call?.[2]).toBe(2);
  });

  /** A kind-2 frame too short for its header is said, never dropped silently. */
  it('reports a short browser audio frame', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      audio.playSamples.mockClear();
      const { server } = await connected();
      server.sendBinary(Buffer.from([2, 0, 1]));
      await until(
        () => warn.mock.calls.some((call) => String(call[0]).includes('browser audio frame')),
        'the refusal to be said',
      );
      expect(audio.playSamples, 'nothing is played from it').not.toHaveBeenCalled();
    } finally {
      warn.mockRestore();
    }
  });
});

describe('the terminal wire', () => {
  /** One kind-4 output frame: the tag, id u16 LE, seq u32 LE, then bytes. */
  function terminalFrame(id: number, seq: number, payload: number[]): Buffer {
    const bytes = Buffer.alloc(7 + payload.length);
    bytes[0] = 4;
    bytes.writeUInt16LE(id, 1);
    bytes.writeUInt32LE(seq, 3);
    Buffer.from(payload).copy(bytes, 7);
    return bytes;
  }

  it('hands a kind-4 terminal frame to onTerminalFrame', async () => {
    const { server, conn } = await connected();
    const heard: { id: number; seq: number; bytes: Uint8Array }[] = [];
    const stop = conn.onTerminalFrame((frame) => heard.push(frame));

    server.sendBinary(terminalFrame(258, 9, [0x1b, 0x5b, 0x41]));
    await until(() => heard.length === 1, 'the terminal frame to arrive');
    expect(heard[0]?.id, 'the id reads little-endian').toBe(258);
    expect(heard[0]?.seq).toBe(9);
    expect([...(heard[0]?.bytes ?? [])], 'the payload is untouched').toEqual([0x1b, 0x5b, 0x41]);
    stop();
  });

  it('sends terminal input as the kind-5 binary frame', async () => {
    const { server, conn } = await connected();
    expect(conn.terminalInput(258, new Uint8Array([0x61, 0x62]))).toBe(true);
    await until(() => server.binary.length === 1, 'the terminal input frame');
    expect([...(server.binary[0] ?? [])], 'the input frame header and bytes').toEqual([
      5, 2, 1, 0x61, 0x62,
    ]);

    conn.close();
    expect(conn.terminalInput(1, new Uint8Array([0x63])), 'a closed socket took input').toBe(false);
  });
});

describe('the browser audio packet decode', () => {
  /** One packet's bytes, starting at `at` in its own buffer. */
  function packetAt(samples: number[], at: number): Uint8Array {
    const backing = new ArrayBuffer(at + 14 + samples.length * 2);
    const bytes = new Uint8Array(backing, at);
    const view = new DataView(backing, at);
    view.setUint8(0, 2);
    view.setUint16(1, 5, true);
    view.setUint16(3, 2, true);
    view.setUint32(5, 7, true);
    view.setUint32(9, 48000, true);
    view.setUint8(13, 2);
    samples.forEach((sample, index) => view.setInt16(14 + index * 2, sample, true));
    return bytes;
  }

  /**
   * **An aligned payload is a view over the packet's own buffer.** The header
   * is 14 bytes over the wire's ArrayBuffer, so the normal case reads the
   * samples in place rather than copying them through DataView one at a time.
   */
  it('views an aligned payload over the packet buffer', () => {
    const bytes = packetAt([0, 16384, -16384, 32767], 0);
    const decoded = browserAudioFrame(bytes);
    expect(decoded, 'the packet did not decode').not.toBeNull();
    expect([...(decoded?.samples ?? [])]).toEqual([0, 16384, -16384, 32767]);
    expect(decoded?.samples.buffer, 'the samples were copied off the wire buffer').toBe(
      bytes.buffer,
    );
    expect(decoded?.samples.byteOffset).toBe(14);
  });

  /**
   * **An unaligned slice still decodes**: a view whose sample payload is not
   * two-byte aligned cannot be an Int16Array over the buffer, so the DataView
   * fallback reads it sample by sample.
   */
  it('decodes an unaligned slice through the DataView fallback', () => {
    const bytes = packetAt([0, 16384, -16384, 32767], 1);
    const decoded = browserAudioFrame(bytes);
    expect(decoded, 'the packet did not decode').not.toBeNull();
    expect([...(decoded?.samples ?? [])]).toEqual([0, 16384, -16384, 32767]);
    expect(decoded?.samples.buffer, 'the unaligned samples read the packet buffer').not.toBe(
      bytes.buffer,
    );
  });
});

describe('frames this client draws', () => {
  /**
   * **A repaired stretch is a frame this client DRAWS, and the socket must
   * know it.** The chat folds it through its own listener, so this switch has
   * nothing to do with it - but the unknown-frame report below is for a frame
   * that arrived and drew nothing, and a `seat_frames` crossing it read as
   * exactly that on a live drive: a repair the client had asked for, reported
   * as a frame it could not draw.
   */
  it('knows the repair frame it asked for', async () => {
    const { server, conn } = await connected();
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const heard: ServerMessage[] = [];
    conn.onMessage((message) => heard.push(message));
    try {
      server.send({
        kind: 'seat_frames',
        slot: ORCHESTRATOR,
        epoch: null,
        frames: [{ seq: 2, update: 'catalog_loaded' }],
        ask: 1,
      });

      await until(() => heard.length === 1, 'the repair to arrive');
      expect(heard[0]?.kind, 'the frame still reaches the listeners, so the chat folds it').toBe(
        'seat_frames',
      );
      expect(
        warned.mock.calls.flat().join(' '),
        'a frame the client draws was reported as one it does not know',
      ).not.toContain('does not know');
    } finally {
      warned.mockRestore();
    }
  });

  /**
   * **The turn-end delta is a frame the chat draws** (rule 32): the server
   * pushes a turn end's settled turns right after the turn_complete update,
   * and the socket hands it to the chat's listener like any page. Reported
   * as unknown it would read as a frame the client cannot draw on every turn
   * end.
   */
  it('knows the settled-turn delta the chat folds', async () => {
    const { server, conn } = await connected();
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const heard: ServerMessage[] = [];
    conn.onMessage((message) => heard.push(message));
    try {
      server.send({
        kind: 'settled_turns',
        slot: ORCHESTRATOR,
        turns: [{ key: null, messages: [] }],
        seq: 1,
        reread: false,
      });

      await until(() => heard.length === 1, 'the delta to arrive');
      expect(heard[0]?.kind, 'the frame still reaches the listeners, so the chat folds it').toBe(
        'settled_turns',
      );
      expect(
        warned.mock.calls.flat().join(' '),
        'a frame the client draws was reported as one it does not know',
      ).not.toContain('does not know');
    } finally {
      warned.mockRestore();
    }
  });

  /**
   * **The settings frame is a server-wide read, not a diagnostic.** It is
   * taken into the page's store, reported as unknown to nobody, and it writes
   * no perf record: the perf log measures frames a page had to parse, and a
   * document carrying the file's values is not one.
   */
  it('takes a settings frame without reporting it or writing a perf record', async () => {
    const { server, conn } = await connected();
    ownSettingsFrame(conn.settingsOwner ?? conn);
    mockSnapshot.mockClear();
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const heard: ServerMessage[] = [];
    conn.onMessage((message) => heard.push(message));
    try {
      server.send({
        kind: 'settings',
        document: {
          version: 'v1.1.34',
          source: '~/.claude/forge/forge.toml',
          totals: { keys: 1, areas: 1 },
          areas: [
            {
              id: 'server',
              name: 'server',
              note: 'the socket',
              keys: [{ path: 'server.port', kind: 'number', value: 8790, class: 'restart' }],
            },
          ],
        },
      });

      await until(() => heard.length === 1, 'the settings frame to arrive');
      expect(heard[0]?.kind, 'the frame still reaches the listeners').toBe('settings');
      expect(
        warned.mock.calls.flat().join(' '),
        'it is not a frame the client does not know',
      ).not.toContain('does not know');
      expect(get(settingsFrame).status, 'the shell holds the document').toBe('ready');
      expect(mockSnapshot, 'a settings frame writes no perf record').not.toHaveBeenCalled();
    } finally {
      warned.mockRestore();
    }
  });

  /**
   * **The browser's two page doors are frames this client draws.** The
   * takeover answers `browser_file_dialog` and saves `browser_download` on
   * its own listener, so this switch knows both; reported as unknown, the
   * whole frame - the download's base64 bytes included - would be logged.
   */
  it('knows the browser file dialog and download frames', async () => {
    const { server, conn } = await connected();
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const heard: ServerMessage[] = [];
    conn.onMessage((message) => heard.push(message));
    try {
      server.send({
        kind: 'browser_file_dialog',
        id: 3,
        tab: 2,
        multiple: true,
      });
      server.send({
        kind: 'browser_download',
        tab: null,
        name: 'report.pdf',
        data: 'aGk=',
        error: null,
        dropped: false,
        lost: null,
      });

      await until(() => heard.length === 2, 'the browser frames to arrive');
      expect(
        warned.mock.calls.flat().join(' '),
        'a browser frame the client draws was reported as one it does not know',
      ).not.toContain('does not know');
    } finally {
      warned.mockRestore();
    }
  });
});

describe('the liveness probe', () => {
  /**
   * **A clock a test drives needs a socket a test drives.** The cases above
   * use a real ws server, which is the honest transport but cannot be
   * advanced ten seconds at a time; here the fake stands in for the
   * browser's own and the timers are fake.
   */
  class FakeSocket {
    static readonly CONNECTING = 0;
    static readonly OPEN = 1;
    static readonly CLOSING = 2;
    static readonly CLOSED = 3;
    static made: FakeSocket[] = [];

    readyState = FakeSocket.CONNECTING;
    binaryType = 'arraybuffer';
    readonly sent: ClientMessage[] = [];
    closed = false;
    onopen: (() => void) | null = null;
    onmessage: ((event: { data: string }) => void) | null = null;
    onclose: (() => void) | null = null;
    onerror: ((event: unknown) => void) | null = null;

    constructor(readonly url: string) {
      FakeSocket.made.push(this);
    }

    send(text: string): void {
      this.sent.push(JSON.parse(text) as ClientMessage);
    }

    /**
     * Close from this side, with **no close event**: the peer never answers
     * the closing handshake, which is the half-open socket the liveness
     * exists for. The page has to report the drop itself rather than wait
     * for an `onclose` the browser would not fire for minutes.
     */
    close(): void {
      this.closed = true;
      this.readyState = FakeSocket.CLOSED;
    }

    /** The server accepted the connection. */
    open(): void {
      this.readyState = FakeSocket.OPEN;
      this.onopen?.();
    }

    /** One server frame, as its text arrived. */
    deliver(message: ServerMessage): void {
      this.onmessage?.({ data: JSON.stringify(message) });
    }
  }

  /** The pings one fake socket sent. */
  function pings(socket: FakeSocket): ClientMessage[] {
    return socket.sent.filter((message) => message.kind === 'ping');
  }

  /** A connection whose first socket has opened, with fakes installed. */
  function live(): { connection: Connection; socket: FakeSocket } {
    FakeSocket.made = [];
    vi.stubGlobal('WebSocket', FakeSocket);
    const connection = connect('ws://127.0.0.1:1/socket');
    const socket = FakeSocket.made[0];
    expect(socket, 'the connection dialled').toBeDefined();
    socket?.open();
    return { connection, socket: socket as FakeSocket };
  }

  afterEach(() => {
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  /** **The shipping numbers are what the book states.** A drift here changes
   *  what a page promises about a dead link, and the book is where a client
   *  author reads it. */
  it('ships the documented liveness pair and dial bound', () => {
    expect(LIVENESS_EVERY_MS, 'a probe after 15 s of quiet').toBe(15_000);
    expect(LIVENESS_DEAD_MS, 'and the write bound plus a margin in a browser').toBe(65_000);
    expect(DIAL_BOUND_MS, 'a dial abandoned at 10 s').toBe(10_000);
  });

  /**
   * **A server that speaks the probe is asked on the timed beat.** The v20
   * half of the gate: only the older branch had a test.
   */
  it('probes a server that speaks the protocol', async () => {
    vi.useFakeTimers();
    const { connection, socket } = live();
    socket.deliver({ kind: 'greeting', version: 20, settings: DEFAULT_SETTINGS });

    await vi.advanceTimersByTimeAsync(LIVENESS_EVERY_MS);

    expect(pings(socket), 'the quiet earns a probe').toHaveLength(1);
    connection.close();
  });

  /**
   * **A probe already out is not pushed out.** A return every few seconds
   * would otherwise re-arm the deadline each time, and a dead link would stay
   * `open` for as long as the person keeps coming back.
   */
  it('does not push an outstanding deadline out on a second probe', async () => {
    vi.useFakeTimers();
    const { connection, socket } = live();
    socket.deliver({ kind: 'greeting', version: 20, settings: DEFAULT_SETTINGS });

    connection.probe();
    expect(pings(socket)).toHaveLength(1);
    // A return 60 s later, while the first probe is still unanswered.
    await vi.advanceTimersByTimeAsync(60_000);
    connection.probe();
    expect(pings(socket), 'the outstanding probe stands').toHaveLength(1);

    // The first deadline reaches at 65 s, five seconds after the second ask.
    await vi.advanceTimersByTimeAsync(LIVENESS_DEAD_MS - 60_000);
    expect(socket.closed, 'the original deadline still fires').toBe(true);
    connection.close();
  });

  /**
   * **The page's own probe waits for a greeting.** A return can land before
   * the greeting is read; asking a server that never said it speaks the probe
   * would book its error on a subscribe.
   */
  it('does not probe on a return before the greeting is read', () => {
    vi.useFakeTimers();
    const { connection, socket } = live();

    connection.probe();
    expect(pings(socket), 'nothing is asked before the greeting').toHaveLength(0);

    socket.deliver({ kind: 'greeting', version: 20, settings: DEFAULT_SETTINGS });
    connection.probe();
    expect(pings(socket), 'and a v20 greeting unlocks it').toHaveLength(1);
    connection.close();
  });

  /**
   * **The previous connection's greeting does not carry over.** A page on v20
   * whose server is rolled back to v19 while it sleeps must not probe the
   * reconnected socket on the stale number.
   */
  it('does not probe a reconnect on the previous greeting', async () => {
    vi.useFakeTimers();
    const { connection, socket } = live();
    socket.deliver({ kind: 'greeting', version: 20, settings: DEFAULT_SETTINGS });

    // The socket drops; the retry dials a fresh one, which has not greeted.
    socket.onclose?.();
    await vi.advanceTimersByTimeAsync(RETRY_MS);
    const next = FakeSocket.made[1];
    expect(next, 'the retry dialled').toBeDefined();
    next?.open();
    connection.probe();

    expect(pings(next as FakeSocket), "the stale v20 is not the new server's").toHaveLength(0);
    connection.close();
  });

  /**
   * **A server older than the probe is not asked.** Its answer would be a
   * `client_message` error, which the refusal arm books on the oldest waiting
   * subscribe - a healthy subject marked refused every quiet spell.
   */
  it('does not probe a server older than the probe', async () => {
    vi.useFakeTimers();
    const { connection, socket } = live();
    socket.deliver({ kind: 'greeting', version: 19, settings: DEFAULT_SETTINGS });

    await vi.advanceTimersByTimeAsync(LIVENESS_EVERY_MS);
    expect(pings(socket), 'a pre-liveness server is never asked').toHaveLength(0);

    await vi.advanceTimersByTimeAsync(LIVENESS_DEAD_MS);
    expect(socket.closed, 'and nothing reaps it for the silence').toBe(false);
    expect(connection.status()).toBe('open');
    connection.close();
  });

  /**
   * **The page's own silence clock is stamped by the link, not by the
   * status.** The measured case is the 8 November server wedge, whose
   * process stayed up and reported nothing, so the last frame's own stamp is
   * the only evidence a page has that the link has gone quiet.
   */
  it('records when a frame last arrived, and announces it', async () => {
    vi.useFakeTimers();
    const { connection, socket } = live();
    const openAt = Date.now();
    expect(connection.lastHeard(), 'the open stamps the link').toBe(openAt);

    const heard: number[] = [];
    const stop = connection.onHeard((at) => heard.push(at));

    await vi.advanceTimersByTimeAsync(42_000);
    socket.deliver({ kind: 'pong' });
    expect(connection.lastHeard(), 'a frame moves the stamp').toBe(openAt + 42_000);
    expect(heard, 'and its watchers are told').toEqual([openAt + 42_000]);

    stop();
    socket.deliver({ kind: 'pong' });
    expect(heard, 'a stopped watcher is not told').toEqual([openAt + 42_000]);
    connection.close();
  });

  /** **A dial that never completes is abandoned and retried.** A peer that
   *  accepts TCP and stalls the handshake must not hold the retry loop. */
  it('abandons a dial that never completes and retries', async () => {
    vi.useFakeTimers();
    FakeSocket.made = [];
    vi.stubGlobal('WebSocket', FakeSocket);
    const connection = connect('ws://127.0.0.1:1/socket');
    const first = FakeSocket.made[0];
    expect(first, 'the connection dialled').toBeDefined();

    await vi.advanceTimersByTimeAsync(DIAL_BOUND_MS);
    expect(first?.closed, 'the stalled dial is abandoned').toBe(true);
    expect(connection.status()).toBe('connecting');

    await vi.advanceTimersByTimeAsync(RETRY_MS);
    expect(FakeSocket.made.length, 'and the retry dials again').toBe(2);
    connection.close();
  });

  /**
   * **A socket that stopped carrying frames is not open**, whatever its
   * status says. The probe goes unanswered here, and the expiry has to run
   * the drop path - `connecting`, then the retry - or the page draws a
   * half-open connection as though it were live.
   */
  it('closes a socket whose probe goes unanswered and retries', async () => {
    vi.useFakeTimers();
    const { connection, socket } = live();

    await vi.advanceTimersByTimeAsync(LIVENESS_EVERY_MS);
    expect(pings(socket), 'the quiet is what earns a probe').toHaveLength(1);

    await vi.advanceTimersByTimeAsync(LIVENESS_DEAD_MS);
    expect(connection.status(), 'the unanswered probe reports the drop').toBe('connecting');
    expect(socket.closed, 'the dead socket is closed').toBe(true);

    await vi.advanceTimersByTimeAsync(RETRY_MS);
    expect(FakeSocket.made.length, 'the retry dials again').toBe(2);
    connection.close();
  });

  /** A probe the answer reaches in time keeps the connection open. */
  it('keeps the connection open while probes are answered', async () => {
    vi.useFakeTimers();
    const { connection, socket } = live();

    for (let beat = 1; beat <= 3; beat += 1) {
      await vi.advanceTimersByTimeAsync(LIVENESS_EVERY_MS);
      expect(pings(socket), 'each quiet earns one probe').toHaveLength(beat);
      // The answer lands within the deadline; a deadline the answer did not
      // clear would fire inside the next advance.
      socket.deliver({ kind: 'pong' });
    }
    await vi.advanceTimersByTimeAsync(LIVENESS_DEAD_MS);
    expect(socket.closed, 'an answered probe does not close the socket').toBe(false);
    expect(connection.status()).toBe('open');
    connection.close();
  });

  /**
   * **The page's own probe goes out at once, deadline and all.** A return
   * from the background asks rather than waiting out the quiet, and a probe
   * nobody answers has to end the socket like the timed one does.
   */
  it('probes at once on a return, and closes when the probe goes unanswered', async () => {
    vi.useFakeTimers();
    const { connection, socket } = live();
    // The page asks only a server that has said it speaks the probe.
    socket.deliver({ kind: 'greeting', version: 20, settings: DEFAULT_SETTINGS });

    connection.probe();
    expect(pings(socket), 'the page asked for a probe').toHaveLength(1);

    await vi.advanceTimersByTimeAsync(LIVENESS_DEAD_MS);
    expect(socket.closed, "the page's probe carries its own deadline").toBe(true);
    expect(connection.status()).toBe('connecting');
    connection.close();
  });

  /** The answer to the page's probe clears the deadline like any frame. */
  it('clears the deadline of a probe the answer reached', async () => {
    vi.useFakeTimers();
    const { connection, socket } = live();
    socket.deliver({ kind: 'greeting', version: 20, settings: DEFAULT_SETTINGS });

    connection.probe();
    await vi.advanceTimersByTimeAsync(5_000);
    socket.deliver({ kind: 'pong' });
    await vi.advanceTimersByTimeAsync(LIVENESS_DEAD_MS);
    expect(socket.closed, 'the answer cleared the deadline').toBe(false);
    connection.close();
  });

  /** **A dropped socket reconnects on a doubling backoff.** */
  it('reconnects on a doubling backoff after a drop', async () => {
    vi.useFakeTimers();
    const { connection, socket } = live();

    socket.onclose?.();
    expect(connection.status(), 'the dropped link is connecting').toBe('connecting');
    await vi.advanceTimersByTimeAsync(RETRY_MS - 1);
    expect(FakeSocket.made, 'no retry before the first beat').toHaveLength(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(FakeSocket.made, 'the first retry dials at the beat').toHaveLength(2);

    FakeSocket.made[1]?.onclose?.();
    await vi.advanceTimersByTimeAsync(RETRY_MS);
    expect(FakeSocket.made, 'the backoff doubled, so no second retry yet').toHaveLength(2);
    await vi.advanceTimersByTimeAsync(RETRY_MS);
    expect(FakeSocket.made, 'the doubled beat dials').toHaveLength(3);
    connection.close();
  });
});

/**
 * The versioned delta stream: a subscribe answer is the base, each patch is
 * the next number, and anything else is a gap answered by one whole read.
 */
describe('the versioned stream', () => {
  /** One home record, as a subscribe answer carries it. */
  function home(data: Record<string, unknown> = {}) {
    return { projects: [], agents: [], fleet: [], unseen: [], ...data };
  }

  it('applies a patch numbered as the next version, and asks nothing', async () => {
    const { server, conn } = await connected();
    conn.subscribe(HOME);
    await until(() => server.received.length === 1, 'the subscribe to arrive');
    server.send({ kind: 'snapshot', subject: HOME, ask: 2, version: 1, data: home() });
    await until(() => conn.store(HOME)?.state().kind === 'ready', 'the whole read');

    server.send({ kind: 'patch', subject: HOME, version: 2, data: { unseen: ['a'] } });
    await until(
      () =>
        (conn.store(HOME)?.snapshot() as { unseen?: unknown[] } | undefined)?.unseen?.length === 1,
      'the patch to apply',
    );
    expect(conn.store(HOME)?.version(), 'the record did not advance').toBe(2);
    expect(conn.store(HOME)?.unexpected()).toEqual([]);
    expect(
      server.received.filter((message) => message.kind === 'subscribe'),
      'a patch bought a whole read',
    ).toHaveLength(1);
  });

  /**
   * **A skipped number is a gap, and a gap costs one whole read.** The store
   * keeps the record it holds, says it is catching up, and asks once - a
   * second gap while that read is in flight rides the same ask rather than
   * stacking another.
   */
  it('asks for one whole read on a gap, and does not stack them', async () => {
    const { server, conn } = await connected();
    conn.subscribe(HOME);
    await until(() => server.received.length === 1, 'the subscribe to arrive');
    server.send({ kind: 'snapshot', subject: HOME, ask: 2, version: 1, data: home() });
    await until(() => conn.store(HOME)?.state().kind === 'ready', 'the whole read');

    // Version 3 over 1: number 2 went missing.
    server.send({ kind: 'patch', subject: HOME, version: 3, data: { unseen: ['a'] } });
    await until(
      () => server.received.filter((message) => message.kind === 'subscribe').length === 2,
      'the one re-ask',
    );
    expect(conn.store(HOME)?.state().kind, 'the store does not say it is catching up').toBe(
      'resyncing',
    );
    expect(conn.store(HOME)?.unexpected(), 'the gap patch was dropped').toHaveLength(1);

    // A second gap while the read is in flight: no second ask.
    server.send({ kind: 'patch', subject: HOME, version: 5, data: { unseen: ['b'] } });
    await until(() => conn.store(HOME)?.unexpected().length === 2, 'the second gap held');
    expect(
      server.received.filter((message) => message.kind === 'subscribe'),
      'the second gap stacked another read',
    ).toHaveLength(2);

    // The read lands and clears the catching-up state.
    server.send({ kind: 'snapshot', subject: HOME, ask: 3, version: 5, data: home() });
    await until(() => conn.store(HOME)?.state().kind === 'ready', 'the resync to settle');
    expect(conn.store(HOME)?.unexpected(), 'the read did not clear the held patches').toEqual([]);
  });

  /** **A patch before the first answer is held, not answered with a read**:
   * the subscribe's snapshot is already on its way and seeds the store; a
   * second read here was a second whole encode of a subject being read. */
  it('holds a patch that arrives before its first answer, without a second read', async () => {
    const { server, conn } = await connected();
    conn.subscribe(HOME);
    await until(() => server.received.length === 1, 'the subscribe to arrive');

    server.send({ kind: 'patch', subject: HOME, version: 1, data: { unseen: ['a'] } });
    await until(() => conn.store(HOME)?.unexpected().length === 1, 'the held patch');
    expect(
      server.received.filter((message) => message.kind === 'subscribe'),
      'a patch before the answer bought a whole read',
    ).toHaveLength(1);
    expect(conn.store(HOME)?.state().kind, 'the read in flight is drawn as waiting').toBe(
      'loading',
    );

    // The subscribe's own answer seeds the store and spends the held patch.
    server.send({ kind: 'snapshot', subject: HOME, ask: 2, version: 2, data: home() });
    await until(() => conn.store(HOME)?.state().kind === 'ready', 'the answer');
    expect(conn.store(HOME)?.unexpected(), 'the answer did not spend the held patch').toEqual([]);
    expect(
      server.received.filter((message) => message.kind === 'subscribe'),
      'the answer bought a whole read',
    ).toHaveLength(1);
  });

  /** **A seat's patch carries no number**, because the seat's stream is
   * numbered by its own frames; it applies whole fields as it arrives. */
  it('applies an unversioned seat patch', async () => {
    const { server, conn } = await connected();
    const seat: Subject = { session: { org: 'TestOrg', project: 'proj', label: 'orchestrator' } };
    conn.subscribe(seat);
    await until(() => server.received.length === 1, 'the seat subscribe');
    server.send({
      kind: 'snapshot',
      subject: seat,
      ask: 2,
      data: { slot: seat.session, composer: { machine: null, bind: 'hold', mode: 'toggle' } },
    });
    await until(() => conn.store(seat)?.state().kind === 'ready', 'the seat read');

    server.send({
      kind: 'patch',
      subject: seat,
      data: { composer: { machine: 'compacting', bind: 'hold', mode: 'toggle' } },
    });
    await until(
      () =>
        (conn.store(seat)?.snapshot() as { composer?: { machine?: string } } | undefined)?.composer
          ?.machine === 'compacting',
      'the seat patch to apply',
    );
    expect(
      server.received.filter((message) => message.kind === 'subscribe'),
      'a seat patch asked for a read',
    ).toHaveLength(1);
  });

  /**
   * **A seat's patch before its first answer is held, not answered with a
   * read.** A seat's patch carries no version, so the store's loading state
   * is what says its first answer is on its way; that answer - the server's
   * record or the shell's catch-up - is at least as new as the patch, and it
   * spends the held patch. Before the fix the store had no base, so the patch
   * was a gap and bought a second whole seat read.
   */
  it('holds a seat patch that arrives before its first answer, without a second read', async () => {
    const { server, conn } = await connected();
    const seat: Subject = { session: { org: 'TestOrg', project: 'proj', label: 'orchestrator' } };
    conn.subscribe(seat);
    await until(() => server.received.length === 1, 'the seat subscribe');

    server.send({
      kind: 'patch',
      subject: seat,
      data: { composer: { machine: 'compacting', bind: 'hold', mode: 'toggle' } },
    });
    await until(() => conn.store(seat)?.unexpected().length === 1, 'the held seat patch');
    expect(
      server.received.filter((message) => message.kind === 'subscribe'),
      'a seat patch before the answer bought a read',
    ).toHaveLength(1);
    expect(conn.store(seat)?.state().kind, 'the read in flight is drawn as waiting').toBe(
      'loading',
    );

    server.send({
      kind: 'snapshot',
      subject: seat,
      ask: 2,
      data: {
        slot: seat.session,
        composer: { machine: 'compacting', bind: 'hold', mode: 'toggle' },
      },
    });
    await until(() => conn.store(seat)?.state().kind === 'ready', 'the seat read');
    expect(conn.store(seat)?.unexpected(), 'the answer did not spend the held seat patch').toEqual(
      [],
    );
    expect(
      server.received.filter((message) => message.kind === 'subscribe'),
      'the answer bought a whole seat read',
    ).toHaveLength(1);
  });

  /**
   * **An answered seat store is not a loading one.** Seat snapshots carry a
   * version and seat patches never do; a numbered patch that skips the
   * answered base has no place in the stream and is a gap - one whole read -
   * exactly as any other number out of sequence. (A numbered patch exactly one
   * past would apply as a whole-field patch, a shape the server does not
   * send; the loading-state key must not swallow this gap.) The fixture seeds
   * version 1 and the patch is numbered 3, two past.
   */
  it('treats a numbered patch over an answered seat as a gap', async () => {
    const { server, conn } = await connected();
    const seat: Subject = { session: { org: 'TestOrg', project: 'proj', label: 'orchestrator' } };
    conn.subscribe(seat);
    await until(() => server.received.length === 1, 'the seat subscribe');
    server.send({
      kind: 'snapshot',
      subject: seat,
      ask: 2,
      version: 1,
      data: { slot: seat.session, composer: { machine: null, bind: 'hold', mode: 'toggle' } },
    });
    await until(() => conn.store(seat)?.state().kind === 'ready', 'the seat read');

    server.send({
      kind: 'patch',
      subject: seat,
      version: 3,
      data: { composer: { machine: 'compacting', bind: 'hold', mode: 'toggle' } },
    });
    await until(
      () => server.received.filter((message) => message.kind === 'subscribe').length === 2,
      'the whole read the numbered patch asks for',
    );
    expect(conn.store(seat)?.state().kind).toBe('resyncing');
    expect(conn.store(seat)?.unexpected()).toHaveLength(1);
  });

  /** A record patch with no number has no place in the stream: same gap. */
  it('asks once for an unversioned record patch', async () => {
    const { server, conn } = await connected();
    conn.subscribe(HOME);
    await until(() => server.received.length === 1, 'the subscribe to arrive');
    server.send({ kind: 'snapshot', subject: HOME, ask: 2, version: 1, data: home() });
    await until(() => conn.store(HOME)?.state().kind === 'ready', 'the whole read');

    server.send({ kind: 'patch', subject: HOME, data: { unseen: ['a'] } });
    await until(
      () => server.received.filter((message) => message.kind === 'subscribe').length === 2,
      'the read an unnumbered patch asks for',
    );
    expect(conn.store(HOME)?.unexpected()).toHaveLength(1);
  });
});

/**
 * Binary chunk pacing: the socket's write-buffer mark is 256 KiB, the drain
 * check runs every 8 ms, and one chunk waits at most 30 s.
 */
describe('chunk sends', () => {
  class FakeChunkSocket {
    static readonly CONNECTING = 0;
    static readonly OPEN = 1;
    static readonly CLOSING = 2;
    static readonly CLOSED = 3;
    static made: FakeChunkSocket[] = [];

    readyState = FakeChunkSocket.CONNECTING;
    binaryType = 'arraybuffer';
    bufferedAmount = 0;
    throwOnSend = false;
    readonly binary: Uint8Array[] = [];
    onopen: (() => void) | null = null;
    onmessage: ((event: { data: string }) => void) | null = null;
    onclose: (() => void) | null = null;
    onerror: ((event: unknown) => void) | null = null;

    constructor(readonly url: string) {
      FakeChunkSocket.made.push(this);
    }

    send(data: string | Uint8Array): void {
      if (this.throwOnSend) throw new Error('the socket write failed');
      if (typeof data !== 'string') this.binary.push(new Uint8Array(data));
    }

    close(): void {
      this.readyState = FakeChunkSocket.CLOSED;
    }

    open(): void {
      this.readyState = FakeChunkSocket.OPEN;
      this.onopen?.();
    }
  }

  /** A connection whose first fake socket has opened. */
  function live(): { connection: Connection; socket: FakeChunkSocket } {
    FakeChunkSocket.made = [];
    vi.stubGlobal('WebSocket', FakeChunkSocket);
    const connection = connect('ws://127.0.0.1:1/socket');
    const socket = FakeChunkSocket.made[0];
    expect(socket, 'the connection dialled').toBeDefined();
    socket?.open();
    return { connection, socket: socket as FakeChunkSocket };
  }

  afterEach(() => {
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  it('sends bytes and resolves true under the write-buffer mark', async () => {
    const { connection, socket } = live();
    const bytes = new Uint8Array([1, 2, 3]);
    await expect(connection.sendChunk(bytes)).resolves.toBe(true);
    expect(socket.binary).toEqual([bytes]);
    connection.close();
  });

  it('answers false when closed or the write throws', async () => {
    const { connection, socket } = live();
    socket.throwOnSend = true;
    await expect(connection.sendChunk(new Uint8Array([1]))).resolves.toBe(false);
    socket.throwOnSend = false;
    connection.close();
    await expect(connection.sendChunk(new Uint8Array([1]))).resolves.toBe(false);
  });

  it('waits for the write buffer to drain, rechecking every 8 ms', async () => {
    vi.useFakeTimers();
    const { connection, socket } = live();
    socket.bufferedAmount = 256 * 1024 + 1;
    let result: boolean | null = null;
    const first = connection.sendChunk(new Uint8Array([1]));
    void first.then((sent) => {
      result = sent;
    });
    await vi.advanceTimersByTimeAsync(7);
    expect(result, 'below the beat, nothing is rechecked').toBeNull();
    await vi.advanceTimersByTimeAsync(1);
    expect(result, 'still over the mark at the first check').toBeNull();
    socket.bufferedAmount = 256 * 1024;
    await vi.advanceTimersByTimeAsync(8);
    await expect(first).resolves.toBe(true);
    expect(result).toBe(true);
    connection.close();
  });

  it('resolves every waiter together on one shared drain loop', async () => {
    vi.useFakeTimers();
    const { connection, socket } = live();
    socket.bufferedAmount = 300 * 1024;
    const one = connection.sendChunk(new Uint8Array([1]));
    const two = connection.sendChunk(new Uint8Array([2]));
    socket.bufferedAmount = 0;
    await vi.advanceTimersByTimeAsync(8);
    await expect(Promise.all([one, two])).resolves.toEqual([true, true]);
    connection.close();
  });

  it('answers false when the socket closes while waiting', async () => {
    vi.useFakeTimers();
    const { connection, socket } = live();
    socket.bufferedAmount = 300 * 1024;
    const waiting = connection.sendChunk(new Uint8Array([1]));
    socket.onclose?.();
    await expect(waiting).resolves.toBe(false);
    connection.close();
  });

  it('rejects with a drain timeout after the 30 s deadline', async () => {
    vi.useFakeTimers();
    const { connection, socket } = live();
    socket.bufferedAmount = 300 * 1024;
    let rejected: unknown = null;
    const waiting = connection.sendChunk(new Uint8Array([1]));
    void waiting.catch((why: unknown) => {
      rejected = why;
    });
    await vi.advanceTimersByTimeAsync(29_999);
    expect(rejected, 'under the deadline').toBeNull();
    await vi.advanceTimersByTimeAsync(1);
    expect(rejected, 'the timeout did not reject as a drain stall').toBeInstanceOf(
      ChunkDrainTimeout,
    );
    expect((rejected as Error).message).toContain('did not drain');
    connection.close();
  });
});
