// @vitest-environment jsdom
import { describe, expect, it, vi } from 'vitest';

import {
  noteAsk,
  noteSnapshot,
  noteSubscribeWritten,
  peekAsk,
  perfProbe,
  perfSink,
  perfSubjectKey,
  perfSurface,
  seatLabel,
  setPerfSocket,
  startPerfProbe,
  takeAsk,
  type PerfRecord,
} from './perf';
import { subjectKey, type Subject } from './protocol';

/**
 * **jsdom answers `hasFocus()` from the last focused element, and these tests
 * create none**, so a page that is focused in the world would read unfocused
 * here. The probe's boot reading asks the page, so the harness owns the
 * answer, and a boot case overrides it.
 */
const focus = vi.spyOn(document, 'hasFocus').mockReturnValue(true);

/** A `pageshow` the browser marks as a bfcache restore; jsdom has no constructor. */
function bfcacheRestore(): void {
  const event = new Event('pageshow');
  Object.defineProperty(event, 'persisted', { value: true });
  window.dispatchEvent(event);
}

/**
 * The probe's clock and frame source, driven by the test.
 *
 * The core is injected with these rather than reaching for `performance` and
 * `requestAnimationFrame` itself, which is the whole reason a known slow
 * frame can be produced here instead of hoped for on a machine.
 */
function harness(
  options: { summaryIntervalMs?: number; focused?: boolean; realAttention?: boolean } = {},
) {
  focus.mockReturnValue(options.focused ?? true);
  const records: PerfRecord[][] = [];
  let clock = 1_000;
  const callbacks: { run: () => void; live: boolean }[] = [];
  let longTask: ((ms: number, name: string) => void) | null = null;
  let heartbeat: ((lateMs: number) => void) | null = null;
  let heartbeatFailed: ((why: string) => void) | null = null;
  let visibility: ((hidden: boolean) => void) | null = null;
  let attention: ((watching: boolean) => void) | null = null;
  const deferred: (() => void)[] = [];
  let cancelled = false;

  const probe = perfProbe({
    now: () => clock,
    schedule: (cb) => {
      const entry = { run: cb, live: true };
      callbacks.push(entry);
      return () => {
        entry.live = false;
        cancelled = true;
      };
    },
    observeLongTasks: (cb) => {
      longTask = cb;
      return () => {
        longTask = null;
      };
    },
    observeHeartbeat: (cb, failed) => {
      heartbeat = cb;
      heartbeatFailed = failed;
      return () => {
        heartbeat = null;
        heartbeatFailed = null;
      };
    },
    observeVisibility: (cb) => {
      visibility = cb;
      return () => {
        visibility = null;
      };
    },
    ...(options.realAttention === true
      ? {}
      : {
          observeAttention: (cb: (watching: boolean) => void) => {
            attention = cb;
            return () => {
              attention = null;
            };
          },
        }),
    // The record for a slow frame is written one macrotask after it, so a
    // test owns that turn: `settle()` runs every deferred callback.
    defer: (cb) => {
      deferred.push(cb);
    },
    sink: (batch) => {
      records.push(batch);
    },
    ...(options.summaryIntervalMs === undefined
      ? {}
      : { summaryIntervalMs: options.summaryIntervalMs }),
  });
  // The order main.ts has: the probe starts at boot, and the router wires
  // the route a moment later - so the run line's reading is boot's own.
  probe.start();

  /** One frame's arrival, `ms` after the previous one. */
  const frame = (ms: number) => {
    clock += ms;
    const entry = callbacks.find((candidate) => candidate.live);
    if (entry === undefined) throw new Error('no frame is scheduled');
    entry.live = false;
    entry.run();
  };

  /** Move the test's clock without a frame: a mark's own timestamp. */
  const advance = (ms: number) => {
    clock += ms;
  };

  return {
    probe,
    frame,
    advance,
    records,
    longTask: (ms: number, name = 'self') => longTask?.(ms, name),
    beat: (lateMs = 5) => heartbeat?.(lateMs),
    failHeartbeat: (why = '') => heartbeatFailed?.(why),
    /** The page's visibility changing, as the browser reports it. */
    hidden: (hidden: boolean) => visibility?.(hidden),
    /** Whether the page is being watched: visible, and with focus. */
    watching: (watching: boolean) => attention?.(watching),
    /** How many frame callbacks are waiting to run: one chain is one. */
    get liveFrames() {
      return callbacks.filter((entry) => entry.live).length;
    },
    /** Whether a frame callback is waiting to run. */
    get scheduled() {
      return callbacks.some((entry) => entry.live);
    },
    /** The macrotask turn the slow frame's record is written on. */
    settle: () => {
      for (let cb = deferred.shift(); cb !== undefined; cb = deferred.shift()) cb();
    },
    get beating() {
      return heartbeat !== null;
    },
    get cancelled() {
      return cancelled;
    },
  };
}

describe('the web page sink', () => {
  function mark(ts: number): PerfRecord {
    return { schema: 'forge-perf/v1', kind: 'frame', run_id: 'run', ts_ms: ts };
  }

  /// **A page with no shell posts its batch over the connection it has**:
  /// one batch per turn, and the connection answers whether it went.
  it('posts one batch per turn over the socket', async () => {
    const posted: PerfRecord[][] = [];
    setPerfSocket((records) => {
      posted.push(records);
      return true;
    });
    try {
      const sink = perfSink();
      sink([mark(1)]);
      sink([mark(2)]);
      await Promise.resolve();
      expect(posted, 'a turn is one batch, not one write per record').toHaveLength(1);
      expect(posted[0]?.map((record) => record.ts_ms)).toEqual([1, 2]);
    } finally {
      setPerfSocket(null);
    }
  });

  /// **A batch posted while the connection is down is dropped, not queued**:
  /// a page that hoards records through an outage measures its own backlog.
  it('drops a batch the connection could not take', async () => {
    const posted: PerfRecord[][] = [];
    setPerfSocket((records) => {
      posted.push(records);
      return false;
    });
    try {
      const sink = perfSink();
      sink([mark(1)]);
      await Promise.resolve();
      sink([mark(2)]);
      await Promise.resolve();
      expect(posted, 'the refused batch is not carried into the next one').toEqual([
        [mark(1)],
        [mark(2)],
      ]);
    } finally {
      setPerfSocket(null);
    }
  });

  /// **No connection at all is silence**, never a throw into a render path.
  it('drops a batch when no connection was ever set', async () => {
    setPerfSocket(null);
    expect(() => perfSink()([mark(1)])).not.toThrow();
    await Promise.resolve();
  });

  /// **The run's own line is not a loss**: the probe starts at module load,
  /// before any socket exists, so `run_started` waits for the first one and
  /// a web log never opens mid-story.
  it('holds the run line until a connection carries it', async () => {
    const line: PerfRecord = {
      schema: 'forge-perf/v1',
      kind: 'run_started',
      run_id: 'run',
      ts_ms: 1,
    };
    setPerfSocket(null);
    perfSink()([line]);
    await Promise.resolve();
    const posts: PerfRecord[][] = [];
    try {
      setPerfSocket((records) => {
        posts.push(records);
        return true;
      });
      expect(posts, 'the opening line goes with the connection').toEqual([[line]]);
    } finally {
      setPerfSocket(null);
    }
  });
});

describe('the frame probe', () => {
  it('opens its log with a run line carrying the boot reading', () => {
    const h = harness();
    const first = h.records.flat()[0];
    expect(first?.kind).toBe('run_started');
    expect(first?.schema).toBe('forge-perf/v1');
    expect(first?.run_id).toBeTruthy();
    expect(first?.version).toBeTruthy();
    // The router wires the route after this line, so null is boot's own
    // reading rather than a missing field.
    expect(first?.surface).toBeNull();
    expect(first?.session).toBeNull();

    // And once the route IS wired, the frames carry it.
    h.probe.setSurface('connect', null);
    h.frame(16);
    h.frame(120);
    h.settle(); // the slow frame's record lands on the next macrotask
    const frame = h.records.flat().find((record) => record.kind === 'frame');
    expect(frame?.surface).toBe('connect');
  });

  it('records a slow frame and nothing for the fast ones between', () => {
    const h = harness();
    h.probe.setSurface('session', 'forge/orchestrator');
    h.frame(16);
    h.frame(16);
    h.frame(120);
    h.settle();

    const frames = h.records.flat().filter((record) => record.kind === 'frame');
    expect(frames).toHaveLength(1);
    expect(frames[0]?.ms).toBe(120);
    expect(frames[0]?.surface).toBe('session');
    expect(frames[0]?.session).toBe('forge/orchestrator');
    expect(frames[0]?.frame).toBe(3);
  });

  it('counts the threshold itself as slow, the way the terminal does', () => {
    const h = harness();
    h.frame(49.9);
    expect(h.records.flat().filter((record) => record.kind === 'frame')).toHaveLength(0);
    h.frame(50);
    h.settle();
    expect(h.records.flat().filter((record) => record.kind === 'frame')).toHaveLength(1);

    // The tick's own gate is the same rule: exactly 50 ms is written.
    const t = harness();
    t.frame(16);
    t.probe.noteClockTick('forge/orchestrator');
    t.frame(50);
    t.settle();
    const ticks = t.records.flat().filter((record) => record.kind === 'tick');
    expect(ticks, 'a tick at the threshold is written').toHaveLength(1);
    expect(ticks[0]?.ms, 'and its span is the threshold itself').toBe(50);
  });

  /**
   * **The record names the write it measured, not the route that drew next**
   * (#2782): the seat, the surface and the span are the write's.
   */
  it('names a slow page-clock tick, the seat it was made on, and its cost', () => {
    const h = harness();
    h.probe.setSurface('session', 'Busytools/busymail/orchestrator');
    h.frame(16);
    // **The tick lands between frames**, as a 30 s clock does: the span it
    // costs is from its own write, not from the previous frame.
    h.advance(24);
    h.probe.noteClockTick('Busytools/busymail/orchestrator');
    // A real route and seat move before the frame lands: the tick belongs to
    // the pair that wrote it, not to whatever drew next.
    h.probe.setSurface('review', 'Busytools/forge/orchestrator');
    h.frame(1_100);
    h.settle();

    const tick = h.records.flat().find((record) => record.kind === 'tick');
    expect(tick?.ms, 'the span runs from the write, not the previous frame').toBe(1_100);
    expect(tick?.session, 'the seat is the one the write was made on').toBe(
      'Busytools/busymail/orchestrator',
    );
    expect(tick?.surface, 'the surface is the one the write was made on').toBe('session');
    expect(tick?.hidden, 'no visibility event crossed this tick').toBe(false);
  });

  it('leaves a fast page-clock tick unwritten, and spends it', () => {
    const h = harness();
    h.frame(16);
    h.advance(16);
    h.probe.noteClockTick('forge/orchestrator');
    h.frame(16);
    // The pending tick is spent by the fast frame that landed on it: a later
    // slow frame must not write it with the idle span.
    h.advance(100);
    h.frame(1_100);
    h.settle();
    expect(
      h.records.flat().filter((record) => record.kind === 'tick'),
      'a fast tick writes nothing, and a later slow frame does not revive it',
    ).toHaveLength(0);
  });

  /**
   * **A tick whose span crossed a hidden window is not a cost**: the page
   * produced no frames, so the record names the hidden period the way a slow
   * frame's does and a reader can discount it.
   */
  it('names a tick that spanned a hidden window as hidden', () => {
    const h = harness();
    h.frame(16);
    h.advance(16);
    h.probe.noteClockTick('Busytools/busymail/orchestrator');
    h.hidden(true);
    h.advance(5_000);
    h.hidden(false);
    h.advance(16);
    h.frame(16);
    h.settle();

    const tick = h.records.flat().find((record) => record.kind === 'tick');
    expect(tick?.hidden, 'a tick whose frame landed after a hidden window is named as one').toBe(
      true,
    );
  });

  /**
   * **A tick written while the frame loop was already dead cannot claim the
   * dead period**: the frame before the write is not recent, so the span is
   * not the write's cost. A slow but alive page still pays for its tick.
   */
  it('drops a tick the frame before it did not follow', () => {
    const h = harness();
    h.frame(16);
    h.advance(5_000);
    h.probe.noteClockTick('Busytools/busymail/orchestrator');
    h.frame(100);
    h.settle();

    expect(
      h.records.flat().filter((record) => record.kind === 'tick'),
      'a tick inside an already-dead frame period writes nothing',
    ).toHaveLength(0);

    // A 10 fps page is slow, not dead: 100 ms after its last frame is inside
    // the dead-loop bound, so the tick is written.
    const slow = harness();
    slow.frame(100);
    slow.advance(100);
    slow.probe.noteClockTick('Busytools/busymail/orchestrator');
    slow.frame(200);
    slow.settle();
    const tick = slow.records.flat().find((record) => record.kind === 'tick');
    expect(tick?.ms, 'a slow page still pays for a tick it followed').toBe(200);
  });

  it('summarises a window even when nothing in it was slow', () => {
    const h = harness({ summaryIntervalMs: 100 });
    h.frame(16);
    h.frame(16);
    h.frame(200);
    h.frame(16);

    const summaries = h.records.flat().filter((record) => record.kind === 'summary');
    // The window covers the frames up to the one that crossed the interval,
    // the same count-then-check rule the view this client replaced applied.
    expect(summaries).toHaveLength(1);
    expect(summaries[0]?.frames).toBe(3);
    expect(summaries[0]?.slow).toBe(1);
    expect(summaries[0]?.max_ms).toBe(200);
  });

  it('names the surface its window OPENED under, even when the seat changes inside it', () => {
    const h = harness({ summaryIntervalMs: 100 });
    h.probe.setSurface('home', null);
    h.frame(60);
    h.frame(60); // window 1 is summarised here; window 2 opens under `home`.

    // The switch lands INSIDE window 2, before its crossing.
    h.probe.setSurface('session', 'Busytools/forge/orchestrator');
    h.frame(120); // window 2's crossing: its summary must still say `home`.
    h.settle();

    const summaries = h.records.flat().filter((record) => record.kind === 'summary');
    expect(summaries).toHaveLength(2);
    expect(summaries[0]?.surface, 'window 1 opened at boot, before the route was wired').toBeNull();
    expect(
      summaries[1]?.surface,
      'the summary says where its window opened, not where it closed',
    ).toBe('home');
    expect(summaries[1]?.session).toBeNull();

    // The frame after the switch carries where IT happened.
    const frames = h.records.flat().filter((record) => record.kind === 'frame');
    const after = frames[frames.length - 1];
    expect(after?.ms).toBe(120);
    expect(after?.surface).toBe('session');
    expect(after?.session).toBe('Busytools/forge/orchestrator');
  });

  it('lands the open window when stopped, the terminal rule at shutdown', () => {
    const h = harness();
    h.frame(16);
    h.frame(16);
    h.probe.stop();

    const summaries = h.records.flat().filter((record) => record.kind === 'summary');
    expect(summaries).toHaveLength(1);
    expect(summaries[0]?.frames, 'a partial window is not dropped').toBe(2);
  });

  it('carries a long task with its own name', () => {
    const h = harness();
    h.probe.setSurface('home', null);
    h.longTask(90, 'self');

    const tasks = h.records.flat().filter((record) => record.kind === 'longtask');
    expect(tasks).toHaveLength(1);
    expect(tasks[0]?.ms).toBe(90);
    expect(tasks[0]?.name).toBe('self');
    expect(tasks[0]?.surface).toBe('home');
  });

  it('stops measuring where it was told to', () => {
    const h = harness();
    h.probe.stop();
    expect(h.cancelled).toBe(true);
  });

  /**
   * **A slow frame's record waits one macrotask, and takes the burst with
   * it** (#2374). A blocked gap's queued ticks are delivered AFTER the frame
   * callback that measured the gap - the defect this test pins: feeding the
   * burst between the frame and the flush, as the engine does, must still
   * land every tick of it on the record, with the WORST lateness (the burst
   * is fed oldest-first so a last-wins reading fails).
   */
  it('writes the slow record after the burst lands, with its beats and worst lateness', () => {
    const h = harness();
    h.probe.setSurface('session', 'Busytools/forge/orchestrator');

    h.beat(3);
    h.beat(7);
    h.frame(16);
    expect(h.records.flat().filter((record) => record.kind === 'frame')).toHaveLength(0);

    // The gap is measured first…
    h.frame(5000);
    // …and the blocked thread's queued ticks are delivered right after it.
    h.beat(2400);
    h.beat(1200);
    h.beat(2);
    h.settle();

    const frames = h.records.flat().filter((record) => record.kind === 'frame');
    expect(frames).toHaveLength(1);
    expect(frames[0]?.worker_beats, 'the burst is on the record too').toBe(3);
    expect(frames[0]?.worker_max_late_ms, 'the WORST lateness, not the last one').toBe(2400);
    expect(frames[0]?.worker_expected_beats, 'five ticks were due over five seconds').toBe(5);
    expect(frames[0]?.worker_tick_ms, 'and the tick it is read against').toBe(1000);
  });

  /**
   * **A gap without the window's visibility reads as a freeze either way.**
   * A hidden document is not being painted at all - WebKit stops producing
   * frames - and `client/src/paint.ts` already reads `document.hidden` for
   * exactly that reason. The slow-frame record says which it was, so a
   * multi-second gap on an occluded window is not read as a stuck thread.
   */
  it("says whether the slow frame's gap overlapped a hidden period", () => {
    const h = harness();
    // The first frame has no gap to measure: the baseline frame is the one
    // the slow one is read against.
    h.frame(16);
    h.hidden(true);
    // **No frames land while hidden - that is the shape being recorded.** The
    // page returns and the first frame after it measures the whole gap, by
    // which time `document.hidden` already reads false.
    h.advance(5_000);
    h.hidden(false);
    h.advance(16);
    h.frame(16);
    h.settle();
    const hidden = h.records.flat().find((record) => record.kind === 'frame');
    expect(hidden?.hidden, 'a gap that overlapped a hidden window is named as one').toBe(true);

    // A gap that stayed visible says so.
    h.frame(16);
    h.frame(120);
    h.settle();
    const shown = h.records.flat().filter((record) => record.kind === 'frame')[1];
    expect(shown?.hidden, 'and a gap on a painting window says it was not hidden').toBe(false);
  });

  /**
   * **The frame loop is the page's one continuous rAF, and it stops when
   * nobody is watching.** Left running behind a locked screen or a hidden
   * window it schedules a frame every refresh for a page no one can see -
   * measured 2026-11-09: 603 frames in a 10 s window with the screen locked.
   * The attention port is visibility plus focus: a hidden window or tab, and
   * the focus loss the desktop window reports when the screen locks.
   */
  it('schedules no frame while the page is not being watched', () => {
    const h = harness();
    h.frame(16);
    expect(h.scheduled, 'the loop runs while the page is watched').toBe(true);

    h.watching(false);
    expect(h.scheduled, 'no frame waits behind a locked screen or a hidden window').toBe(false);
  });

  /**
   * **The first frame back measures the away period, and names it a gate.**
   * A gap read as a freeze is the thing the hidden flag exists to prevent,
   * and this one was produced on purpose: the frame loop stopped rather than
   * the thread blocking, so the resume frame carries the whole span with
   * `hidden`, the same way a hidden window's gap does.
   */
  it('resumes when the page is watched again, naming the away gap as gated', () => {
    const h = harness();
    h.frame(16);
    h.watching(false);
    h.advance(5_000);
    h.watching(true);
    expect(h.scheduled, 'the loop is back').toBe(true);

    h.frame(16);
    h.settle();
    const framed = h.records.flat().filter((record) => record.kind === 'frame');
    expect(framed, 'the away period is one slow record, not a burst').toHaveLength(1);
    expect(framed[0]?.ms, 'the whole away period is the first frame back').toBe(5_016);
    expect(framed[0]?.hidden, 'and it is a gate, not a blocked thread').toBe(true);

    h.frame(16);
    expect(h.scheduled, 'the loop keeps running afterwards').toBe(true);
  });

  /**
   * **A page that boots visible but unfocused schedules nothing.** The boot
   * reading is the page's own answer - the question `Shell.svelte` seeds its
   * notification state with - and no event corrects a window that never had
   * focus, so a login item or an OS restore would otherwise run the loop for
   * the whole unfocused period.
   */
  it('schedules no frame when the page boots visible but unfocused', () => {
    const h = harness({ focused: false });
    expect(h.scheduled, 'an unfocused boot schedules nothing').toBe(false);

    h.watching(true);
    expect(h.scheduled, 'a focus report arms the loop').toBe(true);
  });

  /**
   * **An initial `pageshow` must not undo the boot reading.** It fires on
   * every load, after `startPerfProbe`, so arming on it would run the loop
   * for an unfocused window exactly as the boot read just refused to.
   */
  it('does not arm an unfocused boot from the initial pageshow', () => {
    const h = harness({ focused: false, realAttention: true });
    try {
      expect(h.scheduled, 'an unfocused boot schedules nothing').toBe(false);
      window.dispatchEvent(new Event('pageshow'));
      expect(h.scheduled, 'the initial pageshow is not a restore').toBe(false);
    } finally {
      h.probe.stop();
    }
  });

  /** **A hidden boot schedules nothing either**, and the first report arms it. */
  it('schedules no frame when the page boots hidden', () => {
    const hidden = vi.spyOn(document, 'hidden', 'get').mockReturnValue(true);
    try {
      const h = harness();
      expect(h.scheduled, 'a hidden boot schedules nothing').toBe(false);

      hidden.mockReturnValue(false);
      h.watching(true);
      expect(h.scheduled, 'the first report arms it').toBe(true);
    } finally {
      hidden.mockRestore();
    }
  });

  /**
   * **The real listeners are the pause**, not only the state machine they
   * feed: a blur must stop the loop, focus and a visible visibilitychange
   * must start it, and a stop must take the listeners away.
   */
  it('pauses on the real blur and resumes on the real focus and visibility', () => {
    const hidden = vi.spyOn(document, 'hidden', 'get').mockReturnValue(false);
    try {
      const h = harness({ realAttention: true });
      expect(h.scheduled, 'a watched boot runs the loop').toBe(true);

      window.dispatchEvent(new Event('blur'));
      expect(h.scheduled, 'blur stops the loop').toBe(false);

      window.dispatchEvent(new Event('focus'));
      expect(h.scheduled, 'focus restarts it').toBe(true);

      hidden.mockReturnValue(true);
      document.dispatchEvent(new Event('visibilitychange'));
      expect(h.scheduled, 'a hidden document stops it').toBe(false);

      // An initial `pageshow` is not a restore, and a restore reads focus.
      hidden.mockReturnValue(false);
      window.dispatchEvent(new Event('pageshow'));
      expect(h.scheduled, 'the initial pageshow is not a restore').toBe(false);

      focus.mockReturnValue(false);
      bfcacheRestore();
      expect(h.scheduled, 'a persisted restore without focus stays paused').toBe(false);

      focus.mockReturnValue(true);
      bfcacheRestore();
      expect(h.scheduled, 'a persisted restore with focus arms it').toBe(true);

      hidden.mockReturnValue(true);
      document.dispatchEvent(new Event('visibilitychange'));
      expect(h.scheduled, 'hidden again stops it').toBe(false);

      hidden.mockReturnValue(false);
      document.dispatchEvent(new Event('visibilitychange'));
      expect(h.scheduled, 'a visible, focused document restarts it').toBe(true);

      h.probe.stop();
      window.dispatchEvent(new Event('blur'));
      window.dispatchEvent(new Event('focus'));
      expect(h.scheduled, 'a stopped probe takes its listeners away').toBe(false);
    } finally {
      hidden.mockRestore();
    }
  });

  /** **A stopped probe is unsubscribed**, so no later report re-arms it. */
  it('does not restart from a report after stop', () => {
    const h = harness();
    h.probe.stop();
    h.watching(false);
    h.watching(true);
    expect(h.scheduled, 'a stopped probe is unsubscribed').toBe(false);
  });

  /** **One chain, never two**: a second arm on one return doubles the loop. */
  it('keeps one frame chain across repeated pause and resume cycles', () => {
    const h = harness();
    expect(h.liveFrames, 'one chain while watched').toBe(1);
    h.watching(true);
    expect(h.liveFrames, 'a repeated watched report adds none').toBe(1);
    h.watching(false);
    expect(h.liveFrames, 'none while paused').toBe(0);
    h.watching(true);
    expect(h.liveFrames, 'one on the return').toBe(1);
    h.watching(false);
    expect(h.liveFrames, 'none on the second pause').toBe(0);
    h.watching(true);
    expect(h.liveFrames, 'one on the second return').toBe(1);
  });

  /**
   * **A summary and a quiet say when their span crossed a gated period.**
   * Both carry the away time in their own span, so without the flag a reader
   * has only an adjacent frame record to attribute it to.
   */
  it('marks a summary and a quiet whose span crossed an away period', () => {
    const h = harness({ summaryIntervalMs: 1_000 });
    h.frame(16);
    h.probe.noteConversationOpened('seat');
    h.probe.noteDrawn('conversation');
    h.watching(false);
    h.advance(5_000);
    h.watching(true);
    h.frame(16);
    h.settle();
    h.frame(16);

    const summary = h.records.flat().find((record) => record.kind === 'summary');
    expect(summary?.hidden, 'the summary window crossed the away period').toBe(true);
    const quiet = h.records.flat().find((record) => record.kind === 'quiet');
    expect(quiet?.hidden, 'the open crossed the away period').toBe(true);

    // A span nobody was away for says so.
    const plain = harness({ summaryIntervalMs: 1_000 });
    plain.frame(16);
    plain.advance(1_100);
    plain.frame(16);
    plain.settle();
    plain.probe.noteConversationOpened('seat');
    plain.probe.noteDrawn('conversation');
    plain.frame(16);

    const watched = plain.records.flat().find((record) => record.kind === 'summary');
    expect(watched?.hidden, 'a watched window is not marked').toBe(false);
    const plainQuiet = plain.records.flat().find((record) => record.kind === 'quiet');
    expect(plainQuiet?.hidden, 'an open nobody was away for is not marked').toBe(false);
  });

  /**
   * **A repeated watched report is not a return.** One comeback fires focus
   * and visibilitychange; re-stamping the return on the second would mark
   * the next ordinary gap as a gated one.
   */
  it('does not treat a repeated watched report as an away period', () => {
    const h = harness();
    h.frame(16);
    h.advance(500);
    h.watching(true);
    h.advance(100);
    h.frame(120);
    h.settle();

    const framed = h.records.flat().filter((record) => record.kind === 'frame');
    expect(framed[0]?.hidden, 'the gap crossed no away period').toBe(false);
  });

  /**
   * **The ticks that arrived BEFORE the slow frame keep their worst
   * lateness.** A last-wins reading survives the post-frame burst alone; a
   * descending pre-frame burst (2,400 then 2) fails it.
   */
  it('keeps the worst lateness of a pre-frame burst', () => {
    const h = harness();
    h.frame(16);
    h.beat(2400);
    h.beat(2);
    h.frame(5000);
    h.settle();

    const frames = h.records.flat().filter((record) => record.kind === 'frame');
    expect(frames[0]?.worker_beats).toBe(2);
    expect(frames[0]?.worker_max_late_ms, 'the worst, not the last').toBe(2400);
  });

  /** **A second slow frame before the deferred write does not drop it.** */
  it('writes both records when a second slow frame arrives before the flush', () => {
    const h = harness();
    h.frame(16);
    h.frame(200); // slow 1: its record waits a macrotask…
    h.frame(200); // …and slow 2 arrives first
    h.settle();

    const frames = h.records.flat().filter((record) => record.kind === 'frame');
    expect(frames, 'neither slow frame is lost').toHaveLength(2);
  });

  /** **A fast frame with no record waiting starts the counters over.** */
  it('does not carry a fast frame with a beat into the next slow gap', () => {
    const h = harness();
    h.frame(16);
    h.beat(5); // lands during a fast frame…
    h.frame(16);
    h.frame(5000); // …which must not be on this gap's record
    h.settle();

    const frames = h.records.flat().filter((record) => record.kind === 'frame');
    expect(frames[0]?.worker_beats, 'the normal-cadence beat belongs to no gap').toBe(0);
  });

  /** **A record still waiting when the probe stops is written, not lost.** */
  it('writes a waiting slow record on stop', () => {
    const h = harness();
    h.frame(16);
    h.frame(5000);
    h.probe.stop();

    const frames = h.records.flat().filter((record) => record.kind === 'frame');
    expect(frames, 'the deferred record lands at shutdown').toHaveLength(1);
  });

  /** The expected count is the FLOOR of the gap's tick periods. */
  it('counts expected beats by whole tick periods', () => {
    const h = harness();
    h.frame(16);
    h.frame(60); // a slow gap shorter than a tick: no tick was due
    h.settle();
    h.frame(2999);
    h.settle();

    const frames = h.records.flat().filter((record) => record.kind === 'frame');
    expect(frames).toHaveLength(2);
    expect(frames[0]?.worker_expected_beats, 'a sub-tick gap expects none').toBe(0);
    expect(frames[1]?.worker_expected_beats, '2,999 ms is two whole periods').toBe(2);
  });

  /** **The seat is captured with the gap**: a route move before the deferred
   *  write does not re-attribute the record. */
  it('names the seat the gap happened on, even after the page moved', () => {
    const h = harness();
    h.probe.setSurface('session', 'Busytools/forge/orchestrator');
    h.frame(16);
    h.frame(5000);
    h.probe.setSurface('session', 'Busytools/forge/embed-b-plan');
    h.settle();

    const frames = h.records.flat().filter((record) => record.kind === 'frame');
    expect(frames[0]?.session, 'the gap happened on the orchestrator seat').toBe(
      'Busytools/forge/orchestrator',
    );
  });

  /** **since-beat is absent before the first tick**: there is no arrival to
   *  measure from, and a zero would invent one. */
  it('leaves since-beat absent before the first tick lands', () => {
    const h = harness();
    h.frame(16);
    h.frame(5000); // no beat has ever arrived
    h.settle();

    const frames = h.records.flat().filter((record) => record.kind === 'frame');
    expect(frames[0]?.worker_beats).toBe(0);
    expect(frames[0], 'no arrival to measure from').not.toHaveProperty('worker_since_beat_ms');
  });

  /**
   * **The suspended shape** (#2374): a page that resumes fires its ONE
   * overdue interval, so a long gap carries a single beat with the expected
   * count far above it - the reading that tells "suspended" from "ran".
   */
  it('says a resumed page carried one beat where twenty were due', () => {
    const h = harness();
    h.frame(16);
    h.frame(20_000);
    h.beat(0); // the overdue interval, fired once on resume
    h.settle();

    const frames = h.records.flat().filter((record) => record.kind === 'frame');
    expect(frames[0]?.worker_beats, 'one beat').toBe(1);
    expect(
      frames[0]?.worker_expected_beats,
      'against twenty due - the suspended shape, not a running page',
    ).toBe(20);
  });

  /**
   * **Zero beats says nothing over a short gap** (#2374): at one tick a
   * second, a gap shorter than a tick carries no beat by construction. The
   * record carries the time since the last arrival so a reader can tell
   * "nothing was due" from a page that stopped ticking - and the high
   * lateness of the previous frame must NOT leak into this one.
   */
  it('reports a zero-beat gap with its since-beat time, and no stale lateness', () => {
    const h = harness();
    h.frame(16); // baseline at 1016
    h.beat(1200); // the last arrival, at 1016
    h.frame(800); // this one carries the lateness…
    h.settle();

    h.frame(150); // …and this one lands 950 ms after the last beat: nothing due yet
    h.settle();

    const frames = h.records.flat().filter((record) => record.kind === 'frame');
    expect(frames).toHaveLength(2);
    expect(frames[1]?.worker_beats, 'no tick was due').toBe(0);
    expect(frames[1], 'a zero-beat frame invents no lateness').not.toHaveProperty(
      'worker_max_late_ms',
    );
    expect(frames[1]?.worker_since_beat_ms, 'and says how long since the last arrival').toBe(950);
  });

  /**
   * **A page with no Web Worker writes no evidence fields, rather than
   * zero.** This exercises the REAL port: this test environment has no
   * `Worker`, so the production path answers null and the fields stay
   * absent.
   */
  it('leaves the heartbeat fields absent where there is no worker', () => {
    const records: PerfRecord[][] = [];
    let clock = 1_000;
    const callbacks: (() => void)[] = [];
    const deferred: (() => void)[] = [];
    const probe = perfProbe({
      now: () => clock,
      schedule: (cb) => {
        callbacks.push(cb);
        return () => undefined;
      },
      observeLongTasks: () => () => undefined,
      defer: (cb) => {
        deferred.push(cb);
      },
      sink: (batch) => {
        records.push(batch);
      },
    });
    probe.start();
    const frame = (ms: number) => {
      clock += ms;
      callbacks.shift()?.();
    };
    frame(16);
    frame(5000);
    for (let cb = deferred.shift(); cb !== undefined; cb = deferred.shift()) cb();

    const started = records.flat().find((record) => record.kind === 'run_started');
    expect(started?.heartbeat, 'the run line says the page has no heartbeat').toBe(false);
    const slow = records.flat().filter((record) => record.kind === 'frame');
    expect(slow).toHaveLength(1);
    expect(slow[0]).not.toHaveProperty('worker_beats');
    expect(slow[0]).not.toHaveProperty('worker_max_late_ms');
    probe.stop();
  });

  /**
   * **A worker that fails to load is announced, never silent** (#2374): the
   * load errors arrive on the worker, not at the constructor, so the port
   * reports them - naming the event's own error - and the fields go ABSENT,
   * because a broken asset must not read as a page that stopped. One
   * record, once.
   */
  it('announces a worker that failed to load and omits the fields after it', () => {
    const h = harness();
    h.frame(16);
    h.failHeartbeat('SecurityError: blocked by the scheme');
    h.failHeartbeat('second error, another one is not a record');

    h.beat(5); // a beat that still somehow arrives must not revive the fields
    h.frame(5000);
    h.settle();

    const beats = h.records.flat().filter((record) => record.kind === 'heartbeat');
    expect(beats).toHaveLength(1);
    expect(beats[0]?.heartbeat, 'the record names the failure').toBe(false);
    expect(beats[0]?.name, "and carries the event's own error").toContain('SecurityError');
    const slow = h.records.flat().filter((record) => record.kind === 'frame');
    expect(slow[0], 'and the frame carries no beat evidence after it').not.toHaveProperty(
      'worker_beats',
    );
  });

  /** The run line says whether the page has a heartbeat at all. */
  it('says on the run line that a heartbeat is running', () => {
    const h = harness();
    const started = h.records.flat().find((record) => record.kind === 'run_started');
    expect(started?.heartbeat).toBe(true);
    expect(started?.worker_tick_ms).toBe(1000);
  });

  /** Stopping the probe disconnects the heartbeat with everything else. */
  it('stops the heartbeat where it was told to', () => {
    const h = harness();
    expect(h.beating).toBe(true);
    h.probe.stop();
    expect(h.beating, 'the worker is torn down with the probe').toBe(false);
  });

  /**
   * **The REAL port, below its no-Worker guard** (#2374): the engine's
   * worker is stubbed, so the listeners, the min-offset lateness and both
   * failure paths run as shipped. Two ticks 500 ms apart must report a
   * 500 ms worst lateness - a last-wins offset would report zero - and the
   * teardown must terminate the worker and drop its listeners.
   */
  it('runs the real port: min-offset lateness, and the worker torn down', () => {
    class FakeWorker {
      static last: FakeWorker | null = null;
      readonly listeners = new Map<string, Set<(event: unknown) => void>>();
      readonly terminate = vi.fn();
      constructor() {
        FakeWorker.last = this;
      }
      addEventListener(type: string, fn: (event: unknown) => void): void {
        const set = this.listeners.get(type) ?? new Set<(event: unknown) => void>();
        set.add(fn);
        this.listeners.set(type, set);
      }
      removeEventListener(type: string, fn: (event: unknown) => void): void {
        this.listeners.get(type)?.delete(fn);
      }
      emit(type: string, event: unknown): void {
        for (const fn of this.listeners.get(type) ?? []) fn(event);
      }
    }
    vi.stubGlobal('Worker', FakeWorker);
    let clock = 1_000;
    const nowSpy = vi.spyOn(performance, 'now').mockImplementation(() => clock);
    try {
      const records: PerfRecord[][] = [];
      const callbacks: (() => void)[] = [];
      const deferred: (() => void)[] = [];
      const probe = perfProbe({
        now: () => clock,
        schedule: (cb) => {
          callbacks.push(cb);
          return () => undefined;
        },
        observeLongTasks: () => () => undefined,
        defer: (cb) => {
          deferred.push(cb);
        },
        sink: (batch) => {
          records.push(batch);
        },
      });
      probe.start();
      const worker = FakeWorker.last;
      expect(worker, 'the real port constructed a Worker').not.toBeNull();
      const frame = (ms: number) => {
        clock += ms;
        callbacks.shift()?.();
      };
      frame(16); // the baseline frame
      // Two ticks as the engine sends them: the same worker stamp, the
      // second arriving 500 ms later.
      worker?.emit('message', { data: { t: 100 } }); // arrival 1_016: raw 916
      clock += 500;
      worker?.emit('message', { data: { t: 100 } }); // arrival 1_516: raw 1_416
      frame(5000);
      for (let cb = deferred.shift(); cb !== undefined; cb = deferred.shift()) cb();

      const slow = records.flat().filter((record) => record.kind === 'frame');
      expect(slow[0]?.worker_beats).toBe(2);
      expect(
        slow[0]?.worker_max_late_ms,
        'the second tick is 500 ms later than the first: min-offset keeps the first as zero',
      ).toBe(500);
      expect(slow[0]?.worker_expected_beats).toBe(5);

      probe.stop();
      expect(worker?.terminate, 'the worker is terminated on stop').toHaveBeenCalled();
      expect(worker?.listeners.get('message')?.size ?? 0, 'and its listeners are removed').toBe(0);
      expect(worker?.listeners.get('error')?.size ?? 0, 'the error listener goes with them').toBe(
        0,
      );
      expect(
        worker?.listeners.get('messageerror')?.size ?? 0,
        'and so does the messageerror one',
      ).toBe(0);
    } finally {
      nowSpy.mockRestore();
      vi.unstubAllGlobals();
    }
  });

  /**
   * **Every load-error shape announces, and the cause is read where the DOM
   * puts it** (#2374): a script error is an `ErrorEvent` whose name and
   * message sit on `error`; `messageerror` is a `MessageEvent` carrying
   * neither; a fetch or MIME failure is a plain `Event` with only its type.
   * One record per run, because one failure ends the heartbeat for the page.
   */
  it('announces a worker load failure for every real error shape', () => {
    class FailingWorker {
      static last: FailingWorker | null = null;
      readonly listeners = new Map<string, Set<(event: unknown) => void>>();
      readonly terminate = vi.fn();
      constructor() {
        FailingWorker.last = this;
      }
      addEventListener(type: string, fn: (event: unknown) => void): void {
        const set = this.listeners.get(type) ?? new Set<(event: unknown) => void>();
        set.add(fn);
        this.listeners.set(type, set);
      }
      removeEventListener(type: string, fn: (event: unknown) => void): void {
        this.listeners.get(type)?.delete(fn);
      }
      emit(type: string, event: unknown): void {
        for (const fn of this.listeners.get(type) ?? []) fn(event);
      }
    }
    vi.stubGlobal('Worker', FailingWorker);
    const cases: [string, unknown, string][] = [
      // A script error: ErrorEvent, the cause on `error`.
      [
        'error',
        { type: 'error', error: { name: 'SecurityError', message: 'blocked' } },
        'SecurityError',
      ],
      // No error payload: the event's own type names it.
      ['error', { type: 'error' }, 'error'],
      // A message that could not be deserialized: MessageEvent, neither field.
      ['messageerror', { type: 'messageerror' }, 'messageerror'],
    ];
    try {
      for (const [path, event, named] of cases) {
        const records: PerfRecord[][] = [];
        const probe = perfProbe({
          schedule: () => () => undefined,
          observeLongTasks: () => () => undefined,
          sink: (batch) => {
            records.push(batch);
          },
        });
        probe.start();
        FailingWorker.last?.emit(path, event);
        const failures = records.flat().filter((record) => record.kind === 'heartbeat');
        expect(failures, `${path} is announced`).toHaveLength(1);
        expect(failures[0]?.name, `the cause named for ${path}`).toContain(named);
        probe.stop();
        FailingWorker.last = null;
      }
    } finally {
      vi.unstubAllGlobals();
    }
  });

  /**
   * **A construction throw is a FAILURE, not an absent worker** (#2374): a
   * page that could not build its worker must read differently from one
   * that has none, so the record names it and the run line still says no
   * heartbeat. The report happens synchronously, before the port answers
   * null, which is why the failure flag is not the heartbeat flag.
   */
  it('announces a worker whose construction throws', () => {
    class ThrowingWorker {
      constructor() {
        throw new Error('no worker here');
      }
    }
    vi.stubGlobal('Worker', ThrowingWorker);
    try {
      const records: PerfRecord[][] = [];
      const probe = perfProbe({
        schedule: () => () => undefined,
        observeLongTasks: () => () => undefined,
        sink: (batch) => {
          records.push(batch);
        },
      });
      probe.start();
      const failures = records.flat().filter((record) => record.kind === 'heartbeat');
      expect(failures, 'one record names the construction failure').toHaveLength(1);
      expect(failures[0]?.name).toContain('constructor');
      const started = records.flat().find((record) => record.kind === 'run_started');
      expect(started?.heartbeat, 'and the run line says no heartbeat').toBe(false);
      probe.stop();
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe('the open a conversation begins', () => {
  it('marks the open, then measures the drawn and the quiet from it', () => {
    const h = harness();
    h.probe.setSurface('session', 'Busytools/forge/orchestrator');
    h.probe.noteConversationOpened('Busytools/forge/orchestrator');
    const switches = h.records.flat().filter((record) => record.kind === 'switch');
    expect(switches).toHaveLength(1);
    expect(switches[0]?.session).toBe('Busytools/forge/orchestrator');
    expect(switches[0]?.surface).toBe('session');

    // A normal frame while the seat's answer is still on its way must not
    // read as the open being done: the quiet needs the drawing first.
    h.frame(16);
    expect(h.records.flat().filter((record) => record.kind === 'quiet')).toHaveLength(0);

    h.probe.noteDrawn('conversation');
    const drawn = h.records.flat().filter((record) => record.kind === 'drawn');
    expect(drawn).toHaveLength(1);
    expect(drawn[0]?.ms, 'the drawn mark measures from the open').toBe(16);
    expect(drawn[0]?.state, 'and says what completed the open').toBe('conversation');

    // A slow frame after the drawing is the open still being paid for, so it
    // stays running.
    h.frame(120);
    expect(h.records.flat().filter((record) => record.kind === 'quiet')).toHaveLength(0);

    // The next normal frame is the quiet, measured from the same open.
    h.frame(16);
    const quiet = h.records.flat().filter((record) => record.kind === 'quiet');
    expect(quiet).toHaveLength(1);
    expect(quiet[0]?.ms).toBe(152);

    // A settled column writes nothing more for this open.
    h.frame(16);
    expect(h.records.flat().filter((record) => record.kind === 'quiet')).toHaveLength(1);
  });

  /**
   * **A route change is not a conversation.** The board route names an
   * org/project and no seat, and the review, files and doc routes name a
   * seat no conversation opens for: an open marked off the route would write
   * switches that never settle, or that steal the next real open.
   */
  /**
   * **A move nobody made is written with its own signals.** A draw says where
   * the list stands, never that the reader was carried; without this line a
   * clamp or a restore leaves no record at all.
   */
  it('writes a scroll event with the flags that tell a machine move from the reader', () => {
    const h = harness();
    // **The steady state is the live seat**, not the open's: a reader scrolls
    // long after the open settled and cleared its seat.
    h.probe.setSurface('session', 'Busytools/forge/orchestrator');
    h.probe.noteScrollMove({
      from: 900,
      to: 1200,
      height: 4000,
      room: 1000,
      shrank: false,
      rose: true,
      foot: false,
      reader: false,
      aimed: false,
      restore_owed: true,
      pin: false,
    });
    const scrolls = h.records.flat().filter((record) => record.kind === 'scroll');
    expect(scrolls).toHaveLength(1);
    expect(scrolls[0]).toMatchObject({
      from: 900,
      to: 1200,
      height: 4000,
      room: 1000,
      shrank: false,
      rose: true,
      foot: false,
      reader: false,
      aimed: false,
      restore_owed: true,
      pin: false,
      surface: 'session',
      session: 'Busytools/forge/orchestrator',
    });
  });

  it('marks nothing for a route change alone', () => {
    const h = harness();
    h.probe.setSurface('board', 'Busytools/forge');
    h.probe.noteDrawn('conversation');
    h.frame(16);
    h.frame(120);

    const kinds = h.records.flat().map((record) => record.kind);
    expect(kinds, 'no open, no drawing and no quiet come from a route move').not.toContain(
      'switch',
    );
    expect(kinds).not.toContain('drawn');
    expect(kinds).not.toContain('quiet');
  });

  it('marks a reopen of the same seat: a reconnect opens its conversation again', () => {
    const h = harness();
    h.probe.noteConversationOpened('Busytools/forge/orchestrator');
    h.probe.noteConversationOpened('Busytools/forge/orchestrator');
    expect(h.records.flat().filter((record) => record.kind === 'switch')).toHaveLength(2);
  });

  /**
   * **One drawn mark per open, and none after the open has settled.** The
   * dedupe lives in the probe, and removing it is silent: the column draws
   * on every update it holds, so each redraw would write its own mark and
   * the log would read as a burst of opens that never happened.
   */
  it('writes one drawn mark per open, whatever the column redraws', () => {
    const h = harness();
    h.probe.setSurface('session', 'Busytools/forge/orchestrator');
    h.probe.noteConversationOpened('Busytools/forge/orchestrator');
    h.frame(16);

    h.probe.noteDrawn('conversation');
    h.probe.noteDrawn('conversation');
    h.frame(16);
    h.probe.noteDrawn('conversation'); // the open already settled: a stray redraw marks nothing

    expect(h.records.flat().filter((record) => record.kind === 'drawn')).toHaveLength(1);
  });

  /**
   * **The column's geometry rides the rows' own mark.** A drawn mark
   * reads the record, not the screen, so a frame whose rows never reached the
   * DOM still marks as drawn - the geometry is what tells the two apart. A
   * placeholder draws no rows, so it carries none.
   */
  it('writes the column geometry with the rows mark, and none on a placeholder', () => {
    const h = harness();
    h.probe.setSurface('session', 'Busytools/forge/orchestrator');
    h.probe.noteConversationOpened('Busytools/forge/orchestrator');
    h.frame(16);
    h.probe.noteDrawn('waking');

    const measure = vi.fn(() => ({
      scroll_top: 17_402.5,
      scroll_height: 31_204,
      client_height: 812,
      rows: 9,
      rows_visible: 0,
      pin_refused: true,
    }));
    h.probe.noteDrawn('conversation', measure);
    // **A redraw of a settled open writes nothing, so it pays no measure.**
    // The column marks a state on every update it holds, and measuring it
    // forces layout - the thunk is what keeps that cost on the one write.
    h.probe.noteDrawn('conversation', measure);

    const drawn = h.records.flat().filter((record) => record.kind === 'drawn');
    expect(drawn.map((record) => record.state)).toEqual(['waking', 'conversation']);
    expect(drawn[0], 'a placeholder draws no rows to measure').not.toHaveProperty('rows');
    expect(drawn[1]?.rows, 'the turns the list rendered').toBe(9);
    expect(drawn[1]?.rows_visible, 'and the ones the browser gave a box').toBe(0);
    expect(drawn[1]?.scroll_top, 'and where the list was scrolled').toBe(17_402.5);
    expect(drawn[1]?.client_height, 'and the room it had').toBe(812);
    expect(drawn[1]?.pin_refused, 'and a pin that refused itself').toBe(true);
    expect(measure, 'the measure ran once, on the mark that was written').toHaveBeenCalledTimes(1);
  });

  /**
   * **The drawn mark is the model; the painted mark is the pixels** (#2733,
   * #2752, #1909). The column draws on the effect flush that first holds the
   * seat's turns, which runs before that flush's own DOM exists, so `drawn`
   * cannot say when a reader first had a row on screen - the one number that
   * tells a slow open from a blank one. The column reports the first row the
   * browser gave a box, and the probe stamps it against the open it belongs
   * to, once.
   */
  it('marks the first painted row once per open, from the switch it belongs to', () => {
    const h = harness();
    h.probe.setSurface('session', 'Busytools/forge/orchestrator');
    h.probe.noteConversationOpened('Busytools/forge/orchestrator');
    h.probe.noteDrawn('conversation');

    h.advance(240);
    h.probe.notePainted();
    const painted = h.records.flat().filter((record) => record.kind === 'painted');
    expect(painted, 'the first row with a box is one record').toHaveLength(1);
    expect(painted[0]?.ms, 'measured from the same open the drawn mark measures from').toBe(240);
    expect(painted[0]?.session).toBe('Busytools/forge/orchestrator');
    expect(painted[0]?.surface).toBe('session');

    // Every later row that measures belongs to the same open, and it already
    // has its mark - a busy list must not write one per row.
    h.advance(500);
    h.probe.notePainted();
    expect(h.records.flat().filter((record) => record.kind === 'painted')).toHaveLength(1);
  });

  /**
   * **The mark belongs to the seat that opened.** A row measuring under a seat
   * the reader is merely holding is not an open, and an open the reader leaves
   * before it paints is dropped with the seat - leaving it armed would stamp
   * the next occurrence with a time that belongs to another seat.
   */
  it('arms the painted mark per open, and drops it with the seat', () => {
    const h = harness();
    h.probe.setSurface('session', 'Busytools/forge/orchestrator');
    h.probe.notePainted();
    expect(h.records.flat().filter((record) => record.kind === 'painted')).toHaveLength(0);

    // An open the reader leaves before a row paints takes its span with it: a
    // row measuring under the seat that came next must not be stamped with
    // the seat that opened.
    h.probe.noteConversationOpened('Busytools/forge/orchestrator');
    h.advance(120);
    h.probe.setSurface('session', 'Busytools/forge/busymail');
    h.advance(900);
    h.probe.notePainted();
    expect(
      h.records.flat().filter((record) => record.kind === 'painted'),
      'the seat that left owns no painted mark',
    ).toHaveLength(0);

    // A new open re-arms it, and its time is its own.
    h.probe.noteConversationOpened('Busytools/forge/busymail');
    h.advance(80);
    h.probe.notePainted();
    const painted = h.records.flat().filter((record) => record.kind === 'painted');
    expect(painted).toHaveLength(1);
    expect(painted[0]?.session).toBe('Busytools/forge/busymail');
    expect(painted[0]?.ms).toBe(80);
  });

  /**
   * **An open the seat answers `empty` has no row to paint, ever** (#2754
   * review). The arm survives a quiet because a quiet can settle before the
   * rows land - but an empty seat's first message can arrive minutes later,
   * and holding the arm would stamp that whole wait as the open's paint,
   * which is the misleading reading the record exists to prevent. A
   * placeholder keeps the arm: its content is still on its way and does bring
   * rows.
   */
  it('drops the painted span when the open is answered empty', () => {
    const h = harness();
    h.probe.setSurface('session', 'Busytools/forge/orchestrator');
    h.probe.noteConversationOpened('Busytools/forge/orchestrator');
    h.probe.noteDrawn('empty');
    h.advance(600_000);
    h.probe.notePainted();
    expect(
      h.records.flat().filter((record) => record.kind === 'painted'),
      'a row measuring after an empty open is not that open painting',
    ).toHaveLength(0);

    // The placeholder half: a waking line does NOT drop the arm, because the
    // content drawing that follows it brings the rows.
    h.probe.noteConversationOpened('Busytools/forge/orchestrator');
    h.probe.noteDrawn('waking');
    h.advance(50);
    h.probe.notePainted();
    expect(
      h.records.flat().filter((record) => record.kind === 'painted'),
      'a placeholder leaves the arm for the content that follows',
    ).toHaveLength(1);

    // And neither does a refusal: it is the column's line about an ask, not
    // the seat's answer, and the content drawing that follows brings the
    // rows. Only `empty` drops the arm.
    h.probe.noteConversationOpened('Busytools/forge/orchestrator');
    h.probe.noteDrawn('refused');
    h.advance(50);
    h.probe.notePainted();
    expect(
      h.records.flat().filter((record) => record.kind === 'painted'),
      'a refusal leaves the arm too',
    ).toHaveLength(2);
  });

  /**
   * **The span survives the quiet** (#2754 review). A quiet can settle an open
   * before its rows paint - a big seat's frame loop comes back to normal while
   * the column is still laying out the landing - and reading the span off the
   * open itself would delete the record in exactly the case it exists for.
   */
  it('keeps the painted span across a quiet that lands before the rows', () => {
    const h = harness();
    h.probe.setSurface('session', 'Busytools/forge/orchestrator');
    h.probe.noteConversationOpened('Busytools/forge/orchestrator');
    h.probe.noteDrawn('conversation');

    h.frame(120); // the landing's own slow frame
    h.frame(16); // and the frame loop back to normal: the open settles
    expect(
      h.records.flat().filter((record) => record.kind === 'quiet'),
      'the quiet landed before any row painted',
    ).toHaveLength(1);

    h.advance(240);
    h.probe.notePainted();
    const painted = h.records.flat().filter((record) => record.kind === 'painted');
    expect(painted, 'the row that painted after the quiet is still marked').toHaveLength(1);
    expect(painted[0]?.ms, "and its span is the whole open, not the quiet's").toBe(376);
  });

  /**
   * **A placeholder does not end the open** (#2374): a waking line is the
   * column saying the seat is coming up, not its content arriving. The open
   * stays armed, no quiet may fire while the content is still on its way,
   * and the content's own drawing follows with the total from the switch -
   * which is the click-to-first-row measurement this cut exists for.
   */
  it('records a waking placeholder, then the content drawing, then the quiet', () => {
    const h = harness();
    h.probe.setSurface('session', 'Busytools/forge/orchestrator');
    h.probe.noteConversationOpened('Busytools/forge/orchestrator');
    h.frame(16);

    h.probe.noteDrawn('waking');
    h.probe.noteDrawn('waking'); // a redraw of the placeholder marks nothing new
    // Frames while the content is still on its way settle nothing.
    h.frame(16);
    h.frame(16);
    expect(h.records.flat().filter((record) => record.kind === 'quiet')).toHaveLength(0);
    expect(h.records.flat().filter((record) => record.kind === 'drawn')).toHaveLength(1);

    // The content lands; its drawing carries the whole time since the switch.
    h.frame(120); // the arrival's own slow frame
    h.probe.noteDrawn('conversation');
    h.frame(16);

    const drawn = h.records.flat().filter((record) => record.kind === 'drawn');
    expect(drawn).toHaveLength(2);
    expect(drawn[0]?.state).toBe('waking');
    expect(drawn[0]?.ms).toBe(16);
    expect(drawn[1]?.state).toBe('conversation');
    expect(
      drawn[1]?.ms,
      'the content drawing measures from the switch, placeholder or no placeholder',
    ).toBe(168);
    const quiet = h.records.flat().filter((record) => record.kind === 'quiet');
    expect(quiet).toHaveLength(1);
    expect(quiet[0]?.ms, 'and the quiet settles the same open').toBe(184);
  });

  /** The refused placeholder is the same shape: an answer, but not content. */
  it('records a refused placeholder, then the content and its quiet', () => {
    const h = harness();
    h.probe.setSurface('session', 'Busytools/forge/orchestrator');
    h.probe.noteConversationOpened('Busytools/forge/orchestrator');
    h.frame(16);

    h.probe.noteDrawn('refused');
    h.frame(16);
    expect(h.records.flat().filter((record) => record.kind === 'quiet')).toHaveLength(0);

    h.probe.noteDrawn('conversation');
    h.frame(16);

    const drawn = h.records.flat().filter((record) => record.kind === 'drawn');
    expect(drawn.map((record) => record.state)).toEqual(['refused', 'conversation']);
    expect(h.records.flat().filter((record) => record.kind === 'quiet')).toHaveLength(1);
  });

  /** An empty drawing is content, so the quiet follows it. */
  it('lets the quiet follow an empty drawing', () => {
    const h = harness();
    h.probe.setSurface('session', 'Busytools/forge/orchestrator');
    h.probe.noteConversationOpened('Busytools/forge/orchestrator');
    h.frame(16);

    h.probe.noteDrawn('empty');
    h.frame(16);

    const drawn = h.records.flat().filter((record) => record.kind === 'drawn');
    expect(drawn[0]?.state, 'the state crosses verbatim, not mapped').toBe('empty');
    const quiet = h.records.flat().filter((record) => record.kind === 'quiet');
    expect(quiet).toHaveLength(1);
    expect(quiet[0]?.ms).toBe(32);
  });

  /**
   * **A switch after one conversation has drawn is a new open** (#2374).
   * The flags belong to the open: a reset left out of
   * `noteConversationOpened` would leave every later seat measuring nothing,
   * so this opens a second conversation on top of a settled first one and
   * wants both drawings and both quiets.
   */
  it('measures a second conversation opened after one has drawn', () => {
    const h = harness();
    h.probe.setSurface('session', 'Busytools/forge/orchestrator');
    h.probe.noteConversationOpened('Busytools/forge/orchestrator');
    h.frame(16);
    h.probe.noteDrawn('conversation');
    h.frame(16); // the first open settles

    h.probe.setSurface('session', 'Busytools/forge/w1');
    h.probe.noteConversationOpened('Busytools/forge/w1');
    h.frame(16);
    h.probe.noteDrawn('conversation');
    h.frame(16);

    const seats = (kind: string) =>
      h.records
        .flat()
        .filter((record) => record.kind === kind)
        .map((record) => record.session);
    expect(seats('drawn'), 'the second seat draws its own mark').toEqual([
      'Busytools/forge/orchestrator',
      'Busytools/forge/w1',
    ]);
    expect(seats('quiet'), 'and settles on its own quiet').toEqual([
      'Busytools/forge/orchestrator',
      'Busytools/forge/w1',
    ]);
  });

  /**
   * **A mark names the seat that opened, not where the page moved to.** The
   * route can move on while the seat's drawing is still on its way - to a
   * view of the same seat, whose whole point is that it is not a switch.
   */
  it('attributes the marks to the seat that opened, not the live route', () => {
    const h = harness();
    h.probe.setSurface('session', 'Busytools/forge/orchestrator');
    h.probe.noteConversationOpened('Busytools/forge/orchestrator');
    h.probe.setSurface('review', 'Busytools/forge/orchestrator');
    h.frame(16); // a normal frame while the seat's answer is still on its way

    h.probe.noteDrawn('conversation');
    h.frame(16);

    const marks = h.records
      .flat()
      .filter((record) => record.kind === 'drawn' || record.kind === 'quiet');
    expect(marks).toHaveLength(2);
    for (const mark of marks) {
      expect(mark.session, 'the seat itself is what the mark names').toBe(
        'Busytools/forge/orchestrator',
      );
      expect(mark.surface).toBe('session');
    }
    expect(marks[1]?.ms, 'the quiet measures from the open too').toBe(32);
  });

  /**
   * **An open the page leaves is dropped, not carried.** Home between the
   * open and its first normal frame would otherwise write the seat's own
   * delta under a route that never opened anything.
   */
  it('drops an unfinished open when the page leaves its seat', () => {
    const h = harness();
    h.probe.setSurface('session', 'Busytools/forge/orchestrator');
    h.probe.noteConversationOpened('Busytools/forge/orchestrator');
    h.probe.setSurface('home', null);

    h.probe.noteDrawn('conversation');
    h.frame(16);
    h.frame(16);

    const kinds = h.records.flat().map((record) => record.kind);
    expect(kinds, 'a dropped open leaves no late drawn mark').not.toContain('drawn');
    expect(kinds, 'and no quiet under the route that came next').not.toContain('quiet');
  });
});

describe('the surface a record names', () => {
  it('names the seat on a seat route', () => {
    expect(
      perfSurface({
        name: 'session',
        slot: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
      }),
    ).toEqual({ surface: 'session', session: 'Busytools/forge/orchestrator' });
  });

  /**
   * **One builder, one spelling.** The surface a frame carries and the seat
   * an open's marks name are paired by this string, so a second hand-rolled
   * join is exactly how that pairing silently stops finding anything.
   */
  it('names a seat the same way for a frame and for an open', () => {
    const slot = { org: 'Busytools', project: 'forge', label: 'orchestrator' };
    expect(seatLabel(slot)).toBe('Busytools/forge/orchestrator');
    expect(perfSurface({ name: 'session', slot }).session).toBe(seatLabel(slot));
  });

  it('names the project on a board', () => {
    expect(perfSurface({ name: 'board', org: 'Busytools', project: 'forge' })).toEqual({
      surface: 'board',
      session: 'Busytools/forge',
    });
  });

  it('leaves a sessionless route without one', () => {
    expect(perfSurface({ name: 'home' })).toEqual({ surface: 'home', session: null });
  });
});

describe('the switch gap marks (#2513)', () => {
  /**
   * **A whole read names the subject it read.** String subjects (home, board)
   * logged no name at all, which is how the poll-on-frame loop stayed
   * invisible in the log (#3063, #3074).
   */
  it('names the subject on a subscribe and its snapshot', () => {
    const h = harness();
    h.probe.noteSubscribe(null, false, undefined, 'home');
    h.probe.noteSubscribe('forge/orchestrator', false, undefined, 'session');
    h.probe.noteSnapshot(null, 198_317, 2.5, 'home');

    const subscribes = h.records.flat().filter((record) => record.kind === 'subscribe');
    expect(subscribes[0]?.subject, 'a home subscribe named no subject').toBe('home');
    expect(subscribes[1]?.subject, 'a seat subscribe did not say session').toBe('session');
    const snapshot = h.records.flat().find((record) => record.kind === 'snapshot');
    expect(snapshot?.subject, 'the home read could not be attributed').toBe('home');
  });

  it('measures a subscribe from the click that preceded it', () => {
    const h = harness();
    h.probe.setSurface('session', 'forge/agent');
    h.probe.noteSeatClick('forge/orchestrator');
    h.advance(1_750);
    h.probe.noteSubscribe('forge/orchestrator', false);

    const click = h.records.flat().find((record) => record.kind === 'click');
    expect(click?.session).toBe('forge/orchestrator');
    const subscribe = h.records.flat().find((record) => record.kind === 'subscribe');
    expect(subscribe?.since_click_ms).toBe(1_750);
    expect(subscribe?.auto).toBe(false);
    expect(subscribe?.declare).toBe(false);
    expect(subscribe?.session).toBe('forge/orchestrator');
  });

  it('marks a subscribe that follows a snapshot with no user action', () => {
    const h = harness();
    h.probe.setSurface('session', 'forge/orchestrator');
    h.probe.noteSnapshot('forge/orchestrator', 2_200_000, 38.5);
    h.advance(5);
    h.probe.noteSubscribe('forge/orchestrator', false);

    const snapshot = h.records.flat().find((record) => record.kind === 'snapshot');
    expect(snapshot?.chars).toBe(2_200_000);
    expect(snapshot?.parse_ms).toBe(38.5);
    const subscribe = h.records.flat().find((record) => record.kind === 'subscribe');
    expect(subscribe?.auto).toBe(true);
    expect(subscribe?.since_click_ms).toBeUndefined();
  });

  it("records the desktop shell's own subscribe write wait", () => {
    const h = harness();
    h.probe.noteSeatClick('forge/orchestrator');
    h.advance(1_500);
    h.probe.noteSubscribe('forge/orchestrator', false, 12.5);

    const subscribe = h.records.flat().find((record) => record.kind === 'subscribe');
    expect(subscribe?.since_click_ms).toBe(1_500);
    expect(subscribe?.write_waited_ms).toBe(12.5);
  });

  it('spends a click on the first subscribe it causes', () => {
    const h = harness();
    h.probe.noteSeatClick('forge/orchestrator');
    h.advance(1_000);
    h.probe.noteSubscribe('forge/orchestrator', false);
    h.advance(2_000);
    h.probe.noteSubscribe('forge/orchestrator', false);

    const [first, second] = h.records.flat().filter((record) => record.kind === 'subscribe');
    expect(first?.since_click_ms).toBe(1_000);
    expect(second?.since_click_ms).toBeUndefined();
  });

  /**
   * **A click dies with a subscribe for another seat.** The reader went
   * elsewhere, so a later subscribe of the clicked seat is not that click's
   * measurement - only the sessionless home loop leaves the click armed.
   */
  it('drops a click when another seat is subscribed', () => {
    const h = harness();
    h.probe.setSurface('session', 'forge/agent');
    h.probe.noteSeatClick('forge/orchestrator');
    h.advance(1_000);
    h.probe.noteSubscribe('forge/beta', false);
    h.advance(2_000);
    h.probe.noteSubscribe('forge/orchestrator', false);

    const [other, later] = h.records.flat().filter((record) => record.kind === 'subscribe');
    expect(other?.since_click_ms, 'the other seat is not the click').toBeUndefined();
    expect(
      later?.since_click_ms,
      'a click outlived the subscribe that went elsewhere',
    ).toBeUndefined();
  });

  /**
   * **A click is spent on its own seat's subscribe and no other.** A seat the
   * client already holds opens no subscribe, so a bare timestamp outlived the
   * click - and the next automatic subscribe of an unrelated subject reported
   * the old click's age as its own gap. Measured on the shipping client: a
   * click at 1793438352496, then 18,006 ms later an `auto:true` subscribe
   * with no session carrying `since_click_ms: 18006`, with none between.
   */
  it('does not hand a click to a subscribe for another subject', () => {
    const h = harness();
    // The reader is on another seat and clicks this one: a real switch.
    h.probe.setSurface('session', 'forge/agent');
    h.probe.noteSeatClick('forge/orchestrator');
    h.advance(18_006);
    h.probe.noteSubscribe(null, false);
    h.advance(20);
    h.probe.noteSubscribe('forge/orchestrator', false);

    const [other, same] = h.records.flat().filter((record) => record.kind === 'subscribe');
    expect(
      other?.since_click_ms,
      'a session-less subscribe names the old click gap',
    ).toBeUndefined();
    expect(
      same?.since_click_ms,
      'an unrelated ack landed first and cost the click its own measurement',
    ).toBe(18_026);
  });

  /**
   * **A click on the seat already drawn opens nothing.** No switch and no
   * read follow it, so arming it would hand a later reconnect an old gap as
   * its own. The click record is still written; the timestamp is not armed.
   */
  it('does not arm a click on the seat already drawn', () => {
    const h = harness();
    h.probe.setSurface('session', 'forge/orchestrator');
    h.probe.noteConversationOpened('forge/orchestrator');
    h.probe.noteDrawn('conversation');
    // A baseline frame, then a fast one: the open settles on the fast frame.
    h.frame(16);
    h.frame(16);
    h.probe.noteSeatClick('forge/orchestrator');
    h.advance(30_000);
    h.probe.noteSubscribe('forge/orchestrator', false);

    const subscribe = h.records.flat().find((record) => record.kind === 'subscribe');
    expect(
      subscribe?.since_click_ms,
      'a click that opened nothing was armed anyway',
    ).toBeUndefined();
  });

  /**
   * **A waking line does not spend the click.** A cold seat draws its waking
   * placeholder before its read lands, and only the CONTENT drawing proves
   * the click opened no read - a placeholder clearing the click would lose
   * the measurement of a cold switch entirely.
   */
  it('keeps the click across a waking draw on a cold seat', () => {
    const h = harness();
    // The reader is on another seat and clicks this one: a real switch.
    h.probe.setSurface('session', 'forge/agent');
    h.probe.noteSeatClick('forge/orchestrator');
    h.probe.noteConversationOpened('forge/orchestrator');
    h.probe.noteDrawn('waking');
    h.advance(1_200);
    h.probe.noteSubscribe('forge/orchestrator', false);

    const subscribe = h.records.flat().find((record) => record.kind === 'subscribe');
    expect(
      subscribe?.since_click_ms,
      'a waking line spent the click before the seat was read',
    ).toBe(1_200);
  });

  /**
   * **A seat switch that opens nothing clears its click.** A revisit to a
   * held seat draws from what the client kept and subscribes nothing; the
   * content drawing landing is what proves the click opened no read, and the
   * click must not outlive it. A switch to another seat ends it the same way:
   * no subscribe will ever belong to the seat the reader left.
   */
  it('clears the click when the switch opens no subscribe', () => {
    const h = harness();
    // The reader is on another seat and clicks this one: a real switch.
    h.probe.setSurface('session', 'forge/agent');
    h.probe.noteSeatClick('forge/orchestrator');
    h.probe.noteConversationOpened('forge/orchestrator');
    h.probe.noteDrawn('conversation');
    h.advance(30_000);
    h.probe.noteSubscribe('forge/orchestrator', false);

    h.probe.noteSeatClick('forge/orchestrator');
    h.probe.noteConversationOpened('forge/busymail');
    h.advance(5_000);
    h.probe.noteSubscribe('forge/orchestrator', false);

    const [drawn, switched] = h.records.flat().filter((record) => record.kind === 'subscribe');
    expect(
      drawn?.since_click_ms,
      'a click the switch never spent outlived its open',
    ).toBeUndefined();
    expect(
      switched?.since_click_ms,
      'a click for the seat the reader left outlived the switch',
    ).toBeUndefined();
  });

  it('is not unprompted when the click came after the snapshot', () => {
    const h = harness();
    h.probe.noteSnapshot('forge/orchestrator', 708_018, 12);
    h.advance(10);
    h.probe.noteSeatClick('forge/orchestrator');
    h.advance(10);
    h.probe.noteSubscribe('forge/orchestrator', false);

    const subscribe = h.records.flat().find((record) => record.kind === 'subscribe');
    expect(subscribe?.auto).toBe(false);
    expect(subscribe?.since_click_ms).toBe(10);
  });

  it('starts a fresh connection window and writes nothing for a quiet one', () => {
    const h = harness();
    h.probe.noteSubscribe('forge/orchestrator', false);
    h.frame(1_000);
    h.frame(1_000);
    h.probe.noteSubscribe('forge/orchestrator', false);
    h.frame(1_000);

    const windows = h.records.flat().filter((record) => record.kind === 'connection');
    expect(windows).toHaveLength(2);
    expect(windows[0]?.subscribes).toBe(1);
    expect(windows[1]?.window_ms).toBe(1_000);
    expect(windows[1]?.subscribes).toBe(1);
  });

  /**
   * **A window names the page its counts happened on.** It used to be stamped
   * when the window OPENED, so a record named the seat the reader had already
   * left: a 3.17 MB answer was `forge/orchestrator`'s record and a home read, written
   * under the seat the reader had just left.
   */
  it('names the page the window counted on, not the one it opened on', () => {
    const h = harness();
    h.probe.setSurface('session', 'forge/orchestrator');
    // Boot's own window rolls quiet, so the counted one opens on forge/orchestrator.
    h.frame(1_000);
    // The reader switches before the window closes; both counts are the new
    // seat's.
    h.probe.setSurface('session', 'forge/busymail');
    h.probe.noteSubscribe('forge/busymail', false);
    h.probe.noteSnapshot('forge/busymail', 3_094_048, 4);
    h.frame(1_000);

    const connection = h.records.flat().find((record) => record.kind === 'connection');
    expect(connection?.session, 'the seat whose counts the window carries').toBe('forge/busymail');
    expect(connection?.subscribes).toBe(1);
    expect(connection?.snapshot_chars).toBe(3_094_048);
  });

  it('counts subscribes and snapshot chars per second of connection', () => {
    const h = harness();
    h.probe.setSurface('session', 'forge/orchestrator');
    h.probe.noteSubscribe('forge/orchestrator', false);
    h.probe.noteSubscribe('forge/orchestrator', false);
    h.probe.noteSnapshot('forge/orchestrator', 2_200_000, 10);
    h.frame(1_000);

    const connection = h.records.flat().find((record) => record.kind === 'connection');
    expect(connection?.window_ms).toBe(1_000);
    expect(connection?.subscribes).toBe(2);
    expect(connection?.snapshot_chars).toBe(2_200_000);
    expect(connection?.subscribe_rate).toBe(2);
    expect(connection?.snapshot_chars_per_s).toBe(2_200_000);
  });
});

/**
 * **The browser's round trip is a gesture and the first frame it draws**
 * (#2645): the takeover paints through a native layer or a canvas, and
 * neither leaves a mark anywhere else. Each gesture is marked, and only the
 * frame that answers it - one line per frame would drown a file nobody reads
 * until something is wrong.
 */
describe('the browser surface marks (#2645)', () => {
  it('writes an input and the first frame drawn after it', () => {
    const h = harness();
    h.probe.setSurface('session', 'forge/orchestrator');
    h.probe.noteBrowserInput('mouse:press', 2, 'Busytools/default');
    h.probe.noteBrowserPaint(7, 2, 'Busytools/default');
    h.probe.noteBrowserPaint(8, 2, 'Busytools/default');

    const [input] = h.records.flat().filter((record) => record.kind === 'input');
    const painted = h.records.flat().filter((record) => record.kind === 'paint');
    expect(input?.surface, 'the record names the surface it was measured on').toBe('browser');
    expect(input?.name, 'and the gesture, as it was sent').toBe('mouse:press');
    expect(input?.tab).toBe(2);
    expect(input?.profile).toBe('Busytools/default');
    expect(input?.session, 'the seat the takeover belongs to').toBe('forge/orchestrator');
    expect(painted, 'only the first frame answers the gesture').toHaveLength(1);
    expect(painted[0]?.seq, 'the frame its own sequence').toBe(7);
    expect(painted[0]?.tab).toBe(2);
    expect(painted[0]?.surface).toBe('browser');
  });

  it('writes no paint the gesture did not wait for', () => {
    const h = harness();
    h.probe.noteBrowserPaint(3, 2, 'Busytools/default');
    expect(h.records.flat().filter((record) => record.kind === 'paint')).toHaveLength(0);
  });

  it('does not pair a frame on another tab with the gesture', () => {
    const h = harness();
    h.probe.noteBrowserInput('key', 2, 'Busytools/default');
    h.probe.noteBrowserPaint(4, 3, 'Busytools/default');
    expect(
      h.records.flat().filter((record) => record.kind === 'paint'),
      "another tab's frame is not this gesture's answer",
    ).toHaveLength(0);
    h.probe.noteBrowserPaint(5, 2, 'Busytools/default');
    expect(
      h.records.flat().filter((record) => record.kind === 'paint'),
      'the gesture waits for its own tab',
    ).toHaveLength(1);
  });
});

describe('the column machinery marks', () => {
  it('writes a trim with the window, the rows it dropped and the cut it took', () => {
    const h = harness();
    h.probe.noteChatMove('Busytools/forge/orchestrator', {
      what: 'trim',
      bytes: 8_600_000,
      dropped: 4,
      page_cut: true,
    });
    const record = h.records.flat().find((held) => held.kind === 'chat');
    expect(record, 'the trim is written').toBeDefined();
    expect(record?.session, 'under its own seat').toBe('Busytools/forge/orchestrator');
    expect(record?.what).toBe('trim');
    expect(record?.bytes, 'the window before the cut').toBe(8_600_000);
    expect(record?.dropped, 'and what it dropped').toBe(4);
    expect(record?.page_cut, 'with the newest page cut and the cut armed').toBe(true);
  });

  it('writes a walk step, and the stop that ended it', () => {
    const h = harness();
    h.probe.noteChatMove('Busytools/forge/orchestrator', {
      what: 'walk',
      target: 'forge_nudge_12_ab12cd34',
      step: 3,
    });
    h.probe.noteChatMove('Busytools/forge/orchestrator', {
      what: 'walk',
      target: 'forge_nudge_12_ab12cd34',
      step: 12,
      stopped: 'limit',
    });
    const walks = h.records.flat().filter((held) => held.kind === 'chat');
    expect(
      walks.map((held) => held.step),
      'one line per step',
    ).toEqual([3, 12]);
    expect(walks.at(-1)?.target, 'the turn it walked toward').toBe('forge_nudge_12_ab12cd34');
    expect(walks.at(-1)?.stopped, 'the closing line says why it stopped').toBe('limit');
  });
});

/**
 * **The ask behind a whole read** (row aa9ff6bf): a snapshot record must say
 * which page ask it answers, or that this page asked nothing at all.
 *
 * The window that motivated it: 71 whole seat records of ~1.31-1.34 MB parsed
 * in 70 minutes while the page's own connection counters showed no subscribe
 * in the seconds of their arrival. The pairing here is what names that case
 * (`unsolicited`) instead of leaving it to another forensic pass.
 */
describe('the ask behind a whole read', () => {
  const home = 'home';

  it('carries the ask a subscribe went out with, and pairs its snapshot', () => {
    const h = harness();
    noteAsk(home, 'refresh');
    h.probe.noteSubscribe(null, false, undefined, home, peekAsk(home));
    const subscribe = h.records.flat().find((record) => record.kind === 'subscribe');
    expect(subscribe?.ask, 'the subscribe names why it went').toBe('refresh');

    h.probe.noteSnapshot(null, 198_317, 2.5, home, takeAsk(home));
    const snapshot = h.records.flat().find((record) => record.kind === 'snapshot');
    expect(snapshot?.ask, 'the snapshot names the ask it answers').toBe('refresh');
    expect(snapshot?.via, 'a parsed frame came over the wire').toBe('wire');
  });

  it('names a snapshot with no ask outstanding as unsolicited', () => {
    const h = harness();
    noteAsk(home, 'open');
    takeAsk(home);
    h.probe.noteSnapshot(null, 1_310_000, 7.5, home, takeAsk(home));
    const snapshot = h.records.flat().find((record) => record.kind === 'snapshot');
    expect(snapshot?.ask, 'no page ask was outstanding').toBe('unsolicited');
  });

  /**
   * **One answer per outstanding read.** An escalated seat is two server
   * subscriptions on the shell's own count, so one slot would label the
   * second answer `unsolicited` even though the page asked for it.
   */
  it('keeps one ask per outstanding read on a subject', () => {
    const slot = { org: 'Busytools', project: 'forge', label: 'visualize-native' };
    const seat: Subject = { session: slot };
    const key = subjectKey(seat);
    noteAsk(key, 'open');
    noteAsk(key, 'reread');
    expect(peekAsk(key), 'the oldest read is answered first').toBe('open');
    expect(takeAsk(key)).toBe('open');
    expect(takeAsk(key)).toBe('reread');
    expect(takeAsk(key), 'and only then is nothing outstanding').toBe('unsolicited');
  });

  it('marks the shell hand-off by its zero parse', () => {
    const h = harness();
    noteAsk(home, 'reread');
    h.probe.noteSnapshot(null, 1_340_000, 0, home, takeAsk(home));
    const snapshot = h.records.flat().find((record) => record.kind === 'snapshot');
    expect(snapshot?.via, 'a zero parse is the stored-record hand-off').toBe('handoff');
    expect(snapshot?.ask, 'the ask it answers is still named').toBe('reread');
  });

  it('keys a wire subject and a typed subject to one address', () => {
    const slot = { org: 'Busytools', project: 'forge', label: 'visualize-native' };
    expect(perfSubjectKey({ session: slot }), 'a typed subject').toBe(
      subjectKey({ session: slot }),
    );
    expect(
      perfSubjectKey({
        session: { org: 'Busytools', project: 'forge', label: 'visualize-native' },
      }),
      'a wire value',
    ).toBe(subjectKey({ session: slot }));
    expect(perfSubjectKey('home'), 'a named subject').toBe('home');
  });

  /**
   * **The wrappers are where the pairing actually lives**, and a transport
   * test cannot see it (both transports mock these wrappers). This drives the
   * real ones through a running probe: a wire answer spends the ask, a
   * hand-off keeps it for the wire answer that follows, a shell write with no
   * page ask names itself, and the ask that spends leaves `unsolicited`.
   */
  it('pairs, keeps and spends the ask through the real wrappers', () => {
    const records: PerfRecord[] = [];
    const probe = startPerfProbe({
      sink: (batch) => records.push(...batch),
      now: () => 0,
      schedule: () => () => {},
      observeLongTasks: () => () => {},
      observeHeartbeat: () => null,
      observeVisibility: () => null,
      observeAttention: () => null,
      observeForeground: () => null,
    });
    try {
      const slot = { org: 'Busytools', project: 'forge', label: 'visualize-native' };
      const seat: Subject = { session: slot };
      const key = subjectKey(seat);

      noteAsk(key, 'open');
      noteSnapshot(seat, 10, 2.5, 'wire');
      const first = records.filter((record) => record.kind === 'snapshot').at(-1);
      expect(first?.ask, 'the opened read names its ask').toBe('open');
      expect(first?.via, 'and crossed the wire').toBe('wire');

      noteSnapshot(seat, 11, 2.5, 'wire');
      const second = records.filter((record) => record.kind === 'snapshot').at(-1);
      expect(second?.ask, 'the spent ask does not pair a second answer').toBe('unsolicited');

      // A hand-off arrives first and must not spend the ask the wire answer
      // owns: the pair then reads reread twice, not reread-then-unsolicited.
      noteAsk(key, 'reread');
      noteSnapshot(seat, 12, 0, 'handoff');
      noteSnapshot(seat, 13, 2.5, 'wire');
      const snaps = records.filter((record) => record.kind === 'snapshot');
      expect(snaps.at(-2)?.ask, 'the hand-off names the ask it arrives beside').toBe('reread');
      expect(snaps.at(-2)?.via, 'and says it is the stored-record hand-off').toBe('handoff');
      expect(snaps.at(-1)?.ask, 'the wire answer still owns the ask').toBe('reread');

      // A write the page did not ask for is the shell's own read; naming it
      // keeps its answer out of unsolicited and reserves that word for a
      // frame no transport asked for.
      noteSubscribeWritten(null, 'home', false, 0);
      const shellAsk = records.filter((record) => record.kind === 'subscribe').at(-1);
      expect(shellAsk?.ask, 'a shell-asked read names itself').toBe('shell');
      noteSnapshot('home', 900, 1.5, 'wire');
      const home = records.filter((record) => record.kind === 'snapshot').at(-1);
      expect(home?.ask, 'and its answer pairs with it').toBe('shell');

      // **The frame says what it was** (row 193d9eac): a page answer and a
      // patch are not whole reads.
      noteSnapshot('home', 120_000, 3.0, 'wire', 'page');
      const page = records.filter((record) => record.kind === 'snapshot').at(-1);
      expect(page?.frame_kind, 'a page answer names its kind').toBe('page');
      expect(page?.via, 'and still crossed the wire').toBe('wire');

      // **A page frame is a `more` answer, not an unsolicited whole read.**
      // The server only builds `Page` for a `more` ask, so the record names
      // it without spending the subscribe ask that may be queued.
      noteAsk(key, 'open');
      noteSnapshot(seat, 120_000, 3.0, 'wire', 'page');
      const pageAnswer = records.filter((record) => record.kind === 'snapshot').at(-1);
      expect(pageAnswer?.subject, 'a page answer is a session record').toBe('session');
      expect(pageAnswer?.session, 'and names its seat').toBe('Busytools/forge/visualize-native');
      expect(pageAnswer?.ask, 'the page is the answer to a more ask').toBe('more');
      expect(pageAnswer?.frame_kind, 'and keeps its kind').toBe('page');
      expect(pageAnswer?.via, 'and crossed the wire').toBe('wire');
      noteSnapshot(seat, 12, 2.5, 'wire');
      const afterPage = records.filter((record) => record.kind === 'snapshot').at(-1);
      expect(afterPage?.ask, 'the page spent no subscribe ask').toBe('open');

      // **A settled-turn delta is the turn end's push, not an ask.** It names
      // its own cause and spends none of the queued ask either.
      noteAsk(key, 'open');
      noteSnapshot(seat, 120_000, 3.0, 'wire', 'settled_turns');
      const settled = records.filter((record) => record.kind === 'snapshot').at(-1);
      expect(settled?.subject, 'a settled delta is a session record').toBe('session');
      expect(settled?.session, 'and names its seat').toBe('Busytools/forge/visualize-native');
      expect(settled?.ask, 'the turn end names its push cause').toBe('settled');
      expect(settled?.frame_kind, 'and keeps its kind').toBe('settled_turns');
      expect(settled?.via, 'and crossed the wire').toBe('wire');
      noteSnapshot(seat, 12, 2.5, 'wire');
      const afterSettled = records.filter((record) => record.kind === 'snapshot').at(-1);
      expect(afterSettled?.ask, 'the settled delta spent no subscribe ask').toBe('open');
    } finally {
      probe?.stop();
    }
  });

  it('a pushed snapshot records push and leaves an outstanding ask intact', () => {
    const records: PerfRecord[] = [];
    const probe = startPerfProbe({
      sink: (batch) => records.push(...batch),
      now: () => 0,
      schedule: () => () => {},
      observeLongTasks: () => () => {},
      observeHeartbeat: () => null,
      observeVisibility: () => null,
      observeAttention: () => null,
      observeForeground: () => null,
    });
    try {
      const slot = { org: 'Busytools', project: 'forge', label: 'visualize-native' };
      const seat: Subject = { session: slot };
      const key = subjectKey(seat);
      noteAsk(key, 'open');
      noteSnapshot(seat, 10, 2.5, 'wire', 'snapshot', true);
      const pushed = records.filter((record) => record.kind === 'snapshot').at(-1);
      expect(pushed?.ask, 'a pushed snapshot names its own cause').toBe('push');
      expect(pushed?.via, 'and crossed the wire').toBe('wire');
      expect(peekAsk(key), 'the push spent no outstanding ask').toBe('open');

      noteSnapshot(seat, 11, 2.5, 'wire');
      const answer = records.filter((record) => record.kind === 'snapshot').at(-1);
      expect(answer?.ask, 'the answer still owns the queued ask').toBe('open');
    } finally {
      probe?.stop();
    }
  });
});
