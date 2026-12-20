// @vitest-environment jsdom
/**
 * Stopping a shell listener before its `listen` promise resolves must still
 * give the late registration back: `stop()` lands while registration is in
 * flight, and the registration's `.then` unlistens immediately once it
 * resolves.
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';

const shell = vi.hoisted(() => {
  const pending: Array<{ name: string; settle: (unlisten: () => void) => void }> = [];
  return {
    pending,
    invoke: vi.fn((): Promise<unknown> => Promise.resolve(undefined)),
    emit: vi.fn((): Promise<void> => Promise.resolve()),
    listen: (name: string): Promise<() => void> => {
      let settle: (unlisten: () => void) => void = () => {};
      const promise = new Promise<() => void>((resolve) => {
        settle = resolve;
      });
      pending.push({ name, settle });
      return promise;
    },
  };
});

vi.mock('@tauri-apps/api/core', () => ({
  invoke: shell.invoke,
  isTauri: () => true,
}));
vi.mock('@tauri-apps/api/event', () => ({
  listen: shell.listen,
  emit: shell.emit,
}));
vi.mock('@tauri-apps/plugin-clipboard-manager', () => ({
  writeText: vi.fn((): Promise<void> => Promise.resolve()),
}));

import { onShellMicAwake } from './mic-tauri';
import { tauriPlatform } from './tauri';

/** Resolve the oldest pending listen with a stop spy. */
function answerListen(): ReturnType<typeof vi.fn> {
  const entry = shell.pending.shift();
  if (entry === undefined) throw new Error('no listen was registered');
  const unlisten = vi.fn();
  entry.settle(unlisten);
  return unlisten;
}

/** Let the listen promise's continuation run. */
async function flush(): Promise<void> {
  await Promise.resolve();
  await Promise.resolve();
}

beforeEach(() => {
  shell.pending.length = 0;
  shell.invoke.mockClear();
});

describe('stopping a shell listener before listen resolves', () => {
  it('unlistens a late foreground registration', async () => {
    const stop = tauriPlatform.onForeground(() => {});
    stop();
    const unlisten = answerListen();
    await flush();
    expect(unlisten, 'the late foreground listener stayed registered').toHaveBeenCalledTimes(1);
  });

  it('unlistens a late browser chord registration', async () => {
    const stop = tauriPlatform.onBrowserChord(() => {});
    stop();
    const unlisten = answerListen();
    await flush();
    expect(unlisten, 'the late browser chord listener stayed registered').toHaveBeenCalledTimes(1);
  });

  it('unlistens a late share registration', async () => {
    const stop = tauriPlatform.onShare(() => {});
    stop();
    const unlisten = answerListen();
    await flush();
    expect(unlisten, 'the late share listener stayed registered').toHaveBeenCalledTimes(1);
  });

  it('unlistens a late microphone wake registration', async () => {
    const stop = onShellMicAwake(() => {});
    stop();
    const unlisten = answerListen();
    await flush();
    expect(unlisten, 'the late microphone wake listener stayed registered').toHaveBeenCalledTimes(
      1,
    );
  });
});
