/**
 * The platform authenticator, as the page uses it: a purpose's wrapped key
 * stored, released or dropped, and whether this device can answer.
 *
 * **The gate is one door with a purpose key**, which is what makes a second
 * consumer a new purpose and its own blob shape rather than a new ceremony.
 * On the desktop and the phone the Platform seam's shell answers; in a
 * browser `web.ts` answers behind those same members, its passkey record
 * taking the place of the OS item.
 */

import { platform } from '../platform';

export { reasonOf } from './reason';

/** Whether this device can answer, and with which gesture. */
export interface Availability {
  available: boolean;
  /** True for a biometric gesture, false when the fallback is the device
   *  password (user presence). */
  biometric: boolean;
  /** Why it cannot answer, when it cannot. The card quotes it. */
  reason?: string;
}

/** What one release ended as. */
export type Release =
  | { outcome: 'released'; blob: string }
  | { outcome: 'refused'; reason: string }
  | { outcome: 'not_enrolled' };

/** Whether this device can release a purpose's blob at all. */
export function availability(): Promise<Availability> {
  return platform().biometricAvailability();
}

/** Store `purpose`'s wrapped blob, replacing any blob already there. */
export function store(purpose: string, blob: string): Promise<void> {
  return platform().biometricStore(purpose, blob);
}

/** Release `purpose`'s blob, asking the platform authenticator first. */
export function release(purpose: string): Promise<Release> {
  return platform().biometricRelease(purpose);
}

/** Drop `purpose`'s blob. */
export function remove(purpose: string): Promise<void> {
  return platform().biometricRemove(purpose);
}

/**
 * Whether a gate refusal is the browser's page-focus sentence.
 *
 * **A focus refusal is a no-op on this device's state.** Nothing was proven
 * unusable and no record was replaced, so the record and the marker stay and
 * the retry is one click. The web gate names its error for this check; the
 * shell gates never raise it.
 */
export function isFocusRefusal(why: unknown): boolean {
  return why instanceof Error && why.name === 'FocusRefused';
}
