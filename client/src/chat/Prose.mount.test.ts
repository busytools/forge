// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import Prose from './Prose.svelte';
import { clearObservers, installResizeObserver, resized } from './testing/viewport';

/**
 * A report's table door, as MOUNTED DOM.
 *
 * **The predicate is pinned in `prose.test`; this is the wiring.** A door is a
 * tab stop only while its table overflows, and only the CLIENT can measure
 * that: jsdom performs no layout, so the widths are stated here and the
 * observer's callback is what the test fires. A predicate that is right while
 * the effect that adds the attribute is missing or never runs would leave
 * every wide table unreachable by keyboard, which no render-level test sees.
 *
 * **Every resize is fired WITH a height.** The shim delivers a height only to
 * observers whose node is connected and was actually observed, so a mount
 * that drops `observer.observe(node)` leaves the callback unfired and the
 * assertions below red; a bare `resized()` would fire it anyway and keep the
 * test green over a dead observation.
 */
installResizeObserver();

const REPORT = '## Findings\n\n| # | Severity |\n|---|---|\n| 1 | Important |';

/** The width pair the door reads, stated where jsdom has no layout. */
function widths(el: HTMLElement, scroll: number, client: number): void {
  Object.defineProperty(el, 'scrollWidth', { configurable: true, value: scroll });
  Object.defineProperty(el, 'clientWidth', { configurable: true, value: client });
}

describe("a report table's door", () => {
  let target: HTMLElement;
  let app: ReturnType<typeof mount> | undefined;

  beforeEach(() => {
    target = document.createElement('div');
    document.body.append(target);
    app = mount(Prose, { target, props: { text: REPORT, report: true } });
    flushSync();
  });

  afterEach(() => {
    if (app !== undefined) void unmount(app);
    target.remove();
    clearObservers();
  });

  it('takes the tab stop when the table overflows and gives it back when it fits', () => {
    const door = target.querySelector<HTMLElement>('.tbl');
    expect(door, 'precondition: the report door drew').not.toBeNull();
    if (door === null) return;

    // jsdom's zero widths: nothing measured, no stop.
    expect(door.getAttribute('tabindex'), 'no layout, no stop').toBeNull();

    widths(door, 1531, 731);
    resized(600);
    flushSync();
    expect(door.getAttribute('tabindex'), 'an overflowing table is reachable').toBe('0');

    widths(door, 731, 731);
    resized(600);
    flushSync();
    expect(door.getAttribute('tabindex'), 'a fitting table is not a dead stop').toBeNull();
  });
});

/**
 * **A detached row's ordinal must not outlive it.** The duplicate numbering
 * is page order, so unmounting one of two ending rows once left the survivor
 * announced "Findings table 2" with no first door anywhere. The cleanup
 * renumbers synchronously: Svelte detaches the effect's own DOM before the
 * teardown runs (5.57.1), so the pass already sees the page without the row.
 */
describe('two doors, one unmounted', () => {
  it('renumbers the survivor to the base name', async () => {
    const first = document.createElement('div');
    const second = document.createElement('div');
    document.body.append(first, second);
    const report = '# Findings\n\n| a |\n| - |\n| 1 |';
    const one = mount(Prose, { target: first, props: { text: report, report: true } });
    flushSync();
    const two = mount(Prose, { target: second, props: { text: report, report: true } });
    flushSync();
    const doorIn = (root: HTMLElement): HTMLElement | null =>
      root.querySelector<HTMLElement>('.tbl');

    expect(doorIn(first)?.getAttribute('aria-label'), 'the first door is the base').toBe(
      'Findings table',
    );
    expect(doorIn(second)?.getAttribute('aria-label'), 'and the second is numbered').toBe(
      'Findings table 2',
    );

    // **The assertion runs before any await.** The renumber is synchronous in
    // the teardown, so this passes today; a regression back to a deferred
    // pass would leave the second door numbered when this line runs.
    const done = unmount(one);
    first.remove();
    expect(doorIn(second)?.getAttribute('aria-label'), 'the survivor takes the base back').toBe(
      'Findings table',
    );
    await done;

    await unmount(two);
    second.remove();
  });
});
