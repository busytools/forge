// @vitest-environment jsdom
/**
 * The vault's enrolment lifecycle: the key goes to the gate, the sealed bytes
 * to the core, and neither side alone can open a start.
 *
 * **The enrol and direct-unlock doors went with the settings page's
 * residue**, so the state they wrote is stood up directly: the gate's
 * wrapping key, the device id and the core's sealed blob. What is exercised
 * here is what a client that already holds a sealed row runs - the release,
 * the rotation rewrite and the claim.
 */
import { webcrypto } from 'node:crypto';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import type { ServerMessage } from '../protocol';
import { release, remove } from './index';
import { randomBytes, toBase64 } from './seal';
import { openVaultMaterial, sealVaultMaterial, type VaultMaterial } from './vault';
import {
  enrolmentIdIfMinted,
  forgetVaultMaterial,
  forgetVaultRotation,
  releaseVaultMaterial,
  watchVaultEnrolment,
} from './vault-enrolment';

/**
 * The gate's write, which the module no longer exports: the enrol door went
 * with the settings page's residue, so the fixture stands the record up
 * through this mock directly.
 */
const gateStore = vi.hoisted(() => vi.fn<(purpose: string, blob: string) => Promise<void>>());

vi.mock('./index', () => ({
  release: vi.fn(),
  store: gateStore,
  // A promise, like the real one: the release's cleanup chains `.catch`.
  remove: vi.fn(() => Promise.resolve()),
}));

const gateRelease = vi.mocked(release);
const gateRemove = vi.mocked(remove);

/**
 * jsdom has no WebCrypto subtle; the platform's own is what a webview has, so
 * the test installs Node's rather than standing in for it.
 */
beforeEach(() => {
  vi.stubGlobal('crypto', webcrypto);
  gateRelease.mockReset();
  gateStore.mockReset();
  gateRemove.mockReset();
  gateStore.mockResolvedValue(undefined);
  gateRemove.mockResolvedValue(undefined);
  globalThis.localStorage.clear();
  forgetVaultMaterial();
  forgetVaultRotation();
});

const MATERIAL: VaultMaterial = { refresh_token: 'refresh-1', user_key: 'user-key-1' };

interface Recorded {
  calls: unknown[];
  listeners: ((message: ServerMessage) => void)[];
  claims: { enrolment: string; purpose: string }[];
}

/** A connection double: every command answered from `answers`. */
function aConnection(answers: (command: unknown) => unknown): Recorded & {
  dispatch: (command: unknown) => Promise<unknown>;
  onMessage: (fn: (message: ServerMessage) => void) => () => void;
  claimVaultEnrolment: (enrolment: string, purpose: string) => void;
} {
  const recorded: Recorded = { calls: [], listeners: [], claims: [] };
  return {
    ...recorded,
    dispatch: (command: unknown) => {
      recorded.calls.push(command);
      return Promise.resolve(answers(command));
    },
    onMessage: (fn: (message: ServerMessage) => void) => {
      recorded.listeners.push(fn);
      return () => {};
    },
    claimVaultEnrolment: (enrolment: string, purpose: string) => {
      recorded.claims.push({ enrolment, purpose });
    },
  };
}

/** Let WebCrypto's promises and the rewrite's own awaits settle. */
async function settled(): Promise<void> {
  for (let turn = 0; turn < 6; turn += 1) await Promise.resolve();
  await new Promise((resolve) => setTimeout(resolve, 0));
  for (let turn = 0; turn < 6; turn += 1) await Promise.resolve();
}

/**
 * Poll until `what` holds. **A wait that runs out THROWS**: the rewrite's
 * WebCrypto work resolves on the event loop, so a fixed number of turns is a
 * race under load, and the deadline only stops a broken page hanging.
 */
async function until(what: () => boolean, why: string): Promise<void> {
  const deadline = Date.now() + 4_000;
  for (;;) {
    if (what()) return;
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${why}`);
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
}

function commandName(command: unknown): string | null {
  if (typeof command === 'string') return command;
  if (command === null || typeof command !== 'object') return null;
  const [name] = Object.keys(command);
  return name ?? null;
}

/** Mint the id an enrol used to mint, and keep it where the client reads it. */
function mintDeviceId(): string {
  const id = globalThis.crypto.randomUUID();
  globalThis.localStorage.setItem('forge.biometric.device', id);
  return id;
}

/**
 * Stand up the state an earlier enrol left behind: the gate's wrapping key,
 * the device id and the core's sealed blob. The gate is the mock, so
 * `gateStore.mock.calls[0]` is the key the release will be answered with.
 *
 * **Nothing is dispatched**: the enrol frame no v45 server decodes, and the
 * caller is answered from the returned blob. The core's row is the test's
 * own `biometric_release` answer.
 */
async function enrolForTest(): Promise<{
  enrolment: string;
  blob: string;
  key: string;
}> {
  // The record's wrapping key, made the way the deleted enrol press made it:
  // 256 random bits, base64.
  const raw = randomBytes(32);
  if (raw === null) throw new Error('the test has no random source');
  const key = toBase64(raw);
  await gateStore('vault', key);
  const blob = await sealVaultMaterial(MATERIAL, key);
  if (blob === null) throw new Error('the test could not seal its material');
  const enrolment = mintDeviceId();
  return { enrolment, blob, key };
}

describe('the device id', () => {
  /// A read is a read: an id is only ever adopted, so a comparison against
  /// the core's list cannot create one as a side effect.
  it('never mints an id from a read', () => {
    globalThis.localStorage.clear();

    expect(enrolmentIdIfMinted()).toBeNull();
    expect(globalThis.localStorage.length, 'and stores nothing at all').toBe(0);
  });

  /// **An id under the pre-rename key is the same device.** A client enrolled
  /// before the device-scoped key adopts its id rather than reading "no row"
  /// and naming a second one; the old key goes.
  it('adopts an id enrolled under the pre-rename key', () => {
    const legacy = 'abcdef12-3456-7890-abcd-ef1234567890';
    globalThis.localStorage.setItem('forge.biometric.enrolment.vault', legacy);

    expect(enrolmentIdIfMinted()).toBe(legacy);
    expect(globalThis.localStorage.getItem('forge.biometric.device')).toBe(legacy);
    expect(
      globalThis.localStorage.getItem('forge.biometric.enrolment.vault'),
      'the old key is cleared',
    ).toBeNull();
  });
});

describe('releasing the material', () => {
  it('joins the gate key to the core bytes', async () => {
    const { enrolment, blob } = await enrolForTest();
    const [, key] = gateStore.mock.calls[0] ?? [];
    gateRelease.mockResolvedValue({ outcome: 'released', blob: key as string });
    const releaseConnection = aConnection((command) => {
      if (commandName(command) === 'biometric_release') {
        return { blob };
      }
      return true;
    });

    const answer = await releaseVaultMaterial(releaseConnection);

    expect(answer).toEqual({ outcome: 'released', material: MATERIAL });
    // **The release is the moment the connection learns the token**: the
    // claim is stated as the material lands, naming this device.
    expect(releaseConnection.claims).toEqual([{ enrolment, purpose: 'vault' }]);
  });

  it('refuses when the stored bytes do not open under the released key', async () => {
    mintDeviceId();
    gateRelease.mockResolvedValue({
      outcome: 'released',
      blob: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=',
    });
    const connection = aConnection((command) => {
      if (commandName(command) === 'biometric_release') return { blob: 'c2VhbGVk' };
      return true;
    });

    const answer = await releaseVaultMaterial(connection);

    expect(answer.outcome).toBe('refused');
  });

  /// **No id is no row, and a release never mints one.** A device that never
  /// enrolled has no row to name, so the passkey prompt is not raised and the
  /// card draws the password instead.
  it('answers not_enrolled without a gesture when no id was ever minted', async () => {
    globalThis.localStorage.clear();
    const connection = aConnection(() => null);

    const answer = await releaseVaultMaterial(connection);

    expect(answer).toEqual({ outcome: 'not_enrolled' });
    expect(
      gateRelease,
      'no passkey prompt for a device that never enrolled',
    ).not.toHaveBeenCalled();
    expect(connection.calls, 'and nothing is asked of the core').toHaveLength(0);
    expect(enrolmentIdIfMinted(), 'and the attempt mints no id').toBeNull();
  });

  /// **The row is read before the gesture.** A device revoked elsewhere has
  /// no row, so a gesture would be spent on a call that cannot land.
  it('reads the core row first and drops a revoked device without a gesture', async () => {
    mintDeviceId();
    const connection = aConnection((command) =>
      commandName(command) === 'biometric_release' ? null : true,
    );

    const answer = await releaseVaultMaterial(connection);

    expect(answer).toEqual({ outcome: 'not_enrolled' });
    expect(gateRelease, 'no gesture for a row that is gone').not.toHaveBeenCalled();
    expect(gateRemove, 'the gate record goes with the row').toHaveBeenCalledWith('vault');
    expect(enrolmentIdIfMinted(), 'and the id that named it goes too').toBeNull();
    expect(connection.calls.map(commandName)).toEqual(['biometric_release']);
  });

  /// **The gate is the authority on this device.** A gate that holds no item
  /// answers not_enrolled even while the core still lists the row; the id
  /// goes with the gate's item, or every later card would draw a gesture that
  /// silently falls to the password and a client would keep saying this
  /// client is enrolled.
  it('drops the record and the id when the gate holds no item, row or not', async () => {
    mintDeviceId();
    gateRelease.mockResolvedValue({ outcome: 'not_enrolled' });
    const connection = aConnection(() => ({ blob: 'c2VhbGVk' }));

    const answer = await releaseVaultMaterial(connection);

    expect(answer).toEqual({ outcome: 'not_enrolled' });
    expect(gateRemove, 'the gate record goes').toHaveBeenCalledWith('vault');
    expect(enrolmentIdIfMinted(), 'and so does the id that named it').toBeNull();

    // The next press has nothing to name: no row is read and no gesture is
    // raised, so the card draws the password.
    connection.calls.length = 0;
    gateRelease.mockClear();
    expect(await releaseVaultMaterial(connection)).toEqual({ outcome: 'not_enrolled' });
    expect(connection.calls, 'nothing is asked of the core').toHaveLength(0);
    expect(gateRelease, 'and no gesture is raised').not.toHaveBeenCalled();
  });

  /// A refused gesture is the platform's answer after the row said there is
  /// something to release.
  it('passes a refused gesture through once the row answers', async () => {
    mintDeviceId();
    gateRelease.mockResolvedValue({ outcome: 'refused', reason: 'the gesture was cancelled' });
    const connection = aConnection(() => ({ blob: 'c2VhbGVk' }));

    const answer = await releaseVaultMaterial(connection);

    expect(answer).toEqual({ outcome: 'refused', reason: 'the gesture was cancelled' });
    expect(connection.calls.map(commandName)).toEqual(['biometric_release']);
  });

  /// **A refused gesture costs neither the record nor the id.** The row is
  /// still there and the held item still opens it, so the next ask draws the
  /// same gesture instead of silently falling to the password.
  it('keeps the record and the id when the gesture is refused', async () => {
    const { enrolment } = await enrolForTest();
    gateRelease.mockResolvedValue({ outcome: 'refused', reason: 'the gesture was cancelled' });
    const connection = aConnection(() => ({ blob: 'c2VhbGVk' }));

    const answer = await releaseVaultMaterial(connection);

    expect(answer).toEqual({ outcome: 'refused', reason: 'the gesture was cancelled' });
    expect(gateRemove, 'a refused gesture keeps the gate record').not.toHaveBeenCalled();
    expect(enrolmentIdIfMinted(), 'and the id that names it').toBe(enrolment);
  });
});

describe('the rotation claim', () => {
  it('claims the enrolment this client holds when the watcher starts', () => {
    globalThis.localStorage.setItem(
      'forge.biometric.device',
      '0192e1c0-0000-7000-8000-0000000000cc',
    );
    const live = aConnection(() => null);

    watchVaultEnrolment(live);

    expect(live.claims).toEqual([
      { enrolment: '0192e1c0-0000-7000-8000-0000000000cc', purpose: 'vault' },
    ]);
  });

  it('claims nothing when this client has never enrolled', () => {
    const live = aConnection(() => null);

    watchVaultEnrolment(live);

    expect(live.claims).toEqual([]);
  });

  /**
   * **An unlock is when a locked start's claim finally has a token.** A
   * connection that claimed while the vault was locked is marked already, and
   * the re-claim is the belt to that brace.
   */
  it('claims again when the session unlocks', () => {
    globalThis.localStorage.setItem(
      'forge.biometric.device',
      '0192e1c0-0000-7000-8000-0000000000cc',
    );
    const live = aConnection(() => null);
    watchVaultEnrolment(live);
    expect(live.claims).toHaveLength(1);

    live.listeners[0]?.({ kind: 'update', update: { vault_lock_changed: { locked: false } } });

    expect(live.claims).toEqual([
      { enrolment: '0192e1c0-0000-7000-8000-0000000000cc', purpose: 'vault' },
      { enrolment: '0192e1c0-0000-7000-8000-0000000000cc', purpose: 'vault' },
    ]);
  });
});

describe('a rotation', () => {
  it('rewrites the sealed bytes with the new token', async () => {
    const { blob, key } = await enrolForTest();
    // Hold the material the way a release does.
    gateRelease.mockResolvedValue({ outcome: 'released', blob: key });
    const live = aConnection((command) => {
      if (commandName(command) === 'biometric_release') {
        return { blob };
      }
      return true;
    });
    await releaseVaultMaterial(live);
    const stop = watchVaultEnrolment(live);
    const before = live.calls.length;

    live.listeners[0]?.({
      kind: 'update',
      update: { vault_rotated: { refresh_token: 'refresh-2' } },
    });
    await until(
      () =>
        live.calls.slice(before).some((command) => commandName(command) === 'biometric_rewrite'),
      'the blob to be rewritten',
    );

    // **The rewrite, not the enrol**: the rotation may only update a row the
    // person created, so it can never re-register a revoked device.
    const rewritten = live.calls
      .slice(before)
      .find((command) => commandName(command) === 'biometric_rewrite') as
      { biometric_rewrite: { blob: string } } | undefined;
    expect(rewritten, 'the blob is rewritten').toBeDefined();
    expect(await openVaultMaterial(rewritten?.biometric_rewrite.blob ?? '', key)).toEqual({
      refresh_token: 'refresh-2',
      user_key: 'user-key-1',
    });
    stop();
  });

  it('locks the vault when the rewrite cannot be stored', async () => {
    const { blob, key } = await enrolForTest();
    gateRelease.mockResolvedValue({ outcome: 'released', blob: key });
    const live = aConnection((command) => {
      if (commandName(command) === 'biometric_release') {
        return { blob };
      }
      if (commandName(command) === 'biometric_rewrite') return false;
      return true;
    });
    await releaseVaultMaterial(live);
    watchVaultEnrolment(live);
    const before = live.calls.length;

    live.listeners[0]?.({
      kind: 'update',
      update: { vault_rotated: { refresh_token: 'refresh-2' } },
    });
    await until(() => live.calls.slice(before).includes('vault_lock'), 'the vault to lock');

    expect(live.calls.slice(before)).toContain('vault_lock');
  });

  it('does nothing when this run holds no material', async () => {
    const connection = aConnection(() => true);
    watchVaultEnrolment(connection);

    connection.listeners[0]?.({
      kind: 'update',
      update: { vault_rotated: { refresh_token: 'refresh-2' } },
    });
    await settled();

    expect(connection.calls).toHaveLength(0);
  });

  /**
   * **A rotation that arrives before any material is kept, not dropped.** A
   * restarted client holds nothing until its next release, so the token is
   * kept and sealed into the blob that release opens.
   */
  it('keeps a rotation that arrives before any material, and seals it on the next release', async () => {
    const { blob, key } = await enrolForTest();
    // A restart: the row and the gate key are there, this run holds nothing.
    forgetVaultMaterial();

    const live = aConnection((command) => {
      if (commandName(command) === 'biometric_release') {
        return { blob };
      }
      return true;
    });
    watchVaultEnrolment(live);
    live.listeners[0]?.({
      kind: 'update',
      update: { vault_rotated: { refresh_token: 'refresh-2' } },
    });
    await settled();
    expect(
      live.calls.some((command) => commandName(command) === 'biometric_rewrite'),
      'nothing is rewritten before a release',
    ).toBe(false);

    gateRelease.mockResolvedValue({ outcome: 'released', blob: key });
    const answer = await releaseVaultMaterial(live);

    expect(answer.outcome).toBe('released');
    const rewritten = live.calls.find((command) => commandName(command) === 'biometric_rewrite') as
      { biometric_rewrite: { blob: string } } | undefined;
    expect(rewritten, 'the kept token is sealed into the blob').toBeDefined();
    expect(await openVaultMaterial(rewritten?.biometric_rewrite.blob ?? '', key)).toEqual({
      refresh_token: 'refresh-2',
      user_key: 'user-key-1',
    });
  });

  /**
   * **A kept rotation that cannot be sealed locks the vault instead.** The
   * release opens the blob but the rewrite answering false means the token
   * cannot land in it; the release answers the material it opened - never one
   * the row does not hold - and locks rather than let the next start
   * discover a stale blob.
   */
  it('locks and returns the opened material when the kept rotation cannot be sealed', async () => {
    const { blob, key } = await enrolForTest();
    // A restart: the row and the gate key are there, this run holds nothing.
    forgetVaultMaterial();

    const live = aConnection((command) => {
      const name = commandName(command);
      if (name === 'biometric_release') return { blob };
      if (name === 'biometric_rewrite') return false;
      return true;
    });
    watchVaultEnrolment(live);
    live.listeners[0]?.({
      kind: 'update',
      update: { vault_rotated: { refresh_token: 'refresh-2' } },
    });
    await settled();

    gateRelease.mockResolvedValue({ outcome: 'released', blob: key });
    const answer = await releaseVaultMaterial(live);

    expect(answer).toEqual({ outcome: 'released', material: MATERIAL });
    expect(
      live.calls.some((command) => commandName(command) === 'vault_lock'),
      'an unsealable rotation locks the vault',
    ).toBe(true);
  });

  /**
   * **A revoked device is dropped from the rewrite path.** The enrolments
   * frame names the set the core holds; when this device's id is gone, the
   * material goes, so a rotation that follows has nothing to rewrite.
   */
  it('drops the material when the enrolments frame no longer names this device', async () => {
    const { blob, key } = await enrolForTest();
    gateRelease.mockResolvedValue({ outcome: 'released', blob: key });
    const live = aConnection((command) => {
      if (commandName(command) === 'biometric_release') {
        return { blob };
      }
      return true;
    });
    await releaseVaultMaterial(live);
    watchVaultEnrolment(live);

    live.listeners[0]?.({
      kind: 'update',
      update: { biometric_enrolments_changed: { enrolments: [] } },
    });
    const before = live.calls.length;
    live.listeners[0]?.({
      kind: 'update',
      update: { vault_rotated: { refresh_token: 'refresh-2' } },
    });
    await settled();

    expect(live.calls.slice(before), 'a rotation has nothing to rewrite').toHaveLength(0);
  });

  /// The released path's "the core holds no enrolment" answer is the same
  /// revocation: the local item goes and the material goes with it.
  ///
  /// **This run must first HOLD material**, or the final assertion cannot
  /// fail: with nothing held a rotation only keeps its token and dispatches
  /// nothing. The first release establishes it; the second, against a core
  /// that answers no row, is what must forget it.
  it('forgets the material when the core holds no enrolment', async () => {
    const { blob, key } = await enrolForTest();
    gateRelease.mockResolvedValue({ outcome: 'released', blob: key });
    const seeded = aConnection((command) =>
      commandName(command) === 'biometric_release' ? { blob } : true,
    );
    expect(
      (await releaseVaultMaterial(seeded)).outcome,
      'the first release holds this run material',
    ).toBe('released');

    const live = aConnection((command) =>
      commandName(command) === 'biometric_release' ? null : true,
    );
    const gesturesBefore = gateRelease.mock.calls.length;
    const answer = await releaseVaultMaterial(live);

    expect(answer.outcome).toBe('not_enrolled');
    expect(gateRelease.mock.calls.length, 'no gesture is asked for the missing row').toBe(
      gesturesBefore,
    );
    expect(gateRemove, 'the local item goes with the revoked row').toHaveBeenCalledWith('vault');
    watchVaultEnrolment(live);
    const before = live.calls.length;
    live.listeners[0]?.({
      kind: 'update',
      update: { vault_rotated: { refresh_token: 'refresh-2' } },
    });
    await settled();
    expect(live.calls.slice(before), 'and a rotation has nothing to rewrite').toHaveLength(0);
  });
});

describe('the material this run holds', () => {
  /// A lock drops this run's material, so a later rotation has nothing to
  /// rewrite with and does not pretend otherwise.
  it('drops the held material when the vault locks', async () => {
    const { blob, key } = await enrolForTest();
    gateRelease.mockResolvedValue({ outcome: 'released', blob: key });
    const live = aConnection((command) => {
      if (commandName(command) === 'biometric_release') {
        return { blob };
      }
      return true;
    });
    await releaseVaultMaterial(live);
    watchVaultEnrolment(live);

    live.listeners[0]?.({
      kind: 'update',
      update: { vault_lock_changed: { locked: true } },
    });
    const before = live.calls.length;
    live.listeners[0]?.({
      kind: 'update',
      update: { vault_rotated: { refresh_token: 'refresh-2' } },
    });
    await settled();

    expect(live.calls.slice(before), 'a locked run holds nothing to rewrite with').toHaveLength(0);
  });
});
