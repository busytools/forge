// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { scrollAsk } from '../session/scroll-ask';
import type { MonitorStripRow } from '../session/view';
import MonitorsSegment from './MonitorsSegment.svelte';
import { monitors } from './monitors.svelte';
import { stripSegment } from './testing/strip-segment';

/**
 * The segment's interaction state machine, which SSR cannot hold - the same
 * guards its siblings pin, because it is their sibling by construction: the
 * hover-into-the-gap crossing, the close grace, focus opening and Escape
 * closing (toggle and rows, with focus returned), the tap whose synthesised
 * enter must not eat its click, and the mouseup that lets a press go.
 *
 * On top of the machine it pins what is this row's own: the ring a running
 * monitor wears, the check a settled one does, and the command drawn under
 * each row.
 */
let app: Record<string, unknown> | null = null;

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
  monitors.sync(null);
  scrollAsk.set(null);
  vi.useRealTimers();
});

beforeEach(() => {
  vi.useFakeTimers();
});

const MONITORS: MonitorStripRow[] = [
  {
    id: 'm1',
    running: true,
    completed: false,
    name: 'ci-watch',
    label: 'persistent',
    command: 'gh run watch 18234567',
  },
  {
    id: 'm2',
    running: false,
    completed: true,
    name: 'log-tail',
    label: 'completed 2m',
    command: 'tail -f forge.log',
  },
  {
    id: 'm3',
    running: true,
    completed: false,
    name: 'deps',
    label: 'persistent',
    command: 'npm outdated',
  },
];

function draw(rows: MonitorStripRow[] = MONITORS) {
  monitors.sync(rows);
  app = mount(MonitorsSegment, { target: document.body });
  flushSync();
}

const toggle = () => document.querySelector<HTMLButtonElement>('.sg-tog');
const list = () => document.querySelector('.sg-list');
const rows = () => [...document.querySelectorAll<HTMLButtonElement>('.sg-it')];

/** A pointer event of the kind the browser synthesises, with its device said. */
function pointer(type: string, pointerType: string): PointerEvent {
  return new PointerEvent(type, { pointerType, bubbles: false });
}

describe("the monitors row's interaction state machine", () => {
  stripSegment({ draw, toggle, list, rows });

  it('draws the mark per state, with the command under each row', () => {
    draw();
    toggle()?.click();
    flushSync();

    expect(rows(), 'one row per monitor').toHaveLength(3);
    expect(rows()[0]?.querySelector('.ring'), 'a running monitor wears the ring').not.toBeNull();
    expect(rows()[1]?.querySelector('.ic.ok'), 'a completed one wears the check').not.toBeNull();
    expect(rows()[1]?.classList.contains('settled')).toBe(true);
    expect(rows()[2]?.querySelector('.ring'), 'and the second running one its ring').not.toBeNull();
    expect(rows()[0]?.querySelector('.nm')?.textContent?.trim()).toBe('ci-watch');
    expect(rows()[0]?.querySelector('.n')?.textContent?.trim()).toBe('persistent');
    const subs = [...document.querySelectorAll<HTMLElement>('.sg-sub')];
    expect(subs.map((sub) => sub.textContent?.trim())).toEqual([
      '$ gh run watch 18234567',
      '$ tail -f forge.log',
      '$ npm outdated',
    ]);
  });

  it('counts only the running monitors on the toggle', () => {
    draw();
    // Two of the three run, so a count read off the wrong side reads one.
    expect(toggle()?.textContent).toContain('2 running');
  });

  /**
   * **A settled monitor's mark is picked by OUTCOME.** Only `completed` is
   * a success: the wire folds a failed or killed watch into `stopped`, and
   * a stopped or timed-out watch drawing the green check would read as one
   * that ended well.
   */
  it('draws a failed ending, not a check, for stopped and timed-out watches', () => {
    draw([
      {
        id: 's1',
        running: false,
        completed: false,
        name: 'stopped',
        label: 'stopped 1m',
        command: 'a',
      },
      {
        id: 't1',
        running: false,
        completed: false,
        name: 'timed-out',
        label: 'timed out 1m',
        command: 'b',
      },
      {
        id: 'c1',
        running: false,
        completed: true,
        name: 'completed',
        label: 'completed 1m',
        command: 'c',
      },
    ]);
    toggle()?.click();
    flushSync();

    expect(
      rows()[0]?.querySelector('.ic.bad'),
      'a stopped watch wears the failed mark',
    ).not.toBeNull();
    expect(rows()[0]?.querySelector('.ic.ok'), 'never the green check').toBeNull();
    expect(rows()[1]?.querySelector('.ic.bad'), 'so does a timed-out one').not.toBeNull();
    expect(
      rows()[2]?.querySelector('.ic.ok'),
      'only a completed one wears the check',
    ).not.toBeNull();
  });

  it('holds when the pointer enters the panel over a sub-line, not a row', () => {
    // The command lines carry no row of their own, and entering the panel
    // over one must not leave the close armed from the gap crossing.
    draw();
    toggle()?.dispatchEvent(pointer('pointerenter', 'mouse'));
    flushSync();
    toggle()?.dispatchEvent(pointer('pointerleave', 'mouse'));
    flushSync();
    const grp = document.querySelector('.sg-grp');
    expect(grp, 'the list drew its groups').not.toBeNull();
    expect(grp?.querySelector('.sg-sub'), 'a group carries its command line').not.toBeNull();

    grp?.dispatchEvent(pointer('pointerenter', 'mouse'));
    flushSync();
    vi.advanceTimersByTime(150);
    flushSync();

    expect(list(), 'the entry holds the panel open').not.toBeNull();
  });

  it('closes on a row pick and asks for nothing', () => {
    draw();
    toggle()?.click();
    flushSync();
    rows()[0]?.click();
    flushSync();

    expect(list(), 'the pick closes the list').toBeNull();
    expect(get(scrollAsk), 'and asks the column for nothing').toBeNull();
  });
});
