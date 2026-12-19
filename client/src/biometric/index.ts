/**
 * The platform authenticator, as the page uses it: a purpose's wrapped key
 * released or dropped, and whether this device can answer.
 *
 * **The gate is one door with a purpose key**, which is what makes a second
 * consumer a new purpose and its own blob shape rather than a new ceremony.
 * On the desktop and the phone the shell's gate answers through `invoke`; in
 * a browser `web.ts` answers behind these same functions, its passkey record
 * taking the place of the OS item. The write went with the vault enrol path
 * (2026-12-09); a future enrol door brings it back with that path.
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

/** Release `purpose`'s blob, asking the platform authenticator first. */
export function release(purpose: string): Promise<Release> {
  return platform().biometricRelease(purpose);
}

/** Drop `purpose`'s blob. */
export function remove(purpose: string): Promise<void> {
  return platform().biometricRemove(purpose);
}
