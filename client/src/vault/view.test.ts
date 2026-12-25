import { describe, expect, it } from 'vitest';

import type { BiometricEnrolment } from '../wire/home';
import {
  clientRows,
  deviceRow,
  gestureLabel,
  sessionRow,
  unlockBody,
  type DeviceFacts,
} from './view';

const NOW = 1_790_000_000;
const AT = { secs_since_epoch: NOW - 7_200, nanos_since_epoch: 0 };

function enrolment(
  id: string,
  device: string,
  purposes: { purpose: string; created_at?: typeof AT; last_used_at?: typeof AT | null }[],
): BiometricEnrolment {
  return {
    id,
    device,
    created_at: AT,
    purposes: purposes.map((purpose) => ({
      purpose: purpose.purpose,
      created_at: purpose.created_at ?? AT,
      last_used_at: purpose.last_used_at === undefined ? null : purpose.last_used_at,
    })),
  };
}

function facts(over: Partial<DeviceFacts> = {}): DeviceFacts {
  return {
    gate: { outcome: 'ready', biometric: true },
    locked: false,
    biometric: { outcome: 'read', value: [] },
    myId: null,
    deviceName: 'Chrome on macOS (3f2a9c1b)',
    ...over,
  };
}

const MINE = enrolment('mine', 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]);

describe('the session row', () => {
  it('draws the unlocked session with its idle line and lock action', () => {
    expect(sessionRow({ locked: false, idle_minutes: 15 })).toEqual({
      word: 'unlocked',
      dot: 'ok',
      idle: 'locks after 15 minutes without use',
      detail: null,
      canLock: true,
    });
  });

  it('draws the locked session with the gesture-or-password line and no lock', () => {
    expect(sessionRow({ locked: true, idle_minutes: 15 })).toEqual({
      word: 'locked',
      dot: 'warn',
      idle: 'locks after 15 minutes without use',
      detail: 'the next vault call asks for a device gesture or the Vaultwarden password',
      canLock: false,
    });
  });

  it('words no idle bound and the single minute', () => {
    expect(sessionRow({ locked: false, idle_minutes: null }).idle).toBe('no idle lock');
    expect(sessionRow({ locked: false, idle_minutes: 1 }).idle).toBe(
      'locks after 1 minute without use',
    );
  });
});

describe("this client's row", () => {
  it('starts checking this client while the gate read is in flight', () => {
    expect(deviceRow(facts({ gate: { outcome: 'reading' } }))).toEqual({
      word: 'checking this client',
      dot: 'off',
      lines: [],
      action: null,
      note: null,
    });
  });

  it('reads a ready gate as not enrolled with the enrol press', () => {
    expect(deviceRow(facts())).toEqual({
      word: 'not enrolled',
      dot: 'off',
      lines: [{ text: 'no key for the vault is held on this device yet' }],
      action: { kind: 'enrol', label: 'enrol this client', disabled: false },
      note: null,
    });
  });

  it('draws an enrolled client with its gesture line and device name', () => {
    const row = deviceRow(
      facts({
        gate: { outcome: 'enrolled', biometric: true },
        biometric: { outcome: 'read', value: [MINE] },
        myId: 'mine',
        deviceName: 'Chrome on macOS (3f2a9c1b)',
      }),
    );
    expect(row).toEqual({
      word: 'enrolled',
      dot: 'ok',
      lines: [
        { text: 'the gesture unlocks the vault here' },
        { text: 'Chrome on macOS (3f2a9c1b)' },
      ],
      action: null,
      note: null,
    });
  });

  it('offers unlock only while the vault is locked', () => {
    const enrolled = facts({
      gate: { outcome: 'enrolled', biometric: true },
      biometric: { outcome: 'read', value: [MINE] },
      myId: 'mine',
      locked: true,
    });
    expect(deviceRow(enrolled).action).toEqual({
      kind: 'unlock',
      label: 'unlock',
      disabled: false,
    });
    expect(deviceRow({ ...enrolled, locked: false }).action).toBeNull();
  });

  it('marks the server row gone only when the list read succeeded', () => {
    const gone = deviceRow(
      facts({
        gate: { outcome: 'enrolled', biometric: true },
        myId: 'mine',
        biometric: { outcome: 'read', value: [] },
      }),
    );
    expect(gone).toEqual({
      word: 'enrolled here',
      dot: 'ok',
      lines: [{ text: 'the server has no row - enrol again' }],
      action: { kind: 'enrol', label: 'enrol again', disabled: false },
      note: null,
    });

    // A row with the id but no vault purpose is not this client's vault row.
    expect(
      deviceRow(
        facts({
          gate: { outcome: 'enrolled', biometric: true },
          myId: 'mine',
          biometric: {
            outcome: 'read',
            value: [enrolment('mine', 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'sso' }])],
          },
        }),
      ).word,
    ).toBe('enrolled here');

    const failed = deviceRow(
      facts({
        gate: { outcome: 'enrolled', biometric: true },
        myId: 'mine',
        biometric: { outcome: 'failed', value: 'the list could not be read' },
        deviceName: 'Chrome on macOS (3f2a9c1b)',
      }),
    );
    expect(failed.word, 'a failed list never claims the row is gone').toBe('enrolled');
    expect(failed.lines).toEqual([
      { text: 'the gesture unlocks the vault here' },
      { text: 'Chrome on macOS (3f2a9c1b)' },
    ]);
  });

  it('carries the focus refusal as a status note while the state stays enrolled', () => {
    const row = deviceRow(
      facts({
        gate: {
          outcome: 'enrolled',
          biometric: true,
          note: 'click again with this page focused',
        },
        biometric: { outcome: 'read', value: [MINE] },
        myId: 'mine',
      }),
    );
    expect(row.word).toBe('enrolled');
    expect(row.note).toBe('click again with this page focused');
  });

  it('draws an unavailable gate with its reason and the password unlock while locked', () => {
    const row = deviceRow(
      facts({
        gate: { outcome: 'unavailable', reason: 'no biometric is enrolled on this device' },
        locked: true,
      }),
    );
    expect(row).toEqual({
      word: 'unavailable',
      dot: 'warn',
      lines: [
        { text: "cannot use this device's gesture: no biometric is enrolled on this device" },
      ],
      action: { kind: 'unlock', label: 'unlock', disabled: false },
      note: null,
    });
    expect(
      deviceRow(
        facts({
          gate: { outcome: 'unavailable', reason: 'no biometric' },
          locked: false,
        }),
      ).action,
    ).toBeNull();
  });

  it('draws the enrolling state with a disabled action and the failed state in the bad tone', () => {
    expect(deviceRow(facts({ gate: { outcome: 'enrolling' } }))).toEqual({
      word: 'enrolling',
      dot: 'off',
      lines: [{ text: 'enrolling this client' }],
      action: { kind: 'enrol', label: 'enrol this client', disabled: true },
      note: null,
    });
    expect(
      deviceRow(facts({ gate: { outcome: 'failed', reason: 'the keychain refused' } })),
    ).toEqual({
      word: 'not enrolled',
      dot: 'off',
      lines: [{ text: 'the enrolment did not land: the keychain refused', bad: true }],
      action: { kind: 'enrol', label: 'enrol again', disabled: false },
      note: null,
    });
  });
});

describe('the clients list', () => {
  const enrolments: BiometricEnrolment[] = [
    enrolment('mine', 'Chrome on macOS (3f2a9c1b)', [
      { purpose: 'vault', last_used_at: { secs_since_epoch: NOW - 300, nanos_since_epoch: 0 } },
      { purpose: 'sso', last_used_at: null },
    ]),
    enrolment('other', 'macOS app (7d1e4f20)', [{ purpose: 'vault' }]),
  ];

  it('marks this client, names each device and stamps its age', () => {
    const rows = clientRows(enrolments, 'mine', NOW);
    expect(rows).toEqual([
      {
        id: 'mine',
        device: 'Chrome on macOS (3f2a9c1b)',
        mine: true,
        enrolled: 'enrolled 2h ago',
        purposes: [
          {
            purpose: 'vault',
            use: 'last used 5m ago',
            ariaLabel: 'revoke vault on Chrome on macOS (3f2a9c1b)',
          },
          {
            purpose: 'sso',
            use: 'never used',
            ariaLabel: 'revoke sso on Chrome on macOS (3f2a9c1b)',
          },
        ],
      },
      {
        id: 'other',
        device: 'macOS app (7d1e4f20)',
        mine: false,
        enrolled: 'enrolled 2h ago',
        purposes: [
          {
            purpose: 'vault',
            use: 'never used',
            ariaLabel: 'revoke vault on macOS app (7d1e4f20)',
          },
        ],
      },
    ]);
  });

  it('marks no client as this client when nothing was minted', () => {
    expect(clientRows(enrolments, null, NOW).every((row) => !row.mine)).toBe(true);
  });

  it('reads an absent last-used stamp as never used', () => {
    const absent: BiometricEnrolment = {
      id: 'one',
      device: 'device',
      created_at: AT,
      purposes: [{ purpose: 'vault', created_at: AT }],
    };
    expect(clientRows([absent], null, NOW)[0]?.purposes[0]?.use).toBe('never used');
  });
});

describe('the form copy', () => {
  it('words the unlock body by whether the device offers a gesture', () => {
    expect(unlockBody(true)).toBe(
      'The vault is locked. Release it with this device, or enter the Vaultwarden password.',
    );
    expect(unlockBody(false)).toBe(
      'This device has no gesture to offer, so enter the Vaultwarden password.',
    );
  });

  it('names the gesture button by the gate answer', () => {
    expect(gestureLabel(true)).toBe('Unlock with this device');
    expect(gestureLabel(false)).toBe('Unlock with the device password');
  });
});
