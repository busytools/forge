// @vitest-environment jsdom
/**
 * This client's own gate state, as the vault page reads it: unavailable with
 * the platform's reason, enrolled with the gesture it answers, or ready to
 * enrol. `reading` is the page's state before the read resolves, never an
 * answer `readDeviceGate` returns.
 */
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { setPlatform } from '../platform';
import { fakePlatform } from '../platform/testing';
import { readDeviceGate } from './device';
import type { Availability } from './index';

const DEVICE_STORAGE = 'forge.biometric.device';
const ID = '3f2a9c1b-8d4e-4f0a-9b7c-1d2e3f4a5b6c';

let answer: Availability = { available: true, biometric: true };

beforeEach(() => {
  globalThis.localStorage.clear();
  answer = { available: true, biometric: true };
  setPlatform(fakePlatform({ biometricAvailability: () => Promise.resolve(answer) }));
});

afterEach(() => {
  setPlatform(null);
  globalThis.localStorage.clear();
});

describe("this client's gate state", () => {
  it('reports an unavailable gate with its reason', async () => {
    answer = {
      available: false,
      biometric: false,
      reason: 'this browser has no PRF; use the password',
    };

    expect(await readDeviceGate()).toEqual({
      outcome: 'unavailable',
      reason: 'this browser has no PRF; use the password',
    });
  });

  it('reports an unavailable gate even when an old record this client minted exists', async () => {
    globalThis.localStorage.setItem(DEVICE_STORAGE, ID);
    answer = { available: false, biometric: false, reason: 'this device has no authenticator' };

    expect(await readDeviceGate()).toEqual({
      outcome: 'unavailable',
      reason: 'this device has no authenticator',
    });
  });

  it('falls back to its own words when the gate gives no reason', async () => {
    answer = { available: false, biometric: false };

    expect(await readDeviceGate()).toEqual({
      outcome: 'unavailable',
      reason: 'this device has no authenticator',
    });
  });

  it('reports an enrolled gate with the gesture it answers', async () => {
    globalThis.localStorage.setItem(DEVICE_STORAGE, ID);
    answer = { available: true, biometric: true };

    expect(await readDeviceGate()).toEqual({ outcome: 'enrolled', biometric: true });
  });

  it('reports an enrolled gate whose fallback is the device password', async () => {
    globalThis.localStorage.setItem(DEVICE_STORAGE, ID);
    answer = { available: true, biometric: false };

    expect(await readDeviceGate()).toEqual({ outcome: 'enrolled', biometric: false });
  });

  it('reports a ready gate when this client minted no record', async () => {
    answer = { available: true, biometric: false };

    expect(await readDeviceGate()).toEqual({ outcome: 'ready', biometric: false });
  });

  it('reports a ready gate with a biometric sensor when no record exists', async () => {
    answer = { available: true, biometric: true };

    expect(await readDeviceGate()).toEqual({ outcome: 'ready', biometric: true });
  });

  /// **`reading` belongs to the page, not to this read.** A caller gets an
  /// answer for every combination of gate and record; the initial wait is
  /// the page's own state until this promise settles.
  it('never answers reading, for any gate and record pair', async () => {
    const gates: Availability[] = [
      { available: false, biometric: false, reason: 'unavailable' },
      { available: true, biometric: false },
      { available: true, biometric: true },
    ];
    const records = [null, ID];
    for (const gate of gates) {
      answer = gate;
      for (const record of records) {
        if (record === null) globalThis.localStorage.clear();
        else globalThis.localStorage.setItem(DEVICE_STORAGE, record);
        const state = await readDeviceGate();
        expect(state.outcome, `gate ${JSON.stringify(gate)} record ${String(record)}`).not.toBe(
          'reading',
        );
      }
    }
  });
});
