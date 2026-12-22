// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { scrollAsk } from '../session/scroll-ask';
import type { McpRow } from '../session/view';
import McpSegment from './McpSegment.svelte';
import { mcp } from './mcp.svelte';
import { stripSegment } from './testing/strip-segment';

/**
 * The segment's interaction state machine, which SSR cannot hold - the same
 * guards its four strip siblings pin, because it is their sibling by
 * construction: the hover-into-the-gap crossing, the close grace, focus
 * opening and Escape closing (toggle and rows, with focus returned), the tap
 * whose synthesised enter must not eat its click, the mouseup that lets a
 * press go, and the pointer-leave that must not close over a focused row.
 *
 * On top of the machine it pins what is this row's own: the status depth the
 * inspector's section used to hold - the tools, the command, the failure
 * reason - drawn in the panel.
 */
let app: Record<string, unknown> | null = null;

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
  mcp.sync(null);
  scrollAsk.set(null);
  vi.useRealTimers();
});

beforeEach(() => {
  vi.useFakeTimers();
});

const SERVERS: McpRow[] = [
  {
    name: 'forge',
    k: 'forge \u{b7} session',
    v: '24 tools',
    tools: ['roster', 'session'],
    command: 'node /opt/mcp-servers/forge-server.js',
    reason: null,
    synthetic: false,
  },
  {
    name: 'context7',
    k: 'context7 \u{b7} sdk',
    v: '2 tools',
    tools: ['query-docs', 'resolve-library-id'],
    command: 'npx -y @upstash/context7-mcp',
    reason: null,
    synthetic: false,
  },
  {
    name: 'vercel',
    k: 'vercel \u{b7} session',
    v: 'needs sign-in',
    tools: [],
    command: null,
    reason: 'OAuth token expired',
    synthetic: false,
  },
];

function draw(rows: McpRow[] = SERVERS) {
  mcp.sync(rows);
  app = mount(McpSegment, { target: document.body });
  flushSync();
}

const toggle = () => document.querySelector<HTMLButtonElement>('.sg-tog');
const list = () => document.querySelector('.sg-list');
const rows = () => [...document.querySelectorAll<HTMLButtonElement>('.sg-it')];
const subs = () => [...document.querySelectorAll<HTMLElement>('.sg-sub')];

/** A pointer event of the kind the browser synthesises, with its device said. */
function pointer(type: string, pointerType: string): PointerEvent {
  return new PointerEvent(type, { pointerType, bubbles: false });
}

describe("the MCP row's interaction state machine", () => {
  stripSegment({ draw, toggle, list, rows });

  it('draws each server with its state, and the status depth under it', () => {
    draw();
    toggle()?.click();
    flushSync();

    expect(rows(), 'one row per server').toHaveLength(3);
    expect(
      rows()[0]?.querySelector('.nm')?.textContent?.trim(),
      'the name and scope lead, in the accent the sibling rows use',
    ).toBe('forge \u{b7} session');
    expect(
      rows()[0]?.querySelector('.nm')?.classList.contains('lead'),
      'and take the row, so a long pair elides instead of pushing the state out',
    ).toBe(true);
    expect(
      rows()[0]?.querySelector('.n')?.textContent?.trim(),
      'the state rides the right-hand figure',
    ).toBe('24 tools');
    expect(
      subs().map((sub) => sub.textContent?.trim()),
      'the panel carries what backs each server and what it offers',
    ).toEqual([
      'runs node /opt/mcp-servers/forge-server.js',
      'tools roster, session',
      'runs npx -y @upstash/context7-mcp',
      'tools query-docs, resolve-library-id',
      'OAuth token expired',
    ]);
    expect(subs()[4]?.classList.contains('bad'), 'a failure reason draws in the bad tone').toBe(
      true,
    );
  });

  it('holds when the pointer enters the panel over a sub-line, not a row', () => {
    // The sub-lines carry no row of their own, and entering the panel over
    // one used to leave the close armed from the gap crossing: the panel
    // shut before a hand could arrive.
    draw();
    toggle()?.dispatchEvent(pointer('pointerenter', 'mouse'));
    flushSync();
    toggle()?.dispatchEvent(pointer('pointerleave', 'mouse'));
    flushSync();
    const grp = document.querySelector('.sg-grp');
    expect(grp, 'the list drew its groups').not.toBeNull();
    expect(grp?.querySelector('.sg-sub'), 'a group carries its sub-lines').not.toBeNull();

    // jsdom fires no enter on an ancestor for a synthetic child event, so
    // the group's own enter stands in for the entry landing on its sub-line.
    grp?.dispatchEvent(pointer('pointerenter', 'mouse'));
    flushSync();
    vi.advanceTimersByTime(150);
    flushSync();

    expect(list(), 'the entry holds the panel open').not.toBeNull();
  });

  it('closes on a row pick and asks for nothing: the drive page is not built', () => {
    draw();
    toggle()?.click();
    flushSync();
    rows()[0]?.click();
    flushSync();

    expect(list(), 'the pick closes the list').toBeNull();
    expect(get(scrollAsk), 'and asks the column for nothing').toBeNull();
  });

  it('draws two servers reading the same state without colliding', () => {
    // Rows key on the server's name, and the state text is what they share:
    // keyed by a drawn figure, this pair throws.
    draw([
      {
        name: 'a',
        k: 'a \u{b7} session',
        v: '2 tools',
        tools: [],
        command: null,
        reason: null,
        synthetic: false,
      },
      {
        name: 'b',
        k: 'b \u{b7} session',
        v: '2 tools',
        tools: [],
        command: null,
        reason: null,
        synthetic: false,
      },
    ]);
    toggle()?.click();
    flushSync();

    expect(rows(), 'both servers drew').toHaveLength(2);
  });
});
