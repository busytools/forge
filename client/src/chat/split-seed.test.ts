// @vitest-environment jsdom
/**
 * A turn crossing into parts while the reader follows it at the foot.
 *
 * **The defect is a layout one and jsdom draws no pixels**, so what is pinned
 * here is the reservation the column hands the list. A list sizes an item from
 * its own estimate until the item reports, and the estimate is a short turn's
 * height - so on the crossing frame every part was reserved at about a fifth
 * of what it draws, the conversation's height fell, and a reader at the foot
 * was clamped up with it and glided back as the parts reported. Measured on
 * the dev stack at the 121-row crossing: height 7,131 -> 6,654 (-477) with the
 * foot clamped 6358 -> 5901, then back to 7,162 over a 500px glide.
 *
 * **The whole row's measured height is the one true number the crossing has**,
 * so the parts are seeded from it in proportion to the rows each draws, and
 * every part is mounted for the frames it takes them to report - a part
 * outside the drawn window reports nothing and would keep the estimate. What
 * this test can see is exactly that: the parts reserve the height the single
 * row had, each by its rows, and the list is told to mount them all - and the
 * seed is released only once the parts have reported.
 */
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { ServerMessage } from '../protocol';
import type { Connection, ConnectionStatus } from '../socket';
import type { SessionSlot } from '../wire/types';

vi.mock('virtua/svelte', async () => {
  const { default: List } = await import('./testing/List.svelte');
  return { VList: List };
});

const { default: Chat } = await import('./Chat.svelte');
const { installResizeObserver, resized } = await import('./testing/viewport');
const { keptMounted, records } = await import('./testing/records');

installResizeObserver();

const ORCHESTRATOR: SessionSlot = { org: 'Busytools', project: 'forge', label: 'orchestrator' };

/** A connection the test drives by hand, answering only what a mount asks. */
function stub() {
  const listeners = new Set<(message: ServerMessage) => void>();
  const connection = {
    subscribe: () => ({ state: () => ({ kind: 'ready' as const }) }),
    unsubscribe: () => undefined,
    refresh: () => undefined,
    dispatch: () => null,
    more: () => true,
    onMessage: (fn: (message: ServerMessage) => void) => {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
    onStatus: (_fn: (status: ConnectionStatus) => void) => () => undefined,
    store: () => undefined,
    settings: () => null,
    status: () => 'open' as const,
    close: () => undefined,
  } as unknown as Connection;
  return {
    connection,
    page(turns: unknown[]): void {
      for (const fn of listeners) {
        fn({ kind: 'page', conversation: ORCHESTRATOR, turns, cursor: null });
      }
      flushSync();
    },
  };
}

/** The reader's own frame, which is the one kind a turn opens at. */
const prompting = (text: string): unknown => ({
  type: 'user',
  uuid: `u-${text}`,
  message: { role: 'user', content: [{ type: 'text', text }] },
});

/** One call and its answer, which draw as one row of the turn's work. */
const call = (at: number): unknown[] => [
  {
    type: 'assistant',
    uuid: `a-${at}`,
    timestamp: '2026-10-01T06:00:01Z',
    message: {
      id: `m-${at}`,
      role: 'assistant',
      model: 'claude-opus-5',
      content: [
        {
          type: 'tool_use',
          id: `toolu_${at}`,
          name: 'Read',
          input: { file_path: `src/file-${at}.rs` },
        },
      ],
    },
  },
  {
    type: 'user',
    uuid: `r-${at}`,
    message: {
      role: 'user',
      content: [{ type: 'tool_result', tool_use_id: `toolu_${at}`, content: `file ${at}` }],
    },
  },
];

/** The turn, at `calls` answered calls. */
function turn(calls: number): unknown[] {
  return [prompting('go'), ...Array.from({ length: calls }, (_, at) => call(at)).flat()];
}

/** What the whole row measured, as its own report would deliver it. */
const MEASURED = 2400;

/** Calls before the crossing: one row plus this turn's report fits the split. */
const BEFORE = 119;
/** Calls after: the report no longer fits, and the turn becomes parts. */
const AFTER = 121;

let app: Record<string, unknown> | null = null;

/**
 * The frames the column asked for, by id, so a test can deliver them itself.
 *
 * **A crossing's seed is released on an animation frame**, and jsdom runs one
 * on a timer the test would have to wait out; holding the queue here is what
 * lets a test step the frames and watch each release decision.
 */
const frames = new Map<number, FrameRequestCallback>();
let frameId = 0;

function advance(count = 1): void {
  for (let at = 0; at < count; at += 1) {
    const due = [...frames.values()];
    frames.clear();
    for (const callback of due) callback(performance.now());
    flushSync();
  }
}

beforeEach(() => {
  frames.clear();
  frameId = 0;
  vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback): number => {
    frameId += 1;
    frames.set(frameId, callback);
    return frameId;
  });
  vi.stubGlobal('cancelAnimationFrame', (id: number): void => {
    frames.delete(id);
  });
});

afterEach(() => {
  if (app !== null) void unmount(app);
  app = null;
  document.body.innerHTML = '';
  records.length = 0;
  keptMounted.length = 0;
  vi.unstubAllGlobals();
});

/** What each part's wrapper reserves, in the order the list holds them. */
function reserved(): number[] {
  return [...document.querySelectorAll<HTMLElement>('.conv [data-t]')].map(
    (row) => Number.parseFloat(row.style.minHeight) || 0,
  );
}

/** The crossing, from a page whose turn is one row to a page whose turn is parts. */
function cross(server: ReturnType<typeof stub>): void {
  server.page([{ key: 't-big', messages: turn(BEFORE) }]);
  // The row is one item, and its height is what the column remembers of it.
  expect(records.at(-1)?.length, 'the turn is one row before the crossing').toBe(1);
  resized(MEASURED);
  flushSync();
  server.page([{ key: 't-big', messages: turn(AFTER) }]);
}

describe('a turn crossing the split at the foot', () => {
  it('reserves the height of the row it replaced, and mounts every part', () => {
    const server = stub();
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    cross(server);

    const rows = document.querySelectorAll('.conv [data-t]');
    expect(rows.length, 'the turn is parts after the crossing').toBeGreaterThan(1);

    // **The reservation is the whole row's height, split by rows**: the parts
    // carry it as their floor, so their first report leaves the list's height
    // where the reader left it. Rounded per part, so the sum is off by at most
    // a pixel a part.
    const heights = reserved();
    const sum = heights.reduce((total, at) => total + at, 0);
    expect(
      Math.abs(sum - MEASURED),
      'the parts reserve the height the one row had',
    ).toBeLessThanOrEqual(heights.length);

    // **By rows, not by parts**: the tail of the turn holds a row or two of its
    // hundred-odd, and an equal share would reserve a full slice for it - the
    // same class of jump this seed exists to stop, released a frame later.
    const tail = heights.at(-1) ?? 0;
    const full = Math.max(...heights);
    expect(tail, 'the tail reserves its own rows').toBeGreaterThan(0);
    expect(tail, 'and not a full slice share of the row').toBeLessThan(full / 5);

    // **And every one of them reports now**: a part outside the window is an
    // estimate, and the estimate is what moves the scroll.
    expect(keptMounted.at(-1), 'the list mounts every part of the crossing').toBe(
      JSON.stringify(heights.map((_, at) => at)),
    );
  });

  it('holds the seed while a part has not reported, and releases it after', () => {
    const server = stub();
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    cross(server);
    expect(
      reserved().some((at) => at > 0),
      'the crossing seeded the parts',
    ).toBe(true);

    // **Past the seed's own frame budget with no report from the parts**: the
    // set-aside index is the only slot with a size, and every part is still
    // waiting - releasing now would hand them back to the estimate.
    advance(4);
    expect(
      reserved().some((at) => at > 0),
      'an unreported part keeps its seed',
    ).toBe(true);
    expect(keptMounted.at(-1), 'and stays mounted to report').toBe(
      JSON.stringify(reserved().map((_, at) => at)),
    );

    // Every item reports, and the seed goes on the next frame.
    resized(600);
    flushSync();
    advance(1);
    expect(
      reserved().every((at) => at === 0),
      'a reported part drops its floor',
    ).toBe(true);
    expect(keptMounted.at(-1), 'and the list mounts on its own window again').toBe('[]');
  });

  it('lets the seed go even where no report ever comes', () => {
    const server = stub();
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    cross(server);
    expect(
      reserved().some((at) => at > 0),
      'the crossing seeded the parts',
    ).toBe(true);

    // A part the list never draws would otherwise hold the seed forever; the
    // wait is bounded, and the bound is the one that keeps the list live.
    advance(10);
    expect(
      reserved().every((at) => at === 0),
      'the bounded wait still releases',
    ).toBe(true);
  });
});
