// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('./link', () => ({
  canAttach: vi.fn(() => true),
  clearBrowserLink: vi.fn(),
  drawsSurface: vi.fn(() => true),
  drawsCanvas: vi.fn(() => true),
  focusBar: vi.fn(() => Promise.resolve()),
  focusPage: vi.fn(() => Promise.resolve()),
  keptFrame: vi.fn(() => Promise.resolve(null)),
  showBrowser: vi.fn(() => Promise.resolve(null)),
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
  pageHoldsKeyboard: vi.fn(() => false),
  reattachesOnReconnect: vi.fn(() => false),
  reportSurfaceRect: vi.fn(() => Promise.resolve()),
  resizeBrowser: vi.fn(() => Promise.resolve()),
  sizesAsWatcher: vi.fn(() => false),
  takeControl: vi.fn(() => Promise.resolve()),
  usesPageHistory: vi.fn(() => false),
}));

const perf = vi.hoisted(() => ({ input: vi.fn(), paint: vi.fn() }));
vi.mock('../perf', () => ({
  noteBrowserInput: perf.input,
  noteBrowserPaint: perf.paint,
}));

const reported = vi.hoisted(() => ({ report: vi.fn() }));
vi.mock('../report', () => ({
  report: reported.report,
}));

import BrowserSurface from './BrowserSurface.svelte';
import type { BrowserChordEvent } from './chords';
import { focusBar, hideBrowser, navigateBrowser } from './link';
import { surface } from './surface.svelte';
import { setPlatform } from '../platform';
import { fakePlatform, type FakePlatform } from '../platform/testing';
import type { BrowserInputEvent } from '../protocol';
import type { Connection } from '../socket';

/** A connection that records the gestures the surface sends. */
function stubConnection() {
  const events: BrowserInputEvent[] = [];
  const connection = {
    onMessage: () => () => {},
    onBrowserFrame: () => () => {},
    browserInput: (event: BrowserInputEvent) => {
      events.push(event);
      return true;
    },
  } as unknown as Connection;
  return { connection, events };
}

/** The shell chord listener the surface registered, if any. */
let chordSink: ((event: BrowserChordEvent) => void) | null = null;

/** Install a fake platform whose chord listener a test can fire. */
function installPlatform(overrides: Parameters<typeof fakePlatform>[0] = {}): FakePlatform {
  const fake = fakePlatform({
    onBrowserChord: (cb) => {
      chordSink = cb;
      return () => {
        chordSink = null;
      };
    },
    ...overrides,
  });
  setPlatform(fake);
  return fake;
}

let shown: ReturnType<typeof mount> | null = null;

/** Mount a live takeover with the hidden field focused. */
function open(): { target: HTMLElement; ime: HTMLInputElement; events: BrowserInputEvent[] } {
  surface.phase = 'live';
  surface.reason = null;
  surface.profile = null;
  surface.tab = 2;
  surface.editable = null;
  surface.viewer = 7;
  surface.controller = 7;
  const target = document.createElement('div');
  document.body.appendChild(target);
  const { connection, events } = stubConnection();
  shown = mount(BrowserSurface, { target, props: { connection } });
  flushSync();
  const ime = target.querySelector('input.surface-ime');
  if (!(ime instanceof HTMLInputElement)) throw new Error('the page has no keyboard field');
  ime.focus();
  flushSync();
  return { target, ime, events };
}

function press(target: EventTarget, init: KeyboardEventInit): KeyboardEvent {
  const event = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init });
  target.dispatchEvent(event);
  flushSync();
  return event;
}

function keyboardStates(fake: FakePlatform): boolean[] {
  return fake.calls
    .filter((call) => call.method === 'setBrowserKeyboard')
    .map((call) => call.args[0] === true);
}

beforeEach(() => {
  surface.phase = 'closed';
  surface.id = null;
  surface.tab = null;
  surface.viewer = null;
  surface.controller = null;
  surface.attachedProfile = null;
  surface.profile = null;
  surface.editable = null;
  surface.pageKeys = false;
  chordSink = null;
  perf.input.mockClear();
  perf.paint.mockClear();
  reported.report.mockClear();
  vi.mocked(focusBar).mockClear();
  vi.mocked(navigateBrowser).mockClear();
  vi.mocked(hideBrowser).mockClear();
  vi.mocked(hideBrowser).mockResolvedValue(true);
  vi.stubGlobal('matchMedia', (query: string) => ({ matches: false, media: query }));
});

afterEach(() => {
  surface.phase = 'closed';
  if (shown !== null) void unmount(shown);
  shown = null;
  document.body.innerHTML = '';
  setPlatform(null);
  chordSink = null;
  vi.unstubAllGlobals();
});

describe('the takeover command chords on the page field', () => {
  /// **The browser reserves Cmd+W, Cmd+[ and Cmd+]**: a web page that claimed
  /// them would advertise chords that close its tab or walk its history; only
  /// the macOS shell claims them, through its own key monitor.
  it('leaves the browser-reserved Cmd+W, Cmd+[ and Cmd+] to the host on the DOM', () => {
    installPlatform({ shellBrowserChords: () => Promise.resolve(false) });
    const { ime, events } = open();
    const chords = [
      ['w', 'KeyW'],
      ['[', 'BracketLeft'],
      [']', 'BracketRight'],
    ] as const;
    for (const [key, code] of chords) {
      const chord = press(ime, { key, code, metaKey: true });
      expect(chord.defaultPrevented, `${key} stays the host's`).toBe(false);
    }
    expect(hideBrowser, 'the page did not lower the takeover').not.toHaveBeenCalled();
    expect(navigateBrowser, 'nor moved its page history').not.toHaveBeenCalled();
    expect(events, 'and sent no key to the remote page').toEqual([]);
  });

  it('sends Cmd+A/X/C/Z to the remote page as Command key pairs', () => {
    const { ime, events } = open();
    const keys = [
      ['a', 'KeyA', 65],
      ['x', 'KeyX', 88],
      ['c', 'KeyC', 67],
      ['z', 'KeyZ', 90],
    ] as const;
    for (const [name, code, vk] of keys) {
      events.length = 0;
      const chord = press(ime, { key: name, code, metaKey: true });
      expect(chord.defaultPrevented, name).toBe(true);
      const modifiers = { alt: false, control: false, meta: true, shift: false };
      expect(events, name).toEqual([
        { kind: 'key', down: true, key: name, code, windows_vk: vk, modifiers },
        { kind: 'key', down: false, key: name, code, windows_vk: vk, modifiers },
      ]);
    }
  });

  /// **Cmd+V stays the field's own paste**: the paste inserts into the hidden
  /// field and the input event carries the text on to the remote page, with
  /// no second key event from the keydown.
  it('leaves Cmd+V to the field paste path', () => {
    const { ime, events } = open();
    const chord = press(ime, { key: 'v', code: 'KeyV', metaKey: true });
    expect(chord.defaultPrevented, 'the paste must be allowed to happen').toBe(false);
    expect(events, 'the keydown forwarded nothing').toEqual([]);
    ime.value = 'pasted words';
    ime.dispatchEvent(new InputEvent('input', { bubbles: true }));
    flushSync();
    expect(events).toEqual([{ kind: 'text', text: 'pasted words' }]);
  });

  /// **Chords with an extra modifier, and other Command chords, are the app's
  /// and the page's today way**: the generic named-key path forwards them to
  /// the remote page and nothing local runs.
  it('defers chords with other modifiers and unknown chords', () => {
    const { ime, events } = open();
    const shifted = press(ime, { key: 'W', code: 'KeyW', metaKey: true, shiftKey: true });
    expect(shifted.defaultPrevented).toBe(false);
    expect(hideBrowser).not.toHaveBeenCalled();
    expect(events).toHaveLength(2);
    expect(events[0]).toMatchObject({
      kind: 'key',
      down: true,
      key: 'W',
      code: 'KeyW',
      modifiers: { alt: false, control: false, meta: true, shift: true },
    });
    events.length = 0;
    const other = press(ime, { key: 'b', code: 'KeyB', metaKey: true });
    expect(other.defaultPrevented).toBe(false);
    expect(events).toHaveLength(2);
    expect(events[0]).toMatchObject({ kind: 'key', down: true, key: 'b', code: 'KeyB' });
  });
});

describe('the takeover pane chords on the page field', () => {
  it('hands the keyboard to the bar on Cmd+Option+Up/Down and sends nothing to the page', () => {
    const { ime, events } = open();
    for (const name of ['ArrowUp', 'ArrowDown']) {
      const chord = press(ime, { key: name, code: name, metaKey: true, altKey: true });
      expect(chord.defaultPrevented, name).toBe(true);
    }
    expect(focusBar).toHaveBeenCalledTimes(2);
    expect(events, 'the remote page never sees a pane chord').toEqual([]);
  });

  it('does not leave the field for the bar when this viewer is a watcher', () => {
    const { ime, events } = open();
    surface.controller = null;
    flushSync();
    ime.focus();
    flushSync();
    const chord = press(ime, { key: 'ArrowUp', code: 'ArrowUp', metaKey: true, altKey: true });
    expect(chord.defaultPrevented, 'still claimed for the panes').toBe(true);
    expect(focusBar, 'a watcher has no page keyboard to drive').not.toHaveBeenCalled();
    expect(events).toEqual([]);
  });

  it('puts the keyboard back in the hidden field on the page-focus ask', () => {
    const { ime } = open();
    const other = document.createElement('button');
    document.body.appendChild(other);
    other.focus();
    expect(document.activeElement).toBe(other);
    window.dispatchEvent(new Event('forge-page-focus'));
    flushSync();
    expect(document.activeElement).toBe(ime);
  });

  it('leaves the keyboard where it is when a watcher is asked for the page', () => {
    const { ime } = open();
    surface.controller = null;
    flushSync();
    const other = document.createElement('button');
    document.body.appendChild(other);
    other.focus();
    window.dispatchEvent(new Event('forge-page-focus'));
    flushSync();
    expect(document.activeElement).toBe(other);
    expect(document.activeElement).not.toBe(ime);
  });
});

describe('the shell-forwarded chords', () => {
  it('lowers on Cmd+W and moves history on Cmd+[ and Cmd+] when the shell forwards them', async () => {
    installPlatform({ shellBrowserChords: () => Promise.resolve(true) });
    const { events } = open();
    if (chordSink === null) throw new Error('the surface registered no chord listener');
    chordSink({ chord: '[', text: null });
    chordSink({ chord: ']', text: null });
    flushSync();
    expect(navigateBrowser).toHaveBeenCalledWith('back');
    expect(navigateBrowser).toHaveBeenCalledWith('forward');
    expect(events, 'the remote page never sees these chords').toEqual([]);
    chordSink({ chord: 'w', text: null });
    flushSync();
    await vi.waitFor(() => expect(hideBrowser).toHaveBeenCalledTimes(1));
  });

  it('runs the same handler as the DOM chords', () => {
    installPlatform();
    const { events } = open();
    if (chordSink === null) throw new Error('the surface registered no chord listener');
    chordSink({ chord: 'c', text: null });
    flushSync();
    expect(events).toEqual([
      {
        kind: 'key',
        down: true,
        key: 'c',
        code: 'KeyC',
        windows_vk: 67,
        modifiers: { alt: false, control: false, meta: true, shift: false },
      },
      {
        kind: 'key',
        down: false,
        key: 'c',
        code: 'KeyC',
        windows_vk: 67,
        modifiers: { alt: false, control: false, meta: true, shift: false },
      },
    ]);
    chordSink({ chord: 'v', text: 'from the pasteboard' });
    flushSync();
    expect(events.at(-1)).toEqual({ kind: 'text', text: 'from the pasteboard' });
    chordSink({ chord: ']', text: null });
    flushSync();
    expect(navigateBrowser).toHaveBeenCalledWith('forward');
  });

  it('sends nothing for a Cmd+V whose pasteboard was empty', () => {
    installPlatform();
    const { events } = open();
    if (chordSink === null) throw new Error('the surface registered no chord listener');
    chordSink({ chord: 'v', text: null });
    flushSync();
    expect(events).toEqual([]);
  });
});

describe('the page keyboard state', () => {
  it('records whether the page field holds the keyboard for the bar hint', () => {
    const { ime } = open();
    expect(surface.pageKeys, 'the focused live page holds the keys').toBe(true);
    const other = document.createElement('button');
    document.body.appendChild(other);
    other.focus();
    flushSync();
    expect(surface.pageKeys, 'focus left the page field').toBe(false);
    ime.focus();
    flushSync();
    expect(surface.pageKeys, 'and came back').toBe(true);
    surface.controller = null;
    flushSync();
    expect(surface.pageKeys, 'a watcher holds no page keyboard').toBe(false);
  });

  it('clears the page keyboard state when the surface unmounts', async () => {
    open();
    expect(surface.pageKeys).toBe(true);
    const mounted = shown;
    shown = null;
    if (mounted !== null) await unmount(mounted);
    flushSync();
    expect(surface.pageKeys).toBe(false);
  });
});

describe('the shell keyboard state', () => {
  it('reports no page keyboard while the window does not have focus', () => {
    const fake = installPlatform();
    const focus = vi.spyOn(document, 'hasFocus').mockReturnValue(false);
    try {
      const { ime } = open();
      expect(document.activeElement, 'precondition: the field has DOM focus').toBe(ime);
      expect(
        keyboardStates(fake),
        'an unfocused window must not tell the shell the page holds the keys',
      ).not.toContain(true);
      expect(surface.pageKeys).toBe(false);
    } finally {
      focus.mockRestore();
    }
  });

  it('tells the shell the page lost the keyboard when the window blurs', () => {
    const fake = installPlatform();
    open();
    expect(keyboardStates(fake).at(-1)).toBe(true);
    window.dispatchEvent(new Event('blur'));
    flushSync();
    expect(keyboardStates(fake).at(-1), 'the window lost focus').toBe(false);
    expect(surface.pageKeys).toBe(false);
  });

  it('tells the shell the page lost the keyboard on pagehide and beforeunload', async () => {
    for (const type of ['pagehide', 'beforeunload']) {
      const fake = installPlatform();
      open();
      expect(keyboardStates(fake).at(-1), `${type} precondition: page held the keys`).toBe(true);
      window.dispatchEvent(new Event(type));
      flushSync();
      expect(keyboardStates(fake).at(-1), `${type} sends false`).toBe(false);
      const mounted = shown;
      shown = null;
      if (mounted !== null) await unmount(mounted);
      flushSync();
      document.body.innerHTML = '';
    }
  });

  it('reports a refused keyboard tell and retries the next time', async () => {
    const fake = installPlatform({
      setBrowserKeyboard: (active) =>
        active ? Promise.reject(new Error('emit failed')) : Promise.resolve(),
    });
    open();
    await vi.waitFor(() =>
      expect(reported.report).toHaveBeenCalledWith(
        'the shell was not told whether the page holds the keyboard',
        expect.any(Error),
      ),
    );
    const attempts = (): number =>
      fake.calls.filter((call) => call.method === 'setBrowserKeyboard' && call.args[0] === true)
        .length;
    const before = attempts();
    document.dispatchEvent(new FocusEvent('focusin'));
    flushSync();
    expect(attempts(), 'the cleared latch retried the tell').toBeGreaterThan(before);
  });

  it('tells the shell when the page field holds the keyboard and when it lets go', async () => {
    const fake = installPlatform();
    const { ime } = open();
    expect(keyboardStates(fake).at(-1), 'the hidden field has the keyboard').toBe(true);

    const bar = document.createElement('button');
    document.body.appendChild(bar);
    bar.focus();
    flushSync();
    expect(keyboardStates(fake).at(-1), 'the focus moved to the bar').toBe(false);

    ime.focus();
    flushSync();
    expect(keyboardStates(fake).at(-1), 'the field took it back').toBe(true);

    const mounted = shown;
    shown = null;
    if (mounted !== null) await unmount(mounted);
    flushSync();
    expect(keyboardStates(fake).at(-1), 'the takeover closed').toBe(false);
  });

  it('tells the shell the page lost the keyboard when control is released', () => {
    const fake = installPlatform();
    open();
    expect(keyboardStates(fake).at(-1)).toBe(true);
    surface.controller = null;
    flushSync();
    expect(keyboardStates(fake).at(-1)).toBe(false);
  });

  /// **A fine pointer's field takes focus when the surface goes live**, before
  /// any focus event a person drove; the shell still hears that the page has
  /// the keys.
  it('tells the shell when a fine pointer focus lands on the page field', () => {
    const fake = installPlatform();
    vi.stubGlobal('matchMedia', (query: string) => ({
      matches: query === '(pointer: fine)',
      media: query,
    }));
    surface.phase = 'opening';
    surface.reason = null;
    surface.profile = null;
    surface.tab = 2;
    surface.editable = null;
    surface.viewer = 7;
    surface.controller = 7;
    const target = document.createElement('div');
    document.body.appendChild(target);
    const { connection } = stubConnection();
    shown = mount(BrowserSurface, { target, props: { connection } });
    flushSync();
    surface.phase = 'live';
    flushSync();
    const ime = target.querySelector('input.surface-ime');
    expect(document.activeElement).toBe(ime);
    expect(keyboardStates(fake).at(-1), 'the shell hears the page holds the keys').toBe(true);
  });
});
