/**
 * The vault page's reads into the facts its markup draws: the session row,
 * this client's row and the clients list.
 *
 * Pure, so a test can build every state by hand: the copy lives here, the
 * page draws it and the dispatch wiring stays the component's own.
 */

import type { DeviceGate } from '../biometric/device';
import { VAULT_PURPOSE } from '../biometric/vault';
import { ago } from '../components/age';
import type { BiometricEnrolment, HomeWire, VaultWire } from '../wire/home';

/** The dot classes a row's state draws: the band's flat verdict discs. */
export type VaultDot = 'ok' | 'warn' | 'off' | 'bad';

/** One detail line under a state word. */
export interface StateLine {
  text: string;
  /** A refused sentence, drawn in the bad tone. */
  bad?: boolean;
}

/** The session row's facts: whether the shared vault is open. */
export interface SessionRow {
  word: 'unlocked' | 'locked';
  dot: VaultDot;
  idle: string;
  detail: string | null;
  canLock: boolean;
}

/** The session row, from the vault state the home read carries. */
export function sessionRow(vault: VaultWire): SessionRow {
  const idle =
    vault.idle_minutes === null
      ? 'no idle lock'
      : `locks after ${vault.idle_minutes} ${
          vault.idle_minutes === 1 ? 'minute' : 'minutes'
        } without use`;
  return vault.locked
    ? {
        word: 'locked',
        dot: 'warn',
        idle,
        detail: 'the next vault call asks for a device gesture or the Vaultwarden password',
        canLock: false,
      }
    : { word: 'unlocked', dot: 'ok', idle, detail: null, canLock: true };
}

/** The action this client's row offers, if any. */
export interface DeviceAction {
  kind: 'enrol' | 'unlock';
  label: string;
  disabled: boolean;
}

/** This client's row, read from the gate, the lock state and the list. */
export interface DeviceRow {
  word: string;
  dot: VaultDot;
  lines: StateLine[];
  action: DeviceAction | null;
  /** The gate's transient refusal (a web focus refusal), drawn as a status. */
  note: string | null;
}

/** What this client's row needs, all of it already narrowed. */
export interface DeviceFacts {
  gate: DeviceGate;
  /** Whether the shared session is locked. */
  locked: boolean;
  /** The enrolment list as the home read carries it. */
  biometric: HomeWire['biometric'];
  /** This client's minted enrolment id, or null when it never minted one. */
  myId: string | null;
  /** This client's device name, when the fallback can name it. */
  deviceName: string | null;
}

/** Whether the server's list carries this client's vault enrolment. */
function serverHasVault(biometric: HomeWire['biometric'], myId: string): boolean {
  if (biometric.outcome !== 'read') return false;
  return biometric.value.some(
    (row) => row.id === myId && row.purposes.some((purpose) => purpose.purpose === VAULT_PURPOSE),
  );
}

/** This client's row, from its own gate and the core's list. */
export function deviceRow(facts: DeviceFacts): DeviceRow {
  const { gate, locked, biometric, myId, deviceName } = facts;
  switch (gate.outcome) {
    case 'reading':
      return { word: 'checking this client', dot: 'off', lines: [], action: null, note: null };
    case 'ready':
      return {
        word: 'not enrolled',
        dot: 'off',
        lines: [{ text: 'no key for the vault is held on this device yet' }],
        action: { kind: 'enrol', label: 'enrol this client', disabled: false },
        note: null,
      };
    case 'enrolling':
      return {
        word: 'enrolling',
        dot: 'off',
        lines: [{ text: 'enrolling this client' }],
        action: { kind: 'enrol', label: 'enrol this client', disabled: true },
        note: null,
      };
    case 'unavailable':
      return {
        word: 'unavailable',
        dot: 'warn',
        lines: [{ text: `cannot use this device's gesture: ${gate.reason}` }],
        action: locked ? { kind: 'unlock', label: 'unlock', disabled: false } : null,
        note: null,
      };
    case 'failed':
      return {
        word: 'not enrolled',
        dot: 'off',
        lines: [{ text: `the enrolment did not land: ${gate.reason}`, bad: true }],
        action: { kind: 'enrol', label: 'enrol again', disabled: false },
        note: null,
      };
    case 'enrolled': {
      // **Only a list that was read can say the row is gone.** A read that
      // failed leaves the enrolled state as it is rather than claiming a
      // missing row nobody could check.
      const gone =
        myId !== null && biometric.outcome === 'read' && !serverHasVault(biometric, myId);
      if (gone) {
        return {
          word: 'enrolled here',
          dot: 'ok',
          lines: [{ text: 'the server has no row - enrol again' }],
          action: { kind: 'enrol', label: 'enrol again', disabled: false },
          note: gate.note ?? null,
        };
      }
      const lines: StateLine[] = [{ text: 'the gesture unlocks the vault here' }];
      if (deviceName !== null) lines.push({ text: deviceName });
      return {
        word: 'enrolled',
        dot: 'ok',
        lines,
        action: locked ? { kind: 'unlock', label: 'unlock', disabled: false } : null,
        note: gate.note ?? null,
      };
    }
  }
}

/** One purpose line on a client's card. */
export interface PurposeRow {
  /** The raw purpose string, as the core holds it. */
  purpose: string;
  use: string;
  ariaLabel: string;
}

/** One client's card, as the clients list draws it. */
export interface ClientRow {
  id: string;
  device: string;
  mine: boolean;
  enrolled: string;
  purposes: PurposeRow[];
}

/** The clients list, each device with its purposes and use stamps. */
export function clientRows(
  enrolments: readonly BiometricEnrolment[],
  myId: string | null,
  nowSeconds: number,
): ClientRow[] {
  return enrolments.map((entry) => ({
    id: entry.id,
    device: entry.device,
    mine: myId !== null && entry.id === myId,
    enrolled: `enrolled ${ago(entry.created_at.secs_since_epoch, nowSeconds)} ago`,
    purposes: entry.purposes.map((purpose) => ({
      purpose: purpose.purpose,
      use:
        purpose.last_used_at === null || purpose.last_used_at === undefined
          ? 'never used'
          : `last used ${ago(purpose.last_used_at.secs_since_epoch, nowSeconds)} ago`,
      ariaLabel: `revoke ${purpose.purpose} on ${entry.device}`,
    })),
  }));
}

/** The unlock form's body: the gesture offers itself, or the gate cannot ask. */
export function unlockBody(gesture: boolean): string {
  return gesture
    ? 'The vault is locked. Release it with this device, or enter the Vaultwarden password.'
    : 'This device has no gesture to offer, so enter the Vaultwarden password.';
}

/** The gesture button's name, by whether the gate's answer is a biometric one. */
export function gestureLabel(biometric: boolean): string {
  return biometric ? 'Unlock with this device' : 'Unlock with the device password';
}
