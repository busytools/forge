/**
 * The vault's enrolment lifecycle: enrol this device when the person asks,
 * release that material through the gate on a later start, and rewrite the
 * sealed bytes when the core rotates the refresh token.
 *
 * **Enrolment is never automatic.** A `vault_lock_changed` frame is slot-less
 * and reaches every connected client, so enrolling on it made every connected
 * client a permanent device and let a revoked phone re-register itself on the
 * next unlock. It needs the session unlocked - which is the password - so a
 * revocation sticks until a person enrols that device again. **The vault
 * page's enrol control is the person's own press**, taken while the vault is
 * open; nothing here enrols on a frame.
 *
 * **The gate holds the wrapping key; the core holds the sealed material.**
 * This module is the only place that knows how the two fit together, and the
 * only vault code that touches the gate at all - a second consumer writes its
 * own file with its own material and its own purpose.
 */

import { platform } from '../platform';
import type { Connection } from '../socket';
import { isFocusRefusal, reasonOf, release, remove, store } from './index';
import {
  VAULT_PURPOSE,
  newWrappingKey,
  openVaultMaterial,
  sealVaultMaterial,
  type VaultMaterial,
} from './vault';

/** The connection half the commands need: one dispatch doorway, and the
 *  claim that makes a rotation reach this connection. */
export type VaultConnection = Pick<Connection, 'dispatch' | 'claimVaultEnrolment'>;
/** The connection half the rotation watcher needs: every inbound frame, the
 *  commands a rotation's rewrite sends, and the claim that makes a rotation
 *  reach this connection at all. */
export type VaultWatch = Pick<Connection, 'onMessage' | 'dispatch' | 'claimVaultEnrolment'>;

/**
 * Where this client keeps the id it minted for this device.
 *
 * **One id names a device, not a purpose.** A second purpose on one device is
 * the same device, so the id lives under a key of its own rather than one per
 * purpose; every release and every row's revoke name it.
 */
const DEVICE_STORAGE = 'forge.biometric.device';

/**
 * The purpose-scoped key shipped before the device-scoped key (removed in
 * v1.2.42 and restored here). A client enrolled under it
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

/** What one enrol attempt ended as, as a client draws it. */
export type VaultEnrolment =
  | { outcome: 'enrolled' }
  /** **The core answered no material.** That is a locked session or an
   *  unlocked one with no refresh token to seal; the card says which it
   *  finds from the live lock state, never a lock it cannot prove. */
  | { outcome: 'no_material' }
  | { outcome: 'unavailable'; reason: string }
  /** **The gate refused and touched neither the record nor the marker.** Both
   *  are unchanged (a credential the press created may exist), so the page
   *  keeps an enrolled client's own state rather than drawing an enrolment
   *  failure. The web gate is the only one that answers this today. */
  | { outcome: 'unchanged'; reason: string }
  | { outcome: 'failed'; reason: string };

/** What a direct vault unlock ended as. */
export type VaultUnlock = { outcome: 'unlocked' } | { outcome: 'refused'; reason: string };

/**
 * Unlock the shared vault directly: the master password with the optional
 * 2FA code, or the material the gate released.
 *
 * **The command's wire literal lives here**, with the enrolment's other
 * hand-written commands, so a rename and the server's decoder move together
 * in review. A failure is returned to the caller, never thrown. The vault
 * page's unlock form calls this.
 */
export async function unlockVault(
  connection: VaultConnection,
  credential: { password: string; two_factor: string } | { released: VaultMaterial },
): Promise<VaultUnlock> {
  const command =
    'released' in credential
      ? { vault_unlock: { released: credential.released } }
      : {
          vault_unlock: {
            password: credential.password,
            ...(credential.two_factor === '' ? {} : { two_factor: credential.two_factor }),
          },
        };
  try {
    return unlockAnswer(await connection.dispatch(command));
  } catch (why) {
    return { outcome: 'refused', reason: reasonOf(why) };
  }
}

function unlockAnswer(answer: unknown): VaultUnlock {
  if (answer === null || typeof answer !== 'object') {
    return { outcome: 'refused', reason: 'the unlock answer did not read' };
  }
  const held = answer as Record<string, unknown>;
  if (held['outcome'] === 'unlocked') return { outcome: 'unlocked' };
  const reason = held['reason'];
  return {
    outcome: 'refused',
    reason: typeof reason === 'string' && reason !== '' ? reason : 'the vault refused the unlock',
  };
}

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
 * Drop the gate's record and the id that names it, without letting a failed
 * drop outlive the answer.
 *
 * **Every failed enrol and every release that proves the row gone ends here**,
 * so "nothing is stored" is true whether the core refused the write, the
 * socket threw while it was in flight, or the row was already gone: a record
 * with no row is an orphan the next release would spend a gesture on, and an
 * id naming a record the gate no longer holds keeps the card offering a
 * gesture that silently falls to the password.
 */
function dropRecord(): Promise<void> {
  forgetEnrolmentId();
  return remove(VAULT_PURPOSE).catch(() => {});
}

/**
 * Forget this device's minted id and local gate record.
 *
 * Used by the vault page when this client's own vault purpose is revoked:
 * forgets the minted id and the local gate record so the card stops drawing
 * an enrolled state for a row the person just deleted.
 */
export async function forgetVaultDevice(): Promise<void> {
  await dropRecord();
}

/**
 * Enrol this device, from the material the core hands out while its session
 * is unlocked. The vault page's enrol control calls it: the person's own
 * action, taken while the vault is open.
 *
 * A locked session answers no material and nothing is enrolled; a device
 * whose gate cannot hold a key says why, so the card can tell the person
 * instead of leaving the password path unexplained.
 */
export async function enrolVault(connection: VaultConnection): Promise<VaultEnrolment> {
  // **The synchronous check first, then the gesture.** The wrapping key is
  // the only input the ceremony needs and it is made without a round-trip, so
  // the passkey prompt opens in the press's own turn. A server call first
  // spends the page's activation and focus, and Chromium then refuses the
  // ceremony with its focus sentence - the reported defect.
  const key = newWrappingKey();
  if (key === null) {
    return { outcome: 'unavailable', reason: 'this browser cannot make a wrapping key' };
  }
  // **The gate first**: a blob registered before its key would be a record
  // no release could open.
  try {
    await store(VAULT_PURPOSE, key);
  } catch (why) {
    // **A focus refusal is a no-op on the record and the marker.** Nothing
    // was proven unusable and the passkey is intact, so the card says to
    // click again, the held record keeps opening releases, and an enrolled
    // client keeps its own state.
    if (isFocusRefusal(why)) return { outcome: 'unchanged', reason: reasonOf(why) };
    // **Any other failed store drops the record.** A passkey the person
    // deleted in the browser's own manager makes the held credential's
    // assertion reject; without the drop, every later press would fail on
    // that same dead credential. A cancelled prompt is indistinguishable from
    // it here, so a cancel costs the record; the next press asks the browser
    // for the passkey this purpose minted here, and either reuses it or mints
    // one when none answers.
    await dropRecord();
    return { outcome: 'failed', reason: reasonOf(why) };
  }
  let material: VaultMaterial | null;
  try {
    material = await materialFrom(connection);
  } catch (why) {
    await dropRecord();
    return { outcome: 'failed', reason: reasonOf(why) };
  }
  // **Null is not always a lock.** The core answers null for a locked
  // session and for an unlocked one that holds no refresh token; the card
  // asks the live lock state which of the two it is. The press's ceremony has
  // already run by now, so its record goes with the missing row; the gate's
  // marker stays, and the next press finds the passkey again instead of
  // minting a second one.
  if (material === null) {
    await dropRecord();
    return { outcome: 'no_material' };
  }
  const sealed = await sealVaultMaterial(material, key);
  if (sealed === null) {
    await dropRecord();
    return { outcome: 'failed', reason: 'the material could not be sealed' };
  }
  let written: boolean | string;
  try {
    written = await writeEnrolment(connection, sealed);
  } catch (why) {
    // **A lost reply is not a refused write.** The core may have committed
    // this attempt's row before the answer was lost, so the id it wrote is
    // revoked before the record forgets it; a retry otherwise mints a fresh
    // id and leaves the core a second row for this device. The revoke is
    // best-effort: the dispatch that threw is likely already closed, and its
    // failure cannot change this answer.
    const enrolment = enrolmentIdIfMinted();
    if (enrolment !== null) {
      try {
        await connection.dispatch({
          biometric_revoke: { enrolment, purpose: VAULT_PURPOSE },
        });
      } catch {
        // The failed write already decides the answer.
      }
    }
    await dropRecord();
    return { outcome: 'failed', reason: reasonOf(why) };
  }
  if (written !== true) {
    await dropRecord();
    return {
      outcome: 'failed',
      reason:
        typeof written === 'string' && written !== ''
          ? written
          : 'the core did not store the enrolment',
    };
  }
  // **Held only once the write landed.** Material kept past a refused write
  // would let a later rotation complete an enrolment the card reported
  // failed.
  held = { material, key };
  // **A fresh enrol takes the current material**, so a rotation kept from
  // before it is spent, and the connection claims the enrolment it now holds.
  pendingRotation = null;
  claimEnrolment(connection);
  return { outcome: 'enrolled' };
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
    return { outcome: 'not_enrolled' };
  }
  const released = await release(VAULT_PURPOSE);
  if (released.outcome === 'not_enrolled') {
    // **The gate is the authority on this device.** The core may still hold a
    // row, but nothing can release without the gate's item, and the id names
    // that item: kept, every new ask card would draw a gesture that silently
    // falls to the password, and a client would keep claiming this client is
    // enrolled. The row stays in the core's list to be revoked.
    await dropRecord();
    forgetVaultMaterial();
    forgetVaultRotation();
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

/** The core's current material, or null while the session is locked. */
async function materialFrom(connection: VaultConnection): Promise<VaultMaterial | null> {
  const answer = await connection.dispatch({ vault_enrolment_material: {} });
  return materialOf(answer);
}

function materialOf(answer: unknown): VaultMaterial | null {
  if (answer === null || typeof answer !== 'object') return null;
  const heldMaterial = answer as Record<string, unknown>;
  const refresh = heldMaterial['refresh_token'];
  const userKey = heldMaterial['user_key'];
  if (typeof refresh !== 'string' || refresh === '') return null;
  if (typeof userKey !== 'string' || userKey === '') return null;
  return { refresh_token: refresh, user_key: userKey };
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
 * Register the sealed bytes on the core: `true` when it landed, `false` for
 * a boolean refusal, or the core's own refusal sentence when it answered a
 * string.
 */
async function writeEnrolment(
  connection: VaultConnection,
  blob: string,
): Promise<boolean | string> {
  const enrolment = enrolmentId();
  if (enrolment === null) return false;
  const answer = await connection.dispatch({
    biometric_enrol: {
      enrolment,
      device: platform().biometricDeviceName(enrolment),
      purpose: VAULT_PURPOSE,
      blob,
    },
  });
  if (answer === true) return true;
  return typeof answer === 'string' && answer !== '' ? answer : false;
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
 * The device id this client minted, minting one when there is none, or null
 * when this page cannot keep one - storage that is refused loses the id
 * across a restart, so the release path falls back to the password rather
 * than naming a device it cannot.
 */
export function enrolmentId(): string | null {
  try {
    const stored = enrolmentIdIfMinted();
    if (stored !== null) return stored;
    const minted = mintedId();
    if (minted === null) return null;
    globalThis.localStorage.setItem(DEVICE_STORAGE, minted);
    return minted;
  } catch {
    return null;
  }
}

/**
 * The id this client already holds, or null - **a read, not a mint**. A
 * comparison against the server's list must not create an id as a side
 * effect; only enrolling does that.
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

/** A UUID v4 from the platform's random source, or null without one. */
function mintedId(): string | null {
  const crypto = globalThis.crypto;
  if (crypto === undefined) return null;
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  bytes[6] = ((bytes[6] ?? 0) & 0x0f) | 0x40;
  bytes[8] = ((bytes[8] ?? 0) & 0x3f) | 0x80;
  const hex = [...bytes].map((byte) => byte.toString(16).padStart(2, '0')).join('');
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}
