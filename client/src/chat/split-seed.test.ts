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
 * the dev stack at the 121-row crossing: height 7,131 -> 6,654 (-477), then
 * back to 7,162 over a 500px glide.
 *
 * **The whole row's measured height is the one true number the crossing has**,
 * so the parts are seeded from it in proportion to the rows each draws, and
 * every part is mounted for the frames it takes them to report - a part
 * outside the drawn window reports nothing and would keep the estimate. What
 * this test can see is exactly that: the parts reserve the height the single
 * row had, and the list is told to mount them all.
 */
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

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

const LEAD: SessionSlot = { org: 'Busytools', project: 'forge', label: 'lead' };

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
        fn({ kind: 'page', conversation: LEAD, turns, cursor: null });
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

afterEach(() => {
  if (app !== null) void unmount(app);
  app = null;
  document.body.innerHTML = '';
  records.length = 0;
  keptMounted.length = 0;
});

describe('a turn crossing the split at the foot', () => {
  it('reserves the height of the row it replaced, and mounts every part', () => {
    const server = stub();
    app = mount(Chat, {
      target: document.body,
      props: { slot: LEAD, connection: server.connection },
    });
    flushSync();
    server.page([{ key: 't-big', messages: turn(BEFORE) }]);

    // The row is one item, and its height is what the column remembers of it.
    expect(records.at(-1)?.length, 'the turn is one row before the crossing').toBe(1);
    resized(MEASURED);
    flushSync();

    server.page([{ key: 't-big', messages: turn(AFTER) }]);

    const rows = [...document.querySelectorAll<HTMLElement>('.conv [data-t]')];
    expect(rows.length, 'the turn is parts after the crossing').toBeGreaterThan(1);

    // **The reservation is the whole row's height, split by rows**: the parts
    // carry it as their floor, so their first report leaves the list's height
    // where the reader left it. Rounded per part, so the sum is off by at most
    // a pixel a part.
    const reserved = rows.reduce(
      (sum, row) => sum + (Number.parseFloat(row.style.minHeight) || 0),
      0,
    );
    expect(
      Math.abs(reserved - MEASURED),
      'the parts reserve the height the one row had',
    ).toBeLessThanOrEqual(rows.length);

    // **And every one of them reports now**: a part outside the window is an
    // estimate, and the estimate is what moves the scroll.
    expect(keptMounted.at(-1), 'the list mounts every part of the crossing').toBe(
      JSON.stringify(rows.map((_, at) => at)),
    );
  });
});
