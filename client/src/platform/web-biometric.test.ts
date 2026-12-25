// @vitest-environment jsdom
/**
 * The web platform's biometric contract: `webBiometric.release` deliberately
 * rethrows a non-focus refusal (a dismissed passkey prompt), while the
 * Platform `biometricRelease` contract promises a `Release` union, which the
 * Tauri platform already answers by catching rejections. The write keeps no
 * catch at all: a focus refusal's name has to survive to the lifecycle.
 */
import { webcrypto } from 'node:crypto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { webPlatform } from './web';

const RECORD = 'forge.biometric.web.vault';
const PRF = new Uint8Array(32).fill(7);

/** The credential double a passkey assertion answers with. */
function aCredential(prf: Uint8Array): unknown {
  return {
    rawId: new Uint8Array([1, 2, 3, 4]).buffer,
    getClientExtensionResults: () => ({ prf: { results: { first: prf.buffer.slice(0) } } }),
  };
}

/** Chromium's refusal when the page is not focused as the ceremony opens. */
function aFocusRefusal(): Error {
  const refused = new Error(
    'The operation is not allowed at this time because the page does not have focus.',
  );
  refused.name = 'NotAllowedError';
  return refused;
}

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

describe('the web platform store', () => {
  it('writes the wrapped key through the browser gate', async () => {
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: { get: () => Promise.resolve(aCredential(PRF)) },
    });

    await webPlatform.biometricStore('vault', 'the-wrapping-key');

    const held = JSON.parse(localStorage.getItem(RECORD) ?? '{}') as Record<string, unknown>;
    expect(held['credential'], 'the held passkey is reused').toBe('AQIDBA==');
    expect(held['wrapped'], 'the purpose key was resealed').not.toBe('AAAA');
  });

  it('propagates a page-focus refusal with its name intact', async () => {
    const heldBefore = localStorage.getItem(RECORD);
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: { get: () => Promise.reject(aFocusRefusal()) },
    });

    await expect(webPlatform.biometricStore('vault', 'the-wrapping-key')).rejects.toMatchObject({
      name: 'FocusRefused',
    });
    expect(localStorage.getItem(RECORD), 'a focus refusal keeps the held record').toBe(heldBefore);
  });

  it('propagates any other gate refusal without swallowing it', async () => {
    const dismissed = new Error(
      'The operation either timed out or was not allowed. See: https://w3c.github.io/webauthn/#sctn-privacy-considerations-client.',
    );
    dismissed.name = 'NotAllowedError';
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: { get: () => Promise.reject(dismissed) },
    });

    await expect(webPlatform.biometricStore('vault', 'the-wrapping-key')).rejects.toThrow(
      'did not answer',
    );
  });
});
