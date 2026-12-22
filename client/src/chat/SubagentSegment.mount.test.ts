// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { SubagentCard } from '../session/wire';
import SubagentSegment from './SubagentSegment.svelte';
import { subagents } from './subagents.svelte';
import { stripSegment } from './testing/strip-segment';

/**
 * The segment's interaction state machine, which SSR cannot hold.
 *
 * Everything here is the runtime's: a hover that holds across the gap into
 * the list, the grace that closes after a leave, focus opening the list and
 * Escape closing it, and the tap path a finger takes - where the browser
 * synthesises a pointer enter before the click, and an unguarded hover arm
 * makes that click toggle the panel straight back shut.
 */
let app: Record<string, unknown> | null = null;

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
  subagents.sync(null);
  vi.useRealTimers();
});

beforeEach(() => {
  vi.useFakeTimers();
});

/** One card the list will show: running, so reachability cannot hide it. */
const card = (over: Partial<SubagentCard> = {}): SubagentCard => ({
  name: 'review the fold',
  dispatch_id: 'toolu_task',
  agent_type: 'code-reviewer',
  running: true,
  failed: false,
  backgrounded: false,
  ended_at: null,
  calls: 5,
  tail: [],
  usage: null,
  ...over,
});

function draw(cards: SubagentCard[] = [card()]) {
  subagents.sync(cards);
  subagents.syncReachable(new Set(cards.map((one) => one.dispatch_id)));
  app = mount(SubagentSegment, { target: document.body });
  flushSync();
}

const toggle = () => document.querySelector<HTMLButtonElement>('.sg-tog');
const list = () => document.querySelector('.sg-list');
const rows = () => [...document.querySelectorAll<HTMLButtonElement>('.sg-it')];
/** The list's text with the template's own layout whitespace collapsed. */
const said = () => (list()?.textContent ?? '').replace(/\s+/g, ' ').trim();

describe("the segment's interaction state machine", () => {
  // **The progress a tick carried is drawn where the card is**, which is what
  // lets the chat stop rowing that tick.
  it('draws the figures the frame reported on the card', () => {
    draw([card({ usage: { total_tokens: 10340, tool_uses: 2, duration_ms: 1848 } })]);
    toggle()?.click();
    flushSync();
    expect(said(), 'two tools, as the frame said').toContain('2 tools');
    expect(said(), 'the tokens the tick spent').toContain('10.3k tokens');
  });

  it('says one tool, not "1 tools"', () => {
    draw([card({ usage: { total_tokens: 10, tool_uses: 1, duration_ms: 900 } })]);
    toggle()?.click();
    flushSync();
    expect(said(), 'the first tick carries one').toContain('1 tool');
    expect(said(), 'and not the plural').not.toContain('1 tools');
  });

  stripSegment({ draw, toggle, list, rows });

  it('lists only the instances the page can reach', () => {
    draw([card({ dispatch_id: 'gone', running: false })]);
    // `draw` seeds every card as reachable; the page holds no dispatch here.
    subagents.syncReachable(new Set());
    flushSync();
    toggle()?.click();
    flushSync();

    // The counts are the session's, the list is not: a settled instance whose
    // row the conversation does not hold leads nowhere and is not listed.
    expect(list(), 'the panel drew').not.toBeNull();
    expect(document.querySelector('.sg-it'), 'and holds no row').toBeNull();
  });

  it('closes the panel when a row is picked, with or without a column to jump to', () => {
    // The row's own side effect is the ask; the column owns the scroll, and
    // what it does with the ask is Chat's to pin. What this holds is that the
    // pick closes the panel and asks without a row present to reveal.
    draw();
    toggle()?.click();
    flushSync();
    const row = document.querySelector<HTMLButtonElement>('.sg-it');
    row?.click();
    flushSync();

    expect(list(), 'the panel closes on a pick').toBeNull();
  });
});
