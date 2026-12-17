// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { subjectKey } from '../protocol';
import type { SessionSlot } from '../wire/types';
import { composerRest, REST_CHROME, restingHeight } from './rest.svelte';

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
const { record, take, wire } = await import('./testing');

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
    let box = 132;
    heightOf(comp, () => box);
    fire(comp);
    flushSync();
    expect(composerRest.liveOf(key), 'the live box includes the wrapper foot padding').toBe(
      132 + 2,
    );

    box = 210;
    fire(comp);
    flushSync();
    expect(composerRest.liveOf(key), 'a taller transient lane moves the live height').toBe(210 + 2);
  });
});
