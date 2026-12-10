/**
 * The vault's enrolment lifecycle: release the material this device sealed
 * through the gate on a later start, and rewrite the sealed bytes when the
 * core rotates the refresh token.
 *
 * **The enrol and direct-unlock doors went with the settings page's
 * removal.** A future settings/enrol surface rebuilds them; what stays here
 * is the lifecycle a client that already holds a sealed row runs, plus the
 * claim that keeps its rotation current.
 *
 * **The gate holds the wrapping key; the core holds the sealed material.**
 * This module is the only place that knows how the two fit together, and the
 * only vault code that touches the gate at all - a second consumer writes its
 * own file with its own material and its own purpose.
 */

import type { Connection } from '../socket';
import { release, remove } from './index';

/** The connection half the commands need: one dispatch doorway, and the
 *  claim that makes a rotation reach this connection. */
export type VaultConnection = Pick<Connection, 'dispatch' | 'claimVaultEnrolment'>;
/** The connection half the rotation watcher needs: every inbound frame, the
 *  commands a rotation's rewrite sends, and the claim that makes a rotation
 *  reach this connection at all. */
export type VaultWatch = Pick<Connection, 'onMessage' | 'dispatch' | 'claimVaultEnrolment'>;
import { VAULT_PURPOSE, openVaultMaterial, sealVaultMaterial, type VaultMaterial } from './vault';

/**
 * Where this client keeps the id it minted for this device.
 *
 * **One id names a device, not a purpose.** A second purpose on one device is
 * the same device, so the id lives under a key of its own rather than one per
 * purpose; every release and every row's revoke name it.
 */
const DEVICE_STORAGE = 'forge.biometric.device';

/**
 * The purpose-scoped key shipped before this cut. A client enrolled under it
 * adopts its id rather than reading "no row" and enrolling a second one.
 */
const LEGACY_DEVICE_STORAGE = 'forge.biometric.enrolment.vault';

/** The material and wrapping key this app run last held. */
interface Held {
  material: VaultMaterial;
  key: string;
}

let held: Held | null = null;

/**
 * The token a rotation handed this connection while it held no material.
 *
 * **A restarted client holds nothing until its next release**, so a rotation
 * that arrives first is kept here and sealed into the blob that release
 * opens. It survives a lock - the token is still the session's current one -
 * and is dropped when the core reports this device's row gone, when a revoke
 * removes this client's own row, or when a release finds the core holds
 * nothing for it.
 */
let pendingRotation: string | null = null;

/** Drop a kept rotation: a revocation this client learns of. */
export function forgetVaultRotation(): void {
  pendingRotation = null;
}

/** Claim this connection for the enrolment this client holds, if it has one. */
function claimEnrolment(connection: Pick<Connection, 'claimVaultEnrolment'>): void {
  const enrolment = enrolmentIdIfMinted();
  if (enrolment !== null) connection.claimVaultEnrolment(enrolment, VAULT_PURPOSE);
}

/** What a later start's release ended as, as the unlock card draws it. */
export type VaultRelease =
  | { outcome: 'released'; material: VaultMaterial }
  | { outcome: 'refused'; reason: string }
  | { outcome: 'not_enrolled' };

/** Forget the material this run held: the vault locked, or the device's row
 *  is gone. */
export function forgetVaultMaterial(): void {
  held = null;
}

/**
 * Forget the id this client minted.
 *
 * **The gate is the authority on whether this device holds an item**, and the
 * card draws its gesture from this id: one that names an item the gate no
 * longer has would keep offering a gesture that silently falls to the
 * password.
 */
function forgetEnrolmentId(): void {
  try {
    globalThis.localStorage.removeItem(DEVICE_STORAGE);
    globalThis.localStorage.removeItem(LEGACY_DEVICE_STORAGE);
  } catch {
    // Storage that refuses the delete leaves the id; the next release's
    // not_enrolled tries again, so there is nothing else this can do.
  }
}

/**
 * Drop the gate's record without letting a failed drop outlive the answer.
 *
 * **Every release that proves the row gone ends here**, so "nothing is
 * stored" is true whether the core answered no row or the socket threw while
 * it was in flight: a record with no row is an orphan the next release would
 * spend a gesture on.
 */
function dropRecord(): Promise<void> {
  return remove(VAULT_PURPOSE).catch(() => {});
}

/**
 * Release the vault's material: the gate for the wrapping key, the core for
 * the sealed bytes, and this module for the join. Every ending is the card's
 * to draw.
 */
export async function releaseVaultMaterial(connection: VaultConnection): Promise<VaultRelease> {
  // **No id is no row, and a release never mints one.** A device that has
  // never enrolled has nothing for a gesture to open, so the prompt is not
  // raised and the card draws the password instead.
  const enrolment = enrolmentIdIfMinted();
  if (enrolment === null) return { outcome: 'not_enrolled' };
  // **The row before the gesture.** A device revoked elsewhere holds nothing,
  // so a passkey prompt would be spent on a call that cannot land; the core's
  // answer is read first and a missing row is answered without one.
  const sealed = await sealedFrom(connection, enrolment);
  if (sealed === null) {
    // **The core holds nothing for this device.** The item is a registration
    // the person already revoked, so it goes too rather than leaving a
    // gesture that can never succeed, and so does the material this run held -
    // a later rotation must not rewrite a row the person deleted.
    await dropRecord();
    forgetVaultMaterial();
    forgetVaultRotation();
    forgetEnrolmentId();
    return { outcome: 'not_enrolled' };
  }
  const released = await release(VAULT_PURPOSE);
  if (released.outcome === 'not_enrolled') {
    // **The gate is the authority on this device.** The core may still hold a
    // row, but nothing can release without the gate's item, and the id names
    // that item: kept, every new ask card would draw a gesture that silently
    // falls to the password, and a client would keep claiming this client is
    // enrolled. The row stays in the core's list: no shipped path revokes an
    // enrolment since the enrol door went (2026-12-09).
    await dropRecord();
    forgetVaultMaterial();
    forgetVaultRotation();
    forgetEnrolmentId();
    return released;
  }
  if (released.outcome !== 'released') return released;
  const material = await openVaultMaterial(sealed, released.blob);
  if (material === null) {
    return {
      outcome: 'refused',
      reason: 'the stored unlock could not be opened on this device; use the password',
    };
  }
  // **A rotation kept while this client held nothing is sealed in now**: the
  // release is the first moment there is a key to seal with, and the blob it
  // opened may hold the token the rotation spent.
  if (pendingRotation !== null) {
    const resealed = { ...material, refresh_token: pendingRotation };
    let written = false;
    try {
      const next = await sealVaultMaterial(resealed, released.blob);
      if (next !== null) written = await writeRewrite(connection, next);
    } catch {
      written = false;
    }
    if (written) {
      pendingRotation = null;
      held = { material: resealed, key: released.blob };
      claimEnrolment(connection);
      return { outcome: 'released', material: resealed };
    }
    // The blob could not be brought current; lock rather than let the next
    // start discover it.
    await connection.dispatch('vault_lock');
    held = { material, key: released.blob };
    return { outcome: 'released', material };
  }
  held = { material, key: released.blob };
  // **The session is open now**, so the claim is the moment the connection
  // learns the current token.
  claimEnrolment(connection);
  return { outcome: 'released', material };
}

/**
 * Keep the sealed bytes current while the session is open: rewrite them when
 * the core rotates the refresh token, and lock the vault when the rewrite
 * cannot land - decision 15's own sentence.
 *
 * **A lock drops the material this run held**, so nothing outlives the
 * session it was unlocked for. **A client holding no material cannot
 * rewrite**: it registered the sealed bytes in another run, so this one lets
 * the blob go stale and the next start falls back to the password. That is
 * the decision's other ending, not a silent success.
 */
export function watchVaultEnrolment(connection: VaultWatch): () => void {
  // **A connection that holds an enrolment says so once per connection.**
  // Each reconnect states it again - the web transport remembers it and the
  // page re-states it under the shell - and the core hands a claimed
  // connection the session's current token when the claim lands. A client
  // holding this run's material reseals from it at once; one that restarted
  // without material keeps the token for its next release, which seals the
  // blob it opens. A client that never releases falls back
  // to the password once.
  claimEnrolment(connection);
  return connection.onMessage((message) => {
    if (message.kind !== 'update') return;
    const update = message.update;
    if (typeof update === 'string') return;
    const rotated = update['vault_rotated'];
    if (rotated !== null && typeof rotated === 'object') {
      const token = (rotated as { refresh_token?: unknown }).refresh_token;
      if (typeof token === 'string' && token !== '') {
        void rewrite(connection, token);
      }
      return;
    }
    const changed = update['biometric_enrolments_changed'];
    if (changed !== null && typeof changed === 'object') {
      // **A row this device no longer owns is a revocation.** Dropping the
      // material here is what stops the next rotation from rewriting the row
      // the person just deleted; the rewrite itself is update-only, so a
      // disconnected device still cannot re-create one.
      if (!stillEnrolled((changed as { enrolments?: unknown }).enrolments)) {
        forgetVaultMaterial();
        forgetVaultRotation();
      }
      return;
    }
    const lockChanged = update['vault_lock_changed'];
    if (lockChanged !== null && typeof lockChanged === 'object') {
      if ((lockChanged as { locked?: unknown }).locked === true) {
        forgetVaultMaterial();
      } else {
        // **An unlock is when a locked start's claim finally has a token to
        // hand out.** A rotation that fires after it must reach this
        // connection, and a claim made while locked already marked it; the
        // re-claim is the belt to that brace.
        claimEnrolment(connection);
      }
      return;
    }
  });
}

/** Whether the announced list still carries this device's enrolment id. */
function stillEnrolled(enrolments: unknown): boolean {
  const mine = enrolmentIdIfMinted();
  if (mine === null || !Array.isArray(enrolments)) return false;
  return enrolments.some(
    (entry) =>
      entry !== null && typeof entry === 'object' && (entry as { id?: unknown }).id === mine,
  );
}

/** The sealed bytes the core stores for this device, or null. */
async function sealedFrom(connection: VaultConnection, enrolment: string): Promise<string | null> {
  const answer = await connection.dispatch({
    biometric_release: { enrolment, purpose: VAULT_PURPOSE },
  });
  if (answer === null || typeof answer !== 'object') return null;
  const blob = (answer as { blob?: unknown }).blob;
  return typeof blob === 'string' && blob !== '' ? blob : null;
}

async function rewrite(connection: VaultConnection, refreshToken: string): Promise<void> {
  const current = held;
  if (current === null) {
    // **A restarted client holds nothing yet.** The token is kept for the
    // next release, which seals the blob it opens.
    pendingRotation = refreshToken;
    return;
  }
  const material = { ...current.material, refresh_token: refreshToken };
  let written = false;
  try {
    const sealed = await sealVaultMaterial(material, current.key);
    if (sealed !== null) written = await writeRewrite(connection, sealed);
  } catch {
    written = false;
  }
  if (written) {
    held = { material, key: current.key };
    return;
  }
  // A rewrite that could not land leaves the blob stale; the session locks
  // rather than let the next start discover it (decision 15).
  await connection.dispatch('vault_lock');
}

/**
 * Replace the sealed bytes of an enrolment the core already holds.
 *
 * **This cannot create**: the server answers `false` when the id or the
 * purpose is gone, which is exactly the revoked device's case, and the caller
 * locks instead of re-registering.
 */
async function writeRewrite(connection: VaultConnection, blob: string): Promise<boolean> {
  const enrolment = enrolmentIdIfMinted();
  if (enrolment === null) return false;
  const answer = await connection.dispatch({
    biometric_rewrite: { enrolment, purpose: VAULT_PURPOSE, blob },
  });
  return answer === true;
}

/**
 * The id this client already holds, or null - **a read, not a mint**. A
 * comparison against the server's list must not create an id as a side
 * effect, and since the enrol door went no shipped path mints one at all;
 * the id is only ever adopted from what an earlier client stored.
 *
 * **An id under the pre-rename key is adopted**, not read as absent: a client
 * enrolled before the device-scoped key would otherwise see "the server has
 * no row" and enrol a second one. Adoption moves the same UUID to the new key
 * and drops the old one.
 */
export function enrolmentIdIfMinted(): string | null {
  try {
    const stored = globalThis.localStorage.getItem(DEVICE_STORAGE);
    if (stored !== null && stored !== '') return stored;
    const legacy = globalThis.localStorage.getItem(LEGACY_DEVICE_STORAGE);
    if (legacy === null || legacy === '') return null;
    globalThis.localStorage.setItem(DEVICE_STORAGE, legacy);
    globalThis.localStorage.removeItem(LEGACY_DEVICE_STORAGE);
    return legacy;
  } catch {
    return null;
  }
}
