// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { PROTOCOL_VERSION } from '../protocol';
import { setPlatform } from '../platform';
import type { Connection, ConnectionStatus } from '../socket';
import { resync, watchReturn } from './resync';

/**
 * **A return asks the link one question and reads nothing.** One socket
 * connection multiplexes every subscription as a stream, so the records kept
 * moving while the page was away; what a return owes is the probe that turns
 * a socket dead in the night into the reconnect (rule 32).
 */

/**
 * The shell's resume listener, captured rather than registered: the event
 * the Rust half emits is the phone's only return signal, and a test drives
 * it from here. Each install's unlisten is kept so a stop can be watched.
 */
const { foreground, stops } = vi.hoisted(() => ({
  foreground: [] as (() => void)[],
  stops: [] as ReturnType<typeof vi.fn>[],
}));
vi.mock('@tauri-apps/api/event', () => ({
  listen: (name: string, fn: () => void) => {
    if (name === 'client://foreground') foreground.push(fn);
    const stop = vi.fn();
    stops.push(stop);
    return Promise.resolve(stop);
  },
  emit: () => Promise.resolve(),
}));

/** Pretend this page runs inside the shell, so `canHost` says yes. */
function inShell(on: boolean): void {
  const held = window as unknown as Record<string, unknown>;
  if (on) held['__TAURI_INTERNALS__'] = {};
  else delete held['__TAURI_INTERNALS__'];
}

/**
 * A connection that records every ask a return makes. **The read doors
 * throw**: a return that asked for anything but the probe would fail the
 * test at the call, not only at an assertion.
 */
function fakeConnection() {
  const statuses = new Set<(status: ConnectionStatus) => void>();
  const calls: string[] = [];
  let status: ConnectionStatus = 'open';

  const connection: Connection = {
    subscribe() {
      throw new Error('a return subscribed a subject');
    },
    unsubscribe() {},
    holds: () => false,
    refresh() {
      throw new Error('a return refreshed a subject');
    },
    relist() {
      throw new Error('a return relisted a subject');
    },
    declare() {},
    release() {},
    showing() {},
    claimVaultEnrolment() {},
    dispatch: () => Promise.resolve(null),
    more: () => false,
    dispatchPage: () => false,
    watchDispatch: () => false,
    commitDiff: () => false,
    fileContent: () => false,
    readDocument: () => false,
    seatRange: () => false,
    frame: () => false,
    sendChunk: () => Promise.resolve(false),
    watchCallOutput: () => {},
    browserInput: () => false,
    browserFileAnswer: () => false,
    onBrowserFrame: () => () => {},
    onMessage: () => () => {},
    onStatus(fn) {
      statuses.add(fn);
      return () => {
        statuses.delete(fn);
      };
    },
    onAsk: () => () => {},
    store: () => undefined,
    settings: () => null,
    skew: () => null,
    serverProtocol: () => PROTOCOL_VERSION,
    status: () => status,
    lastHeard: () => null,
    onHeard: () => () => {},
    probe: () => {
      calls.push('probe');
    },
    close: () => {},
  };

  return {
    connection,
    calls,
    setStatus(next: ConnectionStatus) {
      status = next;
      for (const fn of [...statuses]) fn(next);
    },
  };
}

/** Whether the document reports itself hidden, as the browser would. */
function setHidden(hidden: boolean): void {
  Object.defineProperty(document, 'hidden', { configurable: true, get: () => hidden });
}

/** The page's return, as the browser fires it. */
function visibilityChanged(): void {
  document.dispatchEvent(new Event('visibilitychange'));
}

/**
 * A hidden spell long enough to count, then the return.
 *
 * The clock is the fake one, so `Date.now` moves with the advancing timers
 * and the two-second gate is driven rather than slept through.
 */
async function returnAfter(ms: number): Promise<void> {
  setHidden(true);
  visibilityChanged();
  await vi.advanceTimersByTimeAsync(ms);
  setHidden(false);
  visibilityChanged();
}

describe('the return probe', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    setHidden(false);
    setPlatform(null);
  });

  afterEach(() => {
    vi.useRealTimers();
    setHidden(false);
    inShell(false);
    setPlatform(null);
    foreground.length = 0;
    stops.length = 0;
  });

  /** A return asks the link one question, and nothing of the server. */
  it('probes the link and reads nothing', async () => {
    const fake = fakeConnection();
    const stop = watchReturn(fake.connection);

    await returnAfter(5_000);

    expect(fake.calls).toEqual(['probe']);
    stop();
  });

  /** **A glance at another window is not a return.** A hide too short to
   *  have cost anything asks nothing at all. */
  it('does nothing when the hide was under two seconds', async () => {
    const fake = fakeConnection();
    const stop = watchReturn(fake.connection);

    await returnAfter(1_000);

    expect(fake.calls, 'a short hide asks nothing').toEqual([]);
    stop();
  });

  /** A focus without a hide is an ordinary desktop focus change. */
  it('does nothing on a focus without a hide', () => {
    const fake = fakeConnection();
    const stop = watchReturn(fake.connection);

    window.dispatchEvent(new Event('focus'));
    document.dispatchEvent(new Event('visibilitychange'));

    expect(fake.calls).toEqual([]);
    stop();
  });

  /** Two triggers naming one return buy one probe. */
  it('does not probe twice when two returns land together', async () => {
    const fake = fakeConnection();
    const stop = watchReturn(fake.connection);

    await returnAfter(5_000);
    // A second visible signal with no hide in between.
    visibilityChanged();

    expect(fake.calls).toEqual(['probe']);
    stop();
  });

  /**
   * **The phone's resume is the shell's event, and it needs no hide.** A
   * locked Android window reports no focus and may report no visibility
   * change either, so `client://foreground` is the signal the return probe
   * hangs on there.
   */
  it('probes on the shell saying the app is foreground again', async () => {
    const fake = fakeConnection();
    inShell(true);
    const stop = watchReturn(fake.connection);
    // The listener is installed behind a dynamic import, so it lands a
    // microtask after the watcher is made.
    await vi.advanceTimersByTimeAsync(0);
    expect(foreground, 'the shell listener is installed under a shell').toHaveLength(1);

    foreground[0]?.();

    expect(fake.calls).toEqual(['probe']);
    stop();
  });

  /** A mobile resume beside the page's own visibility return is one return. */
  it('counts a shell resume and a visibility return as one probe', async () => {
    const fake = fakeConnection();
    inShell(true);
    const stop = watchReturn(fake.connection);
    await vi.advanceTimersByTimeAsync(0);

    await returnAfter(5_000);
    foreground[0]?.();

    expect(fake.calls).toEqual(['probe']);
    stop();
  });

  /**
   * **A shell resume spends the hide.** The signal names the return, so a
   * bare visible signal that follows is the same return even after the dedupe
   * window has passed - a stale hidden mark would probe again.
   */
  it('does not probe on a bare visible signal after a shell resume', async () => {
    const fake = fakeConnection();
    inShell(true);
    const stop = watchReturn(fake.connection);
    await vi.advanceTimersByTimeAsync(0);

    setHidden(true);
    visibilityChanged();
    await vi.advanceTimersByTimeAsync(3_000);
    foreground[0]?.();
    await vi.advanceTimersByTimeAsync(3_000);
    setHidden(false);
    visibilityChanged();

    expect(fake.calls, 'one return, one probe').toEqual(['probe']);
    stop();
  });

  /** A return while the socket is down probes nothing: its reconnect is the
   *  connection's own business, and the reconnect re-subscribes what is
   *  held. */
  it('asks nothing while the socket is not open', async () => {
    const fake = fakeConnection();
    const stop = watchReturn(fake.connection);
    fake.setStatus('connecting');

    await returnAfter(5_000);

    expect(fake.calls).toEqual([]);
    stop();
  });

  /**
   * **A stopped watcher is dead to both signals**, and it hands its shell
   * listener back: one left behind pins the connection for the page's life.
   */
  it('asks nothing after it is stopped, and gives the listener back', async () => {
    const fake = fakeConnection();
    inShell(true);
    const stop = watchReturn(fake.connection);
    await vi.advanceTimersByTimeAsync(0);
    const unlisten = stops.at(-1);

    stop();

    expect(unlisten, 'the shell listener is given back').toHaveBeenCalled();
    foreground[0]?.();
    setHidden(true);
    visibilityChanged();
    await vi.advanceTimersByTimeAsync(5_000);
    setHidden(false);
    visibilityChanged();
    expect(fake.calls, 'nothing is asked after the stop').toEqual([]);
  });
});

describe('the probe itself', () => {
  it('does nothing at all on a connection that is not open', () => {
    const fake = fakeConnection();
    fake.setStatus('closed');

    resync(fake.connection);

    expect(fake.calls).toEqual([]);
  });

  it('probes an open connection', () => {
    const fake = fakeConnection();

    resync(fake.connection);

    expect(fake.calls).toEqual(['probe']);
  });
});
