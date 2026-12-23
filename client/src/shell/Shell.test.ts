// @vitest-environment jsdom
import { createRequire } from 'node:module';

import { flushSync, mount, unmount } from 'svelte';
import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { AddressInfo, RawData, WebSocket } from 'ws';

import { DEFAULT_ADDRESS, displayAddress } from '../connect/attempt';
import { RETURN_HIDE_MS } from '../connect/resync';
import { rememberedAddress, rememberAddress, serverParameter } from '../connect/remembered';
import { homeWire } from '../dev/fixture.data';
import { currentRoute, goTo } from '../routes';
import { noteSeatClick } from '../perf';
import { setPlatform } from '../platform';
import { PROTOCOL_VERSION, subjectKey, type Subject } from '../protocol';
import { closeSeat, closingSeat } from '../session/close';
import { pendingShare } from '../share/pending';
import { settingsFrame } from './settings-frame';
import { SILENCE_MS } from '../silence';
import { MAX_RETRY_MS, RETRY_MS, type Connection } from '../socket';
import { fontStack } from '../theme';
import { watchUpdate } from '../update/state';
import type { AgentRow, HomeWire } from '../wire/home';
import { DEFAULT_SETTINGS, type ClientSettings } from '../wire/types';
import type { SessionSlot } from '../wire/types';
import Shell from './Shell.svelte';

/**
 * The launch's update check, wrapped so a test can count it: the module's own
 * exports stay real, because the pages read them.
 */
vi.mock('../update/state', async (importOriginal) => {
  const real = await importOriginal<typeof import('../update/state')>();
  return { ...real, watchUpdate: vi.fn() };
});

const mockWatchUpdate = vi.mocked(watchUpdate);

/**
 * **The click's own mark is the shell's to take (#2513)**, in the delegated
 * handler every internal anchor passes through; the module's own exports stay
 * real, because the router reads them.
 */
vi.mock('../perf', async (importOriginal) => {
  const real = await importOriginal<typeof import('../perf')>();
  return { ...real, noteSeatClick: vi.fn() };
});

const mockSeatClick = vi.mocked(noteSeatClick);

/**
 * The launch's share, wrapped so a test can name the share the launch came
 * from without the shell's Android half behind it.
 *
 * **The real one is the default**, so every other case keeps the launch it
 * had; the substitution is for the cases that need a share on the desktop
 * transport the stub forge speaks.
 */
const { launchShareMock, realLaunchShare } = vi.hoisted(() => ({
  launchShareMock: vi.fn<() => Promise<boolean>>(() => Promise.resolve(false)),
  realLaunchShare: { current: null as null | (() => Promise<boolean>) },
}));

vi.mock('../share/pending', async (importOriginal) => {
  const real = await importOriginal<typeof import('../share/pending')>();
  realLaunchShare.current = real.launchShare;
  return { ...real, launchShare: launchShareMock };
});

/**
 * The shell's commands, answered by the test.
 *
 * **The launch asks which seat a notification tap named**, and
 * every other command answers nothing - which is what a shell-less page would
 * have got anyway.
 */
const { invokeMock, order, listenHold, readyHold, listenFailure, notificationHandler } = vi.hoisted(
  () => ({
    /** Every shell command and event listen, in the order the page made them. */
    order: [] as string[],
    invokeMock: vi.fn((_command: string, _args?: unknown): Promise<unknown> =>
      Promise.resolve(null),
    ),
    /**
     * When set, the event listen resolves only after the test releases it.
     *
     * **This is what pins the `await`**: with the mock resolving at its own
     * pace, the launch's ordering passes even when the shell does not await
     * the listener, because both mocks resolve in import order. A held listen
     * makes the launch wait where the real event chunk does.
     */
    listenHold: { current: null as null | { promise: Promise<void>; release: () => void } },
    /** The same hold for the readiness announcement, so its await is pinned too. */
    readyHold: { current: null as null | { promise: Promise<void>; release: () => void } },
    /** When set, the event listen refuses, as a shell with no listener does. */
    listenFailure: { current: false },
    /** The page's notification route handler, captured for a test to fire. */
    notificationHandler: {
      current: null as null | ((event: { payload: unknown }) => void),
    },
  }),
);

vi.mock('@tauri-apps/api/core', async (importOriginal) => {
  const real = await importOriginal<typeof import('@tauri-apps/api/core')>();
  return {
    ...real,
    invoke: (...args: [string, unknown?]) => {
      order.push(args[0]);
      // **The arity is kept**: a one-argument command has to stay one
      // argument for the assertions that name its call.
      const answered = invokeMock(...args);
      const hold = args[0] === 'client_share_ready' ? readyHold.current : null;
      return hold === null ? answered : hold.promise.then(() => answered);
    },
  };
});

/**
 * The event API, recorded in the same order.
 *
 * **The package's own `invoke` bypasses the mock above** - it imports its
 * sibling `./core.js` by relative path - so the listen call is recorded here
 * where a test can see it, before the real listener is registered.
 */
vi.mock('@tauri-apps/api/event', async (importOriginal) => {
  const real = await importOriginal<typeof import('@tauri-apps/api/event')>();
  return {
    ...real,
    listen: (...args: Parameters<typeof real.listen>) => {
      order.push(`listen:${args[0]}`);
      // **Only the share listener fails**: the notification path has its own
      // guard, and rejecting every listen would hand it an unhandled refusal.
      if (listenFailure.current && args[0] === 'client://share') {
        return Promise.reject(new Error('the share listener could not be registered'));
      }
      if (args[0] === 'client://notification') {
        notificationHandler.current = args[1] as unknown as (event: { payload: unknown }) => void;
      }
      const registered = real.listen(...args);
      const hold = listenHold.current;
      return hold === null ? registered : hold.promise.then(() => registered);
    },
  };
});

/**
 * The captured notification handler, read through a function so the loop's
 * reset of the field cannot narrow this read to null.
 */
const currentNotificationHandler = (): null | ((event: { payload: unknown }) => void) =>
  notificationHandler.current;

/**
 * A socket and a server that a test in this realm can use, required through
 * node rather than imported.
 *
 * Test mode resolves bare imports with the browser condition, and `ws`'s
 * browser shim is one function that throws, so destructuring it gives
 * `undefined` rather than a server. jsdom's own WebSocket is no use either:
 * it is built on undici, which constructs its events from this realm's
 * `Event` and then has its own event target reject them.
 *
 * `socket.test.ts` imports `ws` bare, and can only because that file runs in
 * node. Do not unify the two.
 */
const { WebSocket: Socket, WebSocketServer } = createRequire(import.meta.url)(
  'ws',
) as typeof import('ws');

/**
 * What the shell drew, as a reader reads it.
 *
 * The shell is the only component whose work happens in a launch rather than
 * in a render, so it is the only one `svelte/server` cannot reach: it has no
 * `onMount`, and the route a launch lands on is decided after the first frame.
 */
const drawn = () => document.body.textContent ?? '';

/** The address the door's field is showing, which is what a reader would edit. */
function fieldAddress(): string {
  const input = document.querySelector('#address');
  return input instanceof HTMLInputElement ? input.value : '';
}

let app: Record<string, unknown> | null = null;

/**
 * Let the launch land.
 *
 * A launch is a promise chain, so it needs a task turn rather than a
 * microtask; `flushSync` is what pushes the effects a mount schedules without
 * waiting for one.
 */
async function settle(): Promise<void> {
  flushSync();
  await new Promise((resolve) => setTimeout(resolve, 0));
  flushSync();
}

/** Build the shell at `path`, with `address` kept from last time or nothing. */
async function openAt(path: string, address: string | null): Promise<void> {
  history.replaceState(null, '', path);
  if (address !== null) rememberAddress(address);
  app = mount(Shell, { target: document.body, props: {} });
  await settle();
}

/**
 * The page believes it has a shell.
 *
 * The stub carries the two calls the event API makes on the internals, and
 * the teardown is what takes them away, because the shell's own unmount
 * unlistens on them.
 */
function stubTauriShell(): void {
  Object.defineProperty(window, '__TAURI_INTERNALS__', {
    value: { transformCallback: () => 1, invoke: () => Promise.resolve(null) },
    configurable: true,
  });
  Object.defineProperty(window, '__TAURI_EVENT_PLUGIN_INTERNALS__', {
    value: { unregisterListener: () => undefined },
    configurable: true,
  });
}

/** The text of a socket frame, which every frame these tests send is. */
function frameText(raw: RawData): string {
  if (typeof raw === 'string') return raw;
  if (Array.isArray(raw)) return Buffer.concat(raw).toString('utf8');
  if (Buffer.isBuffer(raw)) return raw.toString('utf8');
  return Buffer.from(raw).toString('utf8');
}

/**
 * A forge that greets, and that a test can hold back from greeting.
 *
 * A launch and a submit only overlap while the launch's attempt is in flight,
 * so a test of that overlap has to hold the far end open rather than answer.
 * An acceptance that then says nothing is what the handshake deadline is for,
 * and this is that window with its end under the test's control.
 */
/** The client area the server would push for the stub's settings. An axis the
 *  stub did not set crosses as `null`, as the real document does. */
function documentFor(settings: Partial<ClientSettings>): unknown {
  return {
    version: 'test',
    source: '~/.claude/forge/forge.toml',
    totals: { keys: 3, areas: 1 },
    areas: [
      {
        id: 'client',
        name: 'client',
        note: 'the sets a client draws with',
        keys: [
          { path: 'client.mark', kind: 'string', value: settings.mark ?? null, class: 'live' },
          { path: 'client.theme', kind: 'string', value: settings.theme ?? null, class: 'live' },
          { path: 'client.font', kind: 'string', value: settings.font ?? null, class: 'live' },
        ],
      },
    ],
  };
}

async function stubForge(
  settings: Partial<ClientSettings>,
  greeting: 'now' | 'held' = 'now',
  version: number = PROTOCOL_VERSION,
) {
  // **A `::` listener can share a port with a v4 one**, and the page's v4 dial
  // then lands on that process; bind the address the page dials.
  const server = new WebSocketServer({ host: '127.0.0.1', port: 0 });
  await new Promise((resolve) => server.once('listening', resolve));
  const { port } = server.address() as AddressInfo;

  /** The first connection it accepts, which for a held launch is the launch's. */
  const attached = new Promise<WebSocket>((resolve) => {
    server.once('connection', resolve);
  });

  /** Home reads seen, which is what says a connection was taken. */
  let homeReads = 0;
  /** The ask id the latest home subscribe carried, echoed on pushed home reads. */
  let homeAsk = 0;
  /** Every frame a client sent, which is what a release is read from. */
  const sent: { kind?: unknown; what?: unknown }[] = [];

  const greet = (socket: WebSocket, at: number = version): void => {
    socket.send(
      JSON.stringify({
        kind: 'greeting',
        version: at,
        settings: { ...DEFAULT_SETTINGS, ...settings },
      }),
    );
    // The document follows the greeting in the same open; the shell's axes
    // are applied from this frame and not from the greeting.
    socket.send(JSON.stringify({ kind: 'settings', document: documentFor(settings) }));
  };
  server.on('connection', (socket) => {
    // A home read is the fixture, so a page has a roster to reason over; a
    // seat's read is left unanswered, which is the page's own unread state.
    socket.on('message', (raw) => {
      const message: unknown = JSON.parse(frameText(raw));
      const asked = message as { kind?: unknown; what?: unknown; ask?: unknown };
      sent.push(asked);
      if (asked.kind === 'subscribe' && asked.what === 'home') {
        homeReads += 1;
        if (typeof asked.ask === 'number') homeAsk = asked.ask;
        socket.send(
          JSON.stringify({ kind: 'snapshot', subject: 'home', ask: homeAsk, data: homeWire }),
        );
      }
    });
    if (greeting === 'now') greet(socket);
  });

  return {
    address: `127.0.0.1:${port}`,
    /** How many clients it still has on the end of it. */
    live: () => server.clients.size,
    /**
     * How many home reads a client has made on it.
     *
     * **The signal that a connection was TAKEN, not merely accepted.** The
     * shell subscribes the home once it holds the connection, so this flips
     * only after the address was kept - waiting on `live()` alone raced the
     * greeting on CI (the accept is one frame earlier than the take).
     */
    homeReads: () => homeReads,
    /** Every frame a client sent, in order. */
    sent: () => sent,
    attached,
    /** Let the greeting go, which is what lands a held launch. */
    greet(again: number = version) {
      for (const socket of server.clients) greet(socket, again);
    },
    /** Push a settings frame with axes of the caller's own. */
    axes(next: Partial<ClientSettings>) {
      for (const socket of server.clients) {
        socket.send(JSON.stringify({ kind: 'settings', document: documentFor(next) }));
      }
    },
    /** Push a settings frame this client cannot read. */
    unreadableSettings() {
      for (const socket of server.clients) {
        socket.send(JSON.stringify({ kind: 'settings', document: 'not a document' }));
      }
    },
    /** The next home read, which the server pushes when the fleet moves. */
    home(wire: HomeWire) {
      for (const socket of server.clients) {
        socket.send(
          JSON.stringify({ kind: 'snapshot', subject: 'home', ask: homeAsk, data: wire }),
        );
      }
    },
    /** Remove a seat, as an orchestrator's cascade or another view's despawn does. */
    remove(seat: SessionSlot, spawnedBy: SessionSlot) {
      for (const socket of server.clients) {
        socket.send(
          JSON.stringify({
            kind: 'update',
            update: {
              thread_status_changed: {
                action: 'removed',
                status: { slot: seat, spawned_by: spawnedBy },
              },
            },
          }),
        );
      }
    },
    /** A release announcement, as the core sends it when any view closes a seat. */
    release(seat: SessionSlot) {
      for (const socket of server.clients) {
        socket.send(JSON.stringify({ kind: 'update', update: { releasing: { key: seat } } }));
      }
    },
    /**
     * Kill every live socket without closing the server, as a link that
     * died mid-stream does. The client's own backoff dials back in and
     * re-subscribes what it held, which is the reconnect's own home read.
     */
    drop() {
      for (const client of server.clients) client.terminate();
    },
    /** A document hand-off, as a session's own tool asks it. */
    handOff(seat: SessionSlot, path: string, reviewable: boolean) {
      for (const socket of server.clients) {
        socket.send(
          JSON.stringify({
            kind: 'update',
            update: {
              document_hand_off_pending: { key: seat, id: 'h-1', path, reviewable },
            },
          }),
        );
      }
    },
    async close() {
      for (const client of server.clients) client.terminate();
      await new Promise((resolve) => server.close(resolve));
    },
  };
}

/** Every forge this test opened, closed with the shell. */
const forges: Awaited<ReturnType<typeof stubForge>>[] = [];

/** Type an address into the door and press Connect, as a person would. */
function submit(address: string): void {
  const input = document.querySelector('#address');
  if (!(input instanceof HTMLInputElement)) throw new Error('the door drew no address field');
  input.value = address;
  input.dispatchEvent(new Event('input', { bubbles: true }));
  const form = input.closest('form');
  if (form === null) throw new Error('the door drew no form around the field');
  form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
}

/**
 * The span an absence is claimed over: the span the bare settle before these
 * cases held, and twice the ten task turns the fixed-count loop gave.
 */
const QUIET_MS = 100;

/**
 * Hold a window open, for a claim that the page did NOT move.
 *
 * **An absence has nothing to wait on**: the frame has crossed a real socket
 * and been applied, and what the window buys is the span in which a route
 * that wrongly moved would have moved. Anything positive is waited for with
 * `until`; only a "nothing happened" claim takes this.
 */
async function quiet(ms = QUIET_MS): Promise<void> {
  flushSync();
  await new Promise((resolve) => setTimeout(resolve, ms));
  flushSync();
}

/**
 * How long a wait here is given: a frame crossing a real socket can land after
 * any fixed count of turns (measured twice in one day, both times green on the
 * standalone re-run), so waits run on the client's own reconnect ceiling
 * rather than on a number chosen for a quiet machine.
 */
const WAIT_MS = MAX_RETRY_MS + 1_000;

// The longest case here carries three waits in sequence, so the file's own
// deadline is that sum rather than vitest's five-second default, which leaves
// a chained case to red on a bare timeout.
vi.setConfig({ testTimeout: WAIT_MS * 3 + 5_000 });

/**
 * Wait for a condition, rather than for a fixed count of turns.
 *
 * Waiting on the condition removes the race and keeps the assertion's own
 * message for the case where the page genuinely never arrives; the deadline
 * only stops a broken page from hanging the suite.
 */
async function until(what: () => boolean, why = 'the page to settle'): Promise<void> {
  const deadline = Date.now() + WAIT_MS;
  for (;;) {
    // Flush BEFORE the check, so a condition reading rendered state sees the
    // frame it is waiting on rather than the one before it.
    flushSync();
    if (what()) break;
    // **A wait that runs out THROWS.** Returning at the deadline let the next
    // assertion fail with its own opposite-sounding message ("released
    // twice" for a release that never came), which reads as the wrong
    // defect.
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${why}`);
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
  flushSync();
}

/** Wait for the page to arrive at a path. */
async function landed(path: string): Promise<void> {
  await until(() => location.pathname === path);
}

/**
 * Wait for the launch's home read to reach the PAGE.
 *
 * `homeReads()` flips on the server when the subscribe arrives, one network
 * hop before the snapshot lands in the page and its effects run. A case that
 * pushes its next read immediately can otherwise coalesce the two into one
 * flush (the launch read seeds the new ask, so it is never announced), and a
 * case that moves the page's clock first stamps the snapshot one hop later at
 * the moved time (so the silence line never ages). The drawn project row is
 * only there once the page has taken the read.
 */
async function homeDrawn(forge: { homeReads(): number }): Promise<void> {
  await until(() => forge.homeReads() >= 1, 'the launch to take');
  await until(() => drawn().includes('proj'), 'the launch home read to draw');
}

/** The font stack the page is drawing with, which is what a greeting put there. */
function appliedFont(): string {
  return document.documentElement.style.getPropertyValue('--ui');
}

beforeEach(() => {
  Object.defineProperty(globalThis, 'WebSocket', { configurable: true, value: Socket });
  setPlatform(null);
  order.length = 0;
  listenHold.current = null;
  readyHold.current = null;
  notificationHandler.current = null;
  mockWatchUpdate.mockClear();
  invokeMock.mockReset();
  invokeMock.mockResolvedValue(null);
  launchShareMock.mockReset();
  launchShareMock.mockImplementation(() => realLaunchShare.current?.() ?? Promise.resolve(false));
});

afterEach(async () => {
  // Before the forges close: one case moves the page's clock, and a close
  // that ran on a frozen clock would hang on its own handshake.
  vi.useRealTimers();
  for (const forge of forges.splice(0)) await forge.close();
  if (app !== null) await unmount(app);
  app = null;
  // The shell a case gave a belief in a shell: taken away after its unmount,
  // which is what unlistens through them.
  Reflect.deleteProperty(window, '__TAURI_INTERNALS__');
  Reflect.deleteProperty(window, '__TAURI_EVENT_PLUGIN_INTERNALS__');
  setPlatform(null);
  pendingShare.set(null);
  settingsFrame.set({ status: 'waiting' });
  localStorage.clear();
  history.replaceState(null, '', '/');
});

/**
 * Every launch here is given an address this app cannot use, so the failure
 * lands without a socket: what is under test is where the shell puts the
 * reader and what it draws, not the transport.
 */
describe('the shell at launch', () => {
  /**
   * A first launch has nothing to open on, and the door it lands on carries
   * the address the app would use, so one Enter is enough.
   */
  it('opens the door on the default address when it remembers nothing', async () => {
    await openAt('/', null);

    expect(fieldAddress(), 'the door did not open on the default address').toBe(DEFAULT_ADDRESS);
  });

  /**
   * **A notification tap that cold-starts the app opens the seat it named.**
   * The platform reads the launch intent before this page
   * exists, so the seat is the shell's answer rather than an event, and it
   * outranks the home the launch would otherwise land on.
   */
  it('opens the seat a notification tap launched it on', async () => {
    const seat: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'w1' };
    invokeMock.mockImplementation((command) =>
      Promise.resolve(command === 'client_tap_seat' ? seat : null),
    );
    stubTauriShell();
    // Nothing is remembered, so the launch itself would land on the door: the
    // seat is the whole reason this launch opens anywhere else.
    await openAt('/', null);
    await until(
      () => location.pathname === `/session/${seat.org}/${seat.project}/${seat.label}`,
      'the launch to open the seat a tap named',
    );

    expect(invokeMock, 'the launch never asked for a seat').toHaveBeenCalledWith('client_tap_seat');
  });

  /**
   * **A launch with no notification tap lands on the route the boot chose.**
   * The launch from the root is addressed at the door, so the boot landing is
   * what moves the page to the home a remembered forge answered on. The shell
   * is asked for a tap and answers none; `launched.route` is still applied,
   * and the page draws the home rather than staying on the door.
   */
  it('lands on the boot route when no notification tap launched it', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    stubTauriShell();
    const pushed = vi.spyOn(history, 'pushState');
    try {
      await openAt('/', forge.address);
      await until(() => forge.homeReads() >= 1, 'the launch to take the connection');

      expect(invokeMock, 'the launch never asked for a notification tap').toHaveBeenCalledWith(
        'client_tap_seat',
      );
      expect(get(currentRoute), 'the launch stayed on the door instead of the home').toEqual({
        name: 'home',
      });
      expect(pushed, 'the boot landing pushed a route it was already at').not.toHaveBeenCalled();
      expect(
        document.querySelector('#address'),
        'the door drew over a launch that landed',
      ).toBeNull();
    } finally {
      pushed.mockRestore();
    }
  });

  /**
   * **A notified click that arrives while the launch is booting outranks the
   * launch's own target**: the click is newer than the launch's guess, and the
   * boot landing must not replace the seat it opened.
   *
   * **The same holds when the launch boots to a route of its own.** A launch
   * from the root lands on the home, and `currentRoute.set` there would replace
   * a clicked seat in the store while the URL stayed on the seat - the page
   * would draw the home under a seat address.
   */
  it('keeps a notification route across the boot landing', async () => {
    const seat: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'w1' };
    const clicked: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'clicked' };
    const cases: {
      name: string;
      launched: unknown;
      pathMessage: string;
      routeMessage: string;
    }[] = [
      {
        name: 'keeps a notification route that arrived while the launch was booting',
        launched: { ...seat, board: true },
        pathMessage: 'the click route was replaced by the launch',
        routeMessage: 'the click route was replaced by the launch',
      },
      {
        name: 'keeps a notification route when the launch boots to the home',
        launched: null,
        pathMessage: 'the boot landing moved off the clicked seat',
        routeMessage: 'the boot landing replaced the clicked route',
      },
    ];
    for (const c of cases) {
      if (app !== null) await unmount(app);
      app = null;
      document.body.innerHTML = '';
      localStorage.clear();
      pendingShare.set(null);
      settingsFrame.set({ status: 'waiting' });
      history.replaceState(null, '', '/');
      notificationHandler.current = null;
      invokeMock.mockReset();
      invokeMock.mockImplementation((command) =>
        Promise.resolve(command === 'client_tap_seat' ? c.launched : null),
      );
      stubTauriShell();
      const forge = await stubForge({ mark: null, theme: null, font: null }, 'held');
      forges.push(forge);
      const opening = openAt('/', forge.address);
      await until(() => forge.live() >= 1, 'the launch to dial');
      const handler = currentNotificationHandler();
      if (handler === null) throw new Error('the notification listener was not registered');
      handler({ payload: { ...clicked, board: false } });
      forge.greet();
      await opening;
      await until(() => forge.homeReads() >= 1, 'the launch to take the connection');
      expect(location.pathname, `${c.name}: ${c.pathMessage}`).toBe(
        `/session/${clicked.org}/${clicked.project}/${clicked.label}`,
      );
      expect(get(currentRoute), `${c.name}: ${c.routeMessage}`).toEqual({
        name: 'session',
        slot: clicked,
      });
    }
  });

  /**
   * **A share that launched the app survives the door.** A cold-start share
   * lands on `/share`, which draws the door when the launch cannot connect;
   * the person's connect is what makes the sheet drawable, and a connect that
   * moved to the home would hide the files they shared behind a Back.
   */
  it('stays on the share sheet when a connect follows a cold-start share', async () => {
    launchShareMock.mockImplementation(() => {
      pendingShare.set({
        files: [{ path: '/cache/share/1/a.jpg', name: 'a.jpg', size: 1, mime: null }],
        error: null,
        empty: false,
        text: null,
      });
      return Promise.resolve(true);
    });
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt('/share', null);

    submit(forge.address);
    await until(() => forge.homeReads() >= 1, 'the connect to take');
    await until(
      () => location.pathname === '/share' && drawn().includes('a.jpg'),
      'the sheet to draw the share the launch came from',
    );
  });

  /**
   * **A share that arrives while the app is still booting keeps the reader on
   * the sheet.** The launch's own route is a guess; the warm share's listener
   * has already moved the reader to `/share`, and the boot landing it
   * afterwards must not move them off the file they just shared.
   */
  it('keeps a share that arrived while the launch was booting', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null }, 'held');
    forges.push(forge);
    const opening = openAt('/', forge.address);
    await until(() => forge.live() >= 1, 'the launch to dial');

    pendingShare.set({
      files: [{ path: '/cache/share/1/a.jpg', name: 'a.jpg', size: 1, mime: null }],
      error: null,
      empty: false,
      text: null,
    });
    goTo({ name: 'share' });

    // **The boot landing must not push a second entry**: the sheet is already
    // on screen, and a second `/share` would make the first Back a no-op.
    const pushed = vi.spyOn(history, 'pushState');
    forge.greet();
    await opening;
    await until(() => forge.homeReads() >= 1, 'the launch to take the connection');
    expect(location.pathname, 'the boot landing moved off the sheet').toBe('/share');
    expect(
      pushed.mock.calls.filter(([, , url]) => String(url).startsWith('/share')).length,
      'the boot landing pushed a second /share entry',
    ).toBe(0);
    expect(get(pendingShare), 'the boot landing cleared the share').not.toBeNull();
  });

  /**
   * **A route move while the boot is held does not clear the launch's share.**
   * The clear is on the way OUT of the sheet, so a route the launch itself is
   * still deciding must not drop files that have not been drawn yet.
   */
  it('keeps the launch share through a route move while the boot is held', async () => {
    launchShareMock.mockImplementation(() => {
      pendingShare.set({
        files: [{ path: '/cache/share/1/a.jpg', name: 'a.jpg', size: 1, mime: null }],
        error: null,
        empty: false,
        text: null,
      });
      return Promise.resolve(true);
    });
    const forge = await stubForge({ mark: null, theme: null, font: null }, 'held');
    forges.push(forge);
    const opening = openAt('/', forge.address);
    await until(() => get(pendingShare) !== null, 'the launch share');
    // **The held greeting must land on the launch's own socket.** The share
    // ask answers before the launch dials, and a greeting sent into a server
    // with no client reaches nobody: the launch then waits out its handshake
    // and never sends the read this case waits on. Rendezvous on the dial
    // first, the way the warm-share case above does.
    await until(() => forge.live() >= 1, 'the launch to dial');

    // A notification (or any other move) lands while the socket is greeting.
    goTo({ name: 'home' });
    forge.greet();
    await opening;
    await until(() => forge.homeReads() >= 1, 'the launch to take the connection');
    expect(get(pendingShare), 'a route move during boot cleared the launch share').not.toBeNull();
  });

  /**
   * **A listener that could not be registered is not announced as ready.**
   * The announcement flips the intake's latch, and flipping it with no
   * listener is the swallow the latch exists to prevent.
   */
  it('does not announce readiness when the listener could not be registered', async () => {
    stubTauriShell();
    listenFailure.current = true;
    try {
      await openAt('/', null);
      expect(order, 'the page never tried to listen').toContain('listen:client://share');
      expect(order, 'the intake was told the page is listening without a listener').not.toContain(
        'client_share_ready',
      );
    } finally {
      listenFailure.current = false;
    }
  });

  /**
   * **Leaving the sheet drops the share.** `pendingShare` is the sheet's
   * input, not a history: a delivered share left behind is reopened by the
   * next connect, at idle, with Send enabled - one tap duplicating the upload
   * and the prompt.
   */
  it('drops a share when the sheet is left, so a connect cannot reopen it', async () => {
    launchShareMock.mockImplementation(() => {
      pendingShare.set({
        files: [{ path: '/cache/share/1/a.jpg', name: 'a.jpg', size: 1, mime: null }],
        error: null,
        empty: false,
        text: null,
      });
      return Promise.resolve(true);
    });
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt('/share', null);
    await until(() => get(pendingShare) !== null, 'the share the launch came from');

    goTo({ name: 'home' });
    await until(() => get(pendingShare) === null, 'leaving the sheet to drop the share');

    submit(forge.address);
    await until(() => forge.homeReads() >= 1, 'the connect to take');
    await until(() => location.pathname === '/', 'the connect to land home');
    expect(location.pathname, 'a connect after the sheet was left reopened it').toBe('/');
  });

  /**
   * **The share listener is up before the launch asks for its share.** A warm
   * share can arrive while `client_share_take` is in flight, and the page's
   * `listen` is its only door; asking first leaves a window where the shell
   * triggers a share into a channel the page is not reading.
   *
   * **The listen is held open while the launch runs**: `await` is the fix,
   * so the assertion is that the take has not happened while the listener
   * promise is still pending.
   */
  it('registers the share listener before it asks for the launch share', async () => {
    stubTauriShell();
    let release: () => void = () => {};
    listenHold.current = {
      promise: new Promise<void>((resolve) => {
        release = resolve;
      }),
      release: () => release(),
    };
    let announce: () => void = () => {};
    readyHold.current = {
      promise: new Promise<void>((resolve) => {
        announce = resolve;
      }),
      release: () => announce(),
    };
    try {
      const opening = openAt('/', null);
      await until(
        () => order.includes('listen:client://share'),
        'the page to ask for the share listener',
      );
      expect(
        order,
        `the launch asked for its share while the listener was still registering; calls: ${order.join(', ')}`,
      ).not.toContain('client_share_take');
      listenHold.current.release();
      await until(() => order.includes('client_share_ready'), 'the page to announce its listener');
      expect(
        order,
        `the launch asked for its share before the intake was told; calls: ${order.join(', ')}`,
      ).not.toContain('client_share_take');
      readyHold.current.release();
      await opening;
      await until(
        () => order.includes('client_share_take'),
        'the launch to ask for its share once the listener was up',
      );

      const seen = order.join(', ');
      const listened = order.indexOf('listen:client://share');
      const ready = order.indexOf('client_share_ready');
      const asked = order.indexOf('client_share_take');
      expect(
        listened,
        `the page never listened for a warm share; calls: ${seen}`,
      ).toBeGreaterThanOrEqual(0);
      expect(ready, `the page never announced its listener; calls: ${seen}`).toBeGreaterThanOrEqual(
        0,
      );
      expect(asked, `the launch never asked for its share; calls: ${seen}`).toBeGreaterThanOrEqual(
        0,
      );
      expect(listened, `the launch asked before the listener was up; calls: ${seen}`).toBeLessThan(
        ready,
      );
      expect(ready, `the launch asked before the intake was told; calls: ${seen}`).toBeLessThan(
        asked,
      );
    } finally {
      listenHold.current = null;
      readyHold.current = null;
    }
  });

  /**
   * The update check is a launch act like opening the door, and the notice it
   * feeds draws wherever the home does. Once per launch: a loop here would
   * re-ask the release endpoint for the life of the window.
   */
  it('checks for the client update once at launch', async () => {
    await openAt('/', null);

    expect(mockWatchUpdate).toHaveBeenCalledTimes(1);
  });

  /**
   * A session URL is how a seat stays reachable, and a launch that moved the
   * reader off it would be a bookmark that lies. The socket is still opened
   * for it; the address is what must not move.
   *
   * Nothing answers here, so the door is what the reader meets - which is the
   * same screen the root route falls back to, and why the assertion is the
   * URL rather than the page: a launch from `/` is REWRITTEN to `/connect`,
   * and this one must not be.
   */
  it('does not move off a route the app was addressed at', async () => {
    await openAt('/session/Busytools/forge/orchestrator', '::::');

    expect(location.pathname, 'a launch rewrote the address it was opened at').toBe(
      '/session/Busytools/forge/orchestrator',
    );
    expect(drawn(), 'the door is what a session route draws when nothing answers').toContain(
      'is not an address',
    );
  });

  /**
   * **A hand-off asks; it does not pull.** The raise lands on the seat as
   * the dock's ask, and the reader's Open is what moves the route - so a
   * hand-off arriving mid-read never takes the page from under them. (The
   * ask's card and its Open->route half are the Composer's own tests, where
   * the dock draws without a conversation behind it.)
   */
  it('never moves the reader when a document is handed over', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt('/session/TestOrg/proj/orchestrator', forge.address);
    await until(() => forge.homeReads() >= 1, 'the launch to take');

    forge.handOff(
      { org: 'TestOrg', project: 'proj', label: 'orchestrator' },
      '/proj/docs/a.md',
      false,
    );
    // The claim is that the route did NOT move, so this is a window rather
    // than a wait on anything.
    await quiet();

    expect(location.pathname, 'the raise does not move the reader by itself').toBe(
      '/session/TestOrg/proj/orchestrator',
    );
    expect(drawn(), 'and the viewer never opened').not.toContain('Opening /proj/docs/a.md');
  });

  /**
   * **Looking away is when an ask on the shown seat becomes news.** No frame
   * arrives for a blur, so the rule has to run again on the event itself over
   * the roster the page already holds.
   */
  it('announces the shown seat once the page is not looked at', async () => {
    // **The premise is this case's own**: jsdom answers `hasFocus()` from the
    // last focused element, and this case creates none. Earlier cases in the
    // file focus a composer, which made this pass only in file order.
    const focused = vi.spyOn(document, 'hasFocus').mockReturnValue(true);
    try {
      const forge = await stubForge({ mark: null, theme: null, font: null });
      forges.push(forge);
      await openAt('/session/TestOrg/proj/orchestrator', forge.address);
      await homeDrawn(forge);

      const shown: string[] = [];
      class Note {
        static permission: NotificationPermission = 'granted';
        static requestPermission = (): Promise<NotificationPermission> =>
          Promise.resolve('granted');
        onclick: (() => void) | null = null;
        title: string;
        constructor(title: string) {
          this.title = title;
          shown.push(title);
        }
        close(): void {}
      }
      vi.stubGlobal('Notification', Note);

      const orchestrator = homeWire.agents[0];
      if (orchestrator === undefined) throw new Error('the fixture carries no orchestrator row');
      // The launch's own read seeded the fixture's ask, so this is a NEW one:
      // the shown seat while it is looked at is not news, and the blur is.
      forge.home({
        ...homeWire,
        agents: [{ ...orchestrator, pending: 'question', pending_depth: 1, pending_seq: 1 }],
      });
      await quiet();
      expect(shown, 'the seat on screen is not news while it is looked at').toEqual([]);

      window.dispatchEvent(new Event('blur'));
      await until(() => shown.length === 1, 'the ask to be announced on the blur');
      expect(shown[0], 'the notification names the seat').toContain('proj');
    } finally {
      focused.mockRestore();
      vi.unstubAllGlobals();
    }
  });

  /**
   * The door's own URL is where a launch can finish while the door is already
   * on screen, so the reason has to arrive after the fact. A screen that seeds
   * it once is indistinguishable from one where nothing was tried.
   */
  it('draws the launch reason on a door that was already showing', async () => {
    await openAt('/connect', '::::');

    expect(drawn(), 'the door drew no reason for a launch that had failed').toContain(
      'is not an address',
    );
    expect(fieldAddress(), 'the door did not carry the address it tried').toBe('::::');
  });

  /**
   * **A parameter is this launch's own instruction, and the tab keeps it.**
   * A tab opened at `?server=` opens on that forge and the URL goes on
   * naming it, so a reload re-dials the stack the tab was pointed at rather
   * than the remembered address - which may be a dead one from earlier work.
   */
  it('opens on the server the parameter names and keeps it in the URL', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt(`/?server=${forge.address}`, null);
    await until(() => forge.homeReads() >= 1);

    expect(location.pathname, 'a launch from the root did not land on the home').toBe('/');
    expect(location.search, 'the launch dropped its own parameter').toBe(
      `?server=${forge.address}`,
    );
    expect(
      forge.homeReads(),
      'the launch never landed, so nothing about it can be drawn',
    ).toBeGreaterThan(0);
    expect(document.querySelector('#address'), 'the door drew for a launch that landed').toBeNull();
  });

  /**
   * **The parameter outranks the remembered address**, which is the whole
   * point of it: a tab opened at one forge must open there even when another
   * tab at the same origin remembered a different one.
   */
  it('opens on the parameter even when another address is remembered', async () => {
    const remembered = await stubForge({ mark: null, theme: null, font: null });
    const named = await stubForge({ mark: null, theme: null, font: null });
    forges.push(remembered, named);
    await openAt(`/?server=${named.address}`, remembered.address);
    await until(() => named.homeReads() >= 1);

    expect(named.live(), 'the launch did not dial the parameter').toBe(1);
    expect(remembered.live(), 'the launch dialed the remembered address instead').toBe(0);
  });

  /**
   * **A launch that landed is what the app opens on next time.** A
   * `?server=` launch is how a scratch stack is met, and a memory that only
   * moved on door submits stayed on a dead stack while the live one went
   * unrecorded.
   */
  it('remembers the forge a launch landed on', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt(`/?server=${forge.address}`, null);
    await until(() => forge.homeReads() >= 1);

    expect(rememberedAddress(), 'a launch that landed was not remembered').toBe(forge.address);
  });

  /**
   * **The parameter names where this tab IS, not where it was tried.** A
   * person who corrects a stale parameter at the door has moved the tab, so
   * the URL moves with the connection - otherwise the next launch would dial
   * the dead address they just replaced.
   */
  it('moves the server parameter to the address a submit takes', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt('/?server=::::', null);

    submit(forge.address);
    await until(() => serverParameter(location.search) === forge.address);

    expect(
      serverParameter(location.search),
      'the parameter still names the address the person replaced',
    ).toBe(forge.address);
  });

  /**
   * **A launch that fails does not touch the memory.** The write lives in the
   * shell, so the pin does too: a tab pointed at a dead address goes on
   * opening on the forge it had.
   */
  it('leaves the remembered address alone when a launch fails', async () => {
    const good = await stubForge({ mark: null, theme: null, font: null });
    forges.push(good);
    await openAt('/?server=::::', good.address);

    // The test's own premise: the launch really failed rather than, say,
    // silently falling back to the remembered forge.
    expect(good.live(), 'the remembered forge was dialled, so nothing failed').toBe(0);
    expect(rememberedAddress(), 'a failed launch clobbered the address the app had').toBe(
      good.address,
    );
  });

  /**
   * **What is kept is the connection the app TOOK**, so a door submit that
   * replaces the connection replaces the memory with it rather than sitting
   * beside it.
   */
  it('replaces the remembered address when the door takes another one', async () => {
    const first = await stubForge({ mark: null, theme: null, font: null });
    const second = await stubForge({ mark: null, theme: null, font: null });
    forges.push(first, second);
    await openAt('/', first.address);
    // The wait IS the landing: a home read happens only after the launch was
    // taken, so what follows runs against a finished launch. (An assertion
    // here on the store would be pre-satisfied - `openAt` remembers the
    // address itself.)
    await until(() => first.homeReads() >= 1);

    // Back to the door with the connection still held: a submit replaces it.
    history.replaceState(null, '', '/connect');
    dispatchEvent(new PopStateEvent('popstate'));
    await until(() => document.querySelector('#address') !== null);
    submit(second.address);
    await until(() => second.homeReads() >= 1);

    expect(rememberedAddress(), 'editing the address left the old one remembered').toBe(
      second.address,
    );
  });

  /**
   * A submit is a person acting on what is in front of them; a launch is the
   * app guessing. So a launch that lands after a submit has taken a connection
   * yields, rather than taking the page over: without that it closes the
   * socket the submit just opened, rewrites the address and settings, and
   * draws a forge nobody asked for.
   *
   * The launch here is held in flight by a forge that accepts the socket and
   * then says nothing. `/connect` is where that window is reachable, because
   * the door is drawn while the launch behind it is still running.
   */
  it('yields a launch in flight to a connection a submit took', async () => {
    const guessed = await stubForge({ mark: null, theme: null, font: null }, 'held');
    const asked = await stubForge({ mark: null, theme: null, font: 'system' });
    forges.push(guessed, asked);
    await openAt('/connect', guessed.address);
    await guessed.attached;

    submit(asked.address);
    await until(() => asked.live() === 1, 'the submit to take');
    expect(asked.live(), 'the submit never took, so there is no socket to guard').toBe(1);

    // The launch lands now, into a shell that already holds the person's.
    guessed.greet();
    await until(() => guessed.live() === 0, 'the launch to give its socket back');

    expect(asked.live(), 'the launch closed the socket the person opened').toBe(1);
    expect(guessed.live(), 'a launch that yielded left its own socket open').toBe(0);
    expect(appliedFont(), 'the launch rewrote the settings the submit had taken').toBe(
      fontStack('system')?.ui,
    );
    expect(
      rememberedAddress(),
      'a launch the app discarded still overwrote the address the person chose',
    ).toBe(asked.address);
  });

  /**
   * **An unset axis is the built-in, not a name.** The document carries
   * `null` for a `[client]` key the file does not set; a push that returns
   * one to unset must restore the built-in stack rather than feeding a
   * display default back through `fontStack`, which knows no such name and
   * would remove `--ui` entirely (the page drew in Times).
   */
  it('draws the built-in stack when a pushed font is unset', async () => {
    const forge = await stubForge({ font: 'system' });
    forges.push(forge);
    await openAt('/connect', forge.address);
    await until(() => forge.live() === 1, 'the connection to take');
    await until(() => appliedFont() === fontStack('system')?.ui, 'the system stack to apply');

    forge.axes({ font: null });
    await until(
      () => appliedFont() === fontStack(null)?.ui,
      'the unset font to draw the built-in stack',
    );
  });

  /**
   * **An unreadable settings frame is drawn, not swallowed.** The axes keep
   * the last applied sets (the built-in sets when none has landed); without
   * the strip's line that is silent, and the person's configured mark, theme
   * and font simply do not apply with nothing saying why.
   */
  it('says when a settings frame could not be read', async () => {
    const forge = await stubForge({ mark: 'klin', theme: null, font: null });
    forges.push(forge);
    await openAt('/', forge.address);
    await until(() => forge.homeReads() >= 1, 'the home to take');

    forge.unreadableSettings();
    await until(
      () => drawn().includes('settings frame this client could not read'),
      'the failed frame to be drawn',
    );
    expect(
      document.querySelector('p.stale')?.textContent,
      'the failure did not land in the strip',
    ).toContain('could not read');
  });

  /**
   * **The Shell records the server run the home wire names.** Every take the
   * landing memory stores carries the run it was written under and is refused
   * at the read when another run asks; the Shell's part is recording the id,
   * so a restart's fresh generation 1 cannot match a stored take from the
   * last run once the page has heard the new run. A seat read that lands
   * before the home answer still compares against the run the page has
   * heard.
   */
  it('records the server run the home wire names, without rewriting stored takes', async () => {
    const take = 'forge.dictate.take.session:TestOrg\u0000proj\u0000lead';
    const boot = 'forge.dictate.boot';
    localStorage.setItem(take, '<boot-id>:3');
    const forge = await stubForge({ font: 'system' });
    forges.push(forge);
    await openAt('/session/TestOrg/proj/orchestrator', forge.address);
    await until(() => forge.homeReads() >= 1, 'the launch to take');

    forge.home({ ...homeWire, boot_id: '<boot-id>' });
    await until(() => localStorage.getItem(boot) === '<boot-id>', 'the run to be recorded');
    expect(
      localStorage.getItem(take),
      'the Shell rewrote a stored take: the landing memory owns that value',
    ).toBe('<boot-id>:3');

    // A restart's id is recorded, and the old value is left for the landing
    // memory to refuse by its tag rather than deleted by a sweep.
    forge.home({ ...homeWire, boot_id: 'run-b' });
    await until(() => localStorage.getItem(boot) === 'run-b', 'the new run to be recorded');
    expect(localStorage.getItem(take), 'a new run deleted the stored take').toBe('<boot-id>:3');
  });
});

describe('a shell that is torn down', () => {
  /**
   * **The connection is the shell's, so it goes when the shell does.** A
   * connection left behind keeps reconnecting to the forge it lost - and every
   * failed attempt reports to the console, which is a thread still writing
   * while the run is closing it.
   */
  it('leaves no socket behind', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt('/', forge.address);
    await until(() => forge.homeReads() >= 1);
    expect(forge.live(), 'the launch did not hold a connection').toBe(1);

    const warned: string[] = [];
    const spy = vi.spyOn(console, 'warn').mockImplementation((...args) => {
      warned.push(String(args[0]));
    });
    try {
      if (app === null) throw new Error('the shell was never mounted');
      await unmount(app);
      app = null;
      await until(() => forge.live() === 0);
      expect(forge.live(), 'the shell left its socket open').toBe(0);

      // The forge going away is what the run's own teardown does to a shell.
      await forge.close();
      forges.length = 0;
      // A leak would reconnect on the connection's own 50 ms backoff, so drive
      // that clock rather than waiting it out.
      vi.useFakeTimers();
      try {
        await vi.advanceTimersByTimeAsync(150);
      } finally {
        vi.useRealTimers();
      }
      // The retry socket's failure is real I/O, which lands on the event loop;
      // the claim is that nothing was reported, so this is a window, and it is
      // two of the connection's retry beats wide.
      await quiet(RETRY_MS * 2);
    } finally {
      spy.mockRestore();
    }

    expect(
      warned.filter((line) => line.includes('the socket to')),
      'a torn-down shell kept reconnecting',
    ).toEqual([]);
  });

  /**
   * **A launch still in flight resolves into a shell that has gone.** `take`
   * would store a connection nothing draws through, and it would reconnect
   * forever - the same console noise, from the one path the destroy-time
   * close cannot see.
   */
  it('closes a connection that lands after the shell is gone', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null }, 'held');
    forges.push(forge);
    await openAt('/connect', forge.address);
    await forge.attached;
    expect(forge.live(), 'the held launch never took a socket').toBe(1);

    if (app === null) throw new Error('the shell was never mounted');
    await unmount(app);
    app = null;
    // The launch lands now, into the destroyed shell.
    forge.greet();
    await until(() => forge.live() === 0);

    expect(forge.live(), 'a connection taken after the shell was destroyed survived').toBe(0);
  });
});

describe('a forge that is not the protocol this client speaks', () => {
  /**
   * A version difference is never silent and never a gate: which build is
   * behind, and what to run, are on screen above the live page. A forge far
   * from this client's own connects like any other; the notice carries both
   * halves and the command, rather than a number.
   */
  it('runs against a forge that speaks another protocol and names the halves', async () => {
    const cases: {
      name: string;
      version: number;
      waitFor: string;
      waitWhy: string;
      lands?: string;
      shows: { text: string; message: string }[];
    }[] = [
      {
        name: 'runs against a forge a version behind and names it',
        version: PROTOCOL_VERSION - 1,
        waitFor: `socket v${PROTOCOL_VERSION}`,
        waitWhy: 'the home to draw behind the notice',
        lands: 'a forge a version behind did not land on the home',
        shows: [
          { text: `protocol ${PROTOCOL_VERSION - 1}`, message: 'the skew named no protocol' },
          { text: 'just install', message: 'the skew named no way out' },
          // The home rendered BEHIND the notice: this is the header only that
          // page draws.
          {
            text: `socket v${PROTOCOL_VERSION}`,
            message: 'the home was not drawn behind the notice',
          },
        ],
      },
      {
        name: 'carries a forge below any former floor, with the halves and the command shown',
        version: 3,
        waitFor: 'protocol 3',
        waitWhy: 'the notice to name the far version',
        shows: [
          { text: 'protocol 3', message: 'the notice did not name the far version' },
          { text: `protocol ${PROTOCOL_VERSION}`, message: 'the notice did not name this client' },
          { text: 'just install', message: 'the skew named no way out' },
        ],
      },
    ];
    for (const c of cases) {
      if (app !== null) await unmount(app);
      app = null;
      document.body.innerHTML = '';
      localStorage.clear();
      pendingShare.set(null);
      settingsFrame.set({ status: 'waiting' });
      notificationHandler.current = null;
      history.replaceState(null, '', '/');
      const forge = await stubForge({ mark: null, theme: null, font: null }, 'now', c.version);
      forges.push(forge);
      await openAt('/', forge.address);
      await until(() => drawn().includes(c.waitFor), c.waitWhy);

      const lands = c.lands;
      if (lands !== undefined) {
        expect(location.pathname, `${c.name}: ${lands}`).toBe('/');
      }
      const said = drawn();
      for (const check of c.shows) {
        expect(said, `${c.name}: ${check.message}`).toContain(check.text);
      }
    }
  });

  /**
   * A session page draws its copy in the rail footer, where the build facts
   * live - the shell's strip is an in-flow row, and an in-flow row above a
   * `100dvh` page is a page that scrolls (the stray window scrollbar over
   * the chat's own).
   */
  it('draws the skew in the rail footer on a session route', async () => {
    const forge = await stubForge(
      { mark: null, theme: null, font: null },
      'now',
      PROTOCOL_VERSION - 1,
    );
    forges.push(forge);
    await openAt('/session/TestOrg/proj/w1', forge.address);
    // The line starts in the strip, and moves to the rail once the session
    // page is drawn with the home read it needs; wait for the move, not for
    // the first drawing.
    await until(
      () =>
        document.querySelector('.rfoot .notice')?.textContent?.includes('just install') ?? false,
      'the skew to reach the rail footer',
    );

    const said = drawn();
    expect(said, 'the skew named no way out').toContain('just install');
    expect(said.split('just install').length - 1, 'the skew was drawn twice').toBe(1);
    expect(
      document.querySelector('.rfoot .notice')?.textContent,
      'the skew did not land in the footer',
    ).toContain('just install');
    expect(
      document.querySelector('p.stale'),
      'the shell still drew its in-flow strip above the page',
    ).toBeNull();
  });

  /**
   * The door draws its own copy - one line, in its own column - and the
   * shell stands down there rather than stacking a second identical strip
   * above it.
   */
  it('draws the skew once on the door', async () => {
    const forge = await stubForge(
      { mark: null, theme: null, font: null },
      'now',
      PROTOCOL_VERSION - 1,
    );
    forges.push(forge);
    await openAt('/connect', forge.address);
    await until(() => drawn().includes('just install'), 'the skew to be drawn');

    expect(location.pathname, 'the launch moved the page it was addressed at').toBe('/connect');
    const said = drawn();
    expect(said).toContain('just install');
    expect(said.split('just install').length - 1, 'the skew was drawn twice on one screen').toBe(1);
    // Drawn as the NOTICE and not as a failure.
    expect(document.querySelector('.note'), 'the door drew no notice').not.toBeNull();
    expect(
      document.querySelector('.no'),
      'the door drew a failure for a forge it reads',
    ).toBeNull();
  });

  /**
   * A later greeting from far off the client's protocol redraws the notice
   * on whatever page is up, the door included.
   */
  it('redraws the notice on the door when a later greeting is far off', async () => {
    const forge = await stubForge(
      { mark: null, theme: null, font: null },
      'now',
      PROTOCOL_VERSION - 1,
    );
    forges.push(forge);
    await openAt('/', forge.address);
    await until(() => drawn().includes('just install'), 'the first skew to be drawn');
    expect(location.pathname, 'the skewed forge did not land on the home').toBe('/');

    // A later greeting with a different protocol, as a forge swapped
    // underneath a running client sends.
    forge.greet(PROTOCOL_VERSION + 1);
    await until(() => drawn().includes('just client-release'), 'the later skew to be drawn');

    history.replaceState(null, '', '/connect');
    dispatchEvent(new PopStateEvent('popstate'));
    await until(
      () => drawn().includes(`protocol ${PROTOCOL_VERSION + 1}`),
      'the door to draw the notice',
    );

    const said = drawn();
    expect(said, 'the notice was not named on the door').toContain(
      `protocol ${PROTOCOL_VERSION + 1}`,
    );
    expect(said.split('just client-release').length - 1, 'the notice was drawn twice').toBe(1);
  });
});

/**
 * **A settings frame this client cannot read is a drawn line, once.** The
 * shell's axes keep the last applied sets; the line says what happened, and
 * it follows the skew notice's own routing rules rather than stacking a
 * second copy.
 */
describe('a settings frame this client cannot read', () => {
  const FAILED = 'settings frame this client could not read';

  it('draws it once on the door, not in the strip as well', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt('/connect', forge.address);
    await until(() => forge.live() === 1, 'the connection to take');

    forge.unreadableSettings();
    await until(() => drawn().includes(FAILED), 'the failure to be drawn');

    expect(document.querySelector('p.stale'), 'the strip drew a second line').toBeNull();
    expect(document.querySelectorAll('.note').length, 'the door drew more than one notice').toBe(1);
    expect(document.querySelector('.note')?.textContent).toContain(FAILED);
  });

  it('draws it in the rail footer on a drawn session page', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt('/session/TestOrg/proj/w1', forge.address);
    await until(() => forge.homeReads() >= 1, 'the home read the page draws with');

    forge.unreadableSettings();
    await until(() => drawn().includes(FAILED), 'the failure to be drawn');

    expect(
      document.querySelector('.rfoot .notice')?.textContent,
      'the failure did not land in the footer',
    ).toContain(FAILED);
    expect(document.querySelector('p.stale'), 'the shell drew its strip above the page').toBeNull();
  });
});

describe('a seat removed under the reader', () => {
  /**
   * The mark's clearing rides the roster's own read, not the removal frame:
   * a close that lands by SLEEPING pushes no removal, and the mark held the
   * row's "going to sleep" up until a reload (#1712). Every home read drops
   * the seats it has landed, asleep or gone.
   */
  it("drops a closed seat's mark when a home read lands it", async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt('/', forge.address);
    await until(() => forge.homeReads() >= 1, 'the launch to take');

    const template = homeWire.agents[0];
    if (template === undefined) throw new Error('the fixture holds no agent');
    const row = (label: string, lifecycle: AgentRow['lifecycle']): AgentRow => ({
      ...template,
      slot: { ...template.slot, label },
      label,
      lifecycle,
    });
    const wire: HomeWire = {
      ...homeWire,
      agents: [row('orchestrator', 'Running'), row('w1', 'Running')],
    };
    const W1: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'w1' };
    const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

    // The close, as the rail makes it; the handle never crosses the stub.
    closeSeat({ dispatch: () => null } as unknown as Connection, wire, W1, ORCHESTRATOR);
    expect(closingSeat(W1), 'the close left no mark to clear').toBe(true);

    forge.home({ ...wire, agents: [row('orchestrator', 'Running'), row('w1', 'Sleeping')] });
    await until(() => !closingSeat(W1), 'the landed mark to clear');
    expect(closingSeat(W1), 'a home read left the landed mark standing').toBe(false);
  });

  /**
   * The other door onto a landing: the reader closed nothing, but the seat
   * they are on went - an orchestrator's cascade releasing the threads under it, a
   * despawn from another view. The view this client replaced answered with
   * its `ThreadStatusChanged` handler, and this is the client's: without it
   * the reader sits on a seat with nothing behind it.
   */
  it('moves the reader off a seat the core removes under them', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt('/session/TestOrg/proj/w1', forge.address);
    await until(() => forge.homeReads() >= 1, 'the launch to take');
    expect(location.pathname, 'the fixture did not land on the thread').toBe(
      '/session/TestOrg/proj/w1',
    );

    const W1: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'w1' };
    const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
    forge.remove(W1, ORCHESTRATOR);
    await landed('/session/TestOrg/proj/orchestrator');

    expect(location.pathname, 'the reader was left on a seat with nothing behind it').toBe(
      '/session/TestOrg/proj/orchestrator',
    );
  });

  /**
   * **A seat whose session ended gives its subscription back, exactly once.**
   * A visited seat is otherwise kept subscribed for the connection's life, so
   * the session ending is one of the three doors that release it (the others
   * are the connection closing and the server refusing the seat). The removal
   * frame is this door.
   */
  it('releases the subscription of a seat the fleet no longer holds', async () => {
    const W1: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'w1' };
    const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt(`/session/${W1.org}/${W1.project}/${W1.label}`, forge.address);

    // The page's own subscribe is the precondition; the stub does not answer
    // it, and nothing here needs the record.
    const key = subjectKey({ session: W1 });
    const asks = (kind: string): number =>
      forge
        .sent()
        .filter(
          (frame) =>
            frame.kind === kind &&
            typeof frame.what === 'object' &&
            frame.what !== null &&
            subjectKey(frame.what as Subject) === key,
        ).length;
    await until(() => asks('subscribe') === 1, "the seat's first subscribe");
    expect(asks('subscribe'), 'the page never subscribed the seat').toBe(1);

    forge.remove(W1, ORCHESTRATOR);
    await until(() => asks('unsubscribe') === 1, "the removed seat's release");
    // A second release has nothing to wait on, so this is a window.
    await quiet();
    expect(asks('unsubscribe'), 'the removed seat was released twice').toBe(1);
    expect(asks('subscribe'), 'the removed seat was re-subscribed').toBe(1);
  });

  /**
   * **The door a close made in ANOTHER view opens** (#1930): no removal lands
   * for the seat's own row - a released orchestrator is simply gone from the roster
   * later - so the release announcement is the only word the reader gets. It
   * marks the row and moves the reader off the seat, exactly as the removal
   * path does for a thread.
   */
  it('moves the reader off a seat the core announces a release for', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt('/session/TestOrg/proj/w1', forge.address);
    await until(() => forge.homeReads() >= 1, 'the launch to take');
    expect(location.pathname, 'the fixture did not land on the thread').toBe(
      '/session/TestOrg/proj/w1',
    );

    const W1: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'w1' };
    forge.release(W1);
    await landed('/session/TestOrg/proj/orchestrator');

    // The mark the frame leaves is the rail's own business, pinned where the
    // sets are driven directly (close.test.ts, rail.test.ts); what the SHELL
    // owes is the landing, and without it the reader sits on a seat with
    // nothing behind it.
    expect(location.pathname, 'the reader was left on a seat that is going away').toBe(
      '/session/TestOrg/proj/orchestrator',
    );
  });

  /**
   * **The released ORCHESTRATOR is the case the click path needed a whole-project
   * mark for.** `removedLanding` prefers a seat's own project orchestrator, and
   * for a released orchestrator that preference is the released seat itself - so a
   * landing that consulted only the click's set left the reader exactly
   * where they were, and once the roster caught up the page read as "start
   * this project" and re-spawned the orchestrator that was just closed.
   */
  it('moves the reader off an orchestrator the core announces a release for', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt('/session/TestOrg/proj/orchestrator', forge.address);
    await until(() => forge.homeReads() >= 1, 'the launch to take');
    expect(location.pathname, 'the fixture did not land on the orchestrator').toBe(
      '/session/TestOrg/proj/orchestrator',
    );

    forge.release({ org: 'TestOrg', project: 'proj', label: 'orchestrator' });
    await landed('/');

    // The walk may not offer the released seat and the fixture leaves no
    // other live row, so the reader lands on the home - any route other than
    // the orchestrator's is the point, and this one is exact.
    expect(
      location.pathname,
      'the reader stayed on the orchestrator that is going away, where the page re-spawns it',
    ).toBe('/');
  });

  /**
   * The other half: a removal somewhere else is not the reader's business,
   * and a page that moved on every update would be unusable.
   *
   * The reader is on the HOME, and the removed seat's own landing is a seat
   * elsewhere - so a watcher that moved on any removal would teleport them
   * into a session, which is the regression this pin has to kill.
   */
  it('leaves the reader where they are when another seat is removed', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt('/', forge.address);
    await until(() => forge.homeReads() >= 1, 'the launch to take');
    expect(location.pathname, 'the fixture did not land on the home').toBe('/');

    forge.remove(
      { org: 'TestOrg', project: 'proj', label: 'w1' },
      { org: 'TestOrg', project: 'proj', label: 'orchestrator' },
    );
    // The claim is that the reader did NOT move, so this is a window.
    await quiet();

    expect(location.pathname, 'a removal elsewhere moved the reader').toBe('/');
  });
});

/**
 * #2955: entering the home asks for one home read, through the page's own
 * guards. **The subscription's first read is the boot entry**, so a launch
 * that lands on the home must not ask a second time; a return from another
 * route must, or the server build and the counts stay at the last read while
 * the chat beside them is current.
 */
describe('entering the home (#2955)', () => {
  const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
  const ORCHESTRATOR_PATH = `/session/${ORCHESTRATOR.org}/${ORCHESTRATOR.project}/${ORCHESTRATOR.label}`;

  /**
   * Move the route the way a Back/forward does, and wait for the router to
   * draw it: `document.title` is the route's own (`titleFor`), so a title that
   * landed says the route really moved rather than the URL alone.
   */
  async function moveTo(path: string, title: string): Promise<void> {
    history.replaceState(null, '', path);
    dispatchEvent(new PopStateEvent('popstate'));
    await until(() => document.title === title, `the route at ${path} to be drawn`);
  }

  /**
   * **Entering the home asks for nothing.** The subscription stayed open
   * while the reader was on a seat, so the home's patches were applied as
   * they landed; a route entry that re-read would pay a whole encode for a
   * record it already holds.
   */
  it('does not re-read on an entry, from a deep link or a seat return', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt(ORCHESTRATOR_PATH, forge.address);
    await until(() => forge.homeReads() >= 1, 'the launch to take');
    expect(location.pathname, 'the launch moved off the route it was addressed at').toBe(
      ORCHESTRATOR_PATH,
    );
    expect(forge.homeReads(), 'a deep-link boot read the home twice').toBe(1);

    await moveTo('/', 'forge');
    await quiet();
    expect(forge.homeReads(), 'the entry asked for a home read').toBe(1);

    await moveTo(ORCHESTRATOR_PATH, ORCHESTRATOR.project);
    await moveTo('/', 'forge');
    await quiet();
    expect(forge.homeReads(), 'the seat return asked for a home read').toBe(1);
  });

  /**
   * **A reconnect is the one re-read, and it is the subscription's.** The
   * fresh socket asks for every subject the connection held; no route entry
   * adds to it.
   */
  it('re-reads once on a reconnect, and no entry adds to it', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt('/', forge.address);
    await until(() => forge.homeReads() >= 1, 'the launch to take');
    await moveTo(ORCHESTRATOR_PATH, ORCHESTRATOR.project);

    forge.drop();
    await until(() => forge.homeReads() >= 2, 'the reconnect to re-ask the home');
    await moveTo('/', 'forge');
    await quiet();
    expect(forge.homeReads(), 'the return after a reconnect asked again').toBe(2);
  });
});

/**
 * #2513: a switch's delay has a client-side half between the click and the
 * subscribe. The click's mark has to be taken where the click lands - the
 * shell's delegated handler - not where the route or the column later takes
 * the seat on, or the handler's own share of the gap disappears into the
 * switch mark.
 */
describe('the switch gap marks (#2513)', () => {
  it('marks a seat click before the route moves', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt('/', forge.address);
    await until(() => document.querySelector('.fleet-seat') !== null);

    const seat = document.querySelector<HTMLAnchorElement>('.fleet-seat');
    expect(seat, 'the home drew a seat to click').not.toBeNull();
    const href = seat?.getAttribute('href') ?? '';
    const [, , org, project, label] = href.split('/');
    mockSeatClick.mockClear();
    let markedAt: string | null = null;
    mockSeatClick.mockImplementationOnce(() => {
      markedAt = location.pathname;
    });
    seat?.click();

    expect(mockSeatClick).toHaveBeenCalledTimes(1);
    expect(mockSeatClick).toHaveBeenCalledWith({ org, project, label });
    expect(markedAt, 'the mark is taken before the route moves').toBe('/');
  });
});

/**
 * **A link that is open but has stopped answering is drawn as quiet.** The
 * measured case is the 8 November server wedge: the process stayed up and the
 * page kept painting a two-hour-old board as live, with no status saying
 * anything. The transports' own probes cover a healthy socket; this line is
 * the page's backstop for one whose transport stopped reporting.
 */
describe('a link that is open but has gone quiet', () => {
  /**
   * Move the page's clock, not the machine's. The line is drawn on the
   * shell's own one-second tick, and a real wait of the silence bound would
   * be a test nobody runs. Only `Date` is faked: the tick, the socket and
   * the waits below stay real.
   */
  function quietPast(): void {
    vi.useFakeTimers({ toFake: ['Date'] });
    vi.setSystemTime(Date.now() + SILENCE_MS + 5_000);
  }

  /**
   * Wait for the line to be drawn, or withdrawn.
   *
   * `until` reads `Date.now()` for its deadline, and the clock here is
   * deliberately moved past it, so this poll keeps its deadline on the real
   * monotonic clock instead.
   */
  async function ticked(what: string, shown: boolean): Promise<void> {
    const deadline = performance.now() + WAIT_MS;
    for (;;) {
      flushSync();
      if (drawn().includes(what) === shown) return;
      if (performance.now() > deadline) {
        throw new Error(`timed out waiting for ${shown ? '' : 'no '}${what}: ${drawn()}`);
      }
      await new Promise((resolve) => setTimeout(resolve, 5));
    }
  }

  it('says the link has gone quiet, and stops saying it when a frame lands', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt('/', forge.address);
    await homeDrawn(forge);

    quietPast();
    await ticked('No word from', true);
    expect(drawn(), 'a quiet link was drawn as live').toContain('showing the last read');

    // **The age is drawn, and the announcement is not.** The live region
    // announces what changes; a clock that moves under it every minute is
    // noise, so the age is aria-hidden and the stable sentence is the
    // spoken one.
    const strip = document.querySelector('.stale');
    expect(strip?.querySelector('[aria-hidden="true"]')?.textContent, 'the age is drawn').toContain(
      'for 1m',
    );
    expect(strip?.querySelector('.sr')?.textContent, 'the spoken line is stable').toBe(
      `No word from ${displayAddress(forge.address)} - showing the last read`,
    );

    // **A frame clears the line through the connection's own announcement,
    // not the next tick.** The page's clock is frozen here, so a tick can
    // never carry a new `now` - a page that polled `lastHeard()` on the
    // ticker would keep its old answer for ever. The clear can only come
    // from the stamp landing as state.
    forge.home(homeWire);
    await ticked('No word from', false);
  });

  /**
   * **A low-protocol greeting still gets the silence line.** No protocol
   * number gates the warning: on the connect route the shell's strip stands
   * its skew line down (the door draws its own), so the strip draws the
   * quiet line for an open link past the bound whatever the greeting named.
   */
  it('draws the quiet line for a low-protocol greeting', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null }, 'now', 19);
    forges.push(forge);
    await openAt('/connect', forge.address);
    await until(() => forge.homeReads() >= 1, 'the home read to arrive');
    // A settings frame sent after the home snapshot crosses the same socket
    // in order: waiting for its painted font proves the snapshot has landed
    // in the page before the clock moves.
    forge.axes({ font: 'system' });
    await until(() => appliedFont() === fontStack('system')?.ui, 'the settings frame to land');

    quietPast();
    await ticked('No word from', true);
    expect(drawn(), 'a low-protocol greeting was drawn as live').toContain('showing the last read');
  });

  /**
   * **A dead link outranks a frame this client could not read.** The
   * silence line is the more urgent fact; the settings failure must not
   * mask it, and it comes back when the link does.
   */
  it('draws the quiet line ahead of a settings failure', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt('/', forge.address);
    await homeDrawn(forge);

    forge.unreadableSettings();
    await until(
      () => drawn().includes('settings frame this client could not read'),
      'the failure to be drawn',
    );

    quietPast();
    await ticked('No word from', true);
    expect(
      drawn(),
      'the settings line masked the quiet one, which is the more urgent fact',
    ).not.toContain('settings frame this client could not read');
  });

  /**
   * **A return is not silence, and a blink is not a return.** A parked
   * page's clock stops with it, and a line measured across a long hide would
   * flash on wake before the shell's next word lands. Only a hide the return
   * probe also counts (`RETURN_HIDE_MS`) restarts the window: a brief
   * alt-tab leaves the frames current, and clearing the line for it would
   * re-arm the bound on a line that is still true.
   */
  it('restarts the clock only after a hide long enough to count', async () => {
    const forge = await stubForge({ mark: null, theme: null, font: null });
    forges.push(forge);
    await openAt('/', forge.address);
    await homeDrawn(forge);

    quietPast();
    await ticked('No word from', true);

    const hidden = { value: true };
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => hidden.value });
    try {
      // A blink: hidden and visible again inside the re-read's own window,
      // which `resync.ts` ignores for the same signal.
      document.dispatchEvent(new Event('visibilitychange'));
      hidden.value = false;
      document.dispatchEvent(new Event('visibilitychange'));
      flushSync();
      expect(drawn(), 'a brief hide dropped a line that still stood').toContain('No word from');

      // A real return: the window restarts and the line stands down.
      hidden.value = true;
      document.dispatchEvent(new Event('visibilitychange'));
      vi.setSystemTime(Date.now() + RETURN_HIDE_MS);
      hidden.value = false;
      document.dispatchEvent(new Event('visibilitychange'));
      flushSync();
      expect(drawn(), 'a return did not restart the clock').not.toContain('No word from');
    } finally {
      Reflect.deleteProperty(document, 'hidden');
    }
  });
});
