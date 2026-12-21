// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { scrollAsk } from '../session/scroll-ask';
import SchedulesSegment from './SchedulesSegment.svelte';
import { schedules } from './schedules.svelte';
import { stripSegment } from './testing/strip-segment';

/**
 * The segment's interaction state machine, which SSR cannot hold - the same
 * guards its three strip siblings pin, because it is their sibling by
 * construction: the hover-into-the-gap crossing, the close grace, focus
 * opening and Escape closing (toggle and rows, with focus returned), the tap
 * whose synthesised enter must not eat its click, the mouseup that lets a
 * press go, and the pointer-leave that must not close over a focused row.
 */
let app: Record<string, unknown> | null = null;

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
  schedules.sync(null);
  scrollAsk.set(null);
  vi.useRealTimers();
});

beforeEach(() => {
  vi.useFakeTimers();
});

function draw(
  rows = [
    { id: 'c-1', key: 'rules sweep', value: 'in 27d \u{b7} recurring' },
    { id: 'c-2', key: 'plugin audit', value: 'in 27d \u{b7} one-shot' },
  ],
) {
  schedules.sync(rows);
  app = mount(SchedulesSegment, { target: document.body });
  flushSync();
}

const toggle = () => document.querySelector<HTMLButtonElement>('.sg-tog');
const list = () => document.querySelector('.sg-list');
const rows = () => [...document.querySelectorAll<HTMLButtonElement>('.sg-it')];

describe("the schedules row's interaction state machine", () => {
  stripSegment({ draw, toggle, list, rows });

  it('closes on a row pick and asks for nothing: a schedule has no destination', () => {
    draw();
    toggle()?.click();
    flushSync();
    expect(rows()[0]?.textContent, 'the row reads as its key and value').toContain('rules sweep');
    expect(
      rows()[0]?.querySelector('.nm')?.textContent?.trim(),
      'the key wears the accent class the sibling rows lead with',
    ).toBe('rules sweep');
    expect(
      rows()[0]?.querySelector('.nm')?.classList.contains('lead'),
      'and takes the row, so a long description elides instead of pushing the countdown out',
    ).toBe(true);
    rows()[0]?.click();
    flushSync();

    expect(list(), 'the pick closes the list').toBeNull();
    expect(get(scrollAsk), 'and asks the column for nothing').toBeNull();
  });

  it('draws two schedules reading the same words without colliding', () => {
    // Two crons can share a description (or a first prompt line), and rows
    // keyed by the drawn words throw on exactly that pair.
    draw([
      { id: 'c-1', key: 'rules sweep', value: 'in 27d \u{b7} recurring' },
      { id: 'c-2', key: 'rules sweep', value: 'in 2h \u{b7} one-shot' },
    ]);
    toggle()?.click();
    flushSync();

    expect(rows(), 'both schedules drew').toHaveLength(2);
  });
});
