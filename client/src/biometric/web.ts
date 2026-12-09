/**
 * The browser gate: a WebAuthn platform credential with the PRF extension,
 * whose PRF output unwraps the purpose's key on a release.
 *
 * **There is no bare-biometric web API.** The passkey is the credential and
 * Touch ID or the phone's sensor is the gesture the browser asks for. The PRF
 * output is deterministic per credential and salt, so it derives the same
 * wrapping key on every assertion; the wrapped purpose key lives in
 * localStorage and is useless without a fresh gesture. A passkey that cannot
 * unlock - a manager answered without PRF - is named as that, with the route
 * to remove it and the password as the other way in.
 *
 * The record is per purpose, exactly as the desktop items are: a second
 * consumer wraps its own key under its own salt, and nothing here learns what
 * a purpose means. The write that produced a record went with the vault enrol
 * path (2026-12-09); what stays is releasing a record an earlier client
 * sealed, and dropping it.
 */

import type { Availability, Release } from './index';
import { fresh, fromBase64, openText, randomBytes } from './seal';

/** The localStorage prefix a purpose's record lives under. */
const RECORD_PREFIX = 'forge.biometric.web.';

/**
 * Chromium's refusal when the page lost focus as the ceremony opened, in the
 * card's own words.
 *
 * **The browser's sentence names a rule the person cannot act on.** Its
 * `NotAllowedError` reads "The operation is not allowed at this time because
 * the page does not have focus"; the press can simply be repeated with the
 * page focused, so the card says that instead.
 */
const FOCUS_REFUSAL =
  'the page was not focused when the passkey prompt opened; click again with this page focused';

/** What one purpose's local record holds. */
interface WebRecord {
  /** The credential's raw id, base64. */
  credential: string;
  /** The purpose key, sealed under the PRF output. */
  wrapped: string;
}

/** Whether this browser can answer at all, and with what gesture. */
export async function availability(): Promise<Availability> {
  // **The secure context is checked first.** An insecure page has no WebAuthn
  // at all, and reporting that as "this browser has no WebAuthn" sends a
  // reader looking at the wrong thing.
  if ((globalThis as { isSecureContext?: boolean }).isSecureContext === false) {
    return {
      available: false,
      biometric: false,
      reason:
        'this page is not a secure origin (https or localhost), so the browser offers no passkey; use the password',
    };
  }
  const platform = globalThis.PublicKeyCredential;
  if (platform === undefined) {
    return {
      available: false,
      biometric: false,
      reason: 'this browser has no WebAuthn, so there is no gesture to offer; use the password',
    };
  }
  if (globalThis.crypto?.subtle === undefined) {
    return {
      available: false,
      biometric: false,
      reason:
        'this browser has no WebCrypto, so a passkey could not seal anything; use the password',
    };
  }
  try {
    const usable = await platform.isUserVerifyingPlatformAuthenticatorAvailable();
    if (!usable) {
      return {
        available: false,
        biometric: false,
        reason:
          'this browser has no platform authenticator that can seal a passkey; sealing needs the PRF extension, so use the password',
      };
    }
  } catch {
    return {
      available: false,
      biometric: false,
      reason:
        'the browser could not check for a platform authenticator that can seal a passkey; sealing needs the PRF extension, so use the password',
    };
  }
  if ((await prfSupport(platform)) === 'unsupported') {
    return {
      available: false,
      biometric: false,
      reason:
        'this browser reports no passkey PRF, so no passkey provider here can seal the unlock; use the password',
    };
  }
  return { available: true, biometric: true };
}

/** What the browser says about the PRF extension, before any credential exists. */
type PrfSupport = 'supported' | 'unsupported' | 'unknown';

/**
 * What the browser reports for `extension:prf`.
 *
 * **An absent answer is `unknown`, not `unsupported`.** A browser with no
 * capability API, or one that omits the key, may still answer PRF at
 * creation; the enrol attempt is what settles it, and refusing the press on
 * absence would close a path that works.
 */
async function prfSupport(platform: typeof globalThis.PublicKeyCredential): Promise<PrfSupport> {
  const read = (
    platform as unknown as {
      getClientCapabilities?: () => Promise<Record<string, boolean>>;
    }
  ).getClientCapabilities;
  if (read === undefined) return 'unknown';
  try {
    const capabilities = await read.call(platform);
    const supported = capabilities['extension:prf'];
    if (supported === true) return 'supported';
    if (supported === false) return 'unsupported';
    return 'unknown';
  } catch {
    return 'unknown';
  }
}

/**
 * Chromium's focus refusal, recognised by the sentence it carries.
 *
 * **The message is the signal, not the error name.** A `NotAllowedError` is
 * also what a dismissed prompt raises, so the name cannot tell the two apart;
 * the message says the page lost focus, which is the one refusal that must
 * not cost a record or mark a passkey as unusable.
 */
function isFocusSentence(why: unknown): boolean {
  let message = '';
  if (typeof why === 'string') {
    message = why;
  } else if (why !== null && typeof why === 'object') {
    const held = (why as { message?: unknown }).message;
    if (typeof held === 'string') message = held;
  }
  return /focus/i.test(message);
}

/** Ask the passkey for the gesture and unwrap the purpose key. */
export async function release(purpose: string): Promise<Release> {
  const record = readRecord(purpose);
  if (record === null) return { outcome: 'not_enrolled' };
  const credential = fromBase64(record.credential);
  if (credential === null) return { outcome: 'not_enrolled' };
  let prf: Uint8Array<ArrayBuffer> | null;
  try {
    prf = await assertPasskey(purpose, credential);
  } catch (why) {
    // **A focus refusal is not a dead record.** The passkey is intact and
    // the next press can open it, so the card says what to do and the record
    // stays. Everything else is the platform's answer, drawn as its own.
    if (!isFocusSentence(why)) throw why;
    return { outcome: 'refused', reason: FOCUS_REFUSAL };
  }
  if (prf === null) {
    return {
      outcome: 'refused',
      reason: 'the passkey released no key; use the password',
    };
  }
  const key = await openText(record.wrapped, prf);
  if (key === null) {
    // **A record this passkey cannot open is dead.** The PRF is deterministic,
    // so the next attempt would fail the same way; dropping the record sends
    // the next unlock straight to the password instead of another gesture.
    remove(purpose);
    return {
      outcome: 'refused',
      reason: 'the stored unlock could not be opened with this passkey; use the password',
    };
  }
  return { outcome: 'released', blob: key };
}

/**
 * Drop the purpose's local record. **The platform credential itself stays**:
 * a browser cannot delete a passkey from the page, and a record nothing points
 * at is inert.
 */
export function remove(purpose: string): void {
  try {
    globalThis.localStorage.removeItem(RECORD_PREFIX + purpose);
  } catch {
    // Storage that refuses the delete leaves the record; nothing reads it
    // without a record that opens, so there is nothing else this can do.
  }
}

async function assertPasskey(
  purpose: string,
  credential: Uint8Array<ArrayBuffer>,
): Promise<Uint8Array<ArrayBuffer> | null> {
  const challenge = randomBytes(32);
  if (challenge === null) return null;
  const options = {
    publicKey: {
      challenge,
      allowCredentials: [{ type: 'public-key', id: credential }],
      userVerification: 'required',
      timeout: 60_000,
      extensions: { prf: { eval: { first: prfSalt(purpose) } } },
    },
  } as unknown as CredentialRequestOptions;
  const asserted = (await globalThis.navigator.credentials.get(
    options,
  )) as PublicKeyCredential | null;
  return asserted === null ? null : prfOutput(asserted);
}

/** The PRF output a created or asserted credential carries, when it carries one. */
function prfOutput(credential: PublicKeyCredential): Uint8Array<ArrayBuffer> | null {
  const results = credential.getClientExtensionResults() as {
    prf?: { results?: { first?: ArrayBuffer | null } };
  };
  const first = results.prf?.results?.first;
  if (first === undefined || first === null) return null;
  const bytes = fresh(first.byteLength);
  bytes.set(new Uint8Array(first));
  return bytes;
}

/** The same salt on every call: the passkey derives one key per purpose. */
function prfSalt(purpose: string): Uint8Array<ArrayBuffer> {
  const text = new TextEncoder().encode(`forge.biometric.prf.${purpose}`);
  const salt = fresh(text.length);
  salt.set(text);
  return salt;
}

function recordName(purpose: string): string {
  return RECORD_PREFIX + purpose;
}

function readRecord(purpose: string): WebRecord | null {
  try {
    const raw = globalThis.localStorage.getItem(recordName(purpose));
    if (raw === null) return null;
    const held = JSON.parse(raw) as Record<string, unknown>;
    const credential = held['credential'];
    const wrapped = held['wrapped'];
    if (typeof credential !== 'string' || credential === '') return null;
    if (typeof wrapped !== 'string' || wrapped === '') return null;
    return { credential, wrapped };
  } catch {
    return null;
  }
}
