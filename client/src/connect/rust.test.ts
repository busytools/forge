// @vitest-environment jsdom
/**
 * The desktop's connection, over a mocked shell.
 *
 * **There is no compiler across the `invoke` boundary**, and none across the
 * event names either: the page asks the Rust half for a command or listens
 * for an event, and a one-sided rename fails at runtime as an opaque
 * "failed" naming neither side. This file drives the shim's real code against
 * a mocked shell and asserts the strings on the wire, the way
 * `browser/host.test.ts` does for the browser commands.
 *
 * The second axis is the fold: a frame from `client://inbound` has to land in
 * the stores and reach the listeners exactly as it did over the webview's own
 * socket, because every surface reads through it and a dropped arm here is a
 * page that silently stops following.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';

const invoke = vi.hoisted(() =>
  vi.fn((_command: string, _args?: unknown): Promise<unknown> => Promise.resolve(undefined)),
);
const handlers = vi.hoisted(() => new Map<string, (event: { payload: unknown }) => void>());
const listen = vi.hoisted(() =>
  vi.fn((name: string, fn: (event: { payload: unknown }) => void) => {
    handlers.set(name, fn);
    return Promise.resolve(() => {
      handlers.delete(name);
    });
  }),
);

vi.mock('@tauri-apps/api/core', () => ({ invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen }));

/**
 * **The perf marks are the shim's own edges (#2513).** A snapshot's frame
 * facts and a subscribe's write arrive as shell events; these are the
 * wrappers the page records them through.
 */
vi.mock('../perf', async (importOriginal) => {
  const real = await importOriginal<typeof import('../perf')>();
  return { ...real, noteSnapshot: vi.fn(), noteSubscribeWritten: vi.fn() };
});

import { clearAsks, noteSnapshot, noteSubscribeWritten, peekAsk } from '../perf';
import { noteAsk } from '../ask-ledger';
import { pendingAsksFor } from '../ask-ledger.testing';
import { openJournal, takeJournal } from '../eviction-journal';
import {
  subjectKey,
  type AskEvent,
  type Command,
  type ServerMessage,
  type Subject,
} from '../protocol';
import { onRefusal, NOT_SENT, type Refusal } from '../refusals';
import { variantOf } from '../session/apply';
import { rereadSeat, watchSession } from '../session/live';
import type { StreamGate } from '../session/stream';
import { SILENCE_MS, silenceOf } from '../silence';
import { ANSWERS_THROUGH_A_REPLY, type BrowserFrame, type Connection } from '../socket';
import { DEFAULT_SETTINGS, type SessionSlot } from '../wire/types';
import { connectRust as connectRustForTest, STATE_READ_BOUND_MS } from './rust';

/**
 * Connections a case started, closed when it ends so no read bound or beat
 * outlives it and fires into the next case.
 */
const started = new Set<Connection>();

/** The desktop connection to `url`, remembered for the case's teardown. */
function connectRust(url: string, boundMs?: number): Connection {
  const connection = connectRustForTest(url, boundMs);
  started.add(connection);
  return connection;
}

const slot: SessionSlot = { org: 'Busytools', project: 'forge', label: 'orchestrator' };
const subject = { session: slot };
/** One project's board, the other object arm of `Subject`. */
const BOARD: Subject = { board: { org: 'TestOrg', name: 'proj' } };

/** A client_state answer, overridden per test. */
type State = { status: string; generation?: number; connection?: number; greeting: unknown };
const OPEN: State = { status: 'open', generation: 1, connection: 1, greeting: null };
/** The id the mocked shell hands back for a `client_connect`. */
const SOCKET = 7;

/** One of the shim's events, fired where the shim listens. */
function fire(name: string, payload: unknown): void {
  const fn = handlers.get(name);
  if (fn === undefined) throw new Error(`nothing listens to ${name}`);
  fn({ payload });
}

/** A connection with its listeners in place and the shell's calls answered. */
async function opened(state: State = OPEN, expected = 12, boundMs?: number): Promise<Connection> {
  invoke.mockImplementation((command: string) => {
    if (command === 'client_state') return Promise.resolve(state);
    // The shell's own id for the connection it opened, which `close` names.
    if (command === 'client_connect') return Promise.resolve(SOCKET);
    return Promise.resolve(undefined);
  });
  const connection = connectRust('ws://127.0.0.1:7777/socket', boundMs);
  // Twelve: the connection, the server's frames, the terminal's bytes (the
  // connection's half of a binary frame), the shell's own liveness beat,
  // its byte-progress report, the refusals, the ask and ask-lost events, the
  // browser's own frames for the page's canvas and its audio packets, and
  // #2513's frame facts and subscribe writes - and, under a shell, the
  // phone's resume (`expected`, 13 there).
  await vi.waitFor(() => expect(handlers.size).toBe(expected));
  await vi.waitFor(() =>
    expect(invoke).toHaveBeenCalledWith('client_connect', { url: 'ws://127.0.0.1:7777/socket' }),
  );
  return connection;
}

/**
 * A connection whose dial the test answers itself, for the window between a
 * greeting and `client_connect`'s answer.
 */
function dialed(state: State = OPEN): {
  connection: Connection;
  answer: (id: number) => void;
  fail: (why: Error) => void;
} {
  let answer: (id: number) => void = () => {};
  let fail: (why: Error) => void = () => {};
  const dial = new Promise<unknown>((resolve, reject) => {
    answer = (id: number) => resolve(id);
    fail = (why: Error) => reject(why);
  });
  invoke.mockImplementation((command: string) => {
    if (command === 'client_state') return Promise.resolve(state);
    if (command === 'client_connect') return dial;
    return Promise.resolve(undefined);
  });
  return { connection: connectRust('ws://127.0.0.1:7777/socket'), answer, fail };
}

/** Every listener in place and the dial asked, its answer still pending. */
async function listening(): Promise<void> {
  await vi.waitFor(() => expect(handlers.size).toBe(12));
  await vi.waitFor(() =>
    expect(invoke).toHaveBeenCalledWith('client_connect', { url: 'ws://127.0.0.1:7777/socket' }),
  );
}

afterEach(() => {
  for (const connection of started) connection.close();
  started.clear();
  invoke.mockReset();
  handlers.clear();
  listen.mockClear();
  // The ask registry is one page's run; a case must not inherit another's
  // outstanding read (#aa9ff6bf).
  clearAsks();
  vi.useRealTimers();
  // A test that fakes the shell or the page's visibility leaves neither set.
  delete (window as unknown as Record<string, unknown>)['__TAURI_INTERNALS__'];
  delete (document as { hidden?: unknown }).hidden;
});

describe('what the shell is told', () => {
  /**
   * **The shell takes the connection's dictate subscription when it opens.**
   * A take's frames ride a subject of its own, and a client that never
   * subscribes it draws no take at all - the desktop and Android builds reach
   * the shell only through this ask, so deleting it leaves two of the three
   * shipped clients blind with a green suite.
   *
   * **The page asks once.** A string subject is the shell's to re-ask on its
   * own retry (`socket.rs`), and a second ask from the page would double the
   * count the server holds for it.
   */
  it('takes the dictate subscription at open, and never asks again on a reconnect', async () => {
    const shell: State = { status: 'open', generation: 1, connection: 1, greeting: null };
    const connection = await opened(shell);
    // The ask follows the dial: the shell stamps it with the id the connect
    // answered, so it crosses a microtask after `client_connect`.
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('client_subscribe', {
        what: 'dictate',
        answering: false,
        review: false,
        instance: SOCKET,
      }),
    );
    expect(connection.holds('dictate'), 'the shell carries it').toBe(true);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));

    // **A genuine reconnect**: the generation rises while the page believes
    // the connection open, which is the branch a page-side re-ask would be
    // added to. The shell re-asks its own held subjects; the page must not
    // ask again, or the server's count for the subject doubles.
    invoke.mockClear();
    const seen: string[] = [];
    connection.onStatus((status) => seen.push(status));
    shell.generation = 2;
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(seen).toEqual(['connecting', 'open']));
    expect(
      invoke.mock.calls.filter(([command]) => command === 'client_subscribe'),
      'the page asked again for a subject the shell re-asks itself',
    ).toEqual([]);
    expect(connection.holds('dictate'), 'a reconnect keeps it held').toBe(true);
  });

  /**
   * **A greeting can open the page before the dial's answer is processed.**
   * The shell emits `client://connection` the moment its socket is up, and
   * the drawing effects subscribe the home and the board on it - often
   * before the `client_connect` invoke response has crossed back. An ask
   * stamped with a placeholder id in that window is dropped by the shell
   * (`accepts` refuses any id but the live one), so the stores would sit on
   * Reading for the bound with their whole reads never asked. The asks wait
   * for the dial instead and go out with its id.
   */
  it('holds the asks made before the dial answered until its id lands', async () => {
    let answer: (id: number) => void = () => {};
    const dial = new Promise<unknown>((resolve) => {
      answer = (id: number) => resolve(id);
    });
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') return Promise.resolve(OPEN);
      if (command === 'client_connect') return dial;
      return Promise.resolve(undefined);
    });
    const connection = connectRust('ws://127.0.0.1:7777/socket');
    await vi.waitFor(() => expect(handlers.size).toBe(12));
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('client_connect', { url: 'ws://127.0.0.1:7777/socket' }),
    );

    // The greeting lands first: the page believes itself open while the
    // dial's answer is still in flight, and the drawing effects ask.
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const home = connection.subscribe('home');
    const board = connection.subscribe(BOARD);
    expect(
      invoke.mock.calls.filter(([command]) => command === 'client_subscribe'),
      'an ask crossed before the dial answered',
    ).toEqual([]);

    answer(SOCKET);
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('client_subscribe', {
        what: 'home',
        answering: false,
        review: false,
        instance: SOCKET,
      }),
    );
    expect(invoke).toHaveBeenCalledWith('client_subscribe', {
      what: BOARD,
      answering: false,
      review: false,
      instance: SOCKET,
    });
    // **The ask travels with the held command**: recorded when it is sent,
    // not when the page called for it, so a dropped-and-replayed ask still
    // pairs with the answer it finally gets (#aa9ff6bf).
    expect(peekAsk('home'), 'the held home ask names itself').toBe('open');
    expect(peekAsk(subjectKey(BOARD)), 'and the board one too').toBe('open');
    // **No ask ever names a placeholder.** The dial's id is the only one the
    // shell counts, and anything else is the silent drop this test exists to
    // prevent.
    expect(
      invoke.mock.calls.filter(
        ([command, args]) =>
          (command === 'client_subscribe' || command === 'client_unsubscribe') &&
          (args as { instance?: unknown }).instance !== SOCKET,
      ),
    ).toEqual([]);
    expect(connection.holds('home'), 'the held want landed').toBe(true);
    expect(home, 'the store the effects draw is live').toBe(connection.store('home'));
    expect(board).toBeDefined();
  });

  /**
   * **One leaving reader cancels one queued subscribe**, never every ask for
   * the subject. Two readers of one subject before the dial is the
   * counted-subscription pattern a role escalation holds; cancelling both
   * would leave the remaining reader's ask never sent while `holds` still
   * answered true, and on a loading seat that is a wait nothing ends until a
   * reconnect.
   */
  it('cancels one queued subscribe per leaving reader before the dial', async () => {
    const { connection, answer } = dialed();
    await listening();
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    connection.subscribe(subject);
    connection.subscribe(subject);
    connection.unsubscribe(subject);
    answer(SOCKET);
    await vi.waitFor(() =>
      expect(
        invoke.mock.calls.filter(
          ([command, args]) =>
            command === 'client_subscribe' && (args as { what?: unknown }).what === subject,
        ),
      ).toEqual([
        ['client_subscribe', { what: subject, answering: false, review: false, instance: SOCKET }],
      ]),
    );
    expect(
      invoke.mock.calls.filter(([command]) => command === 'client_unsubscribe'),
      'the leaving reader owed no ask: its subscribe never crossed',
    ).toEqual([]);
    expect(connection.holds(subject), 'the remaining reader still holds it').toBe(true);
  });

  /** The other side of the same edge: the only reader's ask never crosses. */
  it('queues nothing for a subscribe and unsubscribe of its only reader before the dial', async () => {
    const { connection, answer } = dialed();
    await listening();
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    connection.subscribe('home');
    connection.unsubscribe('home');
    answer(SOCKET);
    // The connection's own subscribe is the marker that the flush has run.
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('client_subscribe', {
        what: 'dictate',
        answering: false,
        review: false,
        instance: SOCKET,
      }),
    );
    expect(
      invoke.mock.calls.filter(
        ([command, args]) =>
          (command === 'client_subscribe' && (args as { what?: unknown }).what === 'home') ||
          command === 'client_unsubscribe',
      ),
      'a cancelled ask still crossed',
    ).toEqual([]);
    expect(connection.holds('home'), 'a cancelled ask is not held').toBe(false);
  });

  /**
   * **A queued relist goes with the last departing subscribe.** The relist
   * adds no reader, and flushing it alone would leave the shell a watch with
   * no page-side holder and its record kept for the connection's life.
   */
  it('drops a queued relist with the last departing subscribe before the dial', async () => {
    const { connection, answer } = dialed();
    await listening();
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    connection.subscribe('home');
    connection.relist('home');
    connection.unsubscribe('home');
    answer(SOCKET);
    // The connection's own subscribe is the marker that the flush has run.
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('client_subscribe', {
        what: 'dictate',
        answering: false,
        review: false,
        instance: SOCKET,
      }),
    );
    expect(
      invoke.mock.calls.filter(([command, args]) => {
        const what = (args as { what?: unknown } | undefined)?.what;
        return (
          what === 'home' &&
          (command === 'client_subscribe' ||
            command === 'client_relist' ||
            command === 'client_unsubscribe')
        );
      }),
      'an ask for the departed reader crossed',
    ).toEqual([]);
    expect(connection.holds('home'), 'the relist kept the subject held').toBe(false);
  });

  /**
   * **A surviving reader keeps its queued relist.** With two queued
   * subscribes, one reader leaving cancels only its own ask; the subject is
   * still held, so its queued relist must cross with the dial's id.
   */
  it('keeps a queued relist while a subscribed reader remains', async () => {
    const { connection, answer } = dialed();
    await listening();
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    connection.subscribe('home');
    connection.subscribe('home');
    connection.relist('home', { answering: true });
    connection.unsubscribe('home');
    answer(SOCKET);
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('client_subscribe', {
        what: 'home',
        answering: false,
        review: false,
        instance: SOCKET,
      }),
    );
    // The survivor's relist crossed too, stamped with the dial's id.
    expect(invoke).toHaveBeenCalledWith('client_relist', {
      what: 'home',
      answering: true,
      review: false,
      instance: SOCKET,
    });
    expect(connection.holds('home'), 'the surviving reader still holds it').toBe(true);
  });

  /**
   * **A closed connection declares nothing.** Its socket id is nulled with
   * it, so a destroyed page's late clear would otherwise cross as the
   * no-instance ask and land on whatever connection is live.
   */
  it('sends no declaration from a closed connection', async () => {
    const connection = await opened();
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') {
        return Promise.resolve({ status: 'closed', generation: 1, greeting: null });
      }
      return Promise.resolve(undefined);
    });
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('closed'));
    invoke.mockClear();
    connection.declare(subject, { review: false });
    expect(invoke, 'a closed connection declared anyway').not.toHaveBeenCalledWith(
      'client_declare',
      expect.anything(),
    );
  });

  /**
   * **After the flush the live id is the one that counts.** A subscribe made
   * before the dial crosses with the id the flush brought; the reader
   * leaving afterwards crosses its unsubscribe with the same id, so the
   * shell decrements the reader it just raised.
   */
  it('an unsubscribe after the flush carries the live instance', async () => {
    const { connection, answer } = dialed();
    await listening();
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    connection.subscribe('home');
    answer(SOCKET);
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('client_subscribe', {
        what: 'home',
        answering: false,
        review: false,
        instance: SOCKET,
      }),
    );
    connection.unsubscribe('home');
    expect(invoke).toHaveBeenCalledWith('client_unsubscribe', { what: 'home', instance: SOCKET });
  });

  /**
   * **A dial that never answered carries nothing it held.** The shell has no
   * connection, so every queued ask is a store whose read is never coming:
   * each is told the way a rejected invoke tells its subject, and the
   * connection ends closed rather than waiting on an id that will never
   * exist.
   */
  it('tells the asks a rejected dial would have carried, and strands nothing', async () => {
    const { connection, fail } = dialed();
    await listening();
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const seen: ServerMessage[] = [];
    connection.onMessage((message) => seen.push(message));
    connection.subscribe('home');
    connection.relist(subject);
    fail(new Error('the shell refused the dial'));
    await vi.waitFor(() => expect(connection.status()).toBe('closed'));
    // **Each queued ask is told, in the frame its subject's reader acts
    // on**: a subscribe and a relist both lose their read with the dial.
    const told = seen
      .filter((message) => message.kind === 'error' && message.what === 'subscribe')
      .map((message) => (message as { subject?: unknown }).subject);
    expect(told, 'the failed asks were not told').toEqual(['home', subject]);
    // **The bookkeeping itself, not `holds`**: `holds` answers false for a
    // closed connection whatever its maps say, so asserting through it could
    // not fail. The queue is empty and nothing is claimed held.
    const internals = connection as unknown as {
      held: Map<string, unknown>;
      beforeDial: unknown[];
    };
    expect(internals.beforeDial, 'the failed dial stranded an ask').toEqual([]);
    expect(internals.held.size, 'a failed dial left an ask claimed').toBe(0);
    expect(
      invoke.mock.calls.filter(([command]) => command === 'client_subscribe'),
      'a queued ask crossed after the dial failed',
    ).toEqual([]);
  });

  /**
   * **A release takes every queued ask for its subject and still goes.** The
   * shell may hold the subject from the page this one replaced, and only the
   * release takes that watch and its record away; the subject's queued
   * subscribe beside it never crosses.
   */
  it('a release before the dial drops the queued asks and still goes', async () => {
    const { connection, answer } = dialed();
    await listening();
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    connection.subscribe(subject);
    connection.subscribe('home');
    connection.release(subject);
    answer(SOCKET);
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('client_release', {
        what: subject,
        instance: SOCKET,
      }),
    );
    const crossed = invoke.mock.calls.map(([command, args]) => [
      command,
      (args as { what?: unknown } | undefined)?.what,
    ]);
    expect(crossed, 'the released subject asked anyway').not.toContainEqual([
      'client_subscribe',
      subject,
    ]);
    expect(crossed, 'the other subject still asks').toContainEqual(['client_subscribe', 'home']);
  });

  /** A connection given up before its dial answers never flushes the queue. */
  it('a close before the dial never flushes its queued asks', async () => {
    const { connection, answer } = dialed();
    await listening();
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    connection.subscribe('home');
    connection.close();
    answer(SOCKET);
    // The dial's continuation runs on the microtask queue; a macrotask lands
    // after it, so anything the flush tried to send is visible by here.
    await new Promise((settle) => setTimeout(settle, 0));
    expect(
      invoke.mock.calls.filter(([command]) => command === 'client_subscribe'),
      'a closed connection flushed an ask',
    ).toEqual([]);
  });

  it('a subscribe, an unsubscribe and a refresh each cross as their own command', async () => {
    const connection = await opened();
    connection.subscribe(subject, { answering: true, review: true });
    expect(invoke).toHaveBeenCalledWith('client_subscribe', {
      what: subject,
      answering: true,
      review: true,
      instance: SOCKET,
    });
    connection.unsubscribe(subject);
    expect(invoke).toHaveBeenCalledWith('client_unsubscribe', { what: subject, instance: SOCKET });
    connection.refresh(subject, { review: true });
    expect(invoke).toHaveBeenCalledWith('client_refresh', {
      what: subject,
      review: true,
      instance: SOCKET,
    });
    // **A re-ask that says nothing keeps the shell's held scope.** The bound's
    // retry for a store still loading has no page to ask, and the shell is
    // what remembers which kind of read that store was.
    connection.refresh(subject);
    expect(invoke).toHaveBeenCalledWith('client_refresh', { what: subject, instance: SOCKET });
    connection.declare(subject, { review: true });
    expect(invoke).toHaveBeenCalledWith('client_declare', {
      what: subject,
      review: true,
      instance: SOCKET,
    });
  });

  /**
   * **A subscribe the shell never took is not a subscription, and the seat is
   * told.** An invoke that rejects is the one loss this half can see: the
   * page's store is loading with nothing behind it, so the error frame is
   * what lets a page ask again instead of waiting on an answer nobody owes
   * (#3002).
   */
  it('tells the seat when a subscribe never reached the shell', async () => {
    const connection = await opened();
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const seen: ServerMessage[] = [];
    connection.onMessage((message) => seen.push(message));

    invoke.mockImplementation((command: string) =>
      command === 'client_subscribe'
        ? Promise.reject(new Error('the shell is gone'))
        : Promise.resolve(undefined),
    );
    connection.subscribe(subject);

    await vi.waitFor(() => expect(connection.holds(subject)).toBe(false));
    expect(seen.at(-1), 'the seat was told nothing of the loss').toMatchObject({
      kind: 'error',
      what: 'subscribe',
      why: 'the shell is gone',
      seat: slot,
      subject,
    });
  });

  /** A subject is held until it is given back, and a closed connection holds nothing. */
  it('stops holding a subject when it is released or the connection closes', async () => {
    const connection = await opened();
    await vi.waitFor(() => expect(connection.status()).toBe('open'));

    connection.subscribe(subject);
    expect(connection.holds(subject), 'a subscribed subject was not held').toBe(true);

    connection.release(subject);
    expect(connection.holds(subject), 'a released subject was still held').toBe(false);

    connection.subscribe(subject);
    expect(connection.holds(subject), 'precondition: the seat was held again').toBe(true);
    connection.close();
    expect(connection.holds(subject), 'a closed connection held its wants').toBe(false);
  });

  /**
   * **A drop ends the page's seat wants.** The shell keeps only its string
   * subjects across a retry - every seat leaves with the socket that carried
   * it - so a seat's subscription is gone after any drop, and the page is
   * what re-attaches the seat on screen. `holds` is how it knows (#3002).
   */
  it('drops its seat wants when the socket goes, and leaves the strings alone', async () => {
    const shell: State = { status: 'open', generation: 1, connection: 1, greeting: null };
    const connection = await opened(shell);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    connection.subscribe(subject);
    connection.subscribe('home');
    expect(connection.holds(subject), 'precondition: the seat is held').toBe(true);

    shell.status = 'connecting';
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('connecting'));
    expect(connection.holds(subject), 'a seat outlived the socket that carried it').toBe(false);
    expect(connection.holds('home'), 'a subject the retry re-asks was dropped with the seats').toBe(
      true,
    );

    shell.status = 'open';
    shell.generation = 2;
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    expect(connection.holds(subject), 'the transport re-attached a seat the page owns').toBe(false);

    connection.relist(subject);
    expect(connection.holds(subject), "the page's own relist is the seat's re-attach").toBe(true);
  });

  /**
   * **A retry of the same socket task is still a socket change for a seat.**
   * The task comes back and re-asks its strings; the seat it carried is gone,
   * so the page's want is dropped and the status pair runs once - and the
   * transport itself never relists, because that ask is the page's.
   */
  it('keeps a same-task retry to one status pair and no relist of its own', async () => {
    const shell: State = { status: 'open', generation: 1, connection: 1, greeting: null };
    const connection = await opened(shell);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    connection.subscribe(subject);
    const seen: string[] = [];
    connection.onStatus((status) => seen.push(status));

    shell.status = 'connecting';
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('connecting'));
    shell.status = 'open';
    shell.generation = 2;
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));

    expect(seen, 'a same-task retry ran the pair more than once').toEqual(['connecting', 'open']);
    expect(connection.holds(subject), 'a seat outlived the retry').toBe(false);
    expect(
      invoke.mock.calls.filter(([command]) => command === 'client_relist'),
      'the transport relisted a seat the page owns',
    ).toHaveLength(0);
  });

  /**
   * **A replacement observed at `open` still runs its pair, once.** The forced
   * pair must not leave `transition` set: a later slept-through reconnect
   * would then read as watched and skip its own pair, leaving the seat on
   * screen un-attached.
   */
  it('runs its pair again on a reconnect the page slept through, after a replacement', async () => {
    const shell: State = { status: 'open', generation: 1, connection: 1, greeting: null };
    const connection = await opened(shell);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    connection.subscribe(subject);
    const seen: string[] = [];
    connection.onStatus((status) => seen.push(status));

    // A replacement seen while the bridge is already open: the id changes and
    // no status move arrives.
    shell.connection = 2;
    shell.generation = 2;
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(seen).toEqual(['connecting', 'open']));

    // The webview slept through the next reconnect: the same task, a raised
    // generation, and no `connecting` the page watched.
    shell.generation = 3;
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(seen).toEqual(['connecting', 'open', 'connecting', 'open']));
  });

  /**
   * **A replaced socket task leaves the seats to the page.** A `client_connect`
   * replaces the task, and the new one re-asks only the subjects it owns. The
   * two look alike from a status, so the shell's own socket id is what the
   * page reads: on a change, its seat wants are no longer carried - and the
   * pair below tells the seat on screen to re-attach.
   */
  it('drops a seat it no longer carries when the shell replaces its socket', async () => {
    const shell: State = { status: 'open', generation: 1, connection: 1, greeting: null };
    const connection = await opened(shell);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    connection.subscribe(subject);
    connection.subscribe('home');
    expect(connection.holds(subject), 'precondition: the seat is held').toBe(true);
    expect(connection.holds('home'), 'precondition: the home is held').toBe(true);
    const seen: string[] = [];
    connection.onStatus((status) => seen.push(status));

    shell.connection = 2;
    shell.generation = 2;
    fire('client://connection', undefined);

    await vi.waitFor(() =>
      expect(connection.holds(subject), 'a seat the replaced socket skipped was still held').toBe(
        false,
      ),
    );
    expect(
      connection.holds('home'),
      'a subject the replaced socket re-asks was dropped with the seats',
    ).toBe(true);
    expect(seen, 'the page was never told the socket was replaced').toEqual(['connecting', 'open']);
  });

  /**
   * **The count is the shell's, so one page reader leaving is not the hold
   * ending.** A subject two callers watch stays held until both have gone;
   * answering false on the first would let a page re-subscribe a subject the
   * shell still carries, and the server would hold two where the page holds
   * one.
   */
  it('gives the hold up only when the last page reader does', async () => {
    const connection = await opened();
    await vi.waitFor(() => expect(connection.status()).toBe('open'));

    connection.subscribe(subject);
    connection.subscribe(subject);
    expect(connection.holds(subject), 'precondition: the subject is held').toBe(true);

    connection.unsubscribe(subject);
    expect(connection.holds(subject), 'one reader leaving ended the hold').toBe(true);

    connection.unsubscribe(subject);
    expect(connection.holds(subject), 'the last reader leaving kept the hold').toBe(false);
  });

  /**
   * **The shown seat crosses as its own commands.** `showing` and `relist`
   * are what separate the screen from the subscription, and `release` is the
   * one door that gives a subject back entirely; a one-sided rename of any of
   * them is silent at every layer.
   */
  it('a showing, a relist and a release each cross as their own command', async () => {
    const connection = await opened();
    await vi.waitFor(() => expect(connection.status()).toBe('open'));

    connection.showing(slot);
    expect(invoke).toHaveBeenCalledWith('client_showing', { seat: slot });
    connection.showing(null);
    expect(invoke).toHaveBeenCalledWith('client_showing', { seat: null });
    connection.relist(subject, { answering: true, review: true });
    expect(invoke).toHaveBeenCalledWith('client_relist', {
      what: subject,
      answering: true,
      review: true,
      instance: SOCKET,
    });

    connection.subscribe(subject);
    connection.release(subject);
    expect(invoke, 'the release crossed').toHaveBeenCalledWith('client_release', {
      what: subject,
      instance: SOCKET,
    });
    expect(connection.store(subject), 'the release left a store open on the page').toBeUndefined();
  });

  /**
   * **A rising socket generation while this page believes the connection
   * open is a reconnect it slept through.** A suspended webview wakes to a
   * socket already `open` again: every queued notice re-reads the CURRENT
   * state, `move('open')` no-ops, and without the shell's generation the
   * page would keep a frozen record for ever. A greeting cannot stand in
   * for it - the first socket's greeting arrives twice, and a reconnect to
   * one server repeats the same value.
   */
  it('fires the drop-and-open pair once for a reconnect it never saw', async () => {
    const shell: State = { status: 'open', generation: 1, greeting: null };
    const connection = await opened(shell);
    // The first connect's own read settles before the test moves the shell.
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const seen: string[] = [];
    connection.onStatus((status) => seen.push(status));
    connection.showing(slot);
    invoke.mockClear();
    // The page's own re-attach on an open, as `session/live.ts` does it: the
    // spec's order is re-subscribe, then `Showing`.
    connection.onStatus((status) => {
      if (status === 'open') connection.relist(subject, { answering: true });
    });

    // The shell reconnected while the page was away: the generation rose,
    // the status is `open` again, and the socket's greeting crosses as a
    // frame. Two queued connection notices both read the same state.
    shell.generation = 2;
    fire('client://inbound', {
      kind: 'greeting',
      version: 12,
      settings: DEFAULT_SETTINGS,
    });
    fire('client://connection', undefined);
    fire('client://connection', undefined);

    await vi.waitFor(() => expect(seen).toEqual(['connecting', 'open']));
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('client_showing', { seat: slot }));
    expect(seen, 'the missed reconnect fired more than one pair').toEqual(['connecting', 'open']);
    const commands = invoke.mock.calls.map(([command]) => command);
    const relist = commands.indexOf('client_relist');
    const showing = commands.indexOf('client_showing');
    expect(relist, 'the page did not re-attach its seat on the open').toBeGreaterThanOrEqual(0);
    expect(showing, 'Showing crossed before the seat was re-subscribed').toBeGreaterThan(relist);
  });

  it('holds the enrolment claim for a v40 greeting, and re-sends it after a reconnect', async () => {
    const shell: State = { status: 'open', generation: 1, greeting: null };
    const connection = await opened(shell);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const claim = {
      enrolment: '0192e1c0-0000-7000-8000-0000000000cc',
      purpose: 'vault',
    };
    const claimed = (): boolean =>
      invoke.mock.calls.some(([command]) => command === 'client_vault_enrolment_claim');

    // **A greeting decides, not the open.** The claim is a v40 message, and a
    // v39 server answers it as an unknown one whose refusal is booked on a
    // subscription still waiting for its own answer - so it waits.
    connection.claimVaultEnrolment(claim.enrolment, claim.purpose);
    expect(claimed(), 'the claim crossed before any greeting').toBe(false);

    fire('client://inbound', { kind: 'greeting', version: 39, settings: DEFAULT_SETTINGS });
    expect(claimed(), 'a v39 server was sent the claim').toBe(false);

    fire('client://inbound', { kind: 'greeting', version: 40, settings: DEFAULT_SETTINGS });
    expect(claimed(), 'the v40 greeting did not send the claim').toBe(true);
    expect(invoke).toHaveBeenCalledWith('client_vault_enrolment_claim', claim);

    // **A reconnect starts ungreeted**: leaving open drops the greeting, so a
    // page that states its claim again while the new socket is open still
    // waits for that socket's own greeting.
    const seen: string[] = [];
    connection.onStatus((status) => seen.push(status));
    invoke.mockClear();
    shell.generation = 2;
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(seen).toEqual(['connecting', 'open']));
    connection.claimVaultEnrolment(claim.enrolment, claim.purpose);
    expect(claimed(), 'the claim crossed an ungreeted connection').toBe(false);

    fire('client://inbound', { kind: 'greeting', version: 40, settings: DEFAULT_SETTINGS });
    expect(claimed(), 'the reconnect did not re-send the claim').toBe(true);
  });

  /**
   * **A second missed reconnect is not read as watched.** The synthesized
   * `connecting` sets the same flag a real drop does, so a pair that leaves it
   * set makes the NEXT rise compute "watched" and go unfixed - the seat
   * freezes behind an open status. It is cleared after the pair.
   */
  it('fires one pair for each of two consecutive missed reconnects', async () => {
    const shell: State = { status: 'open', generation: 1, greeting: null };
    const connection = await opened(shell);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const seen: string[] = [];
    connection.onStatus((status) => seen.push(status));

    shell.generation = 2;
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(seen).toEqual(['connecting', 'open']));

    shell.generation = 3;
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(seen).toEqual(['connecting', 'open', 'connecting', 'open']));
    expect(seen, 'a second missed reconnect did not run its own pair').toEqual([
      'connecting',
      'open',
      'connecting',
      'open',
    ]);
  });

  /** A drop the page watched fires its own pair; the generation must not add one. */
  it('does not fire a pair on a reconnect it watched', async () => {
    const shell: State = { status: 'open', generation: 1, greeting: null };
    const connection = await opened(shell);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const seen: string[] = [];
    connection.onStatus((status) => seen.push(status));

    shell.status = 'connecting';
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('connecting'));
    shell.status = 'open';
    shell.generation = 2;
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));

    expect(seen, 'a watched reconnect ran the pair a second time').toEqual(['connecting', 'open']);
  });

  /** The first connect is not a reconnect, however often its greeting arrives. */
  it('does not fire a pair on the first connect', async () => {
    const connection = await opened();
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const seen: string[] = [];
    connection.onStatus((status) => seen.push(status));
    const greeting = { kind: 'greeting', version: 1, settings: DEFAULT_SETTINGS } as const;
    fire('client://inbound', greeting);
    fire('client://inbound', greeting);
    await vi.waitFor(() => expect(connection.settings()).not.toBeNull());
    expect(seen, 'the first connect ran a reconnect').toEqual([]);
  });

  /**
   * **A connection given up before its dial answered is still closed.** The
   * id only exists once `client_connect` answers, so a close that ran first
   * has nothing to name; the dial's own continuation hands the socket back
   * the moment it lands rather than leaving it retrying behind the page.
   */
  it('closes a socket that answers after the page gave the connection up', async () => {
    // A property rather than a local: TypeScript narrows a local assigned
    // only inside a callback to `never` at the call below.
    const dial: { answer: ((id: number) => void) | null } = { answer: null };
    invoke.mockImplementation((command: string) => {
      if (command === 'client_connect') {
        return new Promise<number>((resolve) => {
          dial.answer = resolve;
        });
      }
      if (command === 'client_state') return Promise.resolve(OPEN);
      return Promise.resolve(undefined);
    });
    const connection = connectRust('ws://127.0.0.1:7777/socket');
    await vi.waitFor(() => expect(dial.answer).not.toBeNull());

    connection.close();
    if (dial.answer === null) throw new Error('the dial was never asked');
    dial.answer(SOCKET);
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('client_close', { id: SOCKET }));
  });

  /** A one-sided rename of a command name is exactly what this file catches. */
  it('the closed check gates what crosses', async () => {
    const connection = await opened();
    connection.close();
    expect(invoke, 'the close crossed').toHaveBeenCalledWith('client_close', { id: SOCKET });
    connection.refresh(subject);
    connection.more(slot);
    expect(
      invoke,
      'nothing more was asked once the connection was closed',
    ).not.toHaveBeenCalledWith('client_refresh', expect.anything());
    expect(connection.more(slot), 'and a page is not promised').toBe(false);
  });
});

/**
 * **A no-reply command still answers the crossing.** Its outcome rides the
 * subscription, so the only thing that can say the frame never reached the
 * shell is this promise - and a caller that cleared its state on send had no
 * way to tell that from success (#2688).
 */
describe('a command whose outcome rides the subscription', () => {
  it('answers a resolved promise for a command the shell took', async () => {
    const connection = await opened();
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') return Promise.resolve(OPEN);
      if (command === 'client_dispatch') return Promise.resolve(null);
      return Promise.resolve(undefined);
    });
    await expect(
      connection.dispatch({ cancel: { key: slot } }),
      'an accepted command answers with a resolved promise, null inside',
    ).resolves.toBeNull();
    expect(invoke).toHaveBeenCalledWith('client_dispatch', {
      command: { cancel: { key: slot } },
      reply: false,
    });
  });

  /**
   * The window this exists for: the shell's socket has gone but the page has
   * not processed the status, so the open check passes and the write fails.
   * Reading that as success is a bar cleared and a hand-off answered for a
   * message nobody received.
   */
  it('rejects when the shell could not write it, though the page still reads open', async () => {
    const connection = await opened();
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') return Promise.resolve(OPEN);
      if (command === 'client_dispatch') return Promise.reject(new Error('the socket is closed'));
      return Promise.resolve(undefined);
    });
    const lines: Refusal[] = [];
    const stop = onRefusal((line) => lines.push(line));
    expect(connection.status(), 'the page believed the socket was open').toBe('open');
    await expect(
      connection.dispatch({ cancel: { key: slot } }, slot),
      'a command that never crossed is not a success',
    ).rejects.toThrow('the socket is closed');
    expect(lines, 'and the loss is drawn in the seat the press was made in').toHaveLength(1);
    stop();
  });

  it('journals the refusal when a crossing command is rejected for an evicted seat', async () => {
    const connection = await opened();
    const key = subjectKey({ session: slot });
    openJournal(connection, key);
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') return Promise.resolve(OPEN);
      if (command === 'client_dispatch') return Promise.reject(new Error('the socket is closed'));
      return Promise.resolve(undefined);
    });
    await expect(connection.dispatch({ cancel: { key: slot } }, slot)).rejects.toThrow(
      'the socket is closed',
    );
    await new Promise((resolve) => setTimeout(resolve, 0));

    expect(takeJournal(connection, key)).toEqual({
      frames: [{ notice: { severity: 'warning', text: NOT_SENT } }],
      carry: undefined,
    });
  });

  it('journals a rejected crossing refusal only when the seat journal is open', async () => {
    const connection = await opened();
    const key = subjectKey({ session: slot });
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') return Promise.resolve(OPEN);
      if (command === 'client_dispatch') return Promise.reject(new Error('the socket is closed'));
      return Promise.resolve(undefined);
    });
    await expect(connection.dispatch({ cancel: { key: slot } }, slot)).rejects.toThrow(
      'the socket is closed',
    );
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(takeJournal(connection, key), 'no journal was open for the seat').toEqual({
      frames: [],
      carry: undefined,
    });

    openJournal(connection, key);
    await expect(connection.dispatch({ cancel: { key: slot } }, slot)).rejects.toThrow(
      'the socket is closed',
    );
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(takeJournal(connection, key), 'the open journal takes the refusal notice').toEqual({
      frames: [{ notice: { severity: 'warning', text: NOT_SENT } }],
      carry: undefined,
    });
  });

  it('journals no rejected crossing refusal for a prompt_under whose row carries it', async () => {
    const connection = await opened();
    const key = subjectKey({ session: slot });
    openJournal(connection, key);
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') return Promise.resolve(OPEN);
      if (command === 'client_dispatch') return Promise.reject(new Error('the socket is closed'));
      return Promise.resolve(undefined);
    });
    const lines: Refusal[] = [];
    const stop = onRefusal((line) => lines.push(line));
    await expect(
      connection.dispatch(
        {
          prompt_under: {
            key: slot,
            text: 'the words',
            attachments: [],
            uuid: 'u-prompt',
            source: 'you',
            dispatch_id: 1,
          },
        },
        slot,
      ),
    ).rejects.toThrow('the socket is closed');
    await new Promise((resolve) => setTimeout(resolve, 0));

    expect(lines, 'the prompt row carries its own refusal').toHaveLength(0);
    expect(takeJournal(connection, key), 'and no notice is journaled beside it').toEqual({
      frames: [],
      carry: undefined,
    });
    stop();
  });

  /**
   * **A caller that ignores the promise still gets the loss reported.** The
   * catch inside `dispatch` is what keeps a forgotten rejection off the
   * console; deleting it leaves every other test in this file green while a
   * dead socket goes silent for every fire-and-forget send.
   */
  it('reports a failed crossing for a caller that ignores the promise', async () => {
    const connection = await opened();
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') return Promise.resolve(OPEN);
      if (command === 'client_dispatch') return Promise.reject(new Error('the socket is closed'));
      return Promise.resolve(undefined);
    });
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    void connection.dispatch({ cancel: { key: slot } });
    await vi.waitFor(() =>
      expect(warned, "the loss reaches the reader's log").toHaveBeenCalledWith(
        'forge client: a command could not cross to the shell',
        expect.any(Error),
      ),
    );
    warned.mockRestore();
  });
});

describe('the commands that answer through a reply', () => {
  it('a reply command answers with its body and a no-reply one with the crossing', async () => {
    const connection = await opened();
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') return Promise.resolve(OPEN);
      if (command === 'client_dispatch') return Promise.resolve('the body');
      return Promise.resolve(undefined);
    });
    const answered = connection.dispatch({ spawn_thread: { label: 'x' } });
    expect(answered, 'a command that answers through a reply promises its body').toBeInstanceOf(
      Promise,
    );
    await expect(answered).resolves.toBe('the body');
    expect(invoke).toHaveBeenCalledWith('client_dispatch', {
      command: { spawn_thread: { label: 'x' } },
      reply: true,
    });
    const crossed = connection.dispatch({ cancel: { key: slot } });
    expect(
      crossed,
      'a command whose outcome rides the subscription answers the crossing',
    ).toBeInstanceOf(Promise);
    await expect(crossed).resolves.toBeNull();
    expect(invoke).toHaveBeenCalledWith('client_dispatch', {
      command: { cancel: { key: slot } },
      reply: false,
    });
  });

  /**
   * A thread's delete has no update behind it, so the reply is the only way
   * the page learns it happened - and the server refuses the command outright
   * when it arrives without `reply_to`. The set this test exercises had
   * drifted from the server's and left exactly this command reply-less.
   */
  it('a review thread deletion carries a reply channel', async () => {
    const connection = await opened();
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') return Promise.resolve(OPEN);
      if (command === 'client_dispatch') return Promise.resolve(true);
      return Promise.resolve(undefined);
    });
    const command = {
      delete_review_thread: { project: 'forge', branch: 'b', thread_id: 't1' },
    };
    const answered = connection.dispatch(command);
    expect(answered, 'the delete promises its outcome').toBeInstanceOf(Promise);
    await expect(answered).resolves.toBe(true);
    expect(invoke).toHaveBeenCalledWith('client_dispatch', { command, reply: true });
  });

  /**
   * **Every reply-carrying command, dispatched for real.** The set is shared
   * with the page transport now, and this test is what keeps the desktop path
   * from missing a name: the set drifted once (a thread delete) and the
   * vault's two commands then shipped reply-less on every native client,
   * where the server refuses a reply-less command outright.
   */
  it('every command in the shared set crosses with reply: true', async () => {
    const connection = await opened();
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') return Promise.resolve(OPEN);
      if (command === 'client_dispatch') return Promise.resolve('the body');
      return Promise.resolve(undefined);
    });
    // **The vault's names are asserted literally.** A loop over the very set
    // it checks cannot notice a name missing from it, which is how the
    // desktop path lost these in the first place.
    for (const name of ['biometric_release', 'biometric_rewrite']) {
      expect(ANSWERS_THROUGH_A_REPLY.has(name), `${name} carries a reply`).toBe(true);
    }
    for (const name of ANSWERS_THROUGH_A_REPLY) {
      // The name is this test's data and its payload is irrelevant: the
      // transport decides on the variant alone.
      const command = { [name]: {} } as unknown as Command;
      await connection.dispatch(command);
      expect(invoke).toHaveBeenCalledWith('client_dispatch', { command, reply: true });
    }
  });

  it('a dispatch while closed throws before anything is registered, and the seat is noted', async () => {
    const connection = await opened();
    connection.close();
    const lines: Refusal[] = [];
    const stop = onRefusal((line) => lines.push(line));
    expect(
      () => connection.dispatch({ cancel: { key: slot } }, slot),
      'the throw is the only channel left for a command that never went',
    ).toThrow('the socket is not open');
    expect(lines.length, 'and the loss is drawn in the seat the click was made in').toBe(1);
    stop();
  });

  it('journals a live-only update and a closed dispatch refusal for an evicted seat', async () => {
    const connection = await opened();
    const key = subjectKey({ session: slot });
    openJournal(connection, key);
    const queued = {
      prompt_queued: { key: slot, uuid: 'p1', text: 'words', source: 'you' },
    };
    fire('client://inbound', { kind: 'update', update: queued });
    connection.close();
    expect(() => connection.dispatch({ cancel: { key: slot } }, slot)).toThrow(
      'the socket is not open',
    );

    expect(takeJournal(connection, key)).toEqual({
      frames: [queued, { notice: { severity: 'warning', text: NOT_SENT } }],
      carry: undefined,
    });
  });

  it('journals a closed dispatch refusal only while the seat journal is open', async () => {
    const connection = await opened();
    const key = subjectKey({ session: slot });
    connection.close();
    expect(() => connection.dispatch({ cancel: { key: slot } }, slot)).toThrow(
      'the socket is not open',
    );
    expect(takeJournal(connection, key), 'no journal was open for the seat').toEqual({
      frames: [],
      carry: undefined,
    });

    openJournal(connection, key);
    expect(() => connection.dispatch({ cancel: { key: slot } }, slot)).toThrow(
      'the socket is not open',
    );
    expect(takeJournal(connection, key), 'the open journal takes the refusal notice').toEqual({
      frames: [{ notice: { severity: 'warning', text: NOT_SENT } }],
      carry: undefined,
    });
  });

  it('draws no closed dispatch refusal line for a prompt_under', async () => {
    const connection = await opened();
    const key = subjectKey({ session: slot });
    openJournal(connection, key);
    connection.close();
    const lines: Refusal[] = [];
    const stop = onRefusal((line) => lines.push(line));
    expect(() =>
      connection.dispatch(
        {
          prompt_under: {
            key: slot,
            text: 'the words',
            attachments: [],
            uuid: 'u-prompt',
            source: 'you',
            dispatch_id: 1,
          },
        },
        slot,
      ),
    ).toThrow('the socket is not open');

    expect(lines, 'the prompt row carries its own refusal').toHaveLength(0);
    expect(takeJournal(connection, key), 'and no notice is journaled beside it').toEqual({
      frames: [],
      carry: undefined,
    });
    stop();
  });
});

describe('frames from the bridge', () => {
  it('a frame reaches its stores and every listener as it came', async () => {
    const connection = await opened();
    const seen: ServerMessage[] = [];
    connection.onMessage((message) => seen.push(message));
    connection.subscribe(subject);
    connection.subscribe('home');
    const update = { turn_error: { key: slot } };
    fire('client://inbound', { kind: 'update', update });
    expect(connection.store(subject)?.updates(), 'the seat store holds the frame').toEqual([
      update,
    ]);
    expect(
      connection.store('home')?.updates(),
      'and the home hears a frame its covering rule sends it',
    ).toEqual([update]);
    expect(seen, 'every listener heard the message itself').toHaveLength(1);
    expect(seen[0]?.kind).toBe('update');
    await expect(
      connection.dispatch({ read_call_output: { key: slot, call_id: 'c1' } }),
      'and a command still crosses after a frame',
    ).resolves.toBeNull();
    connection.close();
  });

  /**
   * **The transport owns the `more` ask ledger.** A dropped socket takes every
   * ask answer with it, so the ledger's pending asks go with the link, and an
   * answer landing for a seat with no Chat listener still retires its token
   * before any listener reads the message.
   */
  it('drops the ledger asks a connection had when it leaves open', async () => {
    const connection = await opened();
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const key = subjectKey(subject);
    noteAsk(connection, key);
    noteAsk(connection, key);
    expect(pendingAsksFor(connection, key), 'precondition: two asks pending').toBe(2);

    connection.close();

    expect(pendingAsksFor(connection, key), 'the closed connection kept its pending asks').toBe(0);
  });

  it('retires a seat ask on a page and a more refusal without a chat listener', async () => {
    const connection = await opened();
    const key = subjectKey(subject);

    noteAsk(connection, key);
    fire('client://inbound', { kind: 'page', conversation: slot, turns: [], cursor: null });
    expect(pendingAsksFor(connection, key), 'the page retired the ask').toBe(0);

    noteAsk(connection, key);
    fire('client://inbound', { kind: 'error', what: 'more', why: 'gone', seat: slot });
    expect(pendingAsksFor(connection, key), 'the refusal retired the ask').toBe(0);
  });

  it('a stale answer does not rewind the count on this transport', async () => {
    // **The desktop gate orders with the websocket's rule**, so the mark a
    // subscribe went out at has to reach this gate too: the shell reports
    // each wire ask through `client://ask`, and the answer echoes its id.
    const connection = await opened();
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    connection.subscribe(subject);
    const answer = (seq: number, ask: number): void => {
      fire('client://inbound', {
        kind: 'snapshot',
        subject,
        ask,
        data: { header: { session_id: 'occ', seq } },
      });
    };
    const frame = (seq: number): void => {
      fire('client://inbound', {
        kind: 'update',
        seq,
        span: 1,
        update: {
          chat_appended: {
            key: slot,
            msg: { type: 'user', uuid: `u${seq}`, message: { role: 'user', content: 'x' } },
          },
        },
      });
    };
    fire('client://ask', { seat: slot, ask: 1, kind: 'subscribe' });
    answer(1, 1);
    frame(1);
    frame(2);
    // A second subscribe asks again, and live frames land while the answer is
    // out - the outrun case.
    connection.subscribe(subject);
    fire('client://ask', { seat: slot, ask: 2, kind: 'subscribe' });
    frame(3);
    answer(2, 2);
    invoke.mockClear();
    frame(4);
    expect(
      invoke.mock.calls.filter(([command]) => command === 'client_seat_range'),
      'a stale answer asked for a range every reader holds',
    ).toEqual([]);
    // **A real hole still asks**, so the zero above means the stale answer was
    // judged rather than this transport never asking at all.
    frame(6);
    expect(
      invoke.mock.calls.filter(([command]) => command === 'client_seat_range'),
      'a real hole still asks for its range',
    ).toHaveLength(1);
  });

  /**
   * **A refused seat ask drops its pending mark by its ask id**, and the
   * refusal frame carries the ask id. An answer naming that dropped ask is
   * untracked and ignored on the anchored run.
   */
  it('drops a refused ask mark by its id', async () => {
    const connection = await opened();
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    connection.subscribe(subject);
    // The anchor sets the run at 6; a refresh asks after it (ask 2).
    fire('client://inbound', {
      kind: 'seat_anchors',
      seats: [{ slot, session_id: 'occ', seq: 6 }],
    });
    const events: AskEvent[] = [];
    connection.onAsk((event) => events.push(event));
    const seen: ServerMessage[] = [];
    connection.onMessage((message) => seen.push(message));
    connection.refresh(subject);
    fire('client://ask', { seat: slot, ask: 2, kind: 'subscribe' });
    // The refusal names that ask: its mark drops, and the store is refused.
    fire('client://refused', { key: subjectKey(subject), why: 'no session there', ask: 2 });
    expect(connection.store(subject)?.state()).toEqual({
      kind: 'refused',
      why: 'no session there',
    });
    expect(events).toEqual([
      { seat: slot, ask: 2, kind: 'subscribe', state: 'sent' },
      { seat: slot, ask: 2, kind: 'subscribe', state: 'lost' },
    ]);
    expect(seen.at(-1), 'the refusal frame did not carry its ask id').toEqual({
      kind: 'error',
      what: 'subscribe',
      why: 'no session there',
      seat: slot,
      subject,
      ask: 2,
    });
    // The mark is gone: a snapshot naming that ask is untracked and ignored on
    // the anchored run, so a following frame opens no hole.
    fire('client://inbound', {
      kind: 'snapshot',
      subject,
      ask: 2,
      data: { header: { session_id: 'occ', seq: 1 } },
    });
    invoke.mockClear();
    fire('client://inbound', {
      kind: 'update',
      seq: 2,
      span: 1,
      update: {
        chat_appended: {
          key: slot,
          msg: { type: 'user', uuid: 'u2', message: { role: 'user', content: 'm2' } },
        },
      },
    });
    expect(
      invoke.mock.calls.filter(([command]) => command === 'client_seat_range'),
      'the refused ask mark still judged a later answer',
    ).toEqual([]);
  });

  /**
   * **A shell-origin refusal names no ask.** The shell's own replacement read
   * refused before the page ever asked sends no `ask` key, and a value that
   * is not a number names no ask either: the store is still refused and the
   * error frame still reaches the page, without an `ask` and without an
   * ask-lost event or a gate mark dropped for an ask the page never minted.
   */
  it('refuses a shell-origin or ask-less refusal without touching an ask', async () => {
    const payloads: Record<string, unknown>[] = [
      { key: subjectKey(subject), why: 'no session there' },
      { key: subjectKey(subject), why: 'no session there', ask: null },
      { key: subjectKey(subject), why: 'no session there', ask: 'four' },
    ];
    for (const payload of payloads) {
      const connection = await opened();
      await vi.waitFor(() => expect(connection.status()).toBe('open'));
      const store = connection.subscribe(subject);
      // The gate anchors, then receives a mark for an ask the page tracks.
      fire('client://inbound', {
        kind: 'seat_anchors',
        seats: [{ slot, session_id: 'occ', seq: 6 }],
      });
      const events: AskEvent[] = [];
      connection.onAsk((event) => events.push(event));
      const seen: ServerMessage[] = [];
      connection.onMessage((message) => seen.push(message));
      fire('client://ask', { seat: slot, ask: 4, kind: 'subscribe' });
      const before = events.length;

      fire('client://refused', payload);

      expect(store.state(), 'the refusal did not refuse its store').toEqual({
        kind: 'refused',
        why: 'no session there',
      });
      const frame = seen.at(-1);
      expect(frame, 'the refusal frame did not reach the page').toEqual({
        kind: 'error',
        what: 'subscribe',
        why: 'no session there',
        seat: slot,
        subject,
      });
      expect(frame !== undefined && 'ask' in frame, 'the error frame carried an ask').toBe(false);
      expect(events.slice(before), 'an ask-lost event was emitted').toEqual([]);

      // The ask 4 mark is still in the gate: an answer naming it is tracked,
      // and a lowering answer with no frame moved since the ask restarts the
      // run, which a later frame above the hole reads as a missing stretch.
      invoke.mockClear();
      fire('client://inbound', {
        kind: 'snapshot',
        subject,
        ask: 4,
        data: { header: { session_id: 'occ', seq: 1 } },
      });
      fire('client://inbound', {
        kind: 'update',
        seq: 2,
        span: 1,
        update: {
          chat_appended: {
            key: slot,
            msg: { type: 'user', uuid: 'u2', message: { role: 'user', content: 'm2' } },
          },
        },
      });
      expect(
        invoke.mock.calls.filter(([command]) => command === 'client_seat_range'),
        'the refusal dropped the gate mark for ask 4',
      ).toEqual([['client_seat_range', { slot, epoch: 'occ', from: 1, to: 1 }]]);
      connection.close();
    }
  });

  /**
   * **The shell reports every wire ask through `client://ask` / `client://ask_lost`.**
   * A tracked answer ahead of the held count is adopted and fills the stretch;
   * a lost ask's answer is untracked and leaves the hole open.
   */
  it('drives the gate marks from the shell ask events', async () => {
    const connection = await opened();
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    connection.subscribe(subject);
    const events: AskEvent[] = [];
    connection.onAsk((event) => events.push(event));
    const answer = (seq: number, ask: number): void => {
      fire('client://inbound', {
        kind: 'snapshot',
        subject,
        ask,
        data: { header: { session_id: 'occ', seq } },
      });
    };
    const frame = (seq: number): void => {
      fire('client://inbound', {
        kind: 'update',
        seq,
        span: 1,
        update: {
          chat_appended: {
            key: slot,
            msg: { type: 'user', uuid: `u${seq}`, message: { role: 'user', content: 'x' } },
          },
        },
      });
    };
    const rangeCalls = (): unknown[] =>
      invoke.mock.calls.filter(([command]) => command === 'client_seat_range');

    fire('client://ask', { seat: slot, ask: 1, kind: 'subscribe' });
    answer(1, 1);
    frame(1);
    // A tracked ask whose answer is ahead of the held count fills the stretch.
    fire('client://ask', { seat: slot, ask: 2, kind: 'subscribe' });
    answer(5, 2);
    invoke.mockClear();
    frame(5);
    expect(
      rangeCalls(),
      'a tracked answer ahead of the held count did not fill the stretch',
    ).toEqual([]);

    // The same answer after its ask was marked lost is untracked: the frame
    // above it opens a hole and asks for it.
    fire('client://ask', { seat: slot, ask: 3, kind: 'subscribe' });
    fire('client://ask_lost', { seat: slot, ask: 3, kind: 'subscribe' });
    answer(9, 3);
    frame(9);
    expect(rangeCalls(), 'the lost ask still judged its answer as tracked').toEqual([
      ['client_seat_range', { slot, epoch: 'occ', from: 6, to: 8 }],
    ]);
    expect(events).toEqual([
      { seat: slot, ask: 1, kind: 'subscribe', state: 'sent' },
      { seat: slot, ask: 2, kind: 'subscribe', state: 'sent' },
      { seat: slot, ask: 3, kind: 'subscribe', state: 'sent' },
      { seat: slot, ask: 3, kind: 'subscribe', state: 'lost' },
    ]);
    connection.close();
  });

  /**
   * **Every `seat_range` frame carries the ask id the shell reports through
   * `client://ask`.** The ordering gate's own ask and a caller's direct
   * `seatRange` each mint an ask id, the page hears of each as sent, and a
   * refusal naming a post-anchor ask is active: the gate clears its anchor so
   * the next frame of the new run passes straight through.
   */
  it('judges a seat_range refusal by the ask id the shell reported', async () => {
    const connection = await opened();
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const events: AskEvent[] = [];
    connection.onAsk((event) => events.push(event));
    connection.subscribe(subject);
    const answer = (seq: number, ask: number): void => {
      fire('client://inbound', {
        kind: 'snapshot',
        subject,
        ask,
        data: { header: { session_id: 'occ', seq } },
      });
    };
    const chat = (seq: number): void => {
      fire('client://inbound', {
        kind: 'update',
        seq,
        span: 1,
        update: {
          chat_appended: {
            key: slot,
            msg: { type: 'user', uuid: `u${seq}`, message: { role: 'user', content: `m${seq}` } },
          },
        },
      });
    };
    const rangeCalls = (): unknown[] =>
      invoke.mock.calls.filter(([command]) => command === 'client_seat_range');
    fire('client://ask', { seat: slot, ask: 1, kind: 'subscribe' });
    answer(1, 1);
    chat(1);
    fire('client://inbound', {
      kind: 'seat_anchors',
      seats: [{ slot, session_id: 'occ', seq: 6 }],
    });
    chat(9);
    expect(rangeCalls(), 'precondition: the gate sent one range ask').toHaveLength(1);
    expect(rangeCalls()[0]).toEqual(['client_seat_range', { slot, epoch: 'occ', from: 6, to: 8 }]);
    fire('client://ask', { seat: slot, ask: 2, kind: 'range' });
    expect(connection.seatRange(slot, 'occ', 2, 5)).toBe(true);
    expect(rangeCalls()).toHaveLength(2);
    fire('client://ask', { seat: slot, ask: 3, kind: 'range' });
    // The post-anchor direct ask makes the refusal active: the gate clears
    // its anchor, so the next frame of the new run passes straight through.
    fire('client://inbound', {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed since those numbers were minted",
      seat: slot,
      ask: 3,
    });
    const seen: ServerMessage[] = [];
    connection.onMessage((message) => seen.push(message));
    chat(10);
    expect(
      seen.some((message) => message.kind === 'update'),
      'the refusal was treated as spent and the gate stayed anchored',
    ).toBe(true);
    expect(events).toEqual([
      { seat: slot, ask: 1, kind: 'subscribe', state: 'sent' },
      { seat: slot, ask: 2, kind: 'range', state: 'sent' },
      { seat: slot, ask: 3, kind: 'range', state: 'sent' },
    ]);
  });

  /**
   * **Two asks for one range in flight share one shell invoke.** The gate
   * and the seat store can both ask for the identical stretch; the second
   * request rides the first ask's answer and reports no ask of its own, and
   * the same range goes to the shell again once that answer lands.
   */
  it('coalesces an identical range ask in flight and asks again after its answer', async () => {
    const connection = await opened();
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const events: AskEvent[] = [];
    connection.onAsk((event) => events.push(event));
    const rangeCalls = (): unknown[] =>
      invoke.mock.calls.filter(([command]) => command === 'client_seat_range');

    expect(connection.seatRange(slot, 'occ', 3, 4)).toBe(true);
    expect(
      connection.seatRange(slot, 'occ', 3, 4),
      'the identical range ask in flight was refused',
    ).toBe(true);
    expect(rangeCalls(), 'two identical range asks in flight invoked the shell twice').toEqual([
      ['client_seat_range', { slot, epoch: 'occ', from: 3, to: 4 }],
    ]);
    // The shell reports the ask only once the frame is on the wire; the
    // page hears the single ask the coalesced pair shares.
    fire('client://ask', { seat: slot, ask: 2, kind: 'range' });
    expect(events, 'the coalesced ask was reported as sent').toEqual([
      { seat: slot, ask: 2, kind: 'range', state: 'sent' },
    ]);

    // An answer for a different ask on the seat settles nothing.
    fire('client://inbound', { kind: 'seat_frames', slot, epoch: 'occ', frames: [], ask: 99 });
    expect(connection.seatRange(slot, 'occ', 3, 4)).toBe(true);
    expect(rangeCalls(), 'an answer for another ask cleared the in-flight range').toHaveLength(1);

    // The matching answer settles the ask, so the range goes out again.
    fire('client://inbound', { kind: 'seat_frames', slot, epoch: 'occ', frames: [], ask: 2 });
    expect(connection.seatRange(slot, 'occ', 3, 4)).toBe(true);
    expect(rangeCalls(), 'the range was not asked again after its answer').toHaveLength(2);
  });

  /**
   * **A refused or lost range ask stops coalescing.** A `seat_range` error
   * or an ask reported lost spends the in-flight entry, so a later ask for
   * the same stretch reaches the shell again.
   */
  it('clears a coalesced range ask when the repair is refused or lost', async () => {
    const connection = await opened();
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const rangeCalls = (): unknown[] =>
      invoke.mock.calls.filter(([command]) => command === 'client_seat_range');

    expect(connection.seatRange(slot, 'occ', 3, 4)).toBe(true);
    fire('client://ask', { seat: slot, ask: 2, kind: 'range' });
    fire('client://inbound', {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed since those numbers were minted",
      seat: slot,
      ask: 2,
    });
    expect(rangeCalls()).toHaveLength(1);
    expect(connection.seatRange(slot, 'occ', 3, 4)).toBe(true);
    expect(rangeCalls(), 'the refused range ask was still treated as in flight').toHaveLength(2);

    fire('client://ask', { seat: slot, ask: 3, kind: 'range' });
    fire('client://ask_lost', { seat: slot, ask: 3, kind: 'range' });
    expect(connection.seatRange(slot, 'occ', 3, 4)).toBe(true);
    expect(rangeCalls(), 'a lost range ask was still treated as in flight').toHaveLength(3);
  });

  /**
   * **A socket drop stops coalescing.** The in-flight range ask went with
   * the socket that carried it, so the reconnect may ask the same range
   * again.
   */
  it('clears a coalesced range ask when the connection drops', async () => {
    const state: State = { status: 'open', generation: 1, connection: 1, greeting: null };
    const connection = await opened(state);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const rangeCalls = (): unknown[] =>
      invoke.mock.calls.filter(([command]) => command === 'client_seat_range');

    expect(connection.seatRange(slot, 'occ', 3, 4)).toBe(true);
    fire('client://ask', { seat: slot, ask: 2, kind: 'range' });
    expect(rangeCalls()).toHaveLength(1);

    state.status = 'connecting';
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('connecting'));
    state.status = 'open';
    state.generation = 2;
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));

    expect(connection.seatRange(slot, 'occ', 3, 4)).toBe(true);
    expect(rangeCalls(), 'the drop left the range ask coalescing').toHaveLength(2);
  });

  /**
   * **A desktop socket drop clears the seat's marks and range asks.** The
   * live seat drops its mark queue and range-ask entries on a non-open
   * status, the gate drops its own, and a latched wanted read is served after
   * reconnect rather than staying blocked behind an orphan mark.
   */
  it('clears the seat marks and range asks on a socket drop and serves a latched read after reconnect', async () => {
    const state: State = { status: 'open', generation: 1, connection: 1, greeting: null };
    const connection = await opened(state);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    // A second seat (not watched by the live page) gives the gate's own
    // marks and range-ask entries a subject the live seat does not share.
    const probeSlot: SessionSlot = { org: 'Busytools', project: 'forge', label: 'probe' };
    const probeSubject = { session: probeSlot };
    connection.subscribe(probeSubject);
    const gate = (connection as unknown as { gate: StreamGate }).gate;
    fire('client://inbound', {
      kind: 'snapshot',
      subject: probeSubject,
      ask: 100,
      data: { header: { session_id: 'probe-occ', seq: 5 } },
    });
    fire('client://ask', { seat: probeSlot, ask: 101, kind: 'subscribe' });
    fire('client://ask', { seat: probeSlot, ask: 102, kind: 'range' });
    expect(gate.generation(probeSlot), 'precondition: the gate is at generation 0').toBe(0);

    const view = watchSession(connection, slot, false);
    const stopView = view.subscribe(() => {});
    // The page's seat subscribed; the shell reports the wire ask.
    fire('client://ask', { seat: slot, ask: 2, kind: 'subscribe' });
    fire('client://inbound', {
      kind: 'snapshot',
      subject,
      ask: 2,
      data: { slot, state: { scan_cwd: '/tmp' }, header: { session_id: 'occ', seq: 1 } },
    });
    // A refresh read is in flight (ask 3) with a range ask beside it (ask 4),
    // and a review read latches behind the in-flight one.
    rereadSeat(connection, slot);
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('client_refresh', {
        what: subject,
        review: false,
        instance: SOCKET,
      }),
    );
    fire('client://ask', { seat: slot, ask: 3, kind: 'subscribe' });
    fire('client://ask', { seat: slot, ask: 4, kind: 'range' });
    invoke.mockClear();
    rereadSeat(connection, slot, { review: true });
    expect(
      invoke.mock.calls.filter(([command]) => command === 'client_refresh'),
      'a latched read went out before the answer',
    ).toEqual([]);

    // The socket drops and the shell replaces it with a new socket.
    state.status = 'connecting';
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('connecting'));

    // The gate's own mark and range-ask entry went with the socket: a
    // pre-drop range refusal is spent and a pre-drop mark judges nothing.
    fire('client://inbound', {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed since those numbers were minted",
      seat: probeSlot,
      ask: 102,
    });
    expect(gate.generation(probeSlot), 'the drop left a range ask in the gate').toBe(0);
    fire('client://inbound', {
      kind: 'snapshot',
      subject: probeSubject,
      ask: 101,
      data: { header: { session_id: 'probe-occ', seq: 4 } },
    });
    expect(gate.generation(probeSlot), 'the drop left a subscribe mark in the gate').toBe(0);

    state.status = 'open';
    state.generation = 2;
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('client_relist', {
        what: subject,
        answering: false,
        review: true,
        instance: SOCKET,
      }),
    );

    // A pre-drop range refusal is spent: it resets nothing and buys no read.
    fire('client://inbound', {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed since those numbers were minted",
      seat: slot,
      ask: 4,
    });
    expect(
      invoke.mock.calls.filter(([command]) => command === 'client_refresh'),
      'a pre-drop range refusal bought a read',
    ).toEqual([]);

    // The reconnect's relist ask is reported sent and then lost; the latched
    // review read is still served, not blocked behind the old marks.
    fire('client://ask', { seat: slot, ask: 5, kind: 'subscribe' });
    fire('client://ask_lost', { seat: slot, ask: 5, kind: 'subscribe' });
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('client_refresh', {
        what: subject,
        review: true,
        instance: SOCKET,
      }),
    );
    stopView();
    connection.close();
  });

  /**
   * **A fresh open clears the gate marks and range asks it inherited, and
   * still re-arms the read bound.** An ask event can leak in before the
   * socket opens; moving to open wipes those stale entries, then re-arms a
   * loading subject whose bound expired while connecting.
   */
  it('clears gate marks and range asks on open and still rearms a loading bound', async () => {
    vi.useFakeTimers();
    const state: State = { status: 'connecting', generation: 1, connection: 1, greeting: null };
    const connection = await opened(state, 12, 1_000);
    const store = connection.subscribe(subject);
    const LOADING: Subject = 'extensions';
    const loading = connection.subscribe(LOADING);
    const gate = (connection as unknown as { gate: StreamGate }).gate;
    fire('client://inbound', {
      kind: 'snapshot',
      subject,
      ask: 1,
      data: { header: { session_id: 'occ', seq: 5 } },
    });
    expect(store.state(), 'precondition: the snapshot seeded the store').toEqual({
      kind: 'ready',
    });
    fire('client://ask', { seat: slot, ask: 9, kind: 'subscribe' });
    fire('client://ask', { seat: slot, ask: 10, kind: 'range' });
    expect(gate.generation(slot), 'precondition: the gate is at generation 0').toBe(0);

    // The loading subject's bound expires while connecting: its refresh
    // cannot go, so the timer dies.
    vi.advanceTimersByTime(1_000);
    await vi.waitFor(() =>
      expect(invoke).not.toHaveBeenCalledWith('client_refresh', {
        what: LOADING,
        instance: SOCKET,
      }),
    );

    state.status = 'open';
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));

    // The stale entries are gone: a pre-open range refusal is spent and a
    // pre-open subscribe mark judges nothing.
    fire('client://inbound', {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed since those numbers were minted",
      seat: slot,
      ask: 10,
    });
    expect(gate.generation(slot), 'a pre-open range ask was still active').toBe(0);
    fire('client://inbound', {
      kind: 'snapshot',
      subject,
      ask: 9,
      data: { header: { session_id: 'occ', seq: 4 } },
    });
    expect(gate.generation(slot), 'a pre-open subscribe mark still judged an answer').toBe(0);

    // The open re-armed the still-loading read: its bound asks again now the
    // socket is open.
    vi.advanceTimersByTime(1_000);
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('client_refresh', {
        what: LOADING,
        instance: SOCKET,
      }),
    );
    expect(loading.state(), 'nothing has answered the loading subject').toEqual({
      kind: 'loading',
    });
  });

  /**
   * **Marks the shell reports after a connection notice belong to the socket
   * the notice is about.** On a reconnect the shell emits its connection
   * notice (status `open`) and then its re-ask loop reports the asks it
   * wrote, while the page's state read (`client_state`) is still out: a mark
   * reported in that gap must survive the state move, or its snapshot is
   * judged untracked and the next live frame opens a hole over the stretch
   * it covered. A mark reported before the notice - one the new connection
   * will never answer - is still dropped, and the greeting notice that
   * follows with no state change behind it leaves the fresh marks alone.
   */
  it('keeps a mark reported after the connection notice and drops one from before it', async () => {
    const shell: State = { status: 'open', generation: 1, connection: 1, greeting: null };
    const connection = await opened(shell);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    connection.subscribe(subject);
    const gate = (connection as unknown as { gate: StreamGate }).gate;
    // Anchor the gate at the next number owed 4, so a later answer's seq
    // moves it and the live frame after that proves whether it was taken.
    fire('client://inbound', {
      kind: 'snapshot',
      subject,
      ask: 1,
      data: { header: { session_id: 'occ', seq: 4 } },
    });
    expect(gate.generation(slot), 'precondition: the gate is at generation 0').toBe(0);

    // The socket drops and the page sees it; the gate keeps its anchor.
    shell.status = 'connecting';
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('connecting'));

    // A range ask reported while the socket is down, before the open notice:
    // the new connection will never answer it.
    fire('client://ask', { seat: slot, ask: 2, kind: 'range' });

    // The socket opens: the notice is handled, and the shell's re-ask event
    // lands before the state read resolves.
    shell.status = 'open';
    shell.generation = 2;
    fire('client://connection', undefined);
    fire('client://ask', { seat: slot, ask: 3, kind: 'subscribe' });
    await vi.waitFor(() => expect(connection.status()).toBe('open'));

    // The greeting also emits a connection notice; it changes nothing and
    // must not wipe the fresh mark ask 3.
    const reads = (): number =>
      invoke.mock.calls.filter(([command]) => command === 'client_state').length;
    const beforeGreeting = reads();
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(reads()).toBeGreaterThan(beforeGreeting));
    await new Promise((resolve) => setTimeout(resolve, 0));

    // Ask 3's answer covers frames through 5, so live frame 6 is contiguous
    // with it; an untracked answer would leave the gate at 4 and open a hole
    // over 4..5.
    fire('client://inbound', {
      kind: 'snapshot',
      subject,
      ask: 3,
      data: { header: { session_id: 'occ', seq: 6 } },
    });
    invoke.mockClear();
    fire('client://inbound', {
      kind: 'update',
      seq: 6,
      span: 1,
      update: {
        chat_appended: {
          key: slot,
          msg: { type: 'user', uuid: 'u6', message: { role: 'user', content: 'm6' } },
        },
      },
    });
    expect(
      invoke.mock.calls.filter(([command]) => command === 'client_seat_range'),
      'the fresh mark was wiped and its answer judged untracked',
    ).toEqual([]);

    // The pre-notice range ask's refusal is spent: a refusal naming it does
    // not reset the run.
    fire('client://inbound', {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed since those numbers were minted",
      seat: slot,
      ask: 2,
    });
    expect(gate.generation(slot), 'a pre-notice range ask was still active').toBe(0);
    connection.close();
  });

  /**
   * **The connection-notice fence tells the seat store which marks it dropped.**
   * On a reconnect flap the page stays `connecting` while a brief open lands
   * between two connects: an ask reported around the brief open sits in the
   * seat store's marks at the current generation, and the notice fence clears
   * the gate's marks and `sentAsks` without a status move to clear the store.
   * Left reported, the orphan mark blocks `serveWanted`, so a read latched
   * behind the dropped ask never goes out after reconnect.
   */
  it('reports an ask lost when the connection fence drops it, so a latched read is served after reconnect', async () => {
    const shell: State = { status: 'open', generation: 1, connection: 1, greeting: null };
    const connection = await opened(shell);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const view = watchSession(connection, slot, false);
    const stopView = view.subscribe(() => {});
    const events: AskEvent[] = [];
    connection.onAsk((event) => events.push(event));
    // The page's seat subscribed; the shell reports the wire ask and seeds it.
    fire('client://ask', { seat: slot, ask: 1, kind: 'subscribe' });
    fire('client://inbound', {
      kind: 'snapshot',
      subject,
      ask: 1,
      data: { slot, state: { scan_cwd: '/tmp' }, header: { session_id: 'occ', seq: 1 } },
    });
    await vi.waitFor(() => expect(connection.store(subject)?.state()).toEqual({ kind: 'ready' }));

    // A review refresh is in flight and a second read latches behind it.
    rereadSeat(connection, slot);
    fire('client://ask', { seat: slot, ask: 2, kind: 'subscribe' });
    rereadSeat(connection, slot, { review: true });
    invoke.mockClear();

    // The socket drops; the page moves to connecting and keeps the latched want.
    shell.status = 'connecting';
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('connecting'));

    // A brief open between two connects: the shell reports an ask on it while
    // the page stays connecting, then the next notice replaces the socket
    // before the state read ever sees open.
    fire('client://ask', { seat: slot, ask: 3, kind: 'subscribe' });
    fire('client://connection', undefined);
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(events, 'the fence did not tell the seat store the ask it dropped').toContainEqual({
      seat: slot,
      ask: 3,
      kind: 'subscribe',
      state: 'lost',
    });

    // Reconnect: the relist ask is reported and lost; the latched review read
    // is served rather than blocked behind the leaked mark.
    shell.status = 'open';
    shell.generation = 2;
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('client_relist', {
        what: subject,
        answering: false,
        review: true,
        instance: SOCKET,
      }),
    );
    fire('client://ask', { seat: slot, ask: 4, kind: 'subscribe' });
    fire('client://ask_lost', { seat: slot, ask: 4, kind: 'subscribe' });
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('client_refresh', {
        what: subject,
        review: true,
        instance: SOCKET,
      }),
    );
    stopView();
    connection.close();
  });

  /**
   * **A mark reported after the notice keeps its mark.** The fence clears what
   * was reported before the notice; an ask reported after it belongs to the
   * arriving socket, so its mark survives the notice's state read and its
   * snapshot is adopted.
   */
  it('keeps a post-notice fresh ask and adopts its snapshot', async () => {
    const shell: State = { status: 'open', generation: 1, connection: 1, greeting: null };
    const connection = await opened(shell);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const view = watchSession(connection, slot, false);
    const stopView = view.subscribe(() => {});
    const events: AskEvent[] = [];
    connection.onAsk((event) => events.push(event));
    fire('client://ask', { seat: slot, ask: 1, kind: 'subscribe' });
    fire('client://inbound', {
      kind: 'snapshot',
      subject,
      ask: 1,
      data: { slot, state: { scan_cwd: '/tmp' }, header: { session_id: 'occ', seq: 1 } },
    });
    await vi.waitFor(() => expect(connection.store(subject)?.state()).toEqual({ kind: 'ready' }));

    // The page is connecting; a pre-notice ask is reported and dropped at the
    // notice, and a fresh ask reported after it belongs to the next socket.
    shell.status = 'connecting';
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('connecting'));
    fire('client://ask', { seat: slot, ask: 2, kind: 'subscribe' });
    fire('client://connection', undefined);
    fire('client://ask', { seat: slot, ask: 3, kind: 'subscribe' });
    await new Promise((resolve) => setTimeout(resolve, 0));

    // The fresh ask's answer is tracked and adopted; the dropped one was told lost.
    fire('client://inbound', {
      kind: 'snapshot',
      subject,
      ask: 3,
      data: { slot, state: { scan_cwd: '/tmp' }, header: { session_id: 'occ', seq: 2 } },
    });
    await vi.waitFor(() =>
      expect(connection.store(subject)?.snapshot()).toMatchObject({
        header: { session_id: 'occ', seq: 2 },
      }),
    );
    expect(events.filter((event) => event.ask === 2 && event.state === 'lost')).toHaveLength(1);
    expect(events.filter((event) => event.ask === 3 && event.state === 'lost')).toEqual([]);
    stopView();
    connection.close();
  });

  /**
   * **A notice clears the gate synchronously while the page is connecting,
   * even when the state read confirms nothing changed.** The state-move fence
   * drops earlier marks only when the read confirms a socket change; on a
   * connecting notice whose read reports no change, the synchronous notice
   * clear is the only one. A range ask reported before the notice must
   * already be gone, or its refusal would reset the run, while a range ask
   * reported after the notice stands.
   */
  it('clears pre-notice marks synchronously when a connecting notice reports no change', async () => {
    const shell: State = { status: 'open', generation: 1, connection: 1, greeting: null };
    const connection = await opened(shell);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    connection.subscribe(subject);
    const gate = (connection as unknown as { gate: StreamGate }).gate;
    fire('client://inbound', {
      kind: 'snapshot',
      subject,
      ask: 1,
      data: { header: { session_id: 'occ', seq: 4 } },
    });
    expect(gate.generation(slot), 'precondition: the gate is at generation 0').toBe(0);

    // The socket drops and the page moves to connecting.
    shell.status = 'connecting';
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('connecting'));

    // A range ask reported while connecting, before the next notice. The
    // state read below reports no change, so only the notice's synchronous
    // clear can drop it.
    fire('client://ask', { seat: slot, ask: 2, kind: 'range' });

    const reads = (): number =>
      invoke.mock.calls.filter(([command]) => command === 'client_state').length;
    const beforeNotice = reads();
    fire('client://connection', undefined);
    // Before the state read settles, the pre-notice entry must be gone: an
    // active entry would let this refusal reset the run.
    fire('client://inbound', {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed since those numbers were minted",
      seat: slot,
      ask: 2,
    });
    expect(gate.generation(slot), 'a pre-notice range ask survived the notice clear').toBe(0);

    // A range ask reported after the notice belongs to the arriving socket
    // and survives the unchanged read.
    fire('client://ask', { seat: slot, ask: 3, kind: 'range' });
    await vi.waitFor(() => expect(reads()).toBeGreaterThan(beforeNotice));
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(connection.status(), 'the unchanged read moved the page').toBe('connecting');
    fire('client://inbound', {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed since those numbers were minted",
      seat: slot,
      ask: 3,
    });
    expect(gate.generation(slot), 'the post-notice range ask did not survive').toBe(1);
    connection.close();
  });

  /**
   * **A failed connecting state read does not skip the synchronous notice
   * clear.** The notice still drops the pre-notice marks before its read
   * rejects, so a later refusal for one is spent, while a mark reported after
   * the notice survives the failed read.
   */
  it('clears pre-notice marks synchronously when the connecting state read rejects', async () => {
    const shell: State = { status: 'open', generation: 1, connection: 1, greeting: null };
    const connection = await opened(shell);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    connection.subscribe(subject);
    const gate = (connection as unknown as { gate: StreamGate }).gate;
    fire('client://inbound', {
      kind: 'snapshot',
      subject,
      ask: 1,
      data: { header: { session_id: 'occ', seq: 4 } },
    });
    expect(gate.generation(slot), 'precondition: the gate is at generation 0').toBe(0);

    shell.status = 'connecting';
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('connecting'));

    fire('client://ask', { seat: slot, ask: 2, kind: 'range' });
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      invoke.mockImplementation((command: string) => {
        if (command === 'client_state') return Promise.reject(new Error('no state'));
        return Promise.resolve(undefined);
      });
      fire('client://connection', undefined);
      fire('client://inbound', {
        kind: 'error',
        what: 'seat_range',
        why: "the seat's occupant has changed since those numbers were minted",
        seat: slot,
        ask: 2,
      });
      expect(gate.generation(slot), 'a pre-notice range ask survived the notice clear').toBe(0);

      fire('client://ask', { seat: slot, ask: 3, kind: 'range' });
      await vi.waitFor(() =>
        expect(warned, 'the failed read was not reported').toHaveBeenCalledWith(
          'forge client: a connection state read failed',
          expect.any(Error),
        ),
      );
      expect(connection.status(), 'a failed read moved the page').toBe('connecting');
      fire('client://inbound', {
        kind: 'error',
        what: 'seat_range',
        why: "the seat's occupant has changed since those numbers were minted",
        seat: slot,
        ask: 3,
      });
      expect(gate.generation(slot), 'the post-notice range ask did not survive').toBe(1);
    } finally {
      warned.mockRestore();
    }
    connection.close();
  });

  /**
   * **A dropped ask is reported lost once.** The fence reports its own drop and
   * the shell may report the same ask again through `ask_lost`; a second lost
   * event would reach the seat store's lost handler twice.
   */
  it('does not report a fenced ask lost twice', async () => {
    const shell: State = { status: 'open', generation: 1, connection: 1, greeting: null };
    const connection = await opened(shell);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const events: AskEvent[] = [];
    connection.onAsk((event) => events.push(event));

    // A pre-notice ask dropped by the state read's epoch fence, then reported
    // lost by the shell after.
    fire('client://ask', { seat: slot, ask: 1, kind: 'subscribe' });
    shell.status = 'connecting';
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('connecting'));
    fire('client://ask_lost', { seat: slot, ask: 1, kind: 'subscribe' });
    expect(events.filter((event) => event.ask === 1 && event.state === 'lost')).toHaveLength(1);

    // A pre-notice ask dropped synchronously by the next notice while still
    // connecting, then reported lost by the shell after.
    fire('client://ask', { seat: slot, ask: 2, kind: 'subscribe' });
    fire('client://connection', undefined);
    fire('client://ask_lost', { seat: slot, ask: 2, kind: 'subscribe' });
    expect(events.filter((event) => event.ask === 2 && event.state === 'lost')).toHaveLength(1);
    connection.close();
  });

  /**
   * **A refused ask is reported lost after the refusal lands.** A seat with
   * a review read latched behind the in-flight ask keys off the refused
   * store in its error arm; if the ask_lost event lands first, the lost
   * handler serves that want as a fresh read into the refused seat - one
   * extra refused round trip per refusal. The refusal frame reaches the page
   * first, so the want is cleared rather than served.
   */
  it('applies a refusal before reporting its ask lost, so a latched want is not served', async () => {
    const connection = await opened();
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const view = watchSession(connection, slot, false);
    const stopView = view.subscribe(() => {});
    const events: AskEvent[] = [];
    connection.onAsk((event) => events.push(event));
    fire('client://ask', { seat: slot, ask: 2, kind: 'subscribe' });
    fire('client://inbound', {
      kind: 'snapshot',
      subject,
      ask: 2,
      data: { slot, state: { scan_cwd: '/tmp' }, header: { session_id: 'occ', seq: 1 } },
    });
    await vi.waitFor(() => expect(connection.store(subject)?.state()).toEqual({ kind: 'ready' }));

    // A refresh is in flight (ask 3), and a review read latches behind it.
    rereadSeat(connection, slot);
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('client_refresh', {
        what: subject,
        review: false,
        instance: SOCKET,
      }),
    );
    fire('client://ask', { seat: slot, ask: 3, kind: 'subscribe' });
    rereadSeat(connection, slot, { review: true });
    invoke.mockClear();

    // The server refuses ask 3: the store is refused before the loss is
    // reported, so the latched want is cleared rather than served.
    fire('client://refused', { key: subjectKey(subject), why: 'no session there', ask: 3 });
    expect(connection.store(subject)?.state(), 'the refusal did not land').toEqual({
      kind: 'refused',
      why: 'no session there',
    });
    await Promise.resolve();
    expect(
      invoke.mock.calls.filter(([command]) => command === 'client_refresh'),
      'a latched want was served into the refused seat',
    ).toEqual([]);
    expect(events.at(-1)).toEqual({ seat: slot, ask: 3, kind: 'subscribe', state: 'lost' });

    // A released ask is still reported lost without refusing its seat.
    const otherSlot: SessionSlot = { org: 'Busytools', project: 'forge', label: 'other' };
    const other: Subject = { session: otherSlot };
    const otherStore = connection.subscribe(other);
    fire('client://ask', { seat: otherSlot, ask: 4, kind: 'subscribe' });
    fire('client://inbound', {
      kind: 'snapshot',
      subject: other,
      ask: 4,
      data: { header: { session_id: 'other-occ', seq: 1 } },
    });
    await vi.waitFor(() => expect(otherStore.state()).toEqual({ kind: 'ready' }));
    connection.refresh(other);
    fire('client://ask', { seat: otherSlot, ask: 5, kind: 'subscribe' });
    fire('client://ask_lost', { seat: otherSlot, ask: 4, kind: 'subscribe' });
    expect(otherStore.state(), 'a released ask refused its seat').toEqual({ kind: 'ready' });
    expect(events.at(-1)).toEqual({ seat: otherSlot, ask: 4, kind: 'subscribe', state: 'lost' });

    stopView();
    connection.close();
  });

  describe('the parked stream resumed with anchors', () => {
    const answer = (seq: number, ask: number): void => {
      fire('client://inbound', {
        kind: 'snapshot',
        subject,
        ask,
        data: { header: { session_id: 'occ', seq } },
      });
    };
    const chat = (seq: number): void => {
      fire('client://inbound', {
        kind: 'update',
        seq,
        span: 1,
        update: {
          chat_appended: {
            key: slot,
            msg: { type: 'user', uuid: `u${seq}`, message: { role: 'user', content: `m${seq}` } },
          },
        },
      });
    };
    const rangeCalls = (): unknown[] =>
      invoke.mock.calls.filter(([command]) => command === 'client_seat_range');

    it('a parked stream resumed with anchors sends no seat_range ask', async () => {
      const connection = await opened();
      await vi.waitFor(() => expect(connection.status()).toBe('open'));
      connection.subscribe(subject);
      fire('client://ask', { seat: slot, ask: 1, kind: 'subscribe' });
      answer(1, 1);
      chat(1);
      invoke.mockClear();
      // a parked non-chat update crosses sequence-free (the shell stripped seq)
      fire('client://inbound', {
        kind: 'update',
        update: { context_usage_snapshot: { percentage: 0.5, key: slot } },
      });
      fire('client://inbound', {
        kind: 'seat_anchors',
        seats: [{ slot, session_id: 'occ', seq: 6 }],
      });
      chat(6);
      expect(rangeCalls(), 'anchors leave nothing to ask').toEqual([]);
      const tail = connection.store(subject)?.updates() ?? [];
      const delivered = tail.map((update) => {
        const [name, payload] = variantOf(update);
        if (name !== 'chat_appended') return name;
        const msg = payload['msg'] as { uuid?: string } | undefined;
        return `chat ${msg?.uuid ?? ''}`;
      });
      expect(
        delivered,
        'the parked update must arrive between the two chat frames, before the anchored one',
      ).toEqual(['chat u1', 'context_usage_snapshot', 'chat u6']);
    });

    it('without the anchor the parked jump asks for the missing stretch', async () => {
      const connection = await opened();
      await vi.waitFor(() => expect(connection.status()).toBe('open'));
      connection.subscribe(subject);
      fire('client://ask', { seat: slot, ask: 1, kind: 'subscribe' });
      answer(1, 1);
      chat(1);
      invoke.mockClear();
      chat(6);
      expect(rangeCalls()).toEqual([['client_seat_range', { slot, epoch: 'occ', from: 2, to: 5 }]]);
    });
  });

  it('a snapshot seeds its store, and a refusal lands in it and reaches the page', async () => {
    const connection = await opened();
    const store = connection.subscribe(subject);
    const seen: unknown[] = [];
    connection.onMessage((message) => seen.push(message));
    fire('client://inbound', { kind: 'snapshot', subject, ask: 1, data: { header: {} } });
    expect(store.snapshot()).toEqual({ header: {} });
    expect(store.state()).toEqual({ kind: 'ready' });
    fire('client://refused', { key: subjectKey(subject), why: 'no session there' });
    expect(store.state(), 'a refused subscribe is an answer with its own words').toEqual({
      kind: 'refused',
      why: 'no session there',
    });
    // **The page is told as a frame**, which is what a subject store reads its
    // refused state on; without it a board stays "reading..." forever. The
    // frame names the subject it belongs to, so only that subject's readers
    // act on it.
    expect(seen.at(-1), 'the refusal did not reach the page listeners').toEqual({
      kind: 'error',
      what: 'subscribe',
      why: 'no session there',
      seat: slot,
      subject,
    });
  });

  /**
   * **A stale shell answer naming another occupant merges nothing.** The
   * shell folds a record only when the answer's header names the same
   * occupant, and the page's store holds the same line: the four read-only
   * slices of another occupant are not merged over this record, and the
   * record stays exactly as it was.
   */
  it('does not merge read-only slices from a stale answer naming another occupant', async () => {
    const connection = await opened();
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const store = connection.subscribe(subject);
    const held = {
      header: { session_id: 'occ', seq: 4 },
      conversation: { turns: [{ key: 'current' }], cursor: null },
      branch: 'feat/current',
      diff: { files: [{ path: 'current.ts' }] },
      reviews: [],
      tree_reviews: { threads: { outcome: 'read', value: [] } },
      resume_sessions: null,
    };
    fire('client://inbound', { kind: 'snapshot', subject, ask: 1, version: 7, data: held });
    fire('client://inbound', {
      kind: 'snapshot',
      subject,
      ask: 99,
      version: 1,
      provenance: { kind: 'catch_up', fresh: false },
      data: {
        header: { session_id: 'other', seq: 1 },
        conversation: { turns: [{ key: 'older' }], cursor: null },
        branch: 'feat/other',
        diff: { files: [{ path: 'other.ts' }] },
        reviews: [{ id: 'other-review' }],
        tree_reviews: { threads: { outcome: 'read', value: ['other-tree'] } },
        resume_sessions: [{ session_id: 'another' }],
      },
    });
    expect(store.snapshot(), 'another occupant slices were merged into the record').toEqual(held);
    connection.close();
  });

  /**
   * **A stale shell answer does not replace the record or disarm its bound.**
   * The shell forwards its own over-bound catch-up or replacement read with
   * `provenance.fresh === false` when the frames have outrun it. The record
   * the page holds is newer than that answer, so only the four read-only
   * slices - which no frame carries - are merged into the held snapshot; the
   * record, the update tail, held patches, state, version and the read bound
   * stay. The store's snapshot is what `session/live.ts`'s `absorbReadOnly`
   * reads, so the merge is how live sees the newer slices without the older
   * record.
   */
  it('keeps the held record on a stale shell snapshot and merges only the read-only slices', async () => {
    vi.useFakeTimers();
    const connection = await opened(OPEN, 12, 1_000);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const store = connection.subscribe(subject);
    const S = {
      header: { session_id: 'occ', seq: 4, turn_in_flight: true },
      conversation: { turns: [{ key: 'current' }], cursor: null },
      branch: 'feat/current',
      diff: { files: [{ path: 'current.ts' }] },
      reviews: [],
      tree_reviews: { threads: { outcome: 'read', value: [] } },
      resume_sessions: null,
    };
    fire('client://inbound', { kind: 'snapshot', subject, ask: 1, version: 7, data: S });
    expect(store.state()).toEqual({ kind: 'ready' });
    expect(store.version()).toBe(7);

    // An update tail U and an unplaced patch P held with the store.
    const update = { turn_error: { key: slot } };
    const P = { composer: { machine: 'compacting', bind: 'hold', mode: 'toggle' } };
    fire('client://inbound', { kind: 'update', update });
    store.unplaced(P);
    // A refresh arms the bound again while the store already holds its record.
    expect(connection.refresh(subject)).toBe(true);
    const timersBefore = vi.getTimerCount();

    const stale = {
      header: { session_id: 'occ', seq: 1, turn_in_flight: false },
      conversation: { turns: [{ key: 'older' }], cursor: null },
      branch: 'feat/older',
      diff: { files: [{ path: 'newer.ts' }] },
      reviews: [{ id: 'newer-review' }],
      tree_reviews: { threads: { outcome: 'read', value: ['newer-tree'] } },
      resume_sessions: [{ session_id: 'another' }],
    };
    fire('client://inbound', {
      kind: 'snapshot',
      subject,
      ask: 99,
      version: 3,
      provenance: { kind: 'catch_up', fresh: false },
      data: stale,
    });

    expect(store.snapshot(), 'the stale answer replaced the held record').toEqual({
      ...S,
      diff: stale.diff,
      reviews: stale.reviews,
      tree_reviews: stale.tree_reviews,
      resume_sessions: stale.resume_sessions,
    });
    expect(store.updates(), 'the update tail was cleared').toEqual([update]);
    expect(store.unexpected(), 'the held patch was dropped').toEqual([P]);
    expect(store.version(), 'the stale answer moved the version').toBe(7);
    expect(store.state(), 'the store state moved').toEqual({ kind: 'ready' });
    expect(vi.getTimerCount(), 'the stale answer disarmed the read bound').toBe(timersBefore);

    // A fresh shell answer still seeds the store whole and clears the bound.
    const FRESH = {
      header: { session_id: 'occ', seq: 9 },
      conversation: { turns: [{ key: 'fresh' }], cursor: null },
      branch: 'feat/fresh',
      diff: [],
      reviews: [],
      tree_reviews: { threads: { outcome: 'read', value: [] } },
      resume_sessions: [],
    };
    fire('client://inbound', {
      kind: 'snapshot',
      subject,
      ask: 100,
      version: 9,
      provenance: { kind: 'catch_up', fresh: true },
      data: FRESH,
    });
    expect(store.snapshot()).toEqual(FRESH);
    expect(store.updates()).toEqual([]);
    expect(store.unexpected()).toEqual([]);
    expect(store.version()).toBe(9);
    expect(vi.getTimerCount(), 'the fresh answer did not clear the bound').toBe(timersBefore - 1);

    // A wire answer with no provenance seeds whole the same way.
    const nextUpdate = { turn_error: { key: slot } };
    fire('client://inbound', { kind: 'update', update: nextUpdate });
    store.unplaced(P);
    const WIRE = {
      header: { session_id: 'occ', seq: 11 },
      conversation: { turns: [{ key: 'wire' }], cursor: null },
      branch: 'feat/wire',
      diff: [],
      reviews: [],
      tree_reviews: { threads: { outcome: 'read', value: [] } },
      resume_sessions: [],
    };
    fire('client://inbound', {
      kind: 'snapshot',
      subject,
      ask: 101,
      version: 11,
      data: WIRE,
    });
    expect(store.snapshot(), 'an answer without provenance did not seed whole').toEqual(WIRE);
    expect(store.updates()).toEqual([]);
    expect(store.unexpected()).toEqual([]);
    expect(store.version()).toBe(11);
  });

  /**
   * **A page-origin answer the shell judged stale takes the stale path.** The
   * shell forwards its page ask's answer with `provenance: { kind: 'page',
   * fresh: false }` when the frames have outrun it: the held record, its
   * update tail, unplaced patches, version and read bound stay, and the four
   * read-only slices of the same occupant merge in. A page answer judged
   * fresh still seeds the store whole.
   */
  it('keeps the held record on a stale page-provenance snapshot and seeds on a fresh one', async () => {
    vi.useFakeTimers();
    const connection = await opened(OPEN, 12, 1_000);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const store = connection.subscribe(subject);
    const held = {
      header: { session_id: 'occ', seq: 4, turn_in_flight: true },
      conversation: { turns: [{ key: 'current' }], cursor: null },
      branch: 'feat/current',
      diff: { files: [{ path: 'current.ts' }] },
      reviews: [],
      tree_reviews: { threads: { outcome: 'read', value: [] } },
      resume_sessions: null,
    };
    fire('client://inbound', { kind: 'snapshot', subject, ask: 1, version: 7, data: held });
    const update = { turn_error: { key: slot } };
    const patch = { composer: { machine: 'compacting', bind: 'hold', mode: 'toggle' } };
    fire('client://inbound', { kind: 'update', update });
    store.unplaced(patch);
    expect(connection.refresh(subject)).toBe(true);
    const timersBefore = vi.getTimerCount();

    const stale = {
      header: { session_id: 'occ', seq: 1, turn_in_flight: false },
      conversation: { turns: [{ key: 'older' }], cursor: null },
      branch: 'feat/older',
      diff: { files: [{ path: 'newer.ts' }] },
      reviews: [{ id: 'newer-review' }],
      tree_reviews: { threads: { outcome: 'read', value: ['newer-tree'] } },
      resume_sessions: [{ session_id: 'another' }],
    };
    fire('client://inbound', {
      kind: 'snapshot',
      subject,
      ask: 42,
      version: 3,
      provenance: { kind: 'page', fresh: false },
      data: stale,
    });
    expect(store.snapshot(), 'the stale page answer replaced the held record').toEqual({
      ...held,
      diff: stale.diff,
      reviews: stale.reviews,
      tree_reviews: stale.tree_reviews,
      resume_sessions: stale.resume_sessions,
    });
    expect(store.updates(), 'the update tail was cleared').toEqual([update]);
    expect(store.unexpected(), 'the held patch was dropped').toEqual([patch]);
    expect(store.version(), 'the stale answer moved the version').toBe(7);
    expect(store.state()).toEqual({ kind: 'ready' });
    expect(vi.getTimerCount(), 'the stale page answer disarmed the bound').toBe(timersBefore);

    const fresh = {
      header: { session_id: 'occ', seq: 9 },
      conversation: { turns: [{ key: 'fresh' }], cursor: null },
      branch: 'feat/fresh',
      diff: [],
      reviews: [],
      tree_reviews: { threads: { outcome: 'read', value: [] } },
      resume_sessions: [],
    };
    fire('client://inbound', {
      kind: 'snapshot',
      subject,
      ask: 43,
      version: 9,
      provenance: { kind: 'page', fresh: true },
      data: fresh,
    });
    expect(store.snapshot(), 'the fresh page answer did not seed the store').toEqual(fresh);
    expect(store.updates()).toEqual([]);
    expect(store.unexpected()).toEqual([]);
    expect(store.version()).toBe(9);
    expect(store.state()).toEqual({ kind: 'ready' });
    expect(vi.getTimerCount(), 'the fresh page answer did not clear the bound').toBe(
      timersBefore - 1,
    );
  });

  /**
   * **A stale shell answer leaves a loading store loading**, so its read
   * bound still asks again: the fresh answer comes from that read or the next
   * reply, never from the stale record.
   */
  it('leaves a loading store untouched on a stale shell snapshot and keeps its bound armed', async () => {
    vi.useFakeTimers();
    const connection = await opened(OPEN, 12, 1_000);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const store = connection.subscribe(subject);
    const timersBefore = vi.getTimerCount();
    fire('client://inbound', {
      kind: 'snapshot',
      subject,
      ask: 99,
      version: 3,
      provenance: { kind: 'replacement', fresh: false },
      data: {
        header: { session_id: 'occ', seq: 1 },
        conversation: { turns: [{ key: 'older' }], cursor: null },
        diff: { files: [] },
        reviews: [],
        tree_reviews: { threads: { outcome: 'read', value: [] } },
        resume_sessions: [],
      },
    });
    expect(store.state(), 'a stale answer answered a loading store').toEqual({ kind: 'loading' });
    expect(store.snapshot(), 'a stale answer seeded a loading store').toBeNull();
    expect(vi.getTimerCount(), 'the stale answer disarmed the loading bound').toBe(timersBefore);

    vi.advanceTimersByTime(1_000);
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('client_refresh', { what: subject, instance: SOCKET }),
    );
  });

  /**
   * **A patch the shell forwards lands in its store.** The shell's socket
   * applies nothing; it hands the page every frame it reads, patch frames
   * included, and this page is where a patch is placed. Without this path the
   * desktop and Android clients drew their first read and then stopped: every
   * fold after it was dropped in silence (#3102 review).
   */
  it('applies a patch the shell forwards, against the version its snapshot carried', async () => {
    const connection = await opened();
    const store = connection.subscribe('extensions');
    fire('client://inbound', {
      kind: 'snapshot',
      subject: 'extensions',
      ask: 1,
      version: 1,
      data: { lsp: [], update_run: null },
    });
    expect(store.version(), 'the snapshot took its version').toBe(1);
    invoke.mockClear();
    fire('client://inbound', {
      kind: 'patch',
      subject: 'extensions',
      version: 2,
      data: { lsp: [{ name: 'ts' }] },
    });
    expect(store.snapshot()).toEqual({ lsp: [{ name: 'ts' }], update_run: null });
    expect(store.version()).toBe(2);
    expect(
      invoke.mock.calls.filter(([command]) => command === 'client_refresh'),
      'a patch asked for a whole read',
    ).toEqual([]);
  });

  /**
   * **A version gap earns exactly one whole read, and the patches ride it.**
   * The gap keeps the record on screen and holds the patches it could not
   * place; a second gap while that read is in flight is the same fault, so it
   * asks nothing more - a stream of frames can never become a poll.
   */
  it('asks exactly one whole read when a patch skips its version', async () => {
    const connection = await opened();
    const store = connection.subscribe('extensions');
    fire('client://inbound', {
      kind: 'snapshot',
      subject: 'extensions',
      ask: 1,
      version: 1,
      data: { lsp: [], update_run: null },
    });
    invoke.mockClear();
    fire('client://inbound', {
      kind: 'patch',
      subject: 'extensions',
      version: 3,
      data: { lsp: [{ name: 'ts' }] },
    });
    fire('client://inbound', {
      kind: 'patch',
      subject: 'extensions',
      version: 4,
      data: { lsp: [{ name: 'go' }] },
    });
    expect(store.state(), 'the gap is not drawn').toMatchObject({ kind: 'resyncing' });
    expect(store.unexpected(), 'the patches were dropped').toHaveLength(2);
    expect(
      invoke.mock.calls.filter(([command]) => command === 'client_refresh'),
      'one whole read per gap',
    ).toEqual([['client_refresh', { what: 'extensions', instance: SOCKET }]]);
  });

  /**
   * **A patch that lands before its subscribe's answer is not a lost read.**
   * The snapshot is already on its way and is at least as new as the patch,
   * so the patch is held with the store, the page withholds it, and the
   * answer seeds the store.
   * Asking for a whole read here sent a subject's first answer and a second
   * whole encode back to back - row f6ec21b7's 2026-12-10 06:21:39Z board
   * pair (11:51:39 IST), two board snapshots 79 ms apart on one live
   * connection.
   */
  it('holds a patch that lands before its first snapshot, without a second read', async () => {
    const connection = await opened();
    const store = connection.subscribe(BOARD);
    invoke.mockClear();
    fire('client://inbound', {
      kind: 'patch',
      subject: BOARD,
      version: 1,
      data: { projects: [] },
    });
    expect(store.unexpected(), 'the unplaced patch was dropped').toHaveLength(1);
    expect(
      invoke.mock.calls.filter(([command]) => command === 'client_refresh'),
      'a read already in flight was asked for again',
    ).toEqual([]);

    // The subscribe's own answer seeds the store and spends the held patch.
    fire('client://inbound', {
      kind: 'snapshot',
      subject: BOARD,
      ask: 1,
      version: 2,
      data: { projects: [] },
    });
    expect(store.state().kind).toBe('ready');
    expect(store.unexpected(), 'the answer did not spend the held patch').toEqual([]);
    expect(
      invoke.mock.calls.filter(([command]) => command === 'client_refresh'),
      'the answer bought a whole read',
    ).toEqual([]);
  });

  /**
   * **A seat's patch before its first answer is held the same way.** A seat
   * patch carries no version, so the store's loading state is what says the
   * answer is on its way; the answer - the server's record or the shell's
   * catch-up - spends the held patch, and no read is asked for beside it.
   */
  it('holds a seat patch that lands before its first snapshot, without a second read', async () => {
    const connection = await opened();
    const store = connection.subscribe(subject);
    invoke.mockClear();
    fire('client://inbound', {
      kind: 'patch',
      subject,
      data: { composer: { machine: 'compacting', bind: 'hold', mode: 'toggle' } },
    });
    expect(store.unexpected(), 'the unplaced seat patch was dropped').toHaveLength(1);
    expect(
      invoke.mock.calls.filter(([command]) => command === 'client_refresh'),
      'a seat read already in flight was asked for again',
    ).toEqual([]);

    fire('client://inbound', { kind: 'snapshot', subject, ask: 1, data: { header: {} } });
    expect(store.state().kind).toBe('ready');
    expect(store.unexpected(), 'the answer did not spend the held seat patch').toEqual([]);
    expect(
      invoke.mock.calls.filter(([command]) => command === 'client_refresh'),
      'the answer bought a whole seat read',
    ).toEqual([]);
  });

  /**
   * **A refused subject's gap ends with it.** Left behind, the resync entry
   * says a whole read is still in flight for a subject that will never
   * answer, and the next real gap's ask is swallowed for the connection's
   * life.
   */
  it('clears the gap when the subject is refused, so a later gap asks again', async () => {
    const connection = await opened();
    const store = connection.subscribe('extensions');
    fire('client://inbound', {
      kind: 'snapshot',
      subject: 'extensions',
      ask: 1,
      version: 1,
      data: { lsp: [], update_run: null },
    });
    // One gap: one whole read.
    fire('client://inbound', {
      kind: 'patch',
      subject: 'extensions',
      version: 3,
      data: { lsp: [] },
    });
    // The read the gap asked for is refused.
    fire('client://refused', { key: 'extensions', why: 'this forge holds no extensions' });
    expect(store.state()).toMatchObject({ kind: 'refused' });

    // A later gap on a fresh subscribe asks again, rather than riding an ask
    // whose subject is gone.
    invoke.mockClear();
    fire('client://inbound', {
      kind: 'snapshot',
      subject: 'extensions',
      ask: 1,
      version: 1,
      data: { lsp: [], update_run: null },
    });
    fire('client://inbound', {
      kind: 'patch',
      subject: 'extensions',
      version: 5,
      data: { lsp: [] },
    });
    expect(
      invoke.mock.calls.filter(([command]) => command === 'client_refresh'),
      'the second gap did not ask for its own read',
    ).toHaveLength(1);
  });

  it('names a non-seat subject on the refusal frame, and no seat', async () => {
    const connection = await opened();
    const store = connection.subscribe(BOARD);
    const seen: unknown[] = [];
    connection.onMessage((message) => seen.push(message));
    fire('client://refused', { key: subjectKey(BOARD), why: 'this forge holds no board' });
    expect(store.state(), 'the board store is refused').toEqual({
      kind: 'refused',
      why: 'this forge holds no board',
    });
    expect(seen.at(-1), 'the board refusal did not name its subject').toEqual({
      kind: 'error',
      what: 'subscribe',
      why: 'this forge holds no board',
      seat: null,
      subject: BOARD,
    });
  });

  /**
   * **A read the server never answers is asked again**: on the phone the
   * socket lives in the Rust half, and a first snapshot lost between the
   * server and the page left the store loading with nothing behind it. The
   * re-ask is `client_refresh`, which the Rust half sends as the pair the
   * server counts evenly.
   */
  it('asks the shell again for a read the bound finds still loading', async () => {
    vi.useFakeTimers();
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') return Promise.resolve(OPEN);
      if (command === 'client_connect') return Promise.resolve(SOCKET);
      return Promise.resolve(undefined);
    });
    const connection = connectRust('ws://127.0.0.1:7777/socket', 1_000);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const store = connection.subscribe(subject);
    expect(invoke, 'the first ask crossed').toHaveBeenCalledWith('client_subscribe', {
      what: subject,
      answering: false,
      review: false,
      instance: SOCKET,
    });

    vi.advanceTimersByTime(1_000);
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('client_refresh', { what: subject, instance: SOCKET }),
    );
    expect(
      peekAsk(subjectKey(subject)),
      'the retry names itself rather than inheriting the open ask',
    ).toBe('refresh');
    expect(store.state(), 'nothing has answered it').toEqual({ kind: 'loading' });

    // And an answer clears it: a read that landed owes no re-ask.
    fire('client://inbound', { kind: 'snapshot', subject, ask: 1, data: { header: {} } });
    await vi.waitFor(() => expect(store.state().kind).toBe('ready'));
    invoke.mockClear();
    vi.advanceTimersByTime(5_000);
    expect(invoke, 'an answered read is not re-asked').not.toHaveBeenCalledWith('client_refresh', {
      what: subject,
      instance: SOCKET,
    });
  });

  /**
   * **A relist is bounded like a subscribe.** The page's recovery asks again
   * through `client_relist`, and a snapshot lost on that door must be
   * retried the same way - a seat whose store went back to loading would
   * otherwise wait with no beat behind it (#3002).
   */
  it('asks the shell again for a relisted read the bound finds still loading', async () => {
    vi.useFakeTimers();
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') return Promise.resolve(OPEN);
      if (command === 'client_connect') return Promise.resolve(SOCKET);
      return Promise.resolve(undefined);
    });
    const connection = connectRust('ws://127.0.0.1:7777/socket', 1_000);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const store = connection.subscribe(subject);
    fire('client://inbound', { kind: 'snapshot', subject, ask: 1, data: { header: {} } });
    await vi.waitFor(() => expect(store.state().kind).toBe('ready'));

    // **The occupant is replaced**, which puts the store back to loading. The
    // subscribe's own bound is already cleared by the answer above, so only a
    // relist's arm can schedule the retry below.
    fire('client://inbound', {
      kind: 'update',
      update: {
        connected: {
          key: slot,
          session_id: 'next',
          cwd: '/tmp',
          current_model: null,
          available_models: [],
          mode: null,
          history: [],
          compaction_count: 0,
        },
      },
    });
    await vi.waitFor(() => expect(store.state().kind).toBe('loading'));
    invoke.mockClear();

    connection.relist(subject);
    vi.advanceTimersByTime(1_000);
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('client_refresh', { what: subject, instance: SOCKET }),
    );
  });

  /**
   * **A review read is bounded like any other.** The server no longer waits
   * on the network for it, so an unanswered review read is presumed lost at
   * the same pass as every other read rather than loading forever. This
   * drives the caller rather than arming the bound by hand, so a call site
   * that exempted it again reds here.
   */
  it('asks a review read again when it goes unanswered', async () => {
    vi.useFakeTimers();
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') return Promise.resolve(OPEN);
      if (command === 'client_connect') return Promise.resolve(SOCKET);
      return Promise.resolve(undefined);
    });
    const connection = connectRust('ws://127.0.0.1:7777/socket');
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    connection.subscribe(subject, { review: true });
    invoke.mockClear();

    vi.advanceTimersByTime(5_000);
    await vi.waitFor(() =>
      expect(invoke, 'a review read is presumed lost at the pass').toHaveBeenCalledWith(
        'client_refresh',
        { what: subject, instance: SOCKET },
      ),
    );
  });

  /**
   * **A refresh the shell did not issue stops the retry.** `client_refresh`
   * answers `false` when no ask went out (a stale instance, an unkeyable
   * subject or no socket); nothing is coming for that read, so the bound must
   * not re-arm on a beat for the connection's life. An older shell answering
   * no boolean keeps today's behaviour, and one answering `true` keeps asking.
   */
  it('stops the read bound when the shell reports a refresh was not issued', async () => {
    vi.useFakeTimers();
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') return Promise.resolve(OPEN);
      if (command === 'client_connect') return Promise.resolve(SOCKET);
      if (command === 'client_refresh') return Promise.resolve(false);
      return Promise.resolve(undefined);
    });
    const connection = connectRust('ws://127.0.0.1:7777/socket', 1_000);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const store = connection.subscribe(subject);
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      const refreshes = (): number =>
        invoke.mock.calls.filter(
          ([command, args]) =>
            command === 'client_refresh' &&
            (args as { what?: unknown } | undefined)?.what === subject,
        ).length;

      vi.advanceTimersByTime(1_000);
      expect(refreshes(), 'the bound did not ask again').toBe(1);
      // Let the shell's `false` resolve and clear the bound.
      await Promise.resolve();
      await Promise.resolve();
      expect(warned, 'the declined refresh is reported neutrally').toHaveBeenCalledWith(
        'forge client: the shell declined the refresh (stale instance, unkeyable subject, or no socket)',
        subject,
      );
      vi.advanceTimersByTime(60_000);
      expect(refreshes(), 'a refresh the shell did not issue kept retrying').toBe(1);
      expect(store.state(), 'nothing has answered it').toEqual({ kind: 'loading' });
    } finally {
      warned.mockRestore();
    }
    connection.close();
  });

  it('keeps the read bound when a shell answers true or no boolean', async () => {
    vi.useFakeTimers();
    for (const answer of [true, undefined]) {
      invoke.mockReset();
      invoke.mockImplementation((command: string) => {
        if (command === 'client_state') return Promise.resolve(OPEN);
        if (command === 'client_connect') return Promise.resolve(SOCKET);
        if (command === 'client_refresh') return Promise.resolve(answer);
        return Promise.resolve(undefined);
      });
      const connection = connectRust('ws://127.0.0.1:7777/socket', 1_000);
      await vi.waitFor(() => expect(connection.status()).toBe('open'));
      connection.subscribe(subject);
      const refreshes = (): number =>
        invoke.mock.calls.filter(
          ([command, args]) =>
            command === 'client_refresh' &&
            (args as { what?: unknown } | undefined)?.what === subject,
        ).length;
      vi.advanceTimersByTime(1_000);
      expect(refreshes(), `${String(answer)}: the bound did not ask again`).toBe(1);
      await Promise.resolve();
      await Promise.resolve();
      vi.advanceTimersByTime(60_000);
      expect(refreshes(), `${String(answer)}: the bound stopped re-asking`).toBe(2);
      connection.close();
    }
  });

  /**
   * **An explicit refresh is bounded the same way.** A refresh the shell
   * answers `false` for issued no ask, so its bound is cleared like the
   * bound's own retry, and the decline is reported with all three causes.
   */
  it('clears the bound when an explicit refresh is answered false', async () => {
    vi.useFakeTimers();
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') return Promise.resolve(OPEN);
      if (command === 'client_connect') return Promise.resolve(SOCKET);
      if (command === 'client_refresh') return Promise.resolve(false);
      return Promise.resolve(undefined);
    });
    const connection = connectRust('ws://127.0.0.1:7777/socket', 1_000);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    connection.subscribe(subject);
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      expect(connection.refresh(subject)).toBe(true);
      const refreshes = (): number =>
        invoke.mock.calls.filter(
          ([command, args]) =>
            command === 'client_refresh' &&
            (args as { what?: unknown } | undefined)?.what === subject,
        ).length;
      expect(refreshes()).toBe(1);
      await Promise.resolve();
      await Promise.resolve();
      expect(warned, 'the declined refresh is reported neutrally').toHaveBeenCalledWith(
        'forge client: the shell declined the refresh (stale instance, unkeyable subject, or no socket)',
        subject,
      );
      vi.advanceTimersByTime(60_000);
      expect(refreshes(), 'a manual refresh the shell dropped kept its bound retrying').toBe(1);
    } finally {
      warned.mockRestore();
    }
    connection.close();
  });

  /**
   * **A read bound while the socket is still down owes a retry once it opens.**
   * The bound fired before the connection did, so its refresh could not go and
   * the timer died. The subscribe was queued in the Rust half and goes out when
   * the socket opens; without a fresh bound a lost first answer leaves the store
   * loading forever, which is the "reading the fleet" hang (#2540).
   */
  it('re-arms the bound when the connection opens after a read expired while connecting', async () => {
    vi.useFakeTimers();
    const connection = await opened({ status: 'connecting', greeting: null });
    const store = connection.subscribe(subject);
    expect(invoke, 'the first ask crossed').toHaveBeenCalledWith('client_subscribe', {
      what: subject,
      answering: false,
      review: false,
      instance: SOCKET,
    });

    // The bound fires while connecting: the refresh cannot go, so the timer dies.
    vi.advanceTimersByTime(5_000);
    await vi.waitFor(() =>
      expect(invoke).not.toHaveBeenCalledWith('client_refresh', {
        what: subject,
        instance: SOCKET,
      }),
    );

    // The connection opens: the bound must be re-armed for the still-loading subject.
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') {
        return Promise.resolve({ status: 'open', generation: 1, greeting: null });
      }
      return Promise.resolve(undefined);
    });
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));

    // The re-armed bound asks again now that the socket is open.
    vi.advanceTimersByTime(5_000);
    await vi.waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('client_refresh', { what: subject, instance: SOCKET }),
    );
    expect(store.state(), 'nothing has answered it').toEqual({ kind: 'loading' });
  });

  /**
   * **A closed connection owes no read.** A page that goes closed keeps its
   * loading store but must not keep its bound ticking: a refresh cannot go on
   * a socket that is gone, and the next open is the one that re-arms (#2540).
   */
  it('stops the read bound when the connection closes', async () => {
    vi.useFakeTimers();
    const connection = await opened();
    const store = connection.subscribe(subject);
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') {
        return Promise.resolve({ status: 'closed', generation: 1, greeting: null });
      }
      return Promise.resolve(undefined);
    });
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(connection.status()).toBe('closed'));

    vi.advanceTimersByTime(5_000);
    await vi.waitFor(() =>
      expect(invoke).not.toHaveBeenCalledWith('client_refresh', {
        what: subject,
        instance: SOCKET,
      }),
    );
    expect(store.state(), 'nothing has answered it').toEqual({ kind: 'loading' });
  });
});

describe("the connection's own facts", () => {
  it("the greeting reaches the listeners and the surfaces' own reads", async () => {
    const greeting = {
      kind: 'greeting',
      version: 7,
      forge_version: '1.1.0+abc',
      forge_version_short: '1.1.0',
      settings: { mark: 'klin', theme: 'dark', font: 'mono' },
    };
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') {
        return Promise.resolve({ status: 'open', generation: 1, greeting });
      }
      return Promise.resolve(undefined);
    });
    const connection = connectRust('ws://127.0.0.1:7777/socket');
    const kinds: string[] = [];
    connection.onMessage((message) => kinds.push(message.kind));
    await vi.waitFor(() => expect(connection.settings()).not.toBeNull());
    expect(kinds, 'the greeting crossed as a message, as it always did').toContain('greeting');
    expect(connection.settings()?.mark).toBe('klin');
    expect(connection.serverProtocol()).toBe(7);
    expect(
      connection.skew(),
      "a protocol that differs from this client's is a skew the surfaces draw",
    ).toEqual({ serverProtocol: 7, serverVersion: '1.1.0' });
  });

  /**
   * **The desktop's silence clock is stamped where its frames land.** The
   * measured case is the 8 November server wedge: the process stayed up and
   * the page heard nothing, with no status saying so. The page's only
   * evidence is when it last heard a frame through this seam. **Every seam
   * counts**: the JSON frames, and the browser's and terminal's binary
   * frames, which arrive on events of their own - a session drawing a busy
   * terminal must not be called quiet.
   */
  it('records when a frame last arrived, on every seam, and stamps the open', async () => {
    const before = Date.now();
    const connection = await opened();
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const openAt = connection.lastHeard();
    expect(openAt, 'the open stamps the link').not.toBeNull();
    expect(openAt as number, 'stamped at the open, not before it').toBeGreaterThanOrEqual(before);
    expect(openAt as number).toBeLessThanOrEqual(Date.now());

    const stamps: number[] = [];
    const stop = connection.onHeard((at) => stamps.push(at));

    await new Promise((resolve) => setTimeout(resolve, 5));
    fire('client://inbound', { kind: 'pong' });
    const afterJson = connection.lastHeard();
    expect(afterJson, 'a JSON frame moves the stamp').toBeGreaterThan(openAt as number);

    await new Promise((resolve) => setTimeout(resolve, 5));
    fire('client://browser-frame', {
      profile: 5,
      tab: 2,
      seq: 7,
      width: 2560,
      height: 1440,
      format: 1,
      key: true,
      page_width: 1280,
      page_height: 720,
      bytes: btoa(''),
    });
    const afterBrowser = connection.lastHeard();
    expect(afterBrowser, 'a browser frame moves the stamp').toBeGreaterThan(afterJson as number);

    await new Promise((resolve) => setTimeout(resolve, 5));
    fire('client://terminal-frame', { id: 1, seq: 0, bytes: btoa('') });
    const afterTerminal = connection.lastHeard();
    expect(afterTerminal, 'a terminal frame moves the stamp').toBeGreaterThan(
      afterBrowser as number,
    );

    expect(stamps, 'each frame is announced once').toEqual([
      afterJson,
      afterBrowser,
      afterTerminal,
    ]);
    stop();
    fire('client://inbound', { kind: 'pong' });
    expect(stamps, 'a stopped watcher is not told').toHaveLength(3);
  });

  /**
   * **An idle link is kept alive by the shell's own beat.** An idle desktop
   * link carries no frames at all - the server's control pings are bytes the
   * shell reads and drops - so `client://alive` is the only word the page
   * gets. With it, the beat's 15 s cadence never lets the page's clock reach
   * the silence bound; with the beat stopped, the last stamp is all there is
   * and the line comes.
   */
  it("an idle link is kept alive by the shell's beat", async () => {
    const connection = await opened();
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const before = connection.lastHeard();
    const heard: number[] = [];
    const stop = connection.onHeard((at) => heard.push(at));

    await new Promise((resolve) => setTimeout(resolve, 5));
    fire('client://alive', undefined);
    const stamped = connection.lastHeard();
    expect(stamped, 'the beat stamps the link').toBeGreaterThan(before as number);
    expect(heard, 'and the page is told').toEqual([stamped]);
    stop();

    const at = stamped as number;
    expect(
      silenceOf({
        status: 'open',
        protocol: connection.serverProtocol(),
        heardAt: at,
        now: at + 15_000,
      }),
      'a beat 15 s ago is a current link',
    ).toBeNull();
    expect(
      silenceOf({
        status: 'open',
        protocol: connection.serverProtocol(),
        heardAt: at,
        now: at + SILENCE_MS,
      }),
      'a beat that stopped for the bound is silence',
    ).toBe(SILENCE_MS);
  });

  /**
   * **The shell's own facts reach the perf log as their marks (#2513).** A
   * forwarded snapshot's raw length and parse, and a subscribe's write wait,
   * are measured in the Rust half; a one-sided rename here would silence the
   * switch-gap record with nothing failing.
   */
  it("the shell's frame facts and subscribe writes reach the perf log", async () => {
    await opened();
    vi.mocked(noteSnapshot).mockClear();
    vi.mocked(noteSubscribeWritten).mockClear();

    fire('client://framed', { subject, bytes: 2_200_000, parse_ms: 38.5 });
    expect(noteSnapshot).toHaveBeenCalledWith(subject, 2_200_000, 38.5, 'wire', 'snapshot');
    // **The frame's own kind rides the record** (row 193d9eac): a page answer
    // is not a whole read, and the log must say so.
    fire('client://framed', {
      subject,
      bytes: 990_000,
      parse_ms: 6.1,
      kind: 'page',
    });
    expect(noteSnapshot).toHaveBeenLastCalledWith(subject, 990_000, 6.1, 'wire', 'page');

    fire('client://written', { key: subjectKey(subject), declared: false, waited_ms: 12.5 });
    expect(noteSubscribeWritten).toHaveBeenCalledWith(
      'Busytools/forge/orchestrator',
      subjectKey(subject),
      false,
      12.5,
    );
  });

  /**
   * **Every whole read this transport sends names why it went** (row
   * aa9ff6bf): the ask is recorded where the command leaves, so the answer
   * the shell forwards can be attributed to the page call that asked.
   */
  it('records why each whole read it sends went', async () => {
    const connection = await opened();
    connection.subscribe(subject);
    expect(peekAsk(subjectKey(subject)), 'an open names itself').toBe('open');

    connection.refresh(subject);
    expect(peekAsk(subjectKey(subject)), 'a refresh names itself').toBe('refresh');

    connection.relist(subject);
    expect(peekAsk(subjectKey(subject)), 'a relist names itself').toBe('resubscribe');
  });

  /**
   * **A relayed frame reaches the page's canvas with the viewport it was
   * painted from.** The shell hands it over as base64 with the header's
   * fields; a frame that names no page has nowhere to map a gesture, so it
   * is dropped rather than painted under a size this page would guess.
   */
  it('hands a relayed frame to the canvas with the page it was painted from', async () => {
    const connection = await opened();
    const heard: BrowserFrame[] = [];
    connection.onBrowserFrame((frame) => heard.push(frame));
    const bytes = btoa(String.fromCharCode(0x52, 0x49, 0x46, 0x46));

    fire('client://browser-frame', {
      profile: 5,
      tab: 2,
      seq: 7,
      width: 2560,
      height: 1440,
      format: 1,
      key: true,
      page_width: 1280,
      page_height: 720,
      bytes,
    });
    expect(heard, 'the frame reaches the canvas').toHaveLength(1);
    expect(heard[0], 'with the page it was painted from').toMatchObject({
      profile: 5,
      tab: 2,
      width: 2560,
      height: 1440,
      page_width: 1280,
      page_height: 720,
    });
    expect([...(heard[0]?.bytes ?? [])], 'and the pixels it carried').toEqual([
      0x52, 0x49, 0x46, 0x46,
    ]);

    fire('client://browser-frame', {
      profile: 5,
      tab: 2,
      seq: 8,
      width: 2560,
      height: 1440,
      format: 1,
      key: true,
      bytes,
    });
    expect(heard, 'a frame with no page is not painted').toHaveLength(1);
  });

  it('a status move reaches onStatus', async () => {
    let status = 'connecting';
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') {
        return Promise.resolve({ status, greeting: null });
      }
      return Promise.resolve(undefined);
    });
    const connection = connectRust('ws://127.0.0.1:7777/socket');
    await vi.waitFor(() => expect(handlers.size).toBe(12));
    const moves: string[] = [];
    connection.onStatus((next) => moves.push(next));
    status = 'open';
    fire('client://connection', undefined);
    await vi.waitFor(() => expect(moves).toEqual(['open']));
  });

  /**
   * **One failed state read does not skip the notices queued behind it.**
   * Notices chain their reads in order; a rejection from the first must not
   * poison the chain a second notice waits on, or every notice behind the
   * failure would silently lose its status move.
   */
  it('runs the next notice after a failed state read and reports the failure', async () => {
    const shell: State = { status: 'open', generation: 1, connection: 1, greeting: null };
    const connection = await opened(shell);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      let rejectState: (why: Error) => void = () => {};
      let stateCalls = 0;
      invoke.mockImplementation((command: string) => {
        if (command === 'client_state') {
          stateCalls += 1;
          if (stateCalls === 1) {
            return new Promise<unknown>((_resolve, reject) => {
              rejectState = reject;
            });
          }
          return Promise.resolve({ ...shell, status: 'connecting' });
        }
        return Promise.resolve(undefined);
      });
      // Two notices: the second queues behind the first's pending read.
      fire('client://connection', undefined);
      fire('client://connection', undefined);
      await vi.waitFor(() => expect(stateCalls).toBe(1));
      rejectState(new Error('the shell could not read its state'));
      await vi.waitFor(() =>
        expect(warned, 'the failed read was not reported').toHaveBeenCalledWith(
          'forge client: a connection state read failed',
          expect.any(Error),
        ),
      );
      // The notice queued behind the failed one still reads state and moves.
      await vi.waitFor(() => expect(connection.status()).toBe('connecting'));
      expect(stateCalls, 'the queued notice never read state').toBe(2);
    } finally {
      warned.mockRestore();
    }
    connection.close();
  });

  /**
   * **A rejected state read at open is handled too.** Nothing awaits the
   * connection's opening state read; its rejection must be reported rather
   * than left as an unhandled rejection that also strands the chain.
   */
  it('reports a failed opening state read and still handles the next notice', async () => {
    let stateCalls = 0;
    const state: State = { status: 'connecting', generation: 1, connection: 1, greeting: null };
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') {
        stateCalls += 1;
        if (stateCalls === 1) return Promise.reject(new Error('no state at open'));
        return Promise.resolve(state);
      }
      if (command === 'client_connect') return Promise.resolve(SOCKET);
      return Promise.resolve(undefined);
    });
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      const connection = connectRust('ws://127.0.0.1:7777/socket');
      await vi.waitFor(() => expect(handlers.size).toBe(12));
      await vi.waitFor(() =>
        expect(warned, 'the opening failure was not reported').toHaveBeenCalledWith(
          'forge client: a connection state read failed',
          expect.any(Error),
        ),
      );
      state.status = 'open';
      fire('client://connection', undefined);
      await vi.waitFor(() => expect(connection.status()).toBe('open'));
      connection.close();
    } finally {
      warned.mockRestore();
    }
  });

  /**
   * **A hung state read is bounded.** An `invoke` that never answers must not
   * stall every notice queued behind it for the connection's life: the read
   * times out, reports, and the next notice proceeds.
   */
  it('bounds a hung state read and lets a later notice proceed', async () => {
    const shell: State = { status: 'open', generation: 1, connection: 1, greeting: null };
    const connection = await opened(shell);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    vi.useFakeTimers();
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      let hang = true;
      invoke.mockImplementation((command: string) => {
        if (command === 'client_state') {
          if (hang) return new Promise<unknown>(() => {});
          return Promise.resolve({ ...shell, status: 'connecting' });
        }
        return Promise.resolve(undefined);
      });
      fire('client://connection', undefined);
      await vi.advanceTimersByTimeAsync(STATE_READ_BOUND_MS);
      await vi.waitFor(() =>
        expect(warned, 'the hung read was not reported').toHaveBeenCalledWith(
          'forge client: a connection state read failed',
          expect.any(Error),
        ),
      );
      hang = false;
      fire('client://connection', undefined);
      await vi.waitFor(() => expect(connection.status()).toBe('connecting'));
    } finally {
      warned.mockRestore();
    }
    connection.close();
  });

  /**
   * **A send still crossing when the link dies fails in the close path.**
   *
   * The shell answers a write once the frame is on the wire, and a half-dead
   * link never answers one at all - measured 2026-11-27: 21 minutes of no
   * frames and no close, a message saying `sending` the whole time. The status
   * moving off `open` is the one signal this side gets, so every invoke still
   * open settles there with the refusal the reader needs - never a promise
   * waiting on a socket that is gone, and never a timeout being the first
   * word.
   */
  it('fails a send still crossing when the connection goes down', async () => {
    const shell: State = { status: 'open', generation: 1, connection: 1, greeting: null };
    const connection = await opened(shell);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));

    let answer: ((value: unknown) => void) | null = null;
    invoke.mockImplementation((command: string) => {
      if (command === 'client_state') return Promise.resolve(shell);
      if (command === 'client_dispatch') {
        return new Promise((resolve) => {
          answer = resolve;
        });
      }
      return Promise.resolve(undefined);
    });
    const crossing = connection.dispatch(
      {
        prompt_under: {
          key: slot,
          text: 'the words',
          attachments: [],
          uuid: 'u-close',
          source: 'you',
          dispatch_id: 1,
        },
      },
      slot,
    );
    await vi.waitFor(() => expect(answer).not.toBeNull());

    shell.status = 'closed';
    fire('client://connection', undefined);

    await expect(crossing, 'the close settles the send, not a timeout').rejects.toThrow(
      'the connection is down',
    );
  });

  it("the heartbeat runs on the page's own timer", async () => {
    vi.useFakeTimers();
    const connection = await opened();
    await vi.advanceTimersByTimeAsync(5_000);
    expect(invoke).toHaveBeenCalledWith('client_heartbeat', { visible: true });
    connection.close();
    const heard = invoke.mock.calls.filter(([name]) => name === 'client_heartbeat').length;
    await vi.advanceTimersByTimeAsync(15_000);
    expect(
      invoke.mock.calls.filter(([name]) => name === 'client_heartbeat').length,
      'a closed connection stops beating',
    ).toBe(heard);
  });

  /**
   * **A hidden page says so.** The shell reconciles a spell by handing the
   * drawn seat its whole record, and a hidden window's throttled timer makes
   * every beat look like a spell: 23 MB re-parsed on a page nobody draws,
   * once a minute. The beat carries the page's own visibility so the shell
   * can leave a hidden page parked until it comes back.
   */
  it('a hidden page beats as hidden', async () => {
    vi.useFakeTimers();
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => true });
    try {
      const connection = await opened();
      await vi.advanceTimersByTimeAsync(5_000);
      expect(invoke).toHaveBeenCalledWith('client_heartbeat', { visible: false });
      connection.close();
    } finally {
      delete (document as { hidden?: unknown }).hidden;
    }
  });

  /**
   * **The shell answers a replacement itself.** A REPLACES frame carries the
   * new occupant's session facts and no transcript, so the seat's record is
   * owed one whole read - and the shell's own record fold is where the
   * desktop asks it, forwarding the answer to this page as the ordinary
   * snapshot frame. A page reading too would spend a second whole encode of
   * the same seat on every replacement.
   */
  it('says the shell answers replacements itself', async () => {
    const connection = await opened();
    expect(connection.answersReplacements).toBe(true);
    connection.close();
  });

  /**
   * **A shell resume keeps the page visible where the document does not say
   * so.** Android reports neither focus nor reliably a visibility change on
   * return, so a page left reading `hidden` would park itself for the app's
   * life: no reconcile, and its chat frames dropped rather than held. The
   * resume is the evidence; a visibility change is what takes it back.
   */
  it('a shell resume keeps the beats visible until a hide is reported', async () => {
    vi.useFakeTimers();
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => true });
    (window as unknown as Record<string, unknown>)['__TAURI_INTERNALS__'] = {};
    try {
      const connection = await opened(OPEN, 13);
      fire('client://foreground', undefined);
      invoke.mockClear();
      await vi.advanceTimersByTimeAsync(5_000);
      expect(invoke, 'the resumed page says visible').toHaveBeenCalledWith('client_heartbeat', {
        visible: true,
      });

      // A hide the phone does report takes the resume back.
      document.dispatchEvent(new Event('visibilitychange'));
      invoke.mockClear();
      await vi.advanceTimersByTimeAsync(5_000);
      expect(invoke, 'and a reported hide says hidden again').toHaveBeenCalledWith(
        'client_heartbeat',
        { visible: false },
      );
      connection.close();
    } finally {
      delete (document as { hidden?: unknown }).hidden;
      delete (window as unknown as Record<string, unknown>)['__TAURI_INTERNALS__'];
    }
  });

  /**
   * **A visibility change alone sends no beat.** A return asks the link one
   * question - the probe (`connect/resync.ts`) - and the beat is the
   * connection's own cadence; an immediate beat from this listener would be
   * a second, unnamed signal for the same return.
   */
  it('a visibility change alone sends no heartbeat', async () => {
    const connection = await opened();
    invoke.mockClear();
    document.dispatchEvent(new Event('visibilitychange'));
    await Promise.resolve();
    expect(
      invoke.mock.calls.filter(([name]) => name === 'client_heartbeat'),
      'the listener tracks, it does not beat',
    ).toEqual([]);
    connection.close();
  });

  /** A closed connection gives its visibility listener back. */
  it('releases its visibility listener on close', async () => {
    const added = vi.spyOn(document, 'addEventListener');
    const removed = vi.spyOn(document, 'removeEventListener');
    try {
      const connection = await opened();
      const listener = added.mock.calls.find(([name]) => name === 'visibilitychange')?.[1];
      connection.close();
      expect(listener, 'the connection listens to visibility').toBeTypeOf('function');
      expect(
        removed.mock.calls.some(([name, fn]) => name === 'visibilitychange' && fn === listener),
        'and gives the listener back',
      ).toBe(true);
    } finally {
      added.mockRestore();
      removed.mockRestore();
    }
  });
});

/**
 * **A delivering shell does not re-ask a read it has not lost - inside its
 * deferral span.** This is the Android path's half of the rule, and the
 * phone is where the storm was measured: while `client://inbound` keeps
 * arriving or the shell's byte progress keeps reporting, a loading subject
 * is late rather than lost, and the page asks it no whole read inside the
 * span; at the slow beat it re-asks even while the link keeps delivering.
 */
describe('a read on a delivering shell', () => {
  // **One named subject**, isolated by `afterEach`'s mock reset and a fresh
  // connection per case, so a bound another test left ticking cannot be
  // counted as this read's re-ask. `archived` is the one named subject no
  // other case in this file subscribes: a closed connection's leftover bound
  // still re-asks into the shared `invoke` mock, and a subject every case
  // used would land in this window.
  const ARCHIVED: Subject = 'archived';
  /** A short read bound, injected: the shipping figure is five seconds. */
  const SHORT_READ_BOUND_MS = 40;

  /** The whole re-reads this page asked for `archived`. */
  function archivedRefreshes(): unknown[] {
    return invoke.mock.calls.filter(
      ([command, args]) =>
        command === 'client_refresh' && (args as { what?: unknown } | undefined)?.what === ARCHIVED,
    );
  }

  it('leaves a loading read alone while frames keep arriving', async () => {
    const connection = await opened(OPEN, 12, SHORT_READ_BOUND_MS);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    // **Both clocks are driven together**, so a loaded test process cannot
    // push a frame past the bound and read a delivering link as quiet.
    vi.useFakeTimers();
    connection.subscribe(ARCHIVED);
    expect(invoke).toHaveBeenCalledWith(
      'client_subscribe',
      expect.objectContaining({ what: ARCHIVED }),
    );

    for (let pass = 0; pass < 6; pass += 1) {
      fire('client://inbound', { kind: 'pong' });
      await vi.advanceTimersByTimeAsync(SHORT_READ_BOUND_MS / 2);
    }
    expect(archivedRefreshes(), 'a delivering shell bought a whole re-read').toEqual([]);

    // The link falls quiet and the read is still loading: now it is lost.
    await vi.advanceTimersByTimeAsync(SHORT_READ_BOUND_MS);
    expect(archivedRefreshes().length, 'a quiet link left a lost read unanswered').toBe(1);
  });

  /**
   * **The shell's byte progress is delivery too.** A frame still crossing
   * hands the page no JSON frame yet; the shell reports the bytes moving on
   * its own cadence, and a read waiting behind that frame is late rather
   * than lost. This is the phone's own shape: the measured storm's second
   * board read landed one bound after the first while a seat frame of
   * 186 KB on the wire was crossing.
   */
  it("treats the shell's byte progress as a delivering link", async () => {
    const connection = await opened(OPEN, 12, SHORT_READ_BOUND_MS);
    await vi.waitFor(() => expect(connection.status()).toBe('open'));
    vi.useFakeTimers();
    connection.subscribe(ARCHIVED);
    for (let pass = 0; pass < 6; pass += 1) {
      fire('client://progress', undefined);
      await vi.advanceTimersByTimeAsync(SHORT_READ_BOUND_MS / 2);
    }
    expect(archivedRefreshes(), 'in-flight bytes were read as a quiet link').toEqual([]);

    await vi.advanceTimersByTimeAsync(SHORT_READ_BOUND_MS);
    expect(archivedRefreshes().length, 'a quiet shell left a lost read unanswered').toBe(1);
  });
});
