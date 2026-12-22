// @vitest-environment jsdom
import { readFileSync } from 'node:fs';

import { flushSync, mount, unmount } from 'svelte';
import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { scrollAsk } from '../session/scroll-ask';
import type { TaskStripRow } from '../session/view';
import TasksSegment from './TasksSegment.svelte';
import { tasks } from './tasks.svelte';
import { stripSegment } from './testing/strip-segment';

/**
 * The segment's interaction state machine, which SSR cannot hold - the same
 * guards its siblings pin, because it is their sibling by construction: the
 * hover-into-the-gap crossing, the close grace, focus opening and Escape
 * closing (toggle and rows, with focus returned), the tap whose synthesised
 * enter must not eat its click, and the mouseup that lets a press go.
 *
 * On top of the machine it pins what is this row's own: a mark per state, the
 * lit row a change leaves behind, and rows keyed by the task's own id - two
 * tasks can share a subject.
 */
let app: Record<string, unknown> | null = null;

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
  tasks.sync(null);
  scrollAsk.set(null);
  vi.useRealTimers();
});

beforeEach(() => {
  vi.useFakeTimers();
});

const TASKS: TaskStripRow[] = [
  {
    id: 't1',
    status: 'in_progress',
    display: 'Landing the schedules row',
    subject: 'Land the schedules row',
    owner: 'orchestrator',
    meta: 'in progress \u{b7} 2h',
  },
  {
    id: 't2',
    status: 'waiting',
    display: 'Port the cmdline rule',
    subject: 'Port the cmdline rule',
    owner: 'builder',
    meta: 'waiting \u{b7} on a design call',
  },
  {
    id: 't3',
    status: 'completed',
    display: 'Draw the connector row',
    subject: 'Draw the connector row',
    owner: null,
    meta: 'completed',
  },
  {
    id: 't4',
    status: 'pending',
    display: 'Decide the collapse rule',
    subject: 'Decide the collapse rule',
    owner: null,
    meta: 'pending',
  },
];

function draw(rows: TaskStripRow[] = TASKS) {
  tasks.sync(rows);
  app = mount(TasksSegment, { target: document.body });
  flushSync();
}

const toggle = () => document.querySelector<HTMLButtonElement>('.sg-tog');
const list = () => document.querySelector('.sg-list');
const rows = () => [...document.querySelectorAll<HTMLButtonElement>('.sg-it')];

describe("the tasks row's interaction state machine", () => {
  /**
   * The door this segment is the way into the board by: the strip lists the
   * seat's rows, and the whole project's board hangs off it. The href is the
   * page's to build (the router's own encoder), so what is pinned here is
   * that the list carries it, first, and that the door closes what it opened.
   */
  it('carries the way into the board, and closes the list when it is taken', () => {
    tasks.sync(TASKS);
    app = mount(TasksSegment, {
      target: document.body,
      props: { href: '/board/TestOrg/proj' },
    });
    flushSync();
    toggle()?.click();
    flushSync();

    const door = document.querySelector<HTMLAnchorElement>('.sg-list .sg-open');
    if (door === null) throw new Error('the strip draws no way into the board');
    expect(door.getAttribute('href'), 'the door leads somewhere else').toBe('/board/TestOrg/proj');
    // First in the list, so a reader looking for the board meets it before
    // the rows that are about this seat.
    expect(list()?.firstElementChild, "the door is not the list's first child").toBe(door);

    door.click();
    flushSync();
    expect(list(), 'the door left the list open over the page it opened').toBeNull();
  });

  it('draws no door for a seat with no board to open', () => {
    draw();
    toggle()?.click();
    flushSync();
    expect(document.querySelector('.sg-open'), 'a door drew with no href to lead to').toBeNull();
  });

  it('counts the finished tasks on the toggle', () => {
    draw();
    // One of the four is completed, so a count read off the wrong side
    // reads three: the fixture is asymmetric on purpose.
    expect(toggle()?.textContent, 'the toggle states the finished count').toContain('1 of 4');
  });

  stripSegment({ draw, toggle, list, rows });

  it('draws a mark per state, the subject in accent, and the facts under it', () => {
    draw();
    toggle()?.click();
    flushSync();

    expect(rows(), 'one row per task').toHaveLength(4);
    expect(rows()[0]?.querySelector('.ring'), 'in progress wears the live ring').not.toBeNull();
    expect(
      rows()[0]?.querySelector('.nm')?.textContent?.trim(),
      'a running row leads with its active form, in the accent the sibling rows use',
    ).toBe('Landing the schedules row');
    expect(
      rows()[0]?.querySelector('.nm')?.classList.contains('lead'),
      'and takes the row, so a long subject elides instead of pushing the owner out',
    ).toBe(true);
    expect(rows()[0]?.querySelector('.n')?.textContent?.trim()).toBe('orchestrator');
    expect(rows()[1]?.querySelector('.wait'), 'waiting wears the bars').not.toBeNull();
    // **A mark's class is a claim until the sheet draws it.** The wait span
    // existed with no rule at all, so it drew nothing while the row above it
    // drew a ring - and "the span is present" passes on a blank page. The
    // sheet is read for the rule, the way the density and salvage checks read
    // it, because jsdom applies no layout and would report every mark 0x0.
    // From the suite's own root, which the runner sets to the client: jsdom
    // rewrites `import.meta.url` to a non-file URL.
    const sheet = readFileSync('src/assets/web.css', 'utf8');
    for (const [selector, what] of [
      ['.sg-list .sg-it .ring', 'in progress'],
      ['.sg-list .sg-it .wait', 'waiting'],
      ['.sg-list .sg-it .hollow', 'pending'],
    ] as const) {
      expect(sheet, `${what}'s mark has no rule in the sheet`).toContain(selector);
    }
    expect(rows()[2]?.querySelector('.ic.ok'), 'completed wears the check').not.toBeNull();
    expect(rows()[2]?.classList.contains('settled'), 'and reads as settled').toBe(true);
    expect(rows()[3]?.querySelector('.hollow'), 'pending wears the hollow dot').not.toBeNull();
    const subs = [...document.querySelectorAll<HTMLElement>('.sg-sub')];
    expect(subs[0]?.textContent?.trim(), 'the facts ride a line under the row').toBe(
      'in progress \u{b7} 2h',
    );
  });

  /**
   * **A task that moved lights its row for a beat.** The lit id is the task's
   * own, and the class draws the same tint the reveal leaves - so the row
   * itself is the "something happened" signal, without the list being watched.
   */
  it('lights the row of a task that moved since the last read', () => {
    draw();
    toggle()?.click();
    flushSync();
    expect(rows()[0]?.classList.contains('hit'), 'nothing moved yet').toBe(false);

    // The same task, moved. The store lights it; the row draws it.
    tasks.sync(TASKS.map((row) => (row.id === 't1' ? { ...row, status: 'completed' } : row)));
    flushSync();

    const lit = rows().find((row) => row.classList.contains('hit'));
    expect(lit, 'the moved task lit no row').not.toBeUndefined();
    expect(
      lit?.querySelector('.nm')?.textContent?.trim(),
      'and it is the row of the task that moved',
    ).toBe('Landing the schedules row');

    vi.advanceTimersByTime(6500);
    flushSync();
    expect(
      rows().some((row) => row.classList.contains('hit')),
      'the light stayed on past its beat',
    ).toBe(false);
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

  it('draws two tasks reading the same subject without colliding', () => {
    // Rows key on the task's own id, and the subject is what they share:
    // keyed by a drawn word, this pair throws.
    draw([
      {
        id: 't1',
        status: 'in_progress',
        display: 'the same words',
        subject: 'the same words',
        owner: 'a',
        meta: 'in progress',
      },
      {
        id: 't2',
        status: 'pending',
        display: 'the same words',
        subject: 'the same words',
        owner: 'b',
        meta: 'pending',
      },
    ]);
    toggle()?.click();
    flushSync();

    expect(rows(), 'both tasks drew').toHaveLength(2);
  });
});
