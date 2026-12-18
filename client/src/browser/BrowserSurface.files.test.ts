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

import { fakePlatform, type FakePlatform } from '../platform/testing';
import { setPlatform } from '../platform';
import { chooseFilesPrompt } from '../platform/picker';
import type { BrowserDownloadWire, BrowserFileWire, ServerMessage } from '../protocol';
import type { Connection } from '../socket';
import BrowserSurface from './BrowserSurface.svelte';
import { drawsCanvas } from './link';
import { closeSurface, surface } from './surface.svelte';

/** A connection that lets a test push server messages and reads its answers. */
function stubConnection() {
  const listeners = new Set<(message: ServerMessage) => void>();
  const answers: { id: number; files: BrowserFileWire[] }[] = [];
  let stopped = 0;
  const connection = {
    onMessage: (fn: (message: ServerMessage) => void) => {
      listeners.add(fn);
      return () => {
        stopped += 1;
        listeners.delete(fn);
      };
    },
    onBrowserFrame: () => () => {},
    browserInput: () => false,
    browserFileAnswer: (id: number, files: BrowserFileWire[]) => {
      answers.push({ id, files });
      return true;
    },
  } as unknown as Connection;
  return {
    connection,
    answers,
    stopped: () => stopped,
    emit: (message: ServerMessage) => {
      for (const fn of listeners) fn(message);
    },
  };
}

let shown: ReturnType<typeof mount> | null = null;

function open(connection: Connection): HTMLElement {
  surface.phase = 'live';
  surface.reason = null;
  surface.profile = null;
  surface.tab = 2;
  surface.viewer = 1;
  surface.controller = 1;
  const target = document.createElement('div');
  document.body.appendChild(target);
  shown = mount(BrowserSurface, { target, props: { connection } });
  flushSync();
  return target;
}

function install(overrides: Parameters<typeof fakePlatform>[0] = {}): FakePlatform {
  const fake = fakePlatform(overrides);
  setPlatform(fake);
  return fake;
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
  surface.downloadRefusal = null;
  surface.pageKeys = false;
  vi.mocked(drawsCanvas).mockReturnValue(false);
});

afterEach(() => {
  surface.phase = 'closed';
  if (shown !== null) void unmount(shown);
  shown = null;
  document.body.innerHTML = '';
  setPlatform(null);
  vi.restoreAllMocks();
});

describe('the browser surface file chooser', () => {
  it('answers a dialog with the files the platform chose', async () => {
    const chosen = [{ name: 'cv.pdf', data: 'AAEC' }];
    const fake = install({ chooseFiles: () => Promise.resolve(chosen) });
    const { connection, answers, emit } = stubConnection();
    open(connection);

    emit({ kind: 'browser_file_dialog', id: 17, tab: 2, multiple: true });

    await vi.waitFor(() => expect(answers).toHaveLength(1));
    expect(fake.calls.find((call) => call.method === 'chooseFiles')?.args).toEqual([
      { id: 17, multiple: true },
    ]);
    expect(answers[0]).toEqual({ id: 17, files: chosen });
  });

  it('answers empty when the picker is cancelled', async () => {
    const fake = install({ chooseFiles: () => Promise.resolve([]) });
    const { connection, answers, emit } = stubConnection();
    open(connection);

    emit({ kind: 'browser_file_dialog', id: 5, tab: 2, multiple: false });

    await vi.waitFor(() => expect(answers).toHaveLength(1));
    expect(fake.calls.find((call) => call.method === 'chooseFiles')?.args).toEqual([
      { id: 5, multiple: false },
    ]);
    expect(answers[0]).toEqual({ id: 5, files: [] });
  });

  /// **A superseded prompt sends no answer for its stale dialog id**: the
  /// server's outstanding ask has moved to the newer dialog, so an empty
  /// answer for the old id is refused. Cancelling the newer prompt still
  /// answers it.
  it('does not answer a superseded dialog id, and answers the newer one', async () => {
    window.history.replaceState({ base: true }, '', '/');
    install({ chooseFiles: (options) => chooseFilesPrompt(options) });
    const { connection, answers, emit } = stubConnection();
    open(connection);

    emit({ kind: 'browser_file_dialog', id: 1, tab: 2, multiple: true });
    emit({ kind: 'browser_file_dialog', id: 2, tab: 2, multiple: false });
    flushSync();
    const prompt = document.querySelector('[data-forge-file-prompt="2"]');
    if (!(prompt instanceof HTMLElement)) throw new Error('the newer prompt did not stay open');
    const cancel = [...prompt.querySelectorAll('button')].find(
      (button) => button.textContent.trim() === 'Cancel',
    );
    if (!(cancel instanceof HTMLButtonElement)) throw new Error('the prompt draws no Cancel');
    cancel.click();

    await vi.waitFor(() => expect(answers).toHaveLength(1));
    expect(answers, 'only the newer dialog is answered').toEqual([{ id: 2, files: [] }]);
    await vi.waitFor(() => expect(window.history.state).toEqual({ base: true }));
  });

  /// **A superseded native chooser answers no dialog either**: the shell
  /// resolves a displaced dialog with plain `[]`, so the surface tracks the
  /// newest dialog id it was shown and drops any answer for an older one.
  it('does not answer a superseded native dialog id, and answers the newer one', async () => {
    const releases: Record<number, (files: BrowserFileWire[]) => void> = {};
    const fake = install({
      chooseFiles: (options) =>
        new Promise<BrowserFileWire[]>((resolve) => {
          releases[options.id] = resolve;
        }),
    });
    const { connection, answers, emit } = stubConnection();
    open(connection);

    emit({ kind: 'browser_file_dialog', id: 1, tab: 2, multiple: true });
    emit({ kind: 'browser_file_dialog', id: 2, tab: 2, multiple: false });
    await vi.waitFor(() =>
      expect(fake.calls.filter((call) => call.method === 'chooseFiles')).toHaveLength(2),
    );

    releases[1]?.([]);
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(answers, 'the displaced dialog id sends nothing').toEqual([]);

    const chosen = [{ name: 'cv.pdf', data: 'AAEC' }];
    releases[2]?.(chosen);
    await vi.waitFor(() => expect(answers).toHaveLength(1));
    expect(answers).toEqual([{ id: 2, files: chosen }]);
  });

  /// **A chooser belongs to the tab it was raised on**: once the surface
  /// moved to another tab, the answer would be refused as another tab's.
  it('does not answer a dialog after the surface moved to another tab', async () => {
    let release: (files: BrowserFileWire[]) => void = () => {};
    const fake = install({
      chooseFiles: () =>
        new Promise<BrowserFileWire[]>((resolve) => {
          release = resolve;
        }),
    });
    const { connection, answers, emit } = stubConnection();
    open(connection);

    emit({ kind: 'browser_file_dialog', id: 1, tab: 2, multiple: true });
    await vi.waitFor(() =>
      expect(fake.calls.filter((call) => call.method === 'chooseFiles')).toHaveLength(1),
    );
    surface.tab = 3;
    flushSync();
    release([]);
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(answers, 'the moved surface sends nothing for the old tab').toEqual([]);
  });

  it('reports a picker failure and answers empty', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    install({
      chooseFiles: () => Promise.reject(new Error('the dialog would not open')),
    });
    const { connection, answers, emit } = stubConnection();
    open(connection);

    emit({ kind: 'browser_file_dialog', id: 9, tab: 2, multiple: true });

    await vi.waitFor(() => expect(answers).toHaveLength(1));
    expect(answers[0]).toEqual({ id: 9, files: [] });
    expect(warn.mock.calls.flat().join(' ')).toContain('chooser');
  });

  /// **A native chooser takes the keyboard away from the page**: the shell's
  /// claim goes before the chooser opens and is told again once it closes.
  it('clears the shell keyboard claim before the native chooser and retells it after', async () => {
    vi.mocked(drawsCanvas).mockReturnValue(true);
    let release: (files: BrowserFileWire[]) => void = () => {};
    const fake = install({
      chooseFiles: () =>
        new Promise<BrowserFileWire[]>((resolve) => {
          release = resolve;
        }),
    });
    const { connection, answers, emit } = stubConnection();
    open(connection);
    const ime = document.querySelector<HTMLInputElement>('input.surface-ime');
    if (ime === null) throw new Error('the page has no keyboard field');
    ime.focus();
    flushSync();
    const keyboard = (): boolean[] =>
      fake.calls
        .filter((call) => call.method === 'setBrowserKeyboard')
        .map((call) => call.args[0] === true);
    expect(keyboard().at(-1), 'precondition: the page holds the keyboard').toBe(true);

    emit({ kind: 'browser_file_dialog', id: 4, tab: 2, multiple: false });
    await Promise.resolve();
    const order = fake.calls.map((call) => call.method);
    const told = order.lastIndexOf('setBrowserKeyboard');
    const chosen = order.indexOf('chooseFiles');
    expect(chosen, 'the chooser was called').toBeGreaterThan(-1);
    expect(told, 'the shell was told before the chooser').toBeLessThan(chosen);
    expect(fake.calls[told]?.args, 'the claim was cleared first').toEqual([false]);

    release([]);
    await vi.waitFor(() => expect(answers).toHaveLength(1));
    await vi.waitFor(() => {
      flushSync();
      expect(keyboard().at(-1), 'the claim is retold after the chooser').toBe(true);
    });
  });

  it('stops listening when the surface destroys', () => {
    install();
    const { connection, stopped } = stubConnection();
    open(connection);
    const before = stopped();
    surface.phase = 'closed';
    if (shown !== null) void unmount(shown);
    shown = null;
    expect(stopped()).toBe(before + 1);
  });

  it('ignores a dialog for another tab or without control', async () => {
    const fake = install({ chooseFiles: () => Promise.resolve([]) });
    const { connection, answers, emit } = stubConnection();
    open(connection);

    emit({ kind: 'browser_file_dialog', id: 1, tab: 3, multiple: true });
    surface.controller = 2;
    emit({ kind: 'browser_file_dialog', id: 2, tab: 2, multiple: true });
    await new Promise((resolve) => setTimeout(resolve, 10));

    expect(fake.calls.filter((call) => call.method === 'chooseFiles')).toHaveLength(0);
    expect(answers).toHaveLength(0);
  });
});

describe('the browser surface download', () => {
  it('hands a finished download to the platform save with mapped fields', async () => {
    const fake = install();
    const { connection, emit } = stubConnection();
    open(connection);
    const message: BrowserDownloadWire = {
      tab: 2,
      name: 'report.pdf',
      data: 'AAEC',
      error: null,
      dropped: false,
      lost: null,
    };

    emit({ kind: 'browser_download', ...message });

    await vi.waitFor(() =>
      expect(fake.calls.some((call) => call.method === 'saveDownload')).toBe(true),
    );
    const call = fake.calls.find((entry) => entry.method === 'saveDownload');
    expect(call?.args).toEqual([message]);
    expect(surface.downloadRefusal).toBeNull();
  });

  it('maps omitted download fields to their defaults', async () => {
    const fake = install();
    const { connection, emit } = stubConnection();
    open(connection);

    emit({ kind: 'browser_download', name: 'dropped.pdf' } as unknown as ServerMessage);

    await vi.waitFor(() =>
      expect(fake.calls.some((call) => call.method === 'saveDownload')).toBe(true),
    );
    const call = fake.calls.find((entry) => entry.method === 'saveDownload');
    expect(call?.args).toEqual([
      {
        tab: null,
        name: 'dropped.pdf',
        data: null,
        error: null,
        dropped: false,
        lost: null,
      },
    ]);
  });

  /// **A native save dialog takes the keyboard away from the page too**: the
  /// shell's claim goes before the save opens and is told again once it
  /// closes.
  it('clears the shell keyboard claim before the native save and retells it after', async () => {
    vi.mocked(drawsCanvas).mockReturnValue(true);
    let release: (refusal: string | null) => void = () => {};
    const fake = install({
      saveDownload: () =>
        new Promise<string | null>((resolve) => {
          release = resolve;
        }),
    });
    const { connection, emit } = stubConnection();
    open(connection);
    const ime = document.querySelector<HTMLInputElement>('input.surface-ime');
    if (ime === null) throw new Error('the page has no keyboard field');
    ime.focus();
    flushSync();
    const keyboard = (): boolean[] =>
      fake.calls
        .filter((call) => call.method === 'setBrowserKeyboard')
        .map((call) => call.args[0] === true);
    expect(keyboard().at(-1), 'precondition: the page holds the keyboard').toBe(true);

    emit({
      kind: 'browser_download',
      tab: 2,
      name: 'report.pdf',
      data: 'AAEC',
      error: null,
      dropped: false,
      lost: null,
    });
    await Promise.resolve();
    const order = fake.calls.map((call) => call.method);
    const told = order.lastIndexOf('setBrowserKeyboard');
    const saved = order.indexOf('saveDownload');
    expect(saved, 'the save was called').toBeGreaterThan(-1);
    expect(told, 'the shell was told before the save').toBeLessThan(saved);
    expect(fake.calls[told]?.args, 'the claim was cleared first').toEqual([false]);

    release(null);
    await vi.waitFor(() => {
      flushSync();
      expect(keyboard().at(-1), 'the claim is retold after the save').toBe(true);
    });
  });

  it('draws a refusal line and clears it on the next download', async () => {
    let refusal: string | null = 'the download was not saved';
    install({ saveDownload: () => Promise.resolve(refusal) });
    const { connection, emit } = stubConnection();
    const target = open(connection);

    emit({
      kind: 'browser_download',
      tab: 2,
      name: 'a.pdf',
      data: null,
      error: 'the file was too large',
      dropped: false,
      lost: null,
    });
    await vi.waitFor(() =>
      expect(target.querySelector('.surface-tx.bad')?.textContent).toContain(
        'the download was not saved',
      ),
    );

    refusal = null;
    emit({
      kind: 'browser_download',
      tab: 2,
      name: 'b.pdf',
      data: 'AAEC',
      error: null,
      dropped: false,
      lost: null,
    });
    await vi.waitFor(() => expect(surface.downloadRefusal).toBeNull());
    expect(target.querySelector('.surface-tx.bad'), 'the refusal line is gone').toBeNull();
  });

  it('clears a refusal when the takeover closes', async () => {
    install({ saveDownload: () => Promise.resolve('the download was not saved') });
    const { connection, emit } = stubConnection();
    open(connection);
    emit({
      kind: 'browser_download',
      tab: 2,
      name: 'a.pdf',
      data: null,
      error: 'the file was too large',
      dropped: false,
      lost: null,
    });
    await vi.waitFor(() => expect(surface.downloadRefusal).toBe('the download was not saved'));

    await closeSurface();

    expect(surface.downloadRefusal).toBeNull();
  });

  it('signals an open prompt to cancel when the takeover closes', async () => {
    install();
    const { connection } = stubConnection();
    open(connection);
    const heard: string[] = [];
    const listener = (): void => {
      heard.push('cancel');
    };
    window.addEventListener('forge-file-prompt-cancel', listener);
    try {
      await closeSurface();
      expect(heard, 'closing the takeover left the file prompt floating').toContain('cancel');
    } finally {
      window.removeEventListener('forge-file-prompt-cancel', listener);
    }
  });

  it('signals an open prompt to cancel when the surface unmounts', () => {
    install();
    const { connection } = stubConnection();
    open(connection);
    const heard: string[] = [];
    const listener = (): void => {
      heard.push('cancel');
    };
    window.addEventListener('forge-file-prompt-cancel', listener);
    try {
      if (shown !== null) void unmount(shown);
      shown = null;
      expect(heard, 'unmounting the surface left the file prompt open').toContain('cancel');
    } finally {
      window.removeEventListener('forge-file-prompt-cancel', listener);
    }
  });
});
