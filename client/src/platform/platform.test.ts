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
  /** One-shot refusal of the next `listen` call, spent when it rejects. */
  refuseListen: null as Error | null,
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => tauri.invoke(...args),
  Channel: class {
    onmessage: unknown = null;
  },
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: (name: string, cb: (event: { payload: unknown }) => void) => {
    if (tauri.refuseListen !== null) {
      const why = tauri.refuseListen;
      tauri.refuseListen = null;
      return Promise.reject(why);
    }
    tauri.listens.push({ name, cb });
    const stop = vi.fn();
    tauri.stops.push(stop);
    return Promise.resolve(stop);
  },
  emit: (...args: unknown[]) => tauri.emit(...args),
}));

const webGate = vi.hoisted(() => ({
  store: vi.fn((..._args: unknown[]): Promise<void> => Promise.resolve()),
  release: vi.fn((..._args: unknown[]): Promise<unknown> =>
    Promise.resolve({ outcome: 'not_enrolled' }),
  ),
  remove: vi.fn((..._args: unknown[]): void => {}),
  availability: vi.fn((..._args: unknown[]): Promise<unknown> =>
    Promise.resolve({ available: false, biometric: false }),
  ),
}));

vi.mock('../biometric/web', () => ({
  store: (...args: unknown[]) => webGate.store(...args),
  release: (...args: unknown[]) => webGate.release(...args),
  remove: (...args: unknown[]) => webGate.remove(...args),
  availability: (...args: unknown[]) => webGate.availability(...args),
}));

import { needsPdfJs } from '../doc/pdf';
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
  'biometricAvailability',
  'biometricRelease',
  'biometricRemove',
  'biometricStore',
  'biometricDeviceName',
  'shareTake',
  'onShare',
  'shareReady',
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
const ANDROID =
  'Mozilla/5.0 (Linux; Android 15; Pixel 9) AppleWebKit/537.36 (KHTML, like Gecko) ' +
  'Version/4.0 Chrome/126.0.0.0 Mobile Safari/537.36';
const MAC =
  'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) ' +
  'Version/18.0 Safari/605.1.15';

/** Run one assertion under a temporary user agent and restore the original. */
function withUserAgent(userAgent: string, run: () => void): void {
  const held = Object.getOwnPropertyDescriptor(navigator, 'userAgent');
  try {
    Object.defineProperty(navigator, 'userAgent', { configurable: true, value: userAgent });
    run();
  } finally {
    if (held === undefined) Reflect.deleteProperty(navigator, 'userAgent');
    else Object.defineProperty(navigator, 'userAgent', held);
  }
}

/** Replace the navigator facts device naming reads, answering a restore. */
function withNavigator(facts: {
  userAgentData?: unknown;
  platform?: string;
  userAgent?: string;
}): () => void {
  const keys = ['userAgentData', 'platform', 'userAgent'] as const;
  const saved = keys.map((key) => ({
    key,
    descriptor: Object.getOwnPropertyDescriptor(globalThis.navigator, key),
  }));
  Object.defineProperty(globalThis.navigator, 'userAgentData', {
    configurable: true,
    value: facts.userAgentData,
  });
  Object.defineProperty(globalThis.navigator, 'platform', {
    configurable: true,
    value: facts.platform ?? '',
  });
  Object.defineProperty(globalThis.navigator, 'userAgent', {
    configurable: true,
    value: facts.userAgent ?? '',
  });
  return () => {
    for (const { key, descriptor } of saved) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis.navigator, key);
      else Object.defineProperty(globalThis.navigator, key, descriptor);
    }
  };
}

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
  webGate.store.mockReset();
  webGate.store.mockImplementation(() => Promise.resolve());
  webGate.release.mockReset();
  webGate.release.mockImplementation(() => Promise.resolve({ outcome: 'not_enrolled' }));
  webGate.remove.mockReset();
  webGate.remove.mockImplementation(() => {});
  webGate.availability.mockReset();
  webGate.availability.mockImplementation(() =>
    Promise.resolve({ available: false, biometric: false }),
  );
  tauri.refuseListen = null;
  Reflect.deleteProperty(window, '__TAURI_INTERNALS__');
  setPlatform(null);
});

afterEach(() => {
  Reflect.deleteProperty(window, '__TAURI_INTERNALS__');
  setPlatform(null);
  vi.unstubAllGlobals();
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
    const cases: {
      name: string;
      notice: Parameters<Platform['notify']>[0];
      sent: Record<string, unknown>;
    }[] = [
      {
        name: 'an ask',
        notice: { slot: OTHER, kind: 'question' },
        sent: { kind: 'ask', ask: 'question' },
      },
      {
        name: 'a wait',
        notice: { slot: OTHER, task: 't1', words: 'sign this off', more: 2 },
        sent: { kind: 'wait', words: 'sign this off', more: 2 },
      },
    ];
    for (const c of cases) {
      tauri.invoke.mockClear();
      tauriPlatform.notify(c.notice);
      expect(tauri.invoke, c.name).toHaveBeenCalledWith('client_notify', {
        seat: OTHER,
        notice: c.sent,
      });
    }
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

  it('reports a listener that could not be registered', async () => {
    const cases: { name: string; message: string; start: () => () => void }[] = [
      {
        name: 'the foreground listener',
        message: 'the foreground listener could not be installed',
        start: () => tauriPlatform.onForeground(() => {}),
      },
      {
        name: 'the browser chord listener',
        message: 'the browser chord listener could not be installed',
        start: () => tauriPlatform.onBrowserChord(() => {}),
      },
      {
        name: 'the microphone wake route',
        message: 'the microphone wake route did not open',
        start: () => tauriPlatform.onMicAwake(() => {}),
      },
    ];
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      for (const c of cases) {
        warn.mockClear();
        const why = new Error(c.name);
        tauri.refuseListen = why;
        c.start();
        await vi.waitFor(() =>
          expect(warn, c.name).toHaveBeenCalledWith(`forge client: ${c.message}`, why),
        );
        expect(tauri.refuseListen, `${c.name} refusal is spent`).toBeNull();
      }
    } finally {
      warn.mockRestore();
    }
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

  it('reports platform facts in the shell form', () => {
    expect(tauriPlatform.hasNativeUpdater()).toBe(true);
    expect(tauriPlatform.dictationDeviceKey('seat-a')).toBe('forge.dictate.device.shell.seat-a');
  });

  it('stores a biometric blob through the shell command', async () => {
    await tauriPlatform.biometricStore('vault', 'the-wrapping-key');
    expect(tauri.invoke).toHaveBeenCalledWith('biometric_store', {
      purpose: 'vault',
      blob: 'the-wrapping-key',
    });
  });

  it('lets a refused shell store reach the caller', async () => {
    tauri.invoke.mockRejectedValueOnce('the keychain refused the item');
    await expect(tauriPlatform.biometricStore('vault', 'the-blob')).rejects.toBe(
      'the keychain refused the item',
    );
  });

  it('names this device in the shell app family', () => {
    const restore = withNavigator({
      userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36',
      platform: 'MacIntel',
    });
    try {
      expect(tauriPlatform.biometricDeviceName('3f2a9c1b-8d4e-4f0a-9b7c-1d2e3f4a5b6c')).toBe(
        'macOS app (3f2a9c1b)',
      );
    } finally {
      restore();
    }
  });

  it('asks for pdf.js only in the Android shell', () => {
    withUserAgent(ANDROID, () => {
      expect(tauriPlatform.needsPdfJs(), 'the Android WebView has no PDF viewer').toBe(true);
    });
    withUserAgent(MAC, () => {
      expect(tauriPlatform.needsPdfJs(), 'the desktop webview renders PDFs natively').toBe(false);
    });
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

  it('stores a biometric blob through the web gate', async () => {
    await webPlatform.biometricStore('vault', 'the-wrapping-key');
    expect(webGate.store).toHaveBeenCalledWith('vault', 'the-wrapping-key');
  });

  it('lets a gate refusal throw through the web store with its name', async () => {
    const refused = new Error('click again with this page focused');
    refused.name = 'FocusRefused';
    webGate.store.mockRejectedValueOnce(refused);
    await expect(webPlatform.biometricStore('vault', 'the-blob')).rejects.toBe(refused);
  });

  it('names this device as the browser on its platform', () => {
    const restore = withNavigator({
      userAgentData: {
        platform: 'macOS',
        brands: [{ brand: 'Chromium' }, { brand: 'Google Chrome' }],
      },
      platform: 'MacIntel',
      userAgent: '',
    });
    try {
      expect(webPlatform.biometricDeviceName('3f2a9c1b-8d4e-4f0a-9b7c-1d2e3f4a5b6c')).toBe(
        'Chrome on macOS (3f2a9c1b)',
      );
    } finally {
      restore();
    }
  });

  it('keeps PDFs native in an Android browser', () => {
    withUserAgent(ANDROID, () => {
      expect(webPlatform.needsPdfJs(), 'an Android browser renders PDFs natively').toBe(false);
    });
  });
});

describe('the pdf.js gate', () => {
  it('routes the pdf.js gate through the platform answer', () => {
    setPlatform(fakePlatform({ needsPdfJs: () => true }));
    expect(needsPdfJs(), 'the gate follows a true platform answer').toBe(true);
    setPlatform(fakePlatform({ needsPdfJs: () => false }));
    expect(needsPdfJs(), 'the gate follows a false platform answer').toBe(false);
  });
});

describe('the updater', () => {
  it('asks the shell for the version an update would install', async () => {
    tauri.invoke.mockResolvedValue('1.0.116');

    await expect(tauriPlatform.checkUpdate()).resolves.toBe('1.0.116');
    expect(tauri.invoke).toHaveBeenCalledWith('check_update');
  });

  it('answers null when the build is current', async () => {
    tauri.invoke.mockResolvedValue(null);

    await expect(tauriPlatform.checkUpdate()).resolves.toBeNull();
  });

  it('answers null outside the shell without asking anything', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(() => Promise.reject(new Error('no manifest'))),
    );

    await expect(webPlatform.checkUpdate()).resolves.toBeNull();
    expect(tauri.invoke).not.toHaveBeenCalled();
  });

  /**
   * A check that failed is not a current build, and the header owns the two
   * sentences: swallowing the shell's words here is what makes them draw the
   * same, so the reason is raised rather than turned into `null`.
   */
  it("raises the shell's words when the check itself fails", async () => {
    tauri.invoke.mockRejectedValue('No command check found for plugin FileNamePlugin');

    await expect(tauriPlatform.checkUpdate()).rejects.toBe(
      'No command check found for plugin FileNamePlugin',
    );
  });

  it('asks the shell to install the found update, and answers the stage that finishes it', async () => {
    tauri.invoke.mockResolvedValue('restart');

    await expect(tauriPlatform.installUpdate()).resolves.toBe('restart');
    expect(tauri.invoke).toHaveBeenCalledWith('install_update');
  });

  it('carries the phone browser stage through', async () => {
    tauri.invoke.mockResolvedValue('browser');

    await expect(tauriPlatform.installUpdate()).resolves.toBe('browser');
  });

  /**
   * The one place the stage is narrowed, and it is loud: a value with no
   * words would otherwise become a restart control the platform answers with
   * nothing.
   */
  it('refuses a stage it has no words for', async () => {
    tauri.invoke.mockResolvedValue('something-else');

    await expect(tauriPlatform.installUpdate()).rejects.toThrow(
      'the shell answered an unknown update stage: something-else',
    );
  });

  it('propagates a failed install for the surface to draw', async () => {
    tauri.invoke.mockRejectedValue(new Error('the download failed'));

    await expect(tauriPlatform.installUpdate()).rejects.toThrow('the download failed');
  });

  it('asks the shell to restart into the installed update', async () => {
    tauri.invoke.mockResolvedValue(undefined);

    await tauriPlatform.restartApp();
    expect(tauri.invoke).toHaveBeenCalledWith('restart_app');
  });
});
