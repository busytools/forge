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
  onNav: vi.fn(() => Promise.resolve(() => {})),
  onTabs: vi.fn(() => Promise.resolve(() => {})),
  onView: vi.fn(() => Promise.resolve(() => {})),
  reattachesOnReconnect: vi.fn(() => false),
  resizeBrowser: vi.fn(() => Promise.resolve()),
  sizesAsWatcher: vi.fn(() => false),
  takeControl: vi.fn(() => Promise.resolve()),
  usesPageHistory: vi.fn(() => false),
}));

import { hideBrowser, resizeBrowser } from './link';
import BrowserSurface from './BrowserSurface.svelte';
import { pageArea, surface } from './surface.svelte';
import type { Connection } from '../socket';

/**
 * The connection this surface draws through. These cases exercise mount
 * lifecycle and drawn states, so the connection is a stub.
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
  surface.viewer = null;
  surface.controller = null;
  vi.mocked(resizeBrowser).mockClear();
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
  /**
   * **A fresh mount measures its page area and lays the controller's page
   * out to it**, pinning the live chain `measure()` -> `setRegion()` ->
   * `resizeBrowser`. The shell-report hook this file used to assert through
   * is gone, so deleting the mount effect or breaking `measure()`'s
   * `setRegion` call must turn this red.
   */
  it('measures the page area on mount and lays the controller page out to it', async () => {
    const box = (width: number, height: number): DOMRect => ({
      x: 0,
      y: 0,
      width,
      height,
      top: 0,
      left: 0,
      right: width,
      bottom: height,
      toJSON: () => ({}),
    });
    const zero = (): DOMRect => box(0, 0);
    let page = box(290, 146);
    const rect = vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect');
    const dpr = Object.getOwnPropertyDescriptor(window, 'devicePixelRatio');
    try {
      Object.defineProperty(window, 'devicePixelRatio', {
        configurable: true,
        get: () => 2,
      });
      rect.mockImplementation(function (this: HTMLElement) {
        return this.classList.contains('takeover-page') ? page : zero();
      });
      surface.viewer = 7;
      surface.controller = 7;
      vi.mocked(resizeBrowser).mockClear();
      open('live');
      expect(pageArea()).toEqual({ width: 290, height: 146 });
      expect(resizeBrowser).toHaveBeenCalledWith(580, 292, 2);

      if (shown === null) throw new Error('the takeover did not mount');
      await unmount(shown);
      shown = null;
      document.body.innerHTML = '';
      page = box(320, 180);
      surface.viewer = 7;
      surface.controller = 7;
      vi.mocked(resizeBrowser).mockClear();
      open('live');
      expect(pageArea()).toEqual({ width: 320, height: 180 });
      expect(resizeBrowser).toHaveBeenCalledWith(640, 360, 2);
    } finally {
      rect.mockRestore();
      if (dpr !== undefined) Object.defineProperty(window, 'devicePixelRatio', dpr);
      else Reflect.deleteProperty(window, 'devicePixelRatio');
      surface.viewer = null;
      surface.controller = null;
    }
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

  it('draws the opening state', () => {
    const target = open('opening');
    expect(target.textContent).toContain('opening the browser');
  });

  it("draws the shell's own sentence when the surface failed", () => {
    const target = open('failed');
    expect(target.textContent).toContain('the browser host did not start');
  });
});
