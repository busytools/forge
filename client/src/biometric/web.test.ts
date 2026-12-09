// @vitest-environment jsdom
/**
 * The browser gate, against a WebAuthn double: an assertion's PRF output
 * unwraps the purpose key a record sealed, a browser with no PRF says so
 * instead of pretending, and a record that cannot open is dropped.
 *
 * **The write that sealed a record went with the vault enrol path**
 * (2026-12-09), so the tests stand a record up directly and exercise what
 * stays: the release, the drop and the availability answer. **What a JVM test
 * cannot reach is the platform authenticator itself** - a real Touch ID or
 * phone sensor in a PRF-capable browser - so the live check needs a
 * PRF-capable browser profile and is stated as unexercised in the PR.
 */
import { webcrypto } from 'node:crypto';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { sealText, toBase64 } from './seal';
import * as gate from './web';

const PRF = new Uint8Array(32).fill(7);
const OTHER_PRF = new Uint8Array(32).fill(9);

/** The credential double an assertion answers with. */
function aCredential(prf: Uint8Array | null, rawId = new Uint8Array([1, 2, 3, 4])): unknown {
  return {
    rawId: rawId.buffer,
    getClientExtensionResults: () =>
      prf === null ? {} : { prf: { results: { first: prf.buffer.slice(0) } } },
  };
}

/** Whether this browser holds a purpose's record. */
function holds(purpose: string): boolean {
  return localStorage.getItem(`forge.biometric.web.${purpose}`) !== null;
}

/**
 * Stand up the record an earlier enrol sealed: the credential id and the
 * purpose key sealed under the passkey's PRF output.
 */
async function seed(purpose: string, key: string, prf = PRF): Promise<void> {
  const wrapped = await sealText(key, prf);
  if (wrapped === null) throw new Error('the test could not seal its key');
  localStorage.setItem(
    `forge.biometric.web.${purpose}`,
    JSON.stringify({ credential: toBase64(new Uint8Array([1, 2, 3, 4])), wrapped }),
  );
}

/** Chromium's refusal when the page is not focused as the ceremony opens. */
function aFocusRefusal(): Error {
  const refused = new Error(
    'The operation is not allowed at this time because the page does not have focus.',
  );
  refused.name = 'NotAllowedError';
  return refused;
}

/**
 * Chromium's cancel/timeout refusal. **A `NotAllowedError` that is not about
 * focus**: the classifier reads the message, so this must not be mistaken for
 * the focus gate.
 */
function aDismissal(): Error {
  const refused = new Error(
    'The operation either timed out or was not allowed. See: https://w3c.github.io/webauthn/#sctn-privacy-considerations-client.',
  );
  refused.name = 'NotAllowedError';
  return refused;
}

let asserted: Record<string, unknown>[] = [];

/** The PRF salt one get sent, as its bytes. */
function saltOf(options: Record<string, unknown> | undefined): number[] {
  const extensions = (options?.['publicKey'] as Record<string, unknown> | undefined)?.[
    'extensions'
  ] as { prf?: { eval?: { first?: Uint8Array } } } | undefined;
  const salt = extensions?.prf?.eval?.first;
  return salt === undefined ? [] : [...salt];
}

/** The salt a purpose must use, byte for byte. */
function pinned(purpose: string): number[] {
  return [...new TextEncoder().encode(`forge.biometric.prf.${purpose}`)];
}

beforeEach(() => {
  vi.stubGlobal('crypto', webcrypto);
  // jsdom reports every page insecure; a real browser on localhost or https
  // is not, and that is the context these ceremonies run in.
  vi.stubGlobal('isSecureContext', true);
  vi.stubGlobal('PublicKeyCredential', {
    isUserVerifyingPlatformAuthenticatorAvailable: () => Promise.resolve(true),
  });
  globalThis.localStorage.clear();
  asserted = [];
  Object.defineProperty(globalThis.navigator, 'credentials', {
    configurable: true,
    value: {
      get: (options: Record<string, unknown>) => {
        asserted.push(options);
        return Promise.resolve(aCredential(PRF));
      },
    },
  });
});

describe('the web gate', () => {
  it('releases the purpose key under the passkey PRF', async () => {
    await seed('vault', 'the-purpose-key');

    const released = await gate.release('vault');

    expect(released).toEqual({ outcome: 'released', blob: 'the-purpose-key' });
    expect(asserted, 'one assertion asked for the gesture').toHaveLength(1);
    expect(holds('vault'), 'a release leaves the record').toBe(true);
  });

  it('salts each purpose with its own name', async () => {
    await seed('vault', 'vault-key');
    await seed('sso', 'sso-key');

    const released = await gate.release('sso');

    expect(released).toEqual({ outcome: 'released', blob: 'sso-key' });
    expect(saltOf(asserted[0]), "the assertion carries this purpose's salt").toEqual(pinned('sso'));
  });

  it('answers no enrolment before a record is stored', async () => {
    expect(await gate.release('vault')).toEqual({ outcome: 'not_enrolled' });
    expect(asserted, 'no gesture without a record').toHaveLength(0);
  });

  /// **The unlock gesture hits the focus gate**, and a focus refusal is not a
  /// dead record: the words name the action and the record stays.
  it('draws a page-focus refusal on release in the card own words', async () => {
    await seed('vault', 'the-purpose-key');
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: { get: () => Promise.reject(aFocusRefusal()) },
    });

    const released = await gate.release('vault');

    expect(released.outcome).toBe('refused');
    expect(released.outcome === 'refused' ? released.reason : '').toContain(
      'click again with this page focused',
    );
    expect(holds('vault'), 'a focus refusal leaves the record').toBe(true);
  });

  /// A dismissal is the platform's own answer, drawn as its own words.
  it("passes a dismissed gesture through in the platform's words", async () => {
    await seed('vault', 'the-purpose-key');
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: { get: () => Promise.reject(aDismissal()) },
    });

    await expect(gate.release('vault')).rejects.toThrow('timed out or was not allowed');
    expect(holds('vault'), 'a dismissal keeps the record').toBe(true);
  });

  /// A record the asserted PRF cannot open is dropped, so the next unlock
  /// goes straight to the password instead of raising a gesture that cannot
  /// succeed.
  it('drops a record the asserted PRF cannot open', async () => {
    await seed('vault', 'the-purpose-key');
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: { get: () => Promise.resolve(aCredential(OTHER_PRF)) },
    });

    const released = await gate.release('vault');

    expect(released.outcome).toBe('refused');
    expect(holds('vault'), 'the dead record goes').toBe(false);
  });

  it('drops the record on remove, leaving the purpose idempotent', async () => {
    await seed('vault', 'the-purpose-key');

    gate.remove('vault');

    expect(holds('vault')).toBe(false);
    expect(await gate.release('vault')).toEqual({ outcome: 'not_enrolled' });
    gate.remove('vault');
  });

  /// **The line names what sealing needs.** A provider that answers without
  /// PRF cannot open the record a release reads, so "no platform
  /// authenticator" alone is not the honest bound: the PRF extension is what
  /// seals it.
  it('draws a machine with no platform authenticator as unavailable, naming PRF', async () => {
    vi.stubGlobal('PublicKeyCredential', {
      isUserVerifyingPlatformAuthenticatorAvailable: () => Promise.resolve(false),
    });

    const availability = await gate.availability();

    expect(availability.available).toBe(false);
    expect(availability.reason).toContain('platform authenticator');
    expect(availability.reason, 'sealing needs the PRF extension').toContain('PRF');
    expect(availability.reason, 'the password is the route').toContain('password');
  });

  it('names the password and PRF when the platform check throws', async () => {
    vi.stubGlobal('PublicKeyCredential', {
      isUserVerifyingPlatformAuthenticatorAvailable: () => Promise.reject(new Error('no')),
    });

    const availability = await gate.availability();

    expect(availability.available).toBe(false);
    expect(availability.reason).toContain('PRF');
    expect(availability.reason).toContain('password');
  });

  it('names the password when the page has no WebAuthn', async () => {
    vi.stubGlobal('PublicKeyCredential', undefined);

    const availability = await gate.availability();

    expect(availability.available).toBe(false);
    expect(availability.reason).toContain('WebAuthn');
    expect(availability.reason).toContain('password');
  });

  /// **An insecure page has no WebAuthn at all**, and saying so as "this
  /// browser has no WebAuthn" sends the reader looking at the wrong thing.
  it('draws an insecure origin as its own refusal', async () => {
    vi.stubGlobal('isSecureContext', false);
    vi.stubGlobal('PublicKeyCredential', undefined);

    const availability = await gate.availability();

    expect(availability.available).toBe(false);
    expect(availability.reason).toContain('secure origin');
    expect(availability.reason).toContain('password');
  });

  /// The browser itself can say it has no PRF, before anything is created:
  /// the unlock is not offered and the password is named.
  it('draws a browser whose capabilities report no PRF as unavailable', async () => {
    vi.stubGlobal('PublicKeyCredential', {
      isUserVerifyingPlatformAuthenticatorAvailable: () => Promise.resolve(true),
      getClientCapabilities: () => Promise.resolve({ 'extension:prf': false }),
    });

    const availability = await gate.availability();

    expect(availability.available).toBe(false);
    expect(availability.reason).toContain('PRF');
    expect(availability.reason, 'no provider can seal without it').toContain('provider');
    expect(availability.reason).toContain('password');
  });

  it('is available when the capabilities report the PRF extension', async () => {
    vi.stubGlobal('PublicKeyCredential', {
      isUserVerifyingPlatformAuthenticatorAvailable: () => Promise.resolve(true),
      getClientCapabilities: () => Promise.resolve({ 'extension:prf': true }),
    });

    expect(await gate.availability()).toEqual({ available: true, biometric: true });
  });

  /// **An absent key is not a false one.** A browser with no capability API
  /// (or one that omits the extension) gets the gesture, and the assertion
  /// settles whether the authenticator answers PRF.
  it('offers the gesture when the browser cannot say whether it has PRF', async () => {
    vi.stubGlobal('PublicKeyCredential', {
      isUserVerifyingPlatformAuthenticatorAvailable: () => Promise.resolve(true),
    });

    expect(await gate.availability()).toEqual({ available: true, biometric: true });
  });

  /// **An absent key is not a false one.** A browser that omits `prf` from
  /// its capabilities may still answer it at assertion.
  it('offers the gesture when the capabilities omit the PRF key', async () => {
    vi.stubGlobal('PublicKeyCredential', {
      isUserVerifyingPlatformAuthenticatorAvailable: () => Promise.resolve(true),
      getClientCapabilities: () => Promise.resolve({ 'extension:other': true }),
    });

    expect(await gate.availability()).toEqual({ available: true, biometric: true });
  });

  /// A capability read that throws is unknown, not unsupported.
  it('offers the gesture when the capability check throws', async () => {
    vi.stubGlobal('PublicKeyCredential', {
      isUserVerifyingPlatformAuthenticatorAvailable: () => Promise.resolve(true),
      getClientCapabilities: () => Promise.reject(new Error('no capabilities')),
    });

    expect(await gate.availability()).toEqual({ available: true, biometric: true });
  });

  it('draws a browser with no WebCrypto as unavailable', async () => {
    vi.stubGlobal('PublicKeyCredential', {
      isUserVerifyingPlatformAuthenticatorAvailable: () => Promise.resolve(true),
    });
    vi.stubGlobal('crypto', {});

    const availability = await gate.availability();

    expect(availability.available).toBe(false);
    expect(availability.reason).toContain('WebCrypto');
  });
});
