/**
 * One client-captured take, against a socket and a microphone that are
 * fakes: what it dispatches, when it starts, and what it does when the
 * socket is not there.
 */

import { describe, expect, it, vi } from 'vitest';

import { DEFAULT_AXES } from '../session/wire';
import type { Command, ServerMessage } from '../protocol';
import type { ConnectionStatus } from '../socket';
import type { SessionSlot } from '../wire/types';
import { encodeFrame } from './capture.svelte';
import {
  DRAIN_MS,
  FLUSH_SETTLE_MS,
  LocalTake,
  RELEASE_WAIT_MS,
  WENT_UNSENT,
  microphoneLine,
  type MicSource,
} from './take';

/** A socket that records what it was told, and can be moved by hand. */
function fakeConnection(open = true) {
  const listeners = new Set<(status: ConnectionStatus) => void>();
  const messages = new Set<(message: ServerMessage) => void>();
  let status: ConnectionStatus = open ? 'open' : 'connecting';
  const sent: Command[] = [];
  const frames: Uint8Array[] = [];
  return {
    sent,
    frames,
    dispatch(command: Command) {
      if (status !== 'open') throw new Error('the socket is not open');
      sent.push(command);
      return Promise.resolve(null);
    },
    frame(bytes: Uint8Array) {
      if (status !== 'open') return false;
      frames.push(bytes);
      return true;
    },
    status: () => status,
    onStatus(fn: (status: ConnectionStatus) => void) {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
    onMessage(fn: (message: ServerMessage) => void) {
      messages.add(fn);
      return () => messages.delete(fn);
    },
    move(next: ConnectionStatus) {
      status = next;
      for (const fn of listeners) fn(next);
    },
    push(message: ServerMessage) {
      for (const fn of messages) fn(message);
    },
  };
}

/** A microphone whose frames are handed over by the test. */
function fakeMic() {
  const source: MicSource & {
    stopped: boolean;
    tail: Uint8Array | null;
    asked: number;
    drain?: () => Promise<void>;
  } = {
    onFrame: null,
    stopped: false,
    tail: null,
    asked: 0,
    flush() {
      const tail = source.tail;
      source.tail = null;
      return tail;
    },
    flushWorklet() {
      source.asked += 1;
    },
    stop() {
      source.stopped = true;
    },
  };
  return source;
}

function wiring(connection: ReturnType<typeof fakeConnection>) {
  const lines: string[] = [];
  let ended = 0;
  return {
    lines,
    ended: () => ended,
    seat: { org: 'TestOrg', project: 'proj', label: 'orchestrator' },
    wiring: {
      connection,
      seat: { org: 'TestOrg', project: 'proj', label: 'orchestrator' },
      surface: 'composer',
      options: DEFAULT_AXES,
      onLine: (line: string) => lines.push(line),
      onEnded: () => {
        ended += 1;
      },
    },
  };
}

const SEAT = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

type TakeHooks = {
  onStarted?: (seat: SessionSlot, generation: number) => void;
  onDropped?: () => void;
};

/**
 * One take over the fakes, wired the way the composer wires one: the shared
 * seat and surface, with whatever a case varies passed in.
 */
function startTake(
  connection: ReturnType<typeof fakeConnection>,
  hooks: TakeHooks = {},
  mic: ReturnType<typeof fakeMic> = fakeMic(),
) {
  const w = wiring(connection);
  const take = new LocalTake(mic, connection, DEFAULT_AXES, {
    seat: SEAT,
    surface: 'composer',
    onLine: w.wiring.onLine,
    onEnded: w.wiring.onEnded,
    ...hooks,
  });
  return { take, mic, w };
}

describe('a take on a socket that is up', () => {
  it('starts with the take command, streams, and submits with its stop', () => {
    vi.useFakeTimers();
    try {
      const connection = fakeConnection();
      const { take, mic, w } = startTake(connection);

      expect(connection.sent[0]).toEqual({
        dictate_stream: { key: SEAT, options: DEFAULT_AXES, surface: 'composer' },
      });

      const frame = encodeFrame([0.5]);
      mic.onFrame?.(frame);
      expect(connection.frames).toEqual([frame]);

      mic.tail = encodeFrame([0.25]);
      take.stop(true);
      vi.advanceTimersByTime(DRAIN_MS + FLUSH_SETTLE_MS + 10);
      expect(
        connection.frames[1],
        'the tail goes before the stop, so the take has all of it',
      ).toEqual(encodeFrame([0.25]));
      expect(connection.sent[1]).toEqual({ dictate_stop: { key: SEAT, submit: true } });
      expect(mic.stopped).toBe(true);
      expect(w.ended(), 'and the take is over on this side').toBe(1);
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **The started frame hands its generation to the surface, for this take's
   * own seat only** (#3221 review): a foreign seat's frame and a malformed
   * generation name nothing this take can keep.
   */
  it('hands the started generation to the surface for its own seat only', () => {
    const connection = fakeConnection();
    const started: { seat: unknown; generation: number }[] = [];
    startTake(connection, {
      onStarted: (seat, generation) => started.push({ seat, generation }),
    });

    connection.push({
      kind: 'update',
      update: { dictate_started: { key: SEAT, floor_db: -50, generation: 9 } },
    });
    expect(started).toEqual([{ seat: SEAT, generation: 9 }]);

    connection.push({
      kind: 'update',
      update: {
        dictate_started: { key: { org: 'Other', project: 'p', label: 'w' }, generation: 10 },
      },
    });
    expect(started, "another seat's start is not this take's").toHaveLength(1);

    connection.push({
      kind: 'update',
      update: { dictate_started: { key: SEAT, floor_db: -50, generation: 'x' } },
    });
    expect(started, 'a malformed generation names nothing').toHaveLength(1);
  });

  /// **A socket that leaves under a live take says so**, so a surface can
  /// drop the landing arm it would otherwise leave standing (#3221 review).
  it('tells the surface when the socket leaves under a live take', () => {
    const connection = fakeConnection();
    let dropped = 0;
    const { mic, w } = startTake(connection, {
      onDropped: () => {
        dropped += 1;
      },
    });

    connection.move('connecting');
    expect(dropped, 'the take was killed with the socket and nothing said so').toBe(1);
    expect(mic.stopped, 'and the microphone was let go').toBe(true);
    expect(w.ended(), 'the server drops the take on the close, so this side releases').toBe(1);
  });

  /**
   * The release keeps the capture open for a drain window before the stop.
   *
   * The browser holds audio of its own at the release - already captured,
   * not yet handed over (measured on the fake-mic rig: 42-53 ms) - and it
   * is only delivered while the graph is still running. The frames have to
   * reach the server BEFORE the stop, because the stop is what finalises
   * the take there, so the drain precedes it.
   */
  it('drains the capture before the stop, so the audio in flight lands', () => {
    vi.useFakeTimers();
    try {
      const connection = fakeConnection();
      const { take, mic, w } = startTake(connection);
      mic.onFrame?.(encodeFrame([0.5]));

      take.stop(true);
      expect(connection.sent, 'the stop waits for the drain').toHaveLength(1);
      expect(mic.stopped, 'and the capture stays open through it').toBe(false);

      const inFlight = encodeFrame([0.25]);
      mic.onFrame?.(inFlight);
      vi.advanceTimersByTime(DRAIN_MS + FLUSH_SETTLE_MS + 10);
      expect(connection.frames, 'the audio in flight goes before the stop').toEqual([
        encodeFrame([0.5]),
        inFlight,
      ]);
      expect(connection.sent[1]).toEqual({ dictate_stop: { key: SEAT, submit: true } });
      expect(mic.stopped).toBe(true);
      expect(w.ended()).toBe(1);
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * The worklet holds the newest samples it has not posted yet, and nothing
   * on this side can reach them once the graph is stopped - so the take asks
   * for them before letting go.
   */
  it('asks the worklet for what it still holds, at the end of the drain', () => {
    vi.useFakeTimers();
    try {
      const connection = fakeConnection();
      const { take, mic } = startTake(connection);

      take.stop(true);
      expect(mic.asked, 'not while the drain is still running').toBe(0);
      vi.advanceTimersByTime(DRAIN_MS + 1);
      expect(mic.asked, 'the ask goes out once the drain has had its window').toBe(1);
      vi.advanceTimersByTime(FLUSH_SETTLE_MS + 10);
      expect(mic.stopped).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * A source that closes itself owns its tail.
   *
   * The desktop's native capture drains its pipeline in the shell's own
   * half, where this side cannot reach it at all - so the take waits for
   * that rather than for its own windows, and the stop still goes out only
   * after the last frame has been handed over.
   */
  it('waits for a source that drains itself before the stop goes out', async () => {
    const connection = fakeConnection();
    const mic = fakeMic();
    // One object rather than a bare binding: the resolver is set inside the
    // promise's own executor, which no control-flow analysis can see.
    const gate: { release: (() => void) | null } = { release: null };
    mic.drain = () =>
      new Promise<void>((resolve) => {
        gate.release = resolve;
      });
    const { take, w } = startTake(connection, {}, mic);
    mic.onFrame?.(encodeFrame([0.5]));

    take.stop(true);
    expect(connection.sent, 'the stop waits for the source').toHaveLength(1);
    expect(mic.stopped, 'and the capture stays open through it').toBe(false);

    const inFlight = encodeFrame([0.25]);
    mic.onFrame?.(inFlight);
    gate.release?.();
    await Promise.resolve();
    await Promise.resolve();
    expect(connection.frames, 'the frames in flight go before the stop').toEqual([
      encodeFrame([0.5]),
      inFlight,
    ]);
    expect(connection.sent[1]).toEqual({ dictate_stop: { key: SEAT, submit: true } });
    expect(mic.stopped).toBe(true);
    expect(w.ended()).toBe(1);
  });

  /** An abandon during the drain is still an abandon: the audio goes, at once. */
  it('abandons at once when the release is cancelled during the drain', () => {
    vi.useFakeTimers();
    try {
      const connection = fakeConnection();
      const { take, mic, w } = startTake(connection);

      take.stop(true);
      take.stop(false);
      expect(connection.sent[1], 'the cancel is dispatched without waiting').toEqual({
        dictate_stop: { key: SEAT, submit: false },
      });
      expect(mic.stopped, 'and the microphone goes with it').toBe(true);
      expect(w.ended()).toBe(1);

      const after = connection.sent.length;
      vi.advanceTimersByTime(DRAIN_MS + FLUSH_SETTLE_MS + 10);
      expect(connection.sent, 'the drained release never fires').toHaveLength(after);
    } finally {
      vi.useRealTimers();
    }
  });

  it('counts its wire live, rather than freezing at the first read', () => {
    const connection = fakeConnection();
    const { take, mic } = startTake(connection);

    const first = encodeFrame([0.5]);
    mic.onFrame?.(first);
    expect(take.wire.frames, 'one frame in').toBe(1);
    expect(take.wire.bytes, 'and the socket took it').toBe(first.length);

    mic.onFrame?.(encodeFrame([0.25]));
    expect(take.wire.frames, 'a second frame, read after the first read').toBe(2);
  });

  it('abandons without sending anything, tail included', () => {
    const connection = fakeConnection();
    const mic = fakeMic();
    mic.tail = encodeFrame([0.5]);
    const { take } = startTake(connection, {}, mic);

    mic.onFrame?.(encodeFrame([0.5]));
    take.stop(false);
    expect(connection.frames, 'nothing goes after an abandon').toHaveLength(1);
    expect(connection.sent[1]).toEqual({ dictate_stop: { key: SEAT, submit: false } });
  });

  it('lets go of the microphone when the server says the take ended', () => {
    const connection = fakeConnection();
    const { mic, w } = startTake(connection);

    connection.push({
      kind: 'update',
      update: { dictate_started: { key: SEAT, floor_db: -50, generation: 1 } },
    });
    connection.push({
      kind: 'update',
      update: { dictate_ended: { key: SEAT, outcome: 'cancelled', generation: 1 } },
    });
    expect(mic.stopped, 'the microphone follows the server, not the key alone').toBe(true);
    expect(w.ended()).toBe(1);
  });

  /**
   * A previous take's end can arrive after a fresh take has started: the
   * server sends a take's own start before its end, so an end before this
   * take's start frame, or naming another generation, must not release the
   * fresh capture.
   */
  it("ignores a previous take's cancelled end after its own start frame", () => {
    const connection = fakeConnection();
    let dropped = 0;
    const { mic, w } = startTake(connection, {
      onDropped: () => {
        dropped += 1;
      },
    });

    connection.push({
      kind: 'update',
      update: { dictate_started: { key: SEAT, floor_db: -50, generation: 2 } },
    });
    connection.push({
      kind: 'update',
      update: { dictate_ended: { key: SEAT, outcome: 'cancelled', generation: 1 } },
    });
    expect(mic.stopped, 'the stale end does not stop the fresh capture').toBe(false);
    expect(w.ended(), 'and the fresh take is not over on this side').toBe(0);
    expect(dropped, 'and the surface keeps its take').toBe(0);
    const frame = encodeFrame([0.5]);
    mic.onFrame?.(frame);
    expect(connection.frames, 'the fresh capture still streams').toEqual([frame]);

    connection.push({
      kind: 'update',
      update: { dictate_ended: { key: SEAT, outcome: 'cancelled', generation: 2 } },
    });
    expect(mic.stopped, "the take's own end releases it").toBe(true);
    expect(w.ended()).toBe(1);
  });

  it('ignores an end before its own start frame, then releases on its own generation', () => {
    const connection = fakeConnection();
    const { mic, w } = startTake(connection);

    connection.push({
      kind: 'update',
      update: { dictate_ended: { key: SEAT, outcome: 'cancelled', generation: 1 } },
    });
    expect(mic.stopped, "an end before this take started is a previous take's").toBe(false);
    expect(w.ended()).toBe(0);
    const frame = encodeFrame([0.5]);
    mic.onFrame?.(frame);
    expect(connection.frames, 'the capture keeps accepting frames').toEqual([frame]);

    connection.push({
      kind: 'update',
      update: { dictate_started: { key: SEAT, floor_db: -50, generation: 2 } },
    });
    connection.push({
      kind: 'update',
      update: { dictate_ended: { key: SEAT, outcome: 'cancelled', generation: 2 } },
    });
    expect(mic.stopped, 'its own end releases the capture').toBe(true);
    expect(w.ended()).toBe(1);
  });

  it('ignores a refused frame for another generation after its own start', () => {
    const connection = fakeConnection();
    const { mic, w } = startTake(connection);

    connection.push({
      kind: 'update',
      update: { dictate_started: { key: SEAT, floor_db: -50, generation: 2 } },
    });
    connection.push({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SEAT,
          outcome: { refused: { message: 'this client is already dictating' } },
          generation: 1,
          surface: 'composer',
        },
      },
    });
    expect(mic.stopped, 'a stale refusal does not end this started take').toBe(false);
    expect(w.ended()).toBe(0);

    connection.push({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SEAT,
          outcome: { refused: { message: 'this client is already dictating' } },
          generation: 2,
          surface: 'composer',
        },
      },
    });
    expect(mic.stopped, "its own generation's refusal ends it").toBe(true);
    expect(w.ended()).toBe(1);
  });

  it("lets go when a co-mounted take's own refusal names this surface", () => {
    const connection = fakeConnection();
    const { mic, w } = startTake(connection);

    connection.push({
      kind: 'update',
      update: { dictate_started: { key: SEAT, floor_db: -50, generation: 2 } },
    });
    // A second Dictation co-mounted on the same surface had its own start
    // refused: the refusal names this surface, carries generation 0, and
    // must still release this capture.
    connection.push({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SEAT,
          outcome: { refused: { message: 'this client is already dictating' } },
          generation: 0,
          surface: 'composer',
        },
      },
    });
    expect(mic.stopped, 'the refusal names this surface, so the take lets go').toBe(true);
    expect(w.ended(), 'and the take is over on this side').toBe(1);
  });

  it('ignores a refused frame naming a non-zero generation before its own start frame', () => {
    const connection = fakeConnection();
    const { mic, w } = startTake(connection);

    // This take has not received its own start frame yet; a refusal stamped
    // with some other take's non-zero generation is not this take's end.
    connection.push({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SEAT,
          outcome: { refused: { message: 'this client is already dictating' } },
          generation: 5,
          surface: 'composer',
        },
      },
    });
    expect(mic.stopped, "another generation's refusal does not end this take").toBe(false);
    expect(w.ended()).toBe(0);
  });

  it("keeps recording when another surface's refused start answers a take that never ran", () => {
    const connection = fakeConnection();
    const { mic, w } = startTake(connection);

    // A second start refused while this take is live: the refusal answers a
    // start that never ran, and it names the surface that asked. Releasing
    // here stops the capture and leaves the server's take recording with no
    // frames.
    connection.push({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SEAT,
          outcome: { refused: { message: 'this client is already dictating' } },
          generation: 0,
          surface: 'review',
        },
      },
    });
    expect(mic.stopped, "another surface's refusal is not this take's end").toBe(false);
    expect(w.ended(), 'and the take is not over on this side').toBe(0);
  });

  it('lets go when its own refused start answers a take that never ran', () => {
    const connection = fakeConnection();
    const { mic, w } = startTake(connection);

    // The refusal names this take's own surface, so it is this take's end:
    // nothing else will ever end a start the server refused.
    connection.push({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SEAT,
          outcome: { refused: { message: 'this client is already dictating' } },
          generation: 0,
          surface: 'composer',
        },
      },
    });
    expect(mic.stopped, 'the refused take is let go of').toBe(true);
    expect(w.ended(), 'and the take is over on this side').toBe(1);
  });

  it('lets go when a refusal names a null surface, as Option::None sends it', () => {
    // Rust's `Option<String>` serialises `None` as `null`, not as an absent
    // field; a refusal with either is this take's.
    const cases: { message: string; surface: null | undefined }[] = [
      { message: "a null surface is this take's", surface: null },
      { message: "a refusal with no surface is this take's", surface: undefined },
    ];
    for (const { message, surface } of cases) {
      const connection = fakeConnection();
      const { mic, w } = startTake(connection);
      const refusal = {
        key: SEAT,
        outcome: { refused: { message: 'this client is already dictating' } },
        generation: 0,
      };
      connection.push({
        kind: 'update',
        update:
          surface === undefined
            ? { dictate_ended: refusal }
            : { dictate_ended: { ...refusal, surface } },
      });
      expect(mic.stopped, message).toBe(true);
      expect(w.ended()).toBe(1);
    }
  });

  it('lets go when a landed take ends', () => {
    const connection = fakeConnection();
    const { mic, w } = startTake(connection);

    // A landed outcome is not a refusal, so the surface it names does not
    // scope it: the seat's take is over and the capture is let go of.
    connection.push({
      kind: 'update',
      update: { dictate_started: { key: SEAT, floor_db: -50, generation: 1 } },
    });
    connection.push({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SEAT,
          outcome: { landed: { text: 'hello', truncated: false } },
          generation: 1,
          surface: 'review',
        },
      },
    });
    expect(mic.stopped, 'a landed take is over, so the capture is let go of').toBe(true);
    expect(w.ended()).toBe(1);
  });

  it("ignores another seat's ending", () => {
    const connection = fakeConnection();
    const { mic, w } = startTake(connection);

    connection.push({
      kind: 'update',
      update: {
        dictate_ended: {
          key: { org: 'TestOrg', project: 'proj', label: 'thread' },
          outcome: 'cancelled',
          generation: 1,
        },
      },
    });
    expect(mic.stopped).toBe(false);
    expect(w.ended()).toBe(0);
  });

  it('carries the input the stream resolved to, when the source reports one', () => {
    const connection = fakeConnection();
    const namedMic = { ...fakeMic(), resolved: { id: 'mic-2', label: 'Shure SM7B' } };
    const { take: named } = startTake(connection, {}, namedMic);
    expect(named.resolved, 'the panel learns the default from this').toEqual({
      id: 'mic-2',
      label: 'Shure SM7B',
    });

    const { take: bare } = startTake(connection);
    expect(bare.resolved, 'a source that reports none leaves it unknown').toBeNull();
  });
});

describe('a take whose socket is down', () => {
  it('holds its frames and starts when the socket returns', () => {
    const connection = fakeConnection(false);
    const { mic } = startTake(connection);

    expect(connection.sent, 'nothing is dispatched into a closed socket').toHaveLength(0);
    mic.onFrame?.(encodeFrame([0.5]));
    mic.onFrame?.(encodeFrame([0.25]));
    expect(connection.frames).toHaveLength(0);

    connection.move('open');
    expect(connection.sent[0]).toEqual({
      dictate_stream: { key: SEAT, options: DEFAULT_AXES, surface: 'composer' },
    });
    expect(connection.frames, 'both held frames go, in the order spoken').toEqual([
      encodeFrame([0.5]),
      encodeFrame([0.25]),
    ]);
  });

  it('submits a release that lands once the socket is back', () => {
    vi.useFakeTimers();
    try {
      const connection = fakeConnection(false);
      const { take, mic, w } = startTake(connection);

      mic.onFrame?.(encodeFrame([0.5]));
      mic.tail = encodeFrame([0.25]);
      take.stop(true);
      expect(w.lines, 'the wait is not over yet').toHaveLength(0);

      connection.move('open');
      expect(connection.sent[1], 'the release follows the start, tail included').toEqual({
        dictate_stop: { key: SEAT, submit: true },
      });
      expect(connection.frames).toHaveLength(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it('abandons with its own line when the connection never returns', () => {
    vi.useFakeTimers();
    try {
      const connection = fakeConnection(false);
      const { take, mic, w } = startTake(connection);

      take.stop(true);
      vi.advanceTimersByTime(RELEASE_WAIT_MS + 10);
      expect(w.lines).toEqual([WENT_UNSENT]);
      expect(w.ended()).toBe(1);
      expect(mic.stopped).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * The microphone goes at the GESTURE, not at the end of the wait.
   *
   * A submit with the socket down is held for a connection that may take
   * seconds to arrive, and the whole point of that wait is to SEND what was
   * captured - not to keep capturing. A release that only stopped the
   * microphone when the wait resolved would record past the reader's hand
   * for the length of it.
   */
  it("lets go of the microphone at the gesture, not at the wait's end", () => {
    const connection = fakeConnection(false);
    const { take, mic } = startTake(connection);

    take.stop(true);
    expect(mic.stopped, 'the release must end the recording there and then').toBe(true);
    take.release();
  });
});

describe('the line a microphone that would not open leaves', () => {
  /**
   * The desktop's capture names what it knows: a device id that is gone, a
   * device that will not open, and what else the machine offers. That is the
   * reader's to act on, so it is not flattened into the generic line the
   * browser's unnamed failures get.
   */
  it("keeps the shell's own words about the device", () => {
    expect(
      microphoneLine('no input device named "coreaudio:gone" (available: coreaudio:built-in)'),
    ).toBe(
      'no input device named "coreaudio:gone" (available: coreaudio:built-in) \u{b7} dictation did not start',
    );
  });

  it('reads a browser refusal by its name, and an empty reason not at all', () => {
    expect(microphoneLine(new DOMException('denied', 'NotAllowedError'))).toContain(
      'the microphone was refused',
    );
    expect(microphoneLine('  ')).toBe('the microphone did not open \u{b7} dictation did not start');
  });
});
