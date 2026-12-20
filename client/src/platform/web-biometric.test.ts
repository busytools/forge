// @vitest-environment jsdom
/**
 * The web platform's release contract: `webBiometric.release` deliberately
 * rethrows a non-focus refusal (a dismissed passkey prompt), while the
 * Platform `biometricRelease` contract promises a `Release` union, which the
 * Tauri platform already answers by catching rejections.
 */
import { webcrypto } from 'node:crypto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { webPlatform } from './web';

const RECORD = 'forge.biometric.web.vault';

beforeEach(() => {
  vi.stubGlobal('crypto', webcrypto);
  localStorage.clear();
  localStorage.setItem(RECORD, JSON.stringify({ credential: 'AQIDBA==', wrapped: 'AAAA' }));
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  localStorage.clear();
  Reflect.deleteProperty(globalThis.navigator, 'credentials');
});

describe('the web platform release', () => {
  it('resolves the refusal union when the browser gate rejects a non-focus error', async () => {
    const dismissed = new Error(
      'The operation either timed out or was not allowed. See: https://w3c.github.io/webauthn/#sctn-privacy-considerations-client.',
    );
    dismissed.name = 'NotAllowedError';
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: { get: () => Promise.reject(dismissed) },
    });

    const released = await webPlatform.biometricRelease('vault');

    expect(released).toEqual({ outcome: 'refused', reason: dismissed.message });
  });
});
