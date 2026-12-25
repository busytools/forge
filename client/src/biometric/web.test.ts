// @vitest-environment jsdom
/**
 * The browser gate, against a WebAuthn double: the passkey's PRF output wraps
 * the purpose key, a fresh assertion with the same PRF unwraps it, and a
 * browser with no PRF says so instead of pretending.
 *
 * **What a JVM test cannot reach is the platform authenticator itself** - a
 * real Touch ID or phone sensor in a PRF-capable browser - so this pins the
 * ceremony's own logic: the options it sends, the record it keeps and the
 * seal/unseal round trip. The live check needs a PRF-capable browser profile
 * and is stated as unexercised in the PR.
 */
import { webcrypto } from 'node:crypto';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import * as gate from './web';

const PRF = new Uint8Array(32).fill(7);
const OTHER_PRF = new Uint8Array(32).fill(9);

/** The credential double a create or an assert answers with. */
function aCredential(prf: Uint8Array | null, rawId = new Uint8Array([1, 2, 3, 4])): unknown {
  return {
    rawId: rawId.buffer,
    getClientExtensionResults: () =>
      prf === null ? {} : { prf: { results: { first: prf.buffer.slice(0) } } },
  };
}

/**
 * Whether this browser holds a purpose's record.
 *
 * The gate does not answer this: the page decides enrolment from its own
 * device record, so the store the gate writes is read here directly.
 */
function holds(purpose: string): boolean {
  return localStorage.getItem(`forge.biometric.web.${purpose}`) !== null;
}

/**
 * Whether this browser minted a passkey for the purpose before.
 *
 * The marker outlives the record, which is what lets a re-enrol look for the
 * passkey instead of creating a second one.
 */
function minted(purpose: string): boolean {
  return localStorage.getItem(`forge.biometric.web.minted.${purpose}`) !== null;
}

/** A create that reports PRF enabled but returns no output. */
function anEnabledCredential(): unknown {
  return {
    rawId: new Uint8Array([5, 6, 7, 8]).buffer,
    getClientExtensionResults: () => ({ prf: { enabled: true } }),
  };
}

/** A create that reports PRF disabled. */
function aDisabledCredential(): unknown {
  return {
    rawId: new Uint8Array([5, 6, 7, 8]).buffer,
    getClientExtensionResults: () => ({ prf: { enabled: false } }),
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

/** A discovery `get` with no candidate: no credential answered, null. */
function noCredential(): unknown {
  return Promise.resolve(null);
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

let created: Record<string, unknown>[] = [];
let asserted: Record<string, unknown>[] = [];

/** The PRF salt one create or get sent, as its bytes. */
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
  created = [];
  asserted = [];
  Object.defineProperty(globalThis.navigator, 'credentials', {
    configurable: true,
    value: {
      create: (options: Record<string, unknown>) => {
        created.push(options);
        return Promise.resolve(aCredential(PRF));
      },
      get: (options: Record<string, unknown>) => {
        asserted.push(options);
        return Promise.resolve(aCredential(PRF));
      },
    },
  });
});

describe('the web gate', () => {
  it('seals the purpose key under the passkey PRF and opens it on a fresh assertion', async () => {
    await gate.store('vault', 'the-purpose-key');
    expect(holds('vault'), "the record is this purpose's own").toBe(true);
    expect(holds('sso')).toBe(false);
    const create = created[0]?.['publicKey'] as Record<string, unknown> | undefined;
    expect(create?.['authenticatorSelection']).toMatchObject({
      authenticatorAttachment: 'platform',
      userVerification: 'required',
      residentKey: 'required',
    });
    // **A first enrol asks for nothing first.** No passkey was ever minted
    // here, so a discoverable scan would only open an empty picker.
    expect(asserted, 'a first enrol creates without a discoverable scan').toHaveLength(0);
    expect(create?.['extensions']).toHaveProperty('prf');
    // **The page's own origin is the RP.** No `rp.id` means the browser scopes
    // the credential to the effective domain of the page, which is what the
    // web client wants; the socket server's address is not involved.
    expect(create?.['rp']).toEqual({ name: 'forge' });
    // **The salt is the purpose, pinned byte for byte**: create and get must
    // derive the same wrapping key, so a change on either side is a blob no
    // release can open.
    expect(saltOf(created[0]), 'the creation salt is the purpose').toEqual(pinned('vault'));

    const released = await gate.release('vault');

    expect(released).toEqual({ outcome: 'released', blob: 'the-purpose-key' });
    expect(asserted, 'one assertion asked for the gesture').toHaveLength(1);
    expect(saltOf(asserted[0]), 'the assertion uses the same salt').toEqual(pinned('vault'));
    expect(holds('vault'), 'a release leaves the record').toBe(true);
  });

  it('salts each purpose with its own name', async () => {
    await gate.store('vault', 'vault-key');
    await gate.store('sso', 'sso-key');

    const vault = saltOf(created[0]);
    const sso = saltOf(created[1]);
    expect(vault, 'the first purpose keeps its own salt').toEqual(pinned('vault'));
    expect(sso, 'a second consumer gets its own').toEqual(pinned('sso'));
    expect(vault).not.toEqual(sso);
    expect(holds('vault') && holds('sso')).toBe(true);

    const released = await gate.release('sso');

    expect(released).toEqual({ outcome: 'released', blob: 'sso-key' });
    expect(asserted, 'one assertion asked for the gesture').toHaveLength(1);
    expect(saltOf(asserted[0]), "the assertion carries this purpose's salt").toEqual(pinned('sso'));
    expect(holds('sso'), 'a release leaves the record').toBe(true);
  });

  it('refuses when the assertion carries a different PRF', async () => {
    await gate.store('vault', 'the-purpose-key');
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: () => Promise.resolve(aCredential(PRF)),
        get: (options: Record<string, unknown>) => {
          asserted.push(options);
          return Promise.resolve(aCredential(OTHER_PRF));
        },
      },
    });

    const released = await gate.release('vault');

    expect(released.outcome).toBe('refused');
  });

  /// **A dismissal is the platform's own answer, drawn as its own words.**
  it("passes a dismissed gesture through in the platform's words", async () => {
    await gate.store('vault', 'the-purpose-key');
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: { get: () => Promise.reject(aDismissal()) },
    });

    await expect(gate.release('vault')).rejects.toThrow('timed out or was not allowed');
    expect(holds('vault'), 'a dismissal keeps the record').toBe(true);
  });

  /// **A passkey the manager saved but the gate cannot use is reported as
  /// that**, not as "this browser has no PRF": the browser answered, the
  /// manager saved a credential, and the person has something to remove.
  /// **The marker a create set is cleared**: the passkey is proven unusable,
  /// so the next press creates instead of opening a discoverable picker with
  /// no candidates.
  it('names the passkey manager that saved a PRF-less passkey, and clears the marker', async () => {
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: () => Promise.resolve(aCredential(null)),
        get: () => Promise.resolve(aCredential(PRF)),
      },
    });

    const attempt = gate.store('vault', 'the-purpose-key');

    await expect(attempt).rejects.toThrow('a passkey was saved');
    await expect(attempt).rejects.toThrow('cannot unlock');
    await expect(attempt).rejects.toThrow('passkey manager');
    await expect(attempt).rejects.toThrow('password');
    expect(holds('vault'), 'nothing is recorded').toBe(false);
    expect(minted('vault'), 'the marker the create set is cleared').toBe(false);
  });

  /// **A marker from a build that marked before proving the credential is
  /// stale.** The discoverable scan answers nothing, and the create that
  /// follows proves unusable, so the marker goes: the next press creates
  /// rather than scanning an empty manager again.
  it('clears a stale marker when the create that follows it proves unusable', async () => {
    globalThis.localStorage.setItem('forge.biometric.web.minted.vault', '1');
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: () => Promise.resolve(aCredential(null)),
        get: noCredential,
      },
    });

    await expect(gate.store('vault', 'the-purpose-key')).rejects.toThrow('passkey manager');

    expect(minted('vault'), 'the stale marker goes with the unusable create').toBe(false);
    expect(holds('vault')).toBe(false);
  });

  /// **The discoverable scan answering null is not a dead end**: the press
  /// creates, and the record names the new credential.
  it('creates when the discoverable scan answers no credential', async () => {
    globalThis.localStorage.setItem('forge.biometric.web.minted.vault', '1');
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: (options: Record<string, unknown>) => {
          created.push(options);
          return Promise.resolve(aCredential(PRF));
        },
        get: (options: Record<string, unknown>) => {
          asserted.push(options);
          return noCredential();
        },
      },
    });

    await gate.store('vault', 'the-purpose-key');

    expect(asserted, 'the scan ran once').toHaveLength(1);
    expect(created, 'and the press still created').toHaveLength(1);
    expect(holds('vault')).toBe(true);
    expect(minted('vault')).toBe(true);
  });

  it('answers no enrolment before one is stored', async () => {
    expect(await gate.release('vault')).toEqual({ outcome: 'not_enrolled' });
    expect(asserted, 'no gesture without a record').toHaveLength(0);
  });

  /// **The line names what sealing needs.** A provider that answers without
  /// PRF saves a passkey that cannot unlock, so "no platform authenticator"
  /// alone is not the honest bound: the PRF extension is what seals.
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
  /// the press is not offered and the password is named.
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
  /// (or one that omits the extension) gets the press, and the attempt
  /// settles whether the authenticator answers PRF.
  it('offers the press when the browser cannot say whether it has PRF', async () => {
    vi.stubGlobal('PublicKeyCredential', {
      isUserVerifyingPlatformAuthenticatorAvailable: () => Promise.resolve(true),
    });

    expect(await gate.availability()).toEqual({ available: true, biometric: true });
  });

  /// **An absent key is not a false one.** A browser that omits `prf` from
  /// its capabilities may still answer it at creation.
  it('offers the press when the capabilities omit the PRF key', async () => {
    vi.stubGlobal('PublicKeyCredential', {
      isUserVerifyingPlatformAuthenticatorAvailable: () => Promise.resolve(true),
      getClientCapabilities: () => Promise.resolve({ 'extension:other': true }),
    });

    expect(await gate.availability()).toEqual({ available: true, biometric: true });
  });

  /// A capability read that throws is unknown, not unsupported: the enrol
  /// attempt is what settles it.
  it('offers the press when the capability check throws', async () => {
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

  it('drops the record on remove, leaving the purpose idempotent', async () => {
    await gate.store('vault', 'the-purpose-key');

    gate.remove('vault');

    expect(holds('vault')).toBe(false);
    expect(await gate.release('vault')).toEqual({ outcome: 'not_enrolled' });
    gate.remove('vault');
  });

  /// **A re-enrol replaces the key, not the passkey.** The press is the route
  /// back from a stale blob, and each press must not leave another passkey in
  /// the person's own passkey manager.
  it('reuses the passkey it already made, replacing its sealed key', async () => {
    await gate.store('vault', 'first-key');
    await gate.store('vault', 'second-key');

    expect(created, 'one passkey, not two').toHaveLength(1);
    expect(asserted.length, 'the second press asserted the existing passkey').toBe(1);
    expect(await gate.release('vault')).toEqual({ outcome: 'released', blob: 'second-key' });
  });

  /// **A dead record is resealed under the passkey already held**, not
  /// replaced by a second one: the PRF is deterministic, so one assertion is
  /// enough to make the record work again.
  it('reseals a record the passkey can no longer open under the same passkey', async () => {
    await gate.store('vault', 'first-key');
    const held = JSON.parse(
      globalThis.localStorage.getItem('forge.biometric.web.vault') ?? '{}',
    ) as Record<string, unknown>;
    globalThis.localStorage.setItem(
      'forge.biometric.web.vault',
      JSON.stringify({ ...held, wrapped: 'AAAA' }),
    );

    await gate.store('vault', 'second-key');

    expect(created, 'the passkey is the one already held').toHaveLength(1);
    expect(await gate.release('vault')).toEqual({ outcome: 'released', blob: 'second-key' });
  });

  /// **A lost record is not a lost passkey.** A browser that minted one here
  /// before is asked for it by discoverable assertion instead of minting a
  /// second; the record then names the credential the browser returned.
  it('reuses the passkey this browser already holds when the record is gone', async () => {
    await gate.store('vault', 'first-key');
    gate.remove('vault');
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: (options: Record<string, unknown>) => {
          created.push(options);
          return Promise.resolve(aCredential(PRF));
        },
        get: (options: Record<string, unknown>) => {
          asserted.push(options);
          return Promise.resolve(aCredential(PRF, new Uint8Array([9, 9, 9, 9])));
        },
      },
    });

    await gate.store('vault', 'second-key');

    expect(created, 'one passkey, not two').toHaveLength(1);
    expect(asserted, 'one discoverable assertion').toHaveLength(1);
    const get = asserted[0]?.['publicKey'] as Record<string, unknown> | undefined;
    expect(get?.['allowCredentials'], 'the passkey is discovered, not named').toBeUndefined();
    expect(saltOf(asserted[0]), 'the discovery salt is the purpose').toEqual(pinned('vault'));
    const held = JSON.parse(
      globalThis.localStorage.getItem('forge.biometric.web.vault') ?? '{}',
    ) as Record<string, unknown>;
    expect(held['credential'], 'the record names the credential the browser returned').toBe(
      btoa(String.fromCharCode(9, 9, 9, 9)),
    );
    expect(await gate.release('vault')).toEqual({ outcome: 'released', blob: 'second-key' });
  });

  /// **A discoverable passkey that cannot unlock is a refusal, not a
  /// replacement.** Creating over it would leave the person with another
  /// passkey they cannot use.
  it('refuses a discoverable passkey that cannot unlock, with no second create', async () => {
    await gate.store('vault', 'first-key');
    gate.remove('vault');
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: (options: Record<string, unknown>) => {
          created.push(options);
          return Promise.resolve(aCredential(PRF));
        },
        get: (options: Record<string, unknown>) => {
          asserted.push(options);
          return Promise.resolve(aCredential(null, new Uint8Array([9, 9, 9, 9])));
        },
      },
    });

    const attempt = gate.store('vault', 'second-key');

    await expect(attempt).rejects.toThrow('already holds a passkey');
    await expect(attempt).rejects.toThrow('passkey manager');
    await expect(attempt).rejects.toThrow('password');
    expect(created, 'no third credential').toHaveLength(1);
    expect(holds('vault')).toBe(false);
    expect(minted('vault'), 'the passkey is still there to find').toBe(true);
  });

  /// **A dismissed discoverable prompt is not a dead end.** The browser
  /// answered the scan with nothing - an empty manager sheet, a cancel, a
  /// stale marker - so the press falls through to create rather than leaving
  /// the person with no way to enrol.
  it('falls back to create when the discoverable prompt is dismissed', async () => {
    await gate.store('vault', 'first-key');
    gate.remove('vault');
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: (options: Record<string, unknown>) => {
          created.push(options);
          return Promise.resolve(aCredential(PRF));
        },
        get: () => Promise.reject(aDismissal()),
      },
    });

    await gate.store('vault', 'second-key');

    expect(created, 'the dismissal falls through to a create').toHaveLength(2);
    expect(holds('vault')).toBe(true);
    // The new record names the credential the create returned; an assertion
    // against it opens what was sealed.
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: () => Promise.resolve(aCredential(PRF)),
        get: () => Promise.resolve(aCredential(PRF)),
      },
    });
    expect(await gate.release('vault')).toEqual({ outcome: 'released', blob: 'second-key' });
  });

  /// **Chromium's page-focus refusal is drawn in plain words.** The raw
  /// sentence names a browser rule the person cannot act on; the page needs
  /// the action, and the create that was refused marked nothing.
  it('draws a page-focus refusal from the create in the card own words', async () => {
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: () => Promise.reject(aFocusRefusal()),
        get: () => Promise.resolve(aCredential(PRF)),
      },
    });

    const attempt = gate.store('vault', 'the-purpose-key');

    await expect(attempt).rejects.toThrow('click again with this page focused');
    // **The name is the seam the lifecycle reads**, so it is pinned here and
    // not only in the message.
    await expect(attempt).rejects.toMatchObject({ name: 'FocusRefused' });
    await expect(attempt).rejects.not.toThrow('The operation is not allowed');
    expect(holds('vault')).toBe(false);
    expect(minted('vault'), 'a refused create marked nothing').toBe(false);
  });

  /// **The follow-up assertion hits the same focus gate.** A created
  /// credential whose PRF is fetched by an assertion can lose focus too, and
  /// the plain words stand in for the browser's sentence there as well.
  it('draws a page-focus refusal from the follow-up assertion in the card own words', async () => {
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: () => Promise.resolve(anEnabledCredential()),
        get: () => Promise.reject(aFocusRefusal()),
      },
    });

    const attempt = gate.store('vault', 'the-purpose-key');

    await expect(attempt).rejects.toThrow('click again with this page focused');
    await expect(attempt).rejects.toMatchObject({ name: 'FocusRefused' });
    await expect(attempt).rejects.not.toThrow('The operation is not allowed');
    expect(holds('vault')).toBe(false);
    expect(minted('vault'), 'the created passkey is marked for the retry').toBe(true);
  });

  /// **A refused follow-up assertion leaves the marker in place.** The create
  /// reported the PRF enabled, so the passkey may work; only an answered
  /// assertion with no PRF, or a create reporting the PRF not enabled, may
  /// clear the marker.
  it('keeps the marker when the follow-up assertion is refused on focus', async () => {
    globalThis.localStorage.setItem('forge.biometric.web.minted.vault', '1');
    let asked = 0;
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: () => Promise.resolve(anEnabledCredential()),
        get: () => {
          asked += 1;
          return asked === 1 ? noCredential() : Promise.reject(aFocusRefusal());
        },
      },
    });

    const attempt = gate.store('vault', 'the-purpose-key');

    await expect(attempt).rejects.toThrow('click again with this page focused');
    await expect(attempt).rejects.toMatchObject({ name: 'FocusRefused' });
    expect(asked, 'the scan, then the follow-up assertion').toBe(2);
    expect(minted('vault'), 'the marker is as it was').toBe(true);
    expect(holds('vault')).toBe(false);
  });

  /// **A dismissed follow-up assertion proves nothing.** The create reported
  /// the PRF enabled, so the passkey may have been saved; the marker stays,
  /// the page asks for another press, and nothing claims the passkey cannot
  /// unlock.
  it('keeps the marker and asks for another press when the follow-up assertion is dismissed', async () => {
    globalThis.localStorage.setItem('forge.biometric.web.minted.vault', '1');
    let asked = 0;
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: () => Promise.resolve(anEnabledCredential()),
        get: () => {
          asked += 1;
          return asked === 1 ? noCredential() : Promise.reject(aDismissal());
        },
      },
    });

    const attempt = gate.store('vault', 'the-purpose-key');

    await expect(attempt).rejects.toThrow('may have been saved');
    await expect(attempt).rejects.toThrow('press enrol again');
    await expect(attempt).rejects.not.toThrow('remove it');
    expect(minted('vault'), 'the marker is as it was').toBe(true);
    expect(holds('vault')).toBe(false);
  });

  /// **The retry scans for the passkey the refused press created**, instead
  /// of minting a second one beside it: the create marked the purpose before
  /// the PRF was proven, and the discoverable answer names that credential.
  it('retries by discovering the passkey a refused create left behind', async () => {
    let asked = 0;
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: (options: Record<string, unknown>) => {
          created.push(options);
          return Promise.resolve(anEnabledCredential());
        },
        get: (options: Record<string, unknown>) => {
          asserted.push(options);
          asked += 1;
          return asked === 1 ? Promise.reject(aDismissal()) : Promise.resolve(aCredential(PRF));
        },
      },
    });

    await expect(gate.store('vault', 'first-key')).rejects.toThrow('press enrol again');
    await gate.store('vault', 'second-key');

    expect(created, 'one passkey, not two').toHaveLength(1);
    const retry = asserted[1]?.['publicKey'] as Record<string, unknown> | undefined;
    expect(retry?.['allowCredentials'], 'the retry discovers, it does not name').toBeUndefined();
    expect(await gate.release('vault')).toEqual({ outcome: 'released', blob: 'second-key' });
  });

  /// **A focus refusal is not a dead record.** The held passkey is intact;
  /// the press can be repeated, so the record and the marker stay.
  it('draws a page-focus refusal from the held record and keeps it', async () => {
    await gate.store('vault', 'first-key');
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: () => Promise.resolve(aCredential(PRF)),
        get: () => Promise.reject(aFocusRefusal()),
      },
    });

    const attempt = gate.store('vault', 'second-key');

    await expect(attempt).rejects.toThrow('click again with this page focused');
    await expect(attempt).rejects.toMatchObject({ name: 'FocusRefused' });
    await expect(attempt).rejects.not.toThrow('The operation is not allowed');
    expect(holds('vault'), 'the record survives a focus refusal').toBe(true);
    expect(minted('vault')).toBe(true);
  });

  /// **A focus refusal on the discoverable scan does not raise a second
  /// prompt.** The page is unfocused, so a create now would be refused the
  /// same way; the plain words go straight to the page.
  it('draws a page-focus refusal from the discoverable scan without creating', async () => {
    globalThis.localStorage.setItem('forge.biometric.web.minted.vault', '1');
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: (options: Record<string, unknown>) => {
          created.push(options);
          return Promise.resolve(aCredential(PRF));
        },
        get: () => Promise.reject(aFocusRefusal()),
      },
    });

    const attempt = gate.store('vault', 'the-purpose-key');

    await expect(attempt).rejects.toThrow('click again with this page focused');
    await expect(attempt).rejects.toMatchObject({ name: 'FocusRefused' });
    expect(created, 'no create while the page is unfocused').toHaveLength(0);
    expect(minted('vault'), 'the passkey may still be there to find').toBe(true);
  });

  /// **A corrupt record is not dropped on an untouched refusal.** The gate
  /// answers FocusRefused, which the lifecycle reports as `unchanged`
  /// ("touched neither the record nor the marker"), so the dead record waits
  /// for the discover/create outcome rather than being deleted up front.
  it('keeps a corrupt record when the discoverable scan is refused on focus', async () => {
    globalThis.localStorage.setItem(
      'forge.biometric.web.vault',
      JSON.stringify({ credential: 'not!base64!', wrapped: 'c2VhbGVk' }),
    );
    globalThis.localStorage.setItem('forge.biometric.web.minted.vault', '1');
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: (options: Record<string, unknown>) => {
          created.push(options);
          return Promise.resolve(aCredential(PRF));
        },
        get: () => Promise.reject(aFocusRefusal()),
      },
    });

    const attempt = gate.store('vault', 'the-purpose-key');

    await expect(attempt).rejects.toThrow('click again with this page focused');
    await expect(attempt).rejects.toMatchObject({ name: 'FocusRefused' });
    expect(created, 'no create while the page is unfocused').toHaveLength(0);
    expect(holds('vault'), 'the corrupt record is not dropped on an untouched refusal').toBe(true);
    expect(minted('vault')).toBe(true);
  });

  /// **A corrupt record is dropped on a non-focus failure.** Once the
  /// discover/create outcome answers anything other than a focus refusal, the
  /// dead record goes so the next press can start clean.
  it('drops a corrupt record when the ceremony fails without focus', async () => {
    globalThis.localStorage.setItem(
      'forge.biometric.web.vault',
      JSON.stringify({ credential: 'not!base64!', wrapped: 'c2VhbGVk' }),
    );
    globalThis.localStorage.setItem('forge.biometric.web.minted.vault', '1');
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: () => Promise.reject(aDismissal()),
        get: () => noCredential(),
      },
    });

    const attempt = gate.store('vault', 'the-purpose-key');

    await expect(attempt).rejects.toThrow('timed out or was not allowed');
    expect(holds('vault'), 'the corrupt record is dropped on a non-focus failure').toBe(false);
    expect(minted('vault'), 'the marker stays so the passkey can be found again').toBe(true);
  });

  /// **The unlock gesture hits the same focus gate**, and a focus refusal is
  /// not a dead record: the words name the action and the record stays.
  it('draws a page-focus refusal on release in the card own words', async () => {
    await gate.store('vault', 'the-purpose-key');
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: () => Promise.resolve(aCredential(PRF)),
        get: () => Promise.reject(aFocusRefusal()),
      },
    });

    const released = await gate.release('vault');

    expect(released.outcome).toBe('refused');
    expect(released.outcome === 'refused' ? released.reason : '').toContain(
      'click again with this page focused',
    );
    expect(holds('vault'), 'a focus refusal leaves the record').toBe(true);
  });

  /// **A held passkey that cannot unlock is reported, not replaced.** The
  /// record goes, but no second credential is minted: the person has to
  /// remove the passkey the manager holds.
  it('refuses a held passkey that cannot unlock instead of minting another', async () => {
    await gate.store('vault', 'first-key');
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: (options: Record<string, unknown>) => {
          created.push(options);
          return Promise.resolve(aCredential(PRF));
        },
        get: (options: Record<string, unknown>) => {
          asserted.push(options);
          return Promise.resolve(aCredential(null));
        },
      },
    });

    const attempt = gate.store('vault', 'second-key');

    await expect(attempt).rejects.toThrow('already holds a passkey');
    expect(created, 'no second credential').toHaveLength(1);
    expect(holds('vault'), 'the dead record goes').toBe(false);
  });

  /// **A cancelled gesture on a held record is the gate's refusal**, not the
  /// browser's own error, and it mints nothing.
  it('names a dismissed held-record gesture without creating', async () => {
    await gate.store('vault', 'first-key');
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: (options: Record<string, unknown>) => {
          created.push(options);
          return Promise.resolve(aCredential(PRF));
        },
        get: () => Promise.reject(aDismissal()),
      },
    });

    const attempt = gate.store('vault', 'second-key');

    await expect(attempt).rejects.toThrow('did not answer');
    await expect(attempt).rejects.not.toThrow('timed out');
    expect(created, 'a cancel creates nothing').toHaveLength(1);
    expect(holds('vault'), 'a cancel keeps the record').toBe(true);
    expect(minted('vault')).toBe(true);
  });

  /// **Some authenticators report PRF enabled and withhold the output at
  /// creation.** One assertion fetches it; without that step a working
  /// authenticator would read as PRF-less.
  it('asks for the PRF once when creation withholds the output', async () => {
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: (options: Record<string, unknown>) => {
          created.push(options);
          return Promise.resolve(anEnabledCredential());
        },
        get: (options: Record<string, unknown>) => {
          asserted.push(options);
          return Promise.resolve(aCredential(PRF));
        },
      },
    });

    await gate.store('vault', 'the-purpose-key');

    expect(created).toHaveLength(1);
    expect(asserted, 'one assertion fetched the output').toHaveLength(1);
    expect(await gate.release('vault')).toEqual({ outcome: 'released', blob: 'the-purpose-key' });
  });

  /// A disabled PRF is answered, not retried: there is nothing a second
  /// assertion could return.
  it('does not assert when creation reports the PRF disabled', async () => {
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: () => Promise.resolve(aDisabledCredential()),
        get: (options: Record<string, unknown>) => {
          asserted.push(options);
          return Promise.resolve(aCredential(PRF));
        },
      },
    });

    await expect(gate.store('vault', 'the-purpose-key')).rejects.toThrow('passkey manager');

    expect(asserted).toHaveLength(0);
    expect(holds('vault')).toBe(false);
    expect(minted('vault'), 'the marker the create set is cleared').toBe(false);
  });

  /// A record the asserted PRF cannot open is dropped, so the next unlock
  /// goes straight to the password instead of raising a gesture that cannot
  /// succeed.
  it('drops a record the asserted PRF cannot open', async () => {
    await gate.store('vault', 'the-purpose-key');
    Object.defineProperty(globalThis.navigator, 'credentials', {
      configurable: true,
      value: {
        create: () => Promise.resolve(aCredential(PRF)),
        get: (options: Record<string, unknown>) => {
          asserted.push(options);
          return Promise.resolve(aCredential(OTHER_PRF));
        },
      },
    });

    const released = await gate.release('vault');

    expect(released.outcome).toBe('refused');
    expect(holds('vault'), 'the dead record goes').toBe(false);
  });
});
