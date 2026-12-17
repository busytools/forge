// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { subjectKey } from '../protocol';
import type { SessionSlot } from '../wire/types';
import { composerRest, liveExtent, REST_CHROME, restingHeight } from './rest.svelte';

/**
 * The popover's virtualiser is a stub here, as in Composer.test.ts: the
 * composer mounts the real Autocomplete, and virtua measures through APIs
 * jsdom does not implement.
 */
vi.mock('virtua/svelte', async () => {
  const { default: Virtualizer } = await import('./VirtualizerStub.svelte');
  return { Virtualizer };
});

vi.mock('@tauri-apps/plugin-clipboard-manager', () => ({ writeText: vi.fn() }));

const { default: Harness } = await import('./Harness.svelte');
const { permissionAsk, record, take, wire } = await import('./testing');

describe('the resting composer height store', () => {
  it('keeps a height per seat and falls back to the last measured', () => {
    composerRest.set('seat-a', 80);
    expect(composerRest.of('seat-a'), 'the seat keeps its own reserve').toBe(80);
    composerRest.set('seat-b', 84);
    expect(composerRest.of('seat-a'), 'a neighbour does not overwrite it').toBe(80);
    expect(composerRest.of('seat-b')).toBe(84);
    expect(
      composerRest.of('never-measured'),
      'a seat opened before its rows measured reads the last known reserve',
    ).toBe(84);
  });

  it('ignores a non-positive height', () => {
    composerRest.set('seat-c', 90);
    composerRest.set('seat-c', 0);
    composerRest.set('seat-c', -4);
    expect(composerRest.of('seat-c'), 'only a measured height is a reserve').toBe(90);
    expect(composerRest.of('unknown-seat'), 'and a zero never becomes the fallback').toBe(90);
  });
});

describe('the live composer height store', () => {
  it('keeps a live height per seat', () => {
    composerRest.setLive('live-a', 120);
    composerRest.setLive('live-b', 140);
    expect(composerRest.liveOf('live-a'), 'the seat keeps its own live box height').toBe(120);
    expect(composerRest.liveOf('live-b'), 'a neighbour does not overwrite it').toBe(140);
  });

  it('falls back to the resting height for a seat with no live measurement', () => {
    composerRest.set('live-rest', 80);
    expect(composerRest.liveOf('live-rest'), 'unset live reads the resting reserve').toBe(80);
    composerRest.setLive('live-rest', 130);
    expect(composerRest.liveOf('live-rest'), 'a live measurement wins once published').toBe(130);
    expect(composerRest.of('live-rest'), 'and the resting reserve stays unchanged').toBe(80);
  });

  it('ignores a non-positive live height', () => {
    composerRest.setLive('live-c', 150);
    composerRest.setLive('live-c', 0);
    composerRest.setLive('live-c', -4);
    expect(composerRest.liveOf('live-c'), 'only a positive live height is a box').toBe(150);
  });
});

describe('the resting composer height', () => {
  it('is 0 until both resting rows have measured', () => {
    expect(restingHeight(0, 0), 'neither row measured').toBe(0);
    expect(restingHeight(34, 0), 'the field row has not mounted').toBe(0);
    expect(restingHeight(0, 44), 'the live row has not measured').toBe(0);
  });

  it('sums the two resting rows and the surface chrome', () => {
    expect(restingHeight(34, 44)).toBe(34 + 44 + REST_CHROME);
  });

  it('pins the surface chrome to the borders plus the foot padding', () => {
    expect(REST_CHROME, 'two 1.5px borders plus the 2px foot padding').toBe(5);
  });
});

describe('the live composer extent', () => {
  it('is the box plus the foot padding with no popover open', () => {
    expect(liveExtent(500, 632, [], 2)).toBe(134);
  });

  it('reaches the top of the highest open popover', () => {
    expect(liveExtent(500, 632, [400], 2)).toBe(234);
    expect(liveExtent(500, 632, [380, 420], 2)).toBe(254);
    expect(liveExtent(500, 632, [620], 2), 'a popover below the box top adds nothing').toBe(134);
  });

  it('reports nothing when the box has no measured height', () => {
    expect(liveExtent(0, 0, [], 2)).toBe(0);
    expect(liveExtent(0, 0, [400], 2)).toBe(0);
  });
});

/** What the composer's observers are watching, and whether they are still live. */
class WatchingResizeObserver {
  static all: WatchingResizeObserver[] = [];
  run: () => void;
  nodes: Element[] = [];
  active = true;
  constructor(run: () => void) {
    this.run = run;
    WatchingResizeObserver.all.push(this);
  }
  observe(node: Element): void {
    this.nodes.push(node);
  }
  disconnect(): void {
    this.active = false;
  }
}

function fire(node: Element): void {
  for (const watcher of WatchingResizeObserver.all) {
    if (watcher.active && watcher.nodes.includes(node)) watcher.run();
  }
}

function heightOf(node: Element | null, get: () => number): void {
  if (!(node instanceof HTMLElement)) throw new Error('the composer drew no node to measure');
  Object.defineProperty(node, 'clientHeight', { configurable: true, get });
}

/** A box's rect, as the layout would hand it back. */
function rectOf(node: Element | null, top: number, bottom: number): void {
  if (!(node instanceof HTMLElement)) throw new Error('the composer drew no node to measure');
  node.getBoundingClientRect = () => ({
    top,
    bottom,
    height: bottom - top,
    width: 0,
    left: 0,
    right: 0,
    x: 0,
    y: 0,
    toJSON: () => ({}),
  });
}

describe('the composer measurement', () => {
  let app: Record<string, unknown> | null = null;
  const original: unknown = Reflect.get(globalThis, 'ResizeObserver');

  beforeEach(() => {
    WatchingResizeObserver.all = [];
    Reflect.set(globalThis, 'ResizeObserver', WatchingResizeObserver);
  });

  afterEach(() => {
    if (app !== null) void unmount(app);
    app = null;
    document.body.innerHTML = '';
    Reflect.set(globalThis, 'ResizeObserver', original);
  });

  it('reads the field row after it mounts and ignores a take card height', () => {
    const slot: SessionSlot = { org: 'Busytools', project: 'forge', label: 'rest-measure' };
    const key = subjectKey({ session: slot });
    app = mount(Harness, {
      target: document.body,
      props: { wire: wire(), initial: { slot }, dictation: false },
    }) as Record<string, unknown>;
    flushSync();

    const live = document.querySelector('.live-measure');
    const line = document.querySelector('.surf .slot > .line');
    let liveHeight = 34;
    let lineHeight = 46;
    heightOf(live, () => liveHeight);
    heightOf(line, () => lineHeight);
    if (live === null || line === null) throw new Error('the composer drew no resting rows');
    fire(live);
    fire(line);
    flushSync();
    expect(composerRest.of(key), 'the resting rows publish their sum and chrome').toBe(
      34 + 46 + REST_CHROME,
    );

    // A take replaces the field row with its card: its height is transient
    // chrome, not a reserve, so the published resting height stays put.
    const harness = app as unknown as {
      page: { record: unknown };
    };
    harness.page.record = record({
      slot,
      composer: { take: take(), notice: null, machine: null },
    });
    flushSync();
    expect(document.querySelector('.line.takeline'), 'the take card holds the row').not.toBeNull();
    liveHeight = 34;
    lineHeight = 130;
    fire(live);
    fire(line);
    flushSync();
    expect(composerRest.of(key), 'a take card height does not move the reserve').toBe(
      34 + 46 + REST_CHROME,
    );

    // The take ends and the field mounts again at its own height: the
    // measurement effect reads the freshly mounted row.
    harness.page.record = record({ slot });
    lineHeight = 50;
    flushSync();
    flushSync();
    expect(composerRest.of(key), 'the field row is read again once it mounts').toBe(
      34 + 50 + REST_CHROME,
    );
  });

  it('publishes the composer live box height, transient lanes included', () => {
    const slot: SessionSlot = { org: 'Busytools', project: 'forge', label: 'live-box' };
    const key = subjectKey({ session: slot });
    app = mount(Harness, {
      target: document.body,
      props: { wire: wire(), initial: { slot }, dictation: false },
    }) as Record<string, unknown>;
    flushSync();

    const comp = document.querySelector('.comp');
    if (comp === null) throw new Error('the composer drew no root box');
    rectOf(comp, 500, 632);
    fire(comp);
    flushSync();
    expect(composerRest.liveOf(key), 'the live box includes the wrapper foot padding').toBe(
      132 + 2,
    );

    rectOf(comp, 500, 710);
    fire(comp);
    flushSync();
    expect(composerRest.liveOf(key), 'a taller transient lane moves the live height').toBe(210 + 2);
  });

  it('reaches an open popover above the composer box', () => {
    const slot: SessionSlot = { org: 'Busytools', project: 'forge', label: 'live-pop' };
    const key = subjectKey({ session: slot });
    app = mount(Harness, {
      target: document.body,
      props: { wire: wire(), initial: { slot }, dictation: false },
    }) as Record<string, unknown>;
    flushSync();

    const comp = document.querySelector('.comp');
    if (comp === null) throw new Error('the composer drew no root box');
    rectOf(comp, 500, 632);
    const ac = document.createElement('div');
    ac.className = 'ac';
    rectOf(ac, 420, 520);
    comp.appendChild(ac);
    const hidden = document.createElement('div');
    hidden.className = 'pop';
    rectOf(hidden, 0, 0);
    comp.appendChild(hidden);
    fire(comp);
    flushSync();
    expect(composerRest.liveOf(key), 'the open list lifts the live height').toBe(632 - 420 + 2);

    const pop = document.createElement('div');
    pop.className = 'pop';
    rectOf(pop, 380, 520);
    comp.appendChild(pop);
    fire(comp);
    flushSync();
    expect(composerRest.liveOf(key), 'the higher dictation panel wins').toBe(632 - 380 + 2);

    ac.remove();
    pop.remove();
    hidden.remove();
    fire(comp);
    flushSync();
    expect(composerRest.liveOf(key), 'closing the popovers returns to the box alone').toBe(132 + 2);
  });

  it('publishes each seat from its own measurements across a seat switch', () => {
    const one: SessionSlot = { org: 'Busytools', project: 'forge', label: 'rest-switch-one' };
    const two: SessionSlot = { org: 'Busytools', project: 'forge', label: 'rest-switch-two' };
    const blockedSeat: SessionSlot = {
      org: 'Busytools',
      project: 'forge',
      label: 'rest-switch-blocked',
    };
    const keyOne = subjectKey({ session: one });
    const keyTwo = subjectKey({ session: two });
    const keyBlocked = subjectKey({ session: blockedSeat });
    app = mount(Harness, {
      target: document.body,
      props: { wire: wire(), initial: { slot: one }, dictation: false },
    }) as Record<string, unknown>;
    flushSync();
    const harness = app as unknown as {
      page: { slot: SessionSlot; record: unknown; reading: boolean };
    };

    const comp = document.querySelector('.comp');
    const live = document.querySelector('.live-measure');
    const line = document.querySelector('.surf .slot > .line');
    if (comp === null || live === null || line === null) {
      throw new Error('the composer drew no resting rows');
    }
    let liveHeight = 34;
    let lineHeight = 46;
    heightOf(live, () => liveHeight);
    heightOf(line, () => lineHeight);
    rectOf(comp, 500, 632);
    fire(live);
    fire(line);
    fire(comp);
    flushSync();
    expect(composerRest.of(keyOne), 'precondition: seat one measured its resting sum').toBe(
      34 + 46 + REST_CHROME,
    );
    expect(composerRest.liveOf(keyOne), 'precondition: seat one published its live box').toBe(
      132 + 2,
    );

    // Switching seats before the arriving seat's rows have measured: the
    // heights read for seat one are still in hand, and must not be published
    // under the seat being moved to.
    liveHeight = 0;
    lineHeight = 0;
    harness.page.slot = two;
    harness.page.record = record({ slot: two });
    flushSync();
    // A probe reserve moves the global fallback; the arriving seat reads it
    // only if nothing was written under its own key.
    composerRest.set('probe-one', 999);
    expect(
      composerRest.of(keyTwo),
      'nothing measured on seat one was published under seat two',
    ).toBe(999);

    // Seat two's own rows measuring publish seat two's own sum.
    liveHeight = 40;
    lineHeight = 60;
    fire(live);
    fire(line);
    flushSync();
    expect(composerRest.of(keyTwo), 'seat two publishes its own reserve').toBe(
      40 + 60 + REST_CHROME,
    );

    // A seat switching in behind a blocker has no field row to measure; the
    // previous seat's line height must not stand in for one.
    harness.page.reading = true;
    harness.page.slot = blockedSeat;
    harness.page.record = record({ slot: blockedSeat });
    flushSync();
    expect(
      document.querySelector('.surf .slot > .line'),
      'precondition: the blocker replaced the field row',
    ).toBeNull();
    composerRest.set('probe-two', 777);
    expect(
      composerRest.of(keyBlocked),
      'the blocked seat did not receive the previous seat line height',
    ).toBe(777);

    // Once the blocker clears, the field row mounts and the seat lands at the
    // sum of its own rows.
    lineHeight = 50;
    harness.page.reading = false;
    flushSync();
    const restored = document.querySelector('.surf .slot > .line');
    if (restored === null) throw new Error('the field row did not remount');
    heightOf(restored, () => lineHeight);
    fire(restored);
    flushSync();
    expect(composerRest.of(keyBlocked), 'the field row measured once it mounted').toBe(
      40 + 50 + REST_CHROME,
    );

    // Returning to seat one keeps its own reserve and live box.
    liveHeight = 34;
    lineHeight = 46;
    harness.page.slot = one;
    harness.page.record = record({ slot: one });
    flushSync();
    fire(live);
    fire(line);
    fire(comp);
    flushSync();
    expect(composerRest.of(keyOne), 'seat one keeps its own reserve').toBe(34 + 46 + REST_CHROME);
    expect(composerRest.liveOf(keyOne), 'and its own live box height').toBe(132 + 2);
  });

  it('re-measures when an open popover grows under its own observer', async () => {
    const slot: SessionSlot = { org: 'Busytools', project: 'forge', label: 'live-pop-grow' };
    const key = subjectKey({ session: slot });
    app = mount(Harness, {
      target: document.body,
      props: { wire: wire(), initial: { slot }, dictation: false },
    }) as Record<string, unknown>;
    flushSync();

    const comp = document.querySelector('.comp');
    if (comp === null) throw new Error('the composer drew no root box');
    rectOf(comp, 500, 632);

    // Open the real autocomplete popover by typing its trigger.
    const field = document.querySelector('textarea');
    if (!(field instanceof HTMLTextAreaElement)) throw new Error('the composer drew no field');
    field.value = '/';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    const ac = comp.querySelector('.ac');
    expect(ac, 'precondition: the autocomplete popover is drawn').not.toBeNull();
    if (!(ac instanceof HTMLElement)) throw new Error('the autocomplete popover is not an element');
    rectOf(ac, 420, 520);

    // Let the render land and the effect observe the open popover itself.
    await Promise.resolve();
    await Promise.resolve();
    flushSync();

    const watchersFor = (node: Element): WatchingResizeObserver[] =>
      WatchingResizeObserver.all.filter((watcher) => watcher.nodes.includes(node));
    expect(watchersFor(ac).length, 'the open popover is observed itself').toBeGreaterThan(0);

    // Fire the popover's own observer after it grows upward: the composer box
    // never changed and its observer never reported.
    rectOf(ac, 380, 520);
    fire(ac);
    flushSync();
    expect(composerRest.liveOf(key), 'the grown popover lifts the live height').toBe(632 - 380 + 2);

    // Closing the popover re-runs the effect and disconnects its observer.
    field.value = '';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    await Promise.resolve();
    await Promise.resolve();
    flushSync();
    expect(comp.querySelector('.ac'), 'the popover closed').toBeNull();
    expect(
      watchersFor(ac).every((watcher) => !watcher.active),
      'the closed popover observer is disconnected',
    ).toBe(true);
  });

  it('observes a popover remounted through the dock-ask gate with the same list', async () => {
    const slot: SessionSlot = { org: 'Busytools', project: 'forge', label: 'live-pop-remount' };
    const key = subjectKey({ session: slot });
    app = mount(Harness, {
      target: document.body,
      props: { wire: wire(), initial: { slot }, dictation: false },
    }) as Record<string, unknown>;
    flushSync();
    const harness = app as unknown as { page: { record: unknown } };

    const comp = document.querySelector('.comp');
    if (comp === null) throw new Error('the composer drew no root box');
    rectOf(comp, 500, 632);

    // Type the '/' trigger, then let an ask take the body: the draft survives
    // and the popover hides behind the dock-ask gate.
    const field = document.querySelector('textarea');
    if (!(field instanceof HTMLTextAreaElement)) throw new Error('the composer drew no field');
    field.value = '/';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    expect(comp.querySelector('.ac'), 'precondition: the popover is drawn').not.toBeNull();

    harness.page.record = record({ slot, pending_asks: [permissionAsk()] });
    flushSync();
    await Promise.resolve();
    await Promise.resolve();
    flushSync();
    expect(comp.querySelector('.ac'), 'precondition: the ask gate hid the popover').toBeNull();

    const watchersFor = (node: Element): WatchingResizeObserver[] =>
      WatchingResizeObserver.all.filter((watcher) => watcher.nodes.includes(node));
    const chip = (selector: string): HTMLElement => {
      const found = document.querySelector<HTMLElement>(selector);
      if (found === null) throw new Error(`the row drew no ${selector} chip`);
      return found;
    };

    // Swap the reader's draft into the body: the popover mounts under the
    // unchanged list, dictation panel and seat.
    chip('[data-draft]').click();
    flushSync();
    const first = comp.querySelector('.ac');
    if (!(first instanceof HTMLElement)) throw new Error('the draft body drew no popover');
    rectOf(first, 420, 520);
    await Promise.resolve();
    await Promise.resolve();
    flushSync();
    expect(
      watchersFor(first).some((watcher) => watcher.active),
      'the mounted popover is observed itself',
    ).toBe(true);
    expect(composerRest.liveOf(key), 'precondition: the open popover lifts the live height').toBe(
      632 - 420 + 2,
    );

    // Back to the ask and into the draft again: the popover is a new node under
    // the same list, and the observer has to move to the node that mounted.
    chip('[data-ask]').click();
    flushSync();
    expect(comp.querySelector('.ac'), 'the ask gate hid the popover again').toBeNull();
    chip('[data-draft]').click();
    flushSync();
    const second = comp.querySelector('.ac');
    if (!(second instanceof HTMLElement)) throw new Error('the popover did not remount');
    expect(second, 'the popover is a new node').not.toBe(first);
    rectOf(second, 420, 520);
    await Promise.resolve();
    await Promise.resolve();
    flushSync();
    rectOf(second, 380, 520);
    expect(
      watchersFor(second).some((watcher) => watcher.active),
      'the remounted popover is observed itself',
    ).toBe(true);

    // Fire the remounted popover's own observer after it grows upward: the
    // composer box never changed and its observer never reported.
    fire(second);
    flushSync();
    expect(composerRest.liveOf(key), 'the grown popover lifts the live height').toBe(632 - 380 + 2);
  });

  it('keeps a notice and paste chips out of the resting reserve', async () => {
    const slot: SessionSlot = { org: 'Busytools', project: 'forge', label: 'rest-transient' };
    const key = subjectKey({ session: slot });
    app = mount(Harness, {
      target: document.body,
      props: { wire: wire(), initial: { slot }, dictation: false },
    }) as Record<string, unknown>;
    flushSync();
    const harness = app as unknown as { page: { record: unknown } };
    const comp = document.querySelector('.comp');
    const live = document.querySelector('.live-measure');
    const line = document.querySelector('.surf .slot > .line');
    if (comp === null || live === null || line === null) {
      throw new Error('the composer drew no resting rows');
    }
    const liveHeight = 34;
    const lineHeight = 46;
    heightOf(live, () => liveHeight);
    heightOf(line, () => lineHeight);
    rectOf(comp, 500, 632);
    fire(live);
    fire(line);
    fire(comp);
    flushSync();
    expect(composerRest.of(key), 'precondition: the resting rows measured').toBe(
      34 + 46 + REST_CHROME,
    );

    // A line notice draws its row above the box; the row is transient chrome
    // and neither it nor the taller box it makes moves the resting reserve.
    harness.page.record = record({
      slot,
      composer: {
        take: null,
        notice: { kind: 'line', tone: 'q', text: 'nothing above -50 dBFS in 4s' },
        machine: null,
      },
    });
    flushSync();
    expect(
      document.querySelector('.notice.q'),
      'precondition: the notice row is drawn',
    ).not.toBeNull();
    rectOf(comp, 500, 700);
    fire(live);
    fire(line);
    fire(comp);
    flushSync();
    expect(composerRest.of(key), 'a notice row is transient chrome, not a reserve').toBe(
      34 + 46 + REST_CHROME,
    );
    expect(composerRest.liveOf(key), 'while the live box grew with the notice').toBe(202);

    // A landed notice record that draws no row leaves the reserve alone too.
    harness.page.record = record({
      slot,
      composer: {
        take: null,
        notice: {
          kind: 'landed',
          text: 'push it once CI is green',
          truncated: false,
          generation: 1,
        },
        machine: null,
      },
    });
    flushSync();
    expect(document.querySelector('.notice'), 'a landed notice draws no row here').toBeNull();
    fire(live);
    fire(line);
    flushSync();
    expect(composerRest.of(key), 'a landed notice leaves the resting reserve unchanged').toBe(
      34 + 46 + REST_CHROME,
    );

    // Pasted image chips draw above the box and are transient chrome too.
    harness.page.record = record({ slot });
    flushSync();
    const field = document.querySelector('textarea');
    if (!(field instanceof HTMLTextAreaElement)) throw new Error('the composer drew no field');
    const file = {
      name: 'shot.png',
      type: 'image/png',
      size: 2,
      arrayBuffer: () => Promise.resolve(new Uint8Array([104, 105]).buffer.slice(0)),
    };
    const event = new Event('paste', { bubbles: true, cancelable: true });
    Object.defineProperty(event, 'clipboardData', {
      value: { items: [{ kind: 'file', type: file.type, getAsFile: () => file }] },
    });
    field.dispatchEvent(event);
    flushSync();
    await Promise.resolve();
    await Promise.resolve();
    flushSync();
    expect(
      document.querySelectorAll('.comp .paste'),
      'precondition: the paste chip is drawn',
    ).toHaveLength(1);
    rectOf(comp, 500, 720);
    fire(live);
    fire(line);
    fire(comp);
    flushSync();
    expect(composerRest.of(key), 'paste chips are transient chrome, not a reserve').toBe(
      34 + 46 + REST_CHROME,
    );
    expect(composerRest.liveOf(key), 'while the live box grew with the chip row').toBe(222);
  });

  it('keeps a dock ask out of the resting reserve', () => {
    const slot: SessionSlot = { org: 'Busytools', project: 'forge', label: 'rest-dock' };
    const key = subjectKey({ session: slot });
    app = mount(Harness, {
      target: document.body,
      props: { wire: wire(), initial: { slot }, dictation: false },
    }) as Record<string, unknown>;
    flushSync();
    const harness = app as unknown as { page: { record: unknown } };
    const comp = document.querySelector('.comp');
    const live = document.querySelector('.live-measure');
    const line = document.querySelector('.surf .slot > .line');
    if (comp === null || live === null || line === null) {
      throw new Error('the composer drew no resting rows');
    }
    let liveHeight = 34;
    const lineHeight = 46;
    heightOf(live, () => liveHeight);
    heightOf(line, () => lineHeight);
    rectOf(comp, 500, 632);
    fire(live);
    fire(line);
    flushSync();
    expect(composerRest.of(key), 'precondition: the resting rows measured').toBe(
      34 + 46 + REST_CHROME,
    );

    // A dock ask takes the body slot, so the field row leaves; its lane is
    // transient chrome and the reserve stays where the resting rows put it.
    harness.page.record = record({ slot, pending_asks: [permissionAsk()] });
    flushSync();
    expect(document.querySelector('.dock'), 'precondition: the dock drew').not.toBeNull();
    expect(
      document.querySelector('.surf .slot > .line'),
      'precondition: the field row left',
    ).toBeNull();
    liveHeight = 50;
    rectOf(comp, 500, 760);
    fire(live);
    fire(comp);
    flushSync();
    expect(composerRest.of(key), 'a dock ask does not move the resting reserve').toBe(
      34 + 46 + REST_CHROME,
    );
    expect(composerRest.liveOf(key), 'while the live box grew with the dock lane').toBe(262);
  });

  it('opens a cold seat straight onto a dock ask at zero until its field row mounts', () => {
    composerRest.reset();
    const slot: SessionSlot = { org: 'Busytools', project: 'forge', label: 'rest-cold-dock' };
    const key = subjectKey({ session: slot });
    app = mount(Harness, {
      target: document.body,
      props: {
        wire: wire(),
        initial: { slot, record: record({ slot, pending_asks: [permissionAsk()] }) },
        dictation: false,
      },
    }) as Record<string, unknown>;
    flushSync();
    const harness = app as unknown as { page: { record: unknown } };
    expect(
      document.querySelector('.dock'),
      'precondition: the cold seat opened on a dock ask',
    ).not.toBeNull();
    expect(
      document.querySelector('.surf .slot > .line'),
      'precondition: the dock took the field row',
    ).toBeNull();
    expect(composerRest.of(key), 'nothing is invented for a seat with no measured row').toBe(0);
    expect(composerRest.liveOf(key), 'and no live box is invented either').toBe(0);

    // The ask clears, the field row mounts, and the seat lands at its sum.
    const live = document.querySelector('.live-measure');
    if (live === null) throw new Error('the composer drew no live row wrapper');
    const liveHeight = 34;
    const lineHeight = 46;
    heightOf(live, () => liveHeight);
    harness.page.record = record({ slot });
    flushSync();
    const line = document.querySelector('.surf .slot > .line');
    if (line === null) throw new Error('the field row did not mount');
    heightOf(line, () => lineHeight);
    fire(live);
    fire(line);
    flushSync();
    expect(composerRest.of(key), 'the field row measured once it mounted').toBe(
      34 + 46 + REST_CHROME,
    );
  });
});
