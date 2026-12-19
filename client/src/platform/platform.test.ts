// @vitest-environment jsdom
/**
 * The platform seam's own contracts: selection by the shell marker, the
 * pinned member list on both clients, and the Tauri/web implementations of
 * the capabilities the core calls.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const tauri = vi.hoisted(() => ({
  invoke: vi.fn((..._args: unknown[]): Promise<unknown> => Promise.resolve(null)),
  emit: vi.fn((..._args: unknown[]): Promise<unknown> => Promise.resolve()),
  listens: [] as { name: string; cb: (event: { payload: unknown }) => void }[],
  stops: [] as ReturnType<typeof vi.fn>[],
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => tauri.invoke(...args),
  Channel: class {
    onmessage: unknown = null;
  },
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: (name: string, cb: (event: { payload: unknown }) => void) => {
    tauri.listens.push({ name, cb });
    const stop = vi.fn();
    tauri.stops.push(stop);
    return Promise.resolve(stop);
  },
  emit: (...args: unknown[]) => tauri.emit(...args),
}));

import { platform, setPlatform, type Platform } from './index';
import { fakePlatform } from './testing';
import { tauriPlatform } from './tauri';
import { webPlatform } from './web';

/** Types are equal when each extends the other, tested structurally. */
type Equal<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
/** Compiles only when `T` is `true`. */
type Expect<T extends true> = T;

const PLATFORM_MEMBERS = [
  'notify',
  'onNotificationRoute',
  'takeLaunchRoute',
  'chooseFiles',
  'saveDownload',
  'onBrowserChord',
  'shellBrowserChords',
  'setBrowserKeyboard',
  'micDevices',
  'micSilence',
  'openMic',
  'holdMic',
  'hiddenMic',
  'onMicAwake',
  'copyText',
  'onForeground',
  'looking',
  'biometricAvailability',
  'biometricRelease',
  'biometricRemove',
  'shareTake',
  'onShare',
  'shareReady',
  'shareAck',
  'shareRead',
  'checkUpdate',
  'installUpdate',
  'restartApp',
  'hasNativeUpdater',
  'recordPerf',
  'needsPdfJs',
  'dictationDeviceKey',
] as const;

const OTHER = { org: 'Busytools', project: 'forge', label: 'thread' };

/** A fresh `tauriPlatform` bound to a new module instance, so a test that
 *  exercises the module-level cache does not share it with another. */
async function freshTauriPlatform(): Promise<Platform> {
  vi.resetModules();
  return (await import('./tauri')).tauriPlatform;
}

beforeEach(() => {
  tauri.invoke.mockReset();
  tauri.invoke.mockImplementation(() => Promise.resolve(null));
  tauri.emit.mockReset();
  tauri.emit.mockImplementation(() => Promise.resolve());
  tauri.listens.length = 0;
  tauri.stops.length = 0;
  Reflect.deleteProperty(window, '__TAURI_INTERNALS__');
  setPlatform(null);
});

afterEach(() => {
  Reflect.deleteProperty(window, '__TAURI_INTERNALS__');
  setPlatform(null);
});

describe('platform selection', () => {
  it('picks the web platform without the Tauri marker', () => {
    expect(platform()).toBe(webPlatform);
  });

  it('picks the Tauri platform with the marker', () => {
    Object.defineProperty(window, '__TAURI_INTERNALS__', { value: {}, configurable: true });
    expect(platform()).toBe(tauriPlatform);
  });

  it('lets setPlatform override and clear the choice', () => {
    const fake = fakePlatform();
    setPlatform(fake);
    expect(platform()).toBe(fake);
    setPlatform(null);
    expect(platform(), 'clearing the override selects by marker again').toBe(webPlatform);
  });
});

describe('the Platform interface', () => {
  it('is implemented explicitly by both clients, every pinned member present', () => {
    const coversAll: Expect<Equal<(typeof PLATFORM_MEMBERS)[number], keyof Platform>> = true;
    expect(coversAll).toBe(true);
    expect(PLATFORM_MEMBERS).toHaveLength(32);
    for (const member of PLATFORM_MEMBERS) {
      expect(typeof webPlatform[member], `webPlatform.${member}`).toBe('function');
      expect(typeof tauriPlatform[member], `tauriPlatform.${member}`).toBe('function');
      expect(Object.hasOwn(webPlatform, member), `webPlatform owns ${member}`).toBe(true);
      expect(Object.hasOwn(tauriPlatform, member), `tauriPlatform owns ${member}`).toBe(true);
    }
  });
});

describe('the Tauri platform', () => {
  it('delivers an ask notification through client_notify', () => {
    tauriPlatform.notify({ slot: OTHER, kind: 'question' });
    expect(tauri.invoke).toHaveBeenCalledWith('client_notify', {
      seat: OTHER,
      notice: { kind: 'ask', ask: 'question' },
    });
  });

  it('delivers a wait notification through client_notify', () => {
    tauriPlatform.notify({ slot: OTHER, task: 't1', words: 'sign this off', more: 2 });
    expect(tauri.invoke).toHaveBeenCalledWith('client_notify', {
      seat: OTHER,
      notice: { kind: 'wait', words: 'sign this off', more: 2 },
    });
  });

  it('installs the foreground listener, delivers a resume and unlistens on stop', async () => {
    const seen: number[] = [];
    const stop = tauriPlatform.onForeground(() => seen.push(1));
    expect(tauri.listens.at(-1)?.name).toBe('client://foreground');
    await Promise.resolve();
    tauri.listens.at(-1)?.cb({ payload: null });
    expect(seen).toEqual([1]);
    stop();
    expect(tauri.stops.at(-1)).toHaveBeenCalled();
  });

  it('delivers a forwarded browser chord and drops a payload naming no chord', async () => {
    const seen: unknown[] = [];
    const stop = tauriPlatform.onBrowserChord((event) => seen.push(event));
    expect(tauri.listens.at(-1)?.name).toBe('client://browser-chord');
    await Promise.resolve();
    tauri.listens.at(-1)?.cb({ payload: { chord: 'a' } });
    tauri.listens.at(-1)?.cb({ payload: { chord: 'v', text: 'pasted' } });
    tauri.listens.at(-1)?.cb({ payload: { chord: 'q' } });
    tauri.listens.at(-1)?.cb({ payload: null });
    expect(seen).toEqual([
      { chord: 'a', text: null },
      { chord: 'v', text: 'pasted' },
    ]);
    stop();
    expect(tauri.stops.at(-1)).toHaveBeenCalled();
  });

  it('tells the shell whether the page canvas holds the keyboard', async () => {
    await tauriPlatform.setBrowserKeyboard(true);
    expect(tauri.emit).toHaveBeenCalledWith('client://browser-keyboard', { active: true });
    await tauriPlatform.setBrowserKeyboard(false);
    expect(tauri.emit).toHaveBeenCalledWith('client://browser-keyboard', { active: false });
  });

  it('asks the shell whether its key monitor installed the browser chords, once', async () => {
    const shell = await freshTauriPlatform();
    tauri.invoke.mockResolvedValueOnce(true);
    await expect(shell.shellBrowserChords()).resolves.toBe(true);
    await expect(shell.shellBrowserChords(), 'the module caches the shell answer').resolves.toBe(
      true,
    );
    expect(tauri.invoke, 'the shell is asked once, not on every read').toHaveBeenCalledTimes(1);
    expect(tauri.invoke).toHaveBeenCalledWith('client_browser_chords');
  });

  it('resolves false and warns when the shell command rejects', async () => {
    const shell = await freshTauriPlatform();
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      tauri.invoke.mockRejectedValueOnce(new Error('no key monitor'));
      await expect(shell.shellBrowserChords()).resolves.toBe(false);
      await expect(shell.shellBrowserChords(), 'the refusal is cached too').resolves.toBe(false);
      expect(tauri.invoke, 'a failed read is not retried').toHaveBeenCalledTimes(1);
      expect(warn).toHaveBeenCalledWith(
        'whether the shell claims the browser chords could not be read',
        expect.any(Error),
      );
    } finally {
      warn.mockRestore();
    }
  });

  it('resolves the keyboard tell once the shell accepted it', async () => {
    await expect(tauriPlatform.setBrowserKeyboard(true)).resolves.toBeUndefined();
  });

  it('reports platform facts in the shell form', () => {
    expect(tauriPlatform.looking()).toBe(true);
    expect(tauriPlatform.hasNativeUpdater()).toBe(true);
    expect(tauriPlatform.dictationDeviceKey('seat-a')).toBe('forge.dictate.device.shell.seat-a');
  });
});

describe('the web platform', () => {
  it('leaves the foreground arm a no-op without installing a listener', () => {
    const stop = webPlatform.onForeground(() => undefined);
    expect(tauri.listens).toHaveLength(0);
    stop();
  });

  it('handles browser chords in the DOM alone, with no shell hook', async () => {
    const stop = webPlatform.onBrowserChord(() => undefined);
    await expect(webPlatform.setBrowserKeyboard(true)).resolves.toBeUndefined();
    expect(tauri.listens, 'no shell listener is installed on the web').toHaveLength(0);
    expect(tauri.emit, 'and the web has no shell to tell').not.toHaveBeenCalled();
    stop();
  });

  it('leaves the browser-reserved chords to the host, with no shell to claim them', async () => {
    await expect(webPlatform.shellBrowserChords()).resolves.toBe(false);
  });

  it('refuses a share chunk read with the app-only sentence', async () => {
    await expect(webPlatform.shareRead('/cache/a', 0, 16)).rejects.toThrow(
      'sharing a file needs the app',
    );
  });

  it('reports platform facts in the browser form', async () => {
    expect(webPlatform.needsPdfJs()).toBe(false);
    expect(webPlatform.hasNativeUpdater()).toBe(false);
    expect(webPlatform.dictationDeviceKey('seat-a')).toBe('forge.dictate.device.seat-a');
    await expect(webPlatform.installUpdate()).resolves.toBe('browser');
  });
});

describe('the fake platform', () => {
  it('records calls and delegates overrides', async () => {
    const fake = fakePlatform({ checkUpdate: () => Promise.resolve('2.0.0') });
    await expect(fake.checkUpdate()).resolves.toBe('2.0.0');
    expect(fake.calls.map((call) => call.method)).toEqual(['checkUpdate']);
    await expect(fake.restartApp()).resolves.toBeUndefined();
    expect(fake.calls.map((call) => call.method)).toEqual(['checkUpdate', 'restartApp']);
  });

  it('records the browser chord listeners and the keyboard state it is told', async () => {
    const fake = fakePlatform();
    const stop = fake.onBrowserChord(() => undefined);
    expect(fake.calls.at(-1)?.method).toBe('onBrowserChord');
    await expect(fake.shellBrowserChords()).resolves.toBe(false);
    expect(fake.calls.at(-1)).toEqual({ method: 'shellBrowserChords', args: [] });
    await fake.setBrowserKeyboard(true);
    expect(fake.calls.at(-1)).toEqual({ method: 'setBrowserKeyboard', args: [true] });
    stop();
  });
});
