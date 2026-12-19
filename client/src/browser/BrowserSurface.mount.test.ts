// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('./link', () => ({
  canAttach: vi.fn(() => true),
  clearBrowserLink: vi.fn(),
  drawsSurface: vi.fn(() => true),
  drawsCanvas: vi.fn(() => false),
  focusBar: vi.fn(() => Promise.resolve()),
  focusPage: vi.fn(() => Promise.resolve()),
  keptFrame: vi.fn(() => Promise.resolve(null)),
  showBrowser: vi.fn(() => Promise.resolve({ profile: 'hunt', tab: 1 })),
  hideBrowser: vi.fn(() => Promise.resolve(true)),
  installBrowserLink: vi.fn(),
  listTabs: vi.fn(() =>
    Promise.resolve({
      profile: 'hunt',
      id: 1,
      up: true,
      connected: true,
      closing_at_ms: null,
      rows: [],
    }),
  ),
  navigateBrowser: vi.fn(() => Promise.resolve()),
  onConnection: vi.fn(() => Promise.resolve(() => {})),
  onFailed: vi.fn(() => Promise.resolve(() => {})),
  onLower: vi.fn(() => null),
  onNav: vi.fn(() => Promise.resolve(() => {})),
  onRemeasure: vi.fn(() => null),
  onTabs: vi.fn(() => Promise.resolve(() => {})),
  onView: vi.fn(() => Promise.resolve(() => {})),
  reattachesOnReconnect: vi.fn(() => false),
  reportSurfaceRect: vi.fn(() => Promise.resolve()),
  resizeBrowser: vi.fn(() => Promise.resolve()),
  sizesAsWatcher: vi.fn(() => false),
  takeControl: vi.fn(() => Promise.resolve()),
  usesPageHistory: vi.fn(() => false),
}));

import { hideBrowser, reportSurfaceRect } from './link';
import BrowserSurface from './BrowserSurface.svelte';
import { surface } from './surface.svelte';
import type { Connection } from '../socket';

/**
 * The connection this surface draws through. The page area's measurement is
 * the whole subject here, so the two members the surface can reach are stubs.
 */
const connection = {
  onMessage: () => () => {},
  onBrowserFrame: () => () => {},
  browserInput: () => {},
} as unknown as Connection;

let shown: ReturnType<typeof mount> | null = null;

function open(phase: 'opening' | 'live' | 'failed'): HTMLElement {
  surface.phase = phase;
  surface.profile = null;
  surface.reason = phase === 'failed' ? 'the browser host did not start' : null;
  const target = document.createElement('div');
  document.body.appendChild(target);
  shown = mount(BrowserSurface, { target, props: { connection } });
  flushSync();
  return target;
}

beforeEach(() => {
  surface.phase = 'closed';
  surface.profile = null;
  surface.reason = null;
  vi.mocked(reportSurfaceRect).mockClear();
});

afterEach(() => {
  // **A live surface's unmount closes itself asynchronously**, and that
  // reset can land in the next test; close it synchronously first.
  surface.phase = 'closed';
  if (shown !== null) void unmount(shown);
  shown = null;
  document.body.innerHTML = '';
});

describe('the browser surface', () => {
  it("reports the page area's box to the shell on mount", () => {
    open('live');
    expect(reportSurfaceRect).toHaveBeenCalledTimes(1);
    const [rect, viewport, scale] = vi.mocked(reportSurfaceRect).mock.calls[0] ?? [];
    expect(rect).toMatchObject({ x: 0, y: 0 });
    expect(viewport, "the page's own viewport rides with the area").toMatchObject({
      width: window.innerWidth,
      height: window.innerHeight,
    });
    expect(scale).toBe(window.devicePixelRatio || 1);
  });

  /// **A new open re-reports even when the layout has not moved.** The store
  /// mints a generation per open, and a takeover mounts afresh for each, so a
  /// retry or reopen at the same size still reports its page area.
  it('reports again when a new open takes the surface', () => {
    open('live');
    const first = document.querySelector('.takeover-page');
    expect(first, 'the page area mounted').not.toBeNull();
    if (shown !== null) void unmount(shown);
    shown = null;
    document.body.innerHTML = '';
    open('live');
    expect(reportSurfaceRect, 'the new open is measured by its own report').toHaveBeenCalledTimes(
      2,
    );
  });

  /// **A teardown closes only the mount it belongs to.** A retry or a pick
  /// keeps the same mount; a newer takeover is a new mount, and an older
  /// instance's teardown must not lower it.
  it('a stale mount teardown does not close a newer takeover', async () => {
    surface.phase = 'live';
    surface.profile = null;
    const firstTarget = document.createElement('div');
    document.body.appendChild(firstTarget);
    const first = mount(BrowserSurface, { target: firstTarget, props: { connection } });
    flushSync();
    const secondTarget = document.createElement('div');
    document.body.appendChild(secondTarget);
    const second = mount(BrowserSurface, { target: secondTarget, props: { connection } });
    flushSync();

    vi.mocked(hideBrowser).mockClear();
    await unmount(first);
    expect(hideBrowser, 'the older mount does not close the newer surface').not.toHaveBeenCalled();
    await unmount(second);
    await vi.waitFor(() =>
      expect(hideBrowser, 'the current mount closes its surface').toHaveBeenCalled(),
    );
  });

  /// **The shell can ask for the measurement again.** A refused report was
  /// measured in a transient layout; no ResizeObserver fires when only the
  /// position moved, so the shell's remeasure is what places the surface.
  it('measures again when the shell asks for a remeasure', () => {
    const frames: FrameRequestCallback[] = [];
    vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
      frames.push(callback);
      return frames.length;
    });
    try {
      open('live');
      expect(reportSurfaceRect).toHaveBeenCalledTimes(1);
      window.dispatchEvent(new Event('forge-surface-remeasure'));
      expect(reportSurfaceRect, 'the remeasure waits for the next frame').toHaveBeenCalledTimes(1);
      expect(frames.length, 'and is queued on a frame').toBe(1);
      for (const callback of frames) callback(0);
      expect(reportSurfaceRect, 'the remeasure lands a fresh report').toHaveBeenCalledTimes(2);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('draws the opening state', () => {
    const target = open('opening');
    expect(target.textContent).toContain('opening the browser');
  });

  it("draws the shell's own sentence when the surface failed", () => {
    const target = open('failed');
    expect(target.textContent).toContain('the browser host did not start');
  });
});
