// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { scrollAsk } from '../session/scroll-ask';
import ConnectorsSegment from './ConnectorsSegment.svelte';
import { connectors } from './connectors.svelte';
import { stripSegment } from './testing/strip-segment';

/**
 * The segment's interaction state machine, which SSR cannot hold - the same
 * guards its two strip siblings pin, because it is their sibling by
 * construction: the hover-into-the-gap crossing, the close grace, focus
 * opening and Escape closing, the tap whose synthesised enter must not eat
 * its click, and the rows' own focus and Escape.
 */
let app: Record<string, unknown> | null = null;

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
  connectors.sync(null);
  scrollAsk.set(null);
  vi.useRealTimers();
});

beforeEach(() => {
  vi.useFakeTimers();
});

function draw(
  rows = [
    { kind: 'gotify' as const, id: 'g-1', key: 'client-alerts', value: '>=5' },
    {
      kind: 'slack' as const,
      id: 's-1',
      key: 'forge',
      value: 'mentions anywhere \u{b7} mentions only',
    },
  ],
) {
  connectors.sync(rows);
  app = mount(ConnectorsSegment, { target: document.body });
  flushSync();
}

const toggle = () => document.querySelector<HTMLButtonElement>('.sg-tog');
const list = () => document.querySelector('.sg-list');
const rows = () => [...document.querySelectorAll<HTMLButtonElement>('.sg-it')];

describe("the connectors row's interaction state machine", () => {
  stripSegment({ draw, toggle, list, rows });

  it('closes on a row pick and asks for nothing: a subscription has no destination', () => {
    draw();
    toggle()?.click();
    flushSync();
    expect(
      rows()[0]?.textContent,
      'the row reads as its key and value, separators spaced where they have them',
    ).toContain('client-alerts');
    rows()[0]?.click();
    flushSync();

    expect(list(), 'the pick closes the list').toBeNull();
    expect(get(scrollAsk), 'and asks the column for nothing').toBeNull();
  });

  it("leads each row with its connector's glyph, so slack reads from gotify", () => {
    draw();
    toggle()?.click();
    flushSync();

    expect(
      rows()[0]?.querySelector('use')?.getAttribute('href'),
      'a gotify row wears the gotify glyph',
    ).toBe('#i-gotify');
    expect(
      rows()[1]?.querySelector('use')?.getAttribute('href'),
      'a slack row wears the slack glyph',
    ).toBe('#i-slack');
  });

  it('draws two subscriptions that read the same words without colliding', () => {
    // The live crash shape: a mentions watcher beside the auto-subscribed
    // conversation in one workspace draws the same words twice, and rows
    // keyed by those words throw. Keyed by the subscription's own id, both
    // draw.
    draw([
      {
        kind: 'slack' as const,
        id: 's-1',
        key: 'forge',
        value: 'mentions anywhere \u{b7} mentions only',
      },
      {
        kind: 'slack' as const,
        id: 's-2',
        key: 'forge',
        value: 'forge \u{b7} every message',
      },
    ]);
    toggle()?.click();
    flushSync();

    expect(rows(), 'both subscriptions drew').toHaveLength(2);
  });

  it('returns focus to the toggle when a row Escape closes the list', () => {
    draw();
    toggle()?.click();
    flushSync();
    const row = rows()[0];
    row?.focus();
    row?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    flushSync();

    expect(list(), 'Escape on a row closes it').toBeNull();
    expect(document.activeElement, 'and focus returns to the toggle').toBe(toggle());
  });
});
