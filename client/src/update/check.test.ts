// @vitest-environment jsdom
import { invoke } from '@tauri-apps/api/core';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { setPlatform } from '../platform';
import { tauriPlatform } from '../platform/tauri';
import { webPlatform } from '../platform/web';
import { checkForUpdate, installUpdate, restartApp } from './check';

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
  isTauri: vi.fn(),
}));

const mockInvoke = vi.mocked(invoke);

beforeEach(() => {
  mockInvoke.mockReset();
  setPlatform(tauriPlatform);
});

afterEach(() => {
  setPlatform(null);
  vi.unstubAllGlobals();
});

describe('checkForUpdate', () => {
  it('asks the shell for the version an update would install', async () => {
    mockInvoke.mockResolvedValue('1.0.116');

    await expect(checkForUpdate()).resolves.toBe('1.0.116');
    expect(mockInvoke).toHaveBeenCalledWith('check_update');
  });

  it('answers null when the build is current', async () => {
    mockInvoke.mockResolvedValue(null);

    await expect(checkForUpdate()).resolves.toBeNull();
  });

  it('answers null outside the shell without asking anything', async () => {
    setPlatform(webPlatform);
    vi.stubGlobal(
      'fetch',
      vi.fn(() => Promise.reject(new Error('no manifest'))),
    );

    await expect(checkForUpdate()).resolves.toBeNull();
    expect(mockInvoke).not.toHaveBeenCalled();
  });

  /**
   * A check that failed is not a current build, and the header owns the two
   * sentences: swallowing the shell's words here is what makes them draw the
   * same, so the reason is raised rather than turned into `null`.
   */
  it("raises the shell's words when the check itself fails", async () => {
    mockInvoke.mockRejectedValue('No command check found for plugin FileNamePlugin');

    await expect(checkForUpdate()).rejects.toBe('No command check found for plugin FileNamePlugin');
  });
});

describe('installUpdate', () => {
  it('asks the shell to install the found update, and answers the stage that finishes it', async () => {
    mockInvoke.mockResolvedValue('restart');

    await expect(installUpdate()).resolves.toBe('restart');
    expect(mockInvoke).toHaveBeenCalledWith('install_update');
  });

  it('carries the phone browser stage through', async () => {
    mockInvoke.mockResolvedValue('browser');

    await expect(installUpdate()).resolves.toBe('browser');
  });

  /**
   * The one place the stage is narrowed, and it is loud: a value with no
   * words would otherwise become a restart control the platform answers with
   * nothing.
   */
  it('refuses a stage it has no words for', async () => {
    mockInvoke.mockResolvedValue('something-else');

    await expect(installUpdate()).rejects.toThrow(
      'the shell answered an unknown update stage: something-else',
    );
  });

  it('propagates a failed install for the surface to draw', async () => {
    mockInvoke.mockRejectedValue(new Error('the download failed'));

    await expect(installUpdate()).rejects.toThrow('the download failed');
  });
});

describe('restartApp', () => {
  it('asks the shell to restart into the installed update', async () => {
    mockInvoke.mockResolvedValue(undefined);

    await restartApp();
    expect(mockInvoke).toHaveBeenCalledWith('restart_app');
  });
});
