// @vitest-environment jsdom
/**
 * The focus seam, end to end: the browser gate names its refusal, the seam
 * carries it through the platform facade, and the vault lifecycle therefore
 * keeps a held record.
 *
 * **No mock on the gate.** The unit suites replace the platform, so deleting
 * the error's name or changing the predicate would leave every one of them
 * green while a focus refusal dropped the record again. This suite runs the
 * real gate, the real facade and the real lifecycle together.
 */
import { webcrypto } from 'node:crypto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { setPlatform } from '../platform';
import { webPlatform } from '../platform/web';
import { store } from './index';
import { enrolVault } from './vault-enrolment';

const FOCUS_MESSAGE =
  'The operation is not allowed at this time because the page does not have focus.';
const PRF = new Uint8Array(32).fill(7);

/** The credential double a create answers with. */
function aCredential(): unknown {
  return {
    rawId: new Uint8Array([1, 2, 3, 4]).buffer,
    getClientExtensionResults: () => ({ prf: { results: { first: PRF.buffer.slice(0) } } }),
  };
}

/** Chromium's refusal when the page is not focused as the ceremony opens. */
function aFocusRefusal(): Error {
  const refused = new Error(FOCUS_MESSAGE);
  refused.name = 'NotAllowedError';
  return refused;
}

/**
 * Chromium's cancel/timeout refusal. **Same error name as the focus gate**, so
 * a predicate widened to accept any `NotAllowedError` would treat this as a
 * no-op; it must be the other ending: the record goes.
 */
function aDismissal(): Error {
  const refused = new Error(
    'The operation either timed out or was not allowed. See: https://w3c.github.io/webauthn/#sctn-privacy-considerations-client.',
  );
  refused.name = 'NotAllowedError';
  return refused;
}

beforeEach(() => {
  vi.stubGlobal('crypto', webcrypto);
  globalThis.localStorage.clear();
  setPlatform(webPlatform);
  Object.defineProperty(globalThis.navigator, 'credentials', {
    configurable: true,
    value: {
      create: () => Promise.resolve(aCredential()),
      get: () => Promise.resolve(aCredential()),
    },
  });
});

afterEach(() => {
  setPlatform(null);
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  globalThis.localStorage.clear();
  Reflect.deleteProperty(globalThis.navigator, 'credentials');
});

describe('the gate refusal seam', () => {
  it('keeps the held record when the real gate refuses on page focus', async () => {
    await store('vault', 'the-wrapping-key');
    const held = globalThis.localStorage.getItem('forge.biometric.web.vault');
    expect(held, 'the record the press would replace').not.toBeNull();

    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: () => Promise.reject(new Error('no create expected')),
        get: () => Promise.reject(aFocusRefusal()),
      },
    });

    const dispatch = vi.fn(() => Promise.reject(new Error('the core must not be asked')));
    const connection = { dispatch, claimVaultEnrolment: vi.fn() } as unknown as Parameters<
      typeof enrolVault
    >[0];

    const answer = await enrolVault(connection);

    expect(answer.outcome, 'a refusal that changed nothing is not a failure').toBe('unchanged');
    expect(answer.outcome === 'unchanged' ? answer.reason : '').toContain(
      'click again with this page focused',
    );
    expect(dispatch, 'the ceremony was refused before the core was asked').not.toHaveBeenCalled();
    expect(
      globalThis.localStorage.getItem('forge.biometric.web.vault'),
      'the record survives a focus refusal',
    ).toBe(held);
  });

  /**
   * **The other ending of the same error name.** A dismissal is a
   * `NotAllowedError` too, and it costs the record: the passkey may be gone
   * from the manager, and a record kept on it fails every later press. A
   * predicate widened to any `NotAllowedError` would call this a no-op and
   * keep the dead record, so this case is the seam's negative half.
   */
  it('drops the held record when the real gate answers a dismissal', async () => {
    await store('vault', 'the-wrapping-key');
    expect(globalThis.localStorage.getItem('forge.biometric.web.vault')).not.toBeNull();

    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: () => Promise.reject(new Error('no create expected')),
        get: () => Promise.reject(aDismissal()),
      },
    });

    const dispatch = vi.fn(() => Promise.reject(new Error('the core must not be asked')));
    const connection = { dispatch, claimVaultEnrolment: vi.fn() } as unknown as Parameters<
      typeof enrolVault
    >[0];

    const answer = await enrolVault(connection);

    expect(answer.outcome, 'a dismissal is a failed press').toBe('failed');
    expect(dispatch, 'no core call for a refusal').not.toHaveBeenCalled();
    expect(
      globalThis.localStorage.getItem('forge.biometric.web.vault'),
      'the dead record goes',
    ).toBeNull();
  });
});
