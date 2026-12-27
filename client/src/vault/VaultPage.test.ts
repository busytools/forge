// @vitest-environment jsdom
/**
 * The vault page as it draws and acts: the loading and no-vault states, the
 * session and this-client rows in every gate state, the clients card and the
 * forms, driven over a fake Platform and a connection a test answers.
 */
import { webcrypto } from 'node:crypto';

import { flushSync, mount, tick, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { sealVaultMaterial, type VaultMaterial } from '../biometric/vault';
import { homeWire } from '../dev/fixture.data';
import { setPlatform, type Platform } from '../platform';
import { fakePlatform, type FakePlatform } from '../platform/testing';
import type { ServerMessage } from '../protocol';
import type { Connection } from '../socket';
import { violationsOf } from '../testing/axe';
import type { BiometricEnrolment, HomeWire } from '../wire/home';
import VaultLive from './testing/VaultLive.svelte';
import VaultPage from './VaultPage.svelte';

const forget = vi.hoisted(() => ({ material: vi.fn(), rotation: vi.fn() }));
vi.mock('../biometric/vault-enrolment', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../biometric/vault-enrolment')>();
  return {
    ...actual,
    forgetVaultMaterial: () => {
      forget.material();
      actual.forgetVaultMaterial();
    },
    forgetVaultRotation: () => {
      forget.rotation();
      actual.forgetVaultRotation();
    },
  };
});

const LOCAL_ID = '11111111-2222-4333-8444-555555555555';
const ENROLMENT_KEY = 'forge.biometric.device';
const MATERIAL: VaultMaterial = { refresh_token: 'refresh-1', user_key: 'user-key-1' };

let app: Record<string, unknown> | null = null;
let host: HTMLElement | null = null;

beforeEach(() => {
  vi.stubGlobal('crypto', webcrypto);
  globalThis.localStorage.clear();
  forget.material.mockReset();
  forget.rotation.mockReset();
});

afterEach(() => {
  if (app !== null) void unmount(app);
  app = null;
  host?.remove();
  host = null;
  document.body.innerHTML = '';
  setPlatform(null);
  globalThis.localStorage.clear();
  vi.unstubAllGlobals();
});

function stamp(secondsAgo: number): { secs_since_epoch: number; nanos_since_epoch: number } {
  return { secs_since_epoch: Math.floor(Date.now() / 1000) - secondsAgo, nanos_since_epoch: 0 };
}

function enrolment(
  id: string,
  device: string,
  purposes: { purpose: string; usedSecs?: number | null }[],
): BiometricEnrolment {
  return {
    id,
    device,
    created_at: stamp(7_200),
    purposes: purposes.map((entry) => ({
      purpose: entry.purpose,
      created_at: stamp(7_200),
      last_used_at:
        entry.usedSecs === undefined || entry.usedSecs === null ? null : stamp(entry.usedSecs),
    })),
  };
}

function wireWith(
  vault: { locked: boolean; idle_minutes: number | null } | null,
  enrolments: BiometricEnrolment[] = [],
): HomeWire {
  return { ...homeWire, vault, biometric: { outcome: 'read', value: enrolments } };
}

const LOCKED = { locked: true, idle_minutes: 15 };
const UNLOCKED = { locked: false, idle_minutes: 15 };

interface OpenOptions {
  wire?: HomeWire | null;
  answers?: (command: unknown) => unknown;
  dispatch?: (command: unknown) => Promise<unknown>;
  platform?: Partial<Platform>;
}

interface Opened {
  host: HTMLElement;
  dispatched: unknown[];
  platform: FakePlatform;
  connection: Connection;
  /** Deliver a server message to the page's own `onMessage` listeners. */
  emit: (message: ServerMessage) => void;
}

interface LiveOpened extends Opened {
  setWire: (wire: HomeWire) => void;
}

/** The connection double: dispatch answers, and the page's listeners are reachable. */
function fakeConnection(
  listeners: Set<(message: ServerMessage) => void>,
  options: OpenOptions,
  dispatched: unknown[],
): Connection {
  return {
    dispatch: (command: unknown) => {
      dispatched.push(command);
      if (options.dispatch !== undefined) return options.dispatch(command);
      return Promise.resolve(options.answers?.(command) ?? null);
    },
    claimVaultEnrolment: () => {},
    onMessage: (fn: (message: ServerMessage) => void) => {
      listeners.add(fn);
      return () => {
        listeners.delete(fn);
      };
    },
  } as unknown as Connection;
}

function emitter(listeners: Set<(message: ServerMessage) => void>) {
  return (message: ServerMessage): void => {
    for (const listener of [...listeners]) listener(message);
  };
}

function platformWith(overrides: Partial<Platform> = {}): FakePlatform {
  const fake = fakePlatform({
    biometricAvailability: () => Promise.resolve({ available: true, biometric: true }),
    biometricStore: () => Promise.resolve(),
    biometricRelease: () => Promise.resolve({ outcome: 'not_enrolled' }),
    biometricRemove: () => Promise.resolve(),
    biometricDeviceName: (id: string) => `Chrome on macOS (${id.slice(0, 8)})`,
    ...overrides,
  });
  setPlatform(fake);
  return fake;
}

function open(options: OpenOptions = {}): Opened {
  const dispatched: unknown[] = [];
  const listeners = new Set<(message: ServerMessage) => void>();
  const fake = platformWith(options.platform);
  const connection = fakeConnection(listeners, options, dispatched);
  host = document.createElement('div');
  document.body.append(host);
  const wire = options.wire === undefined ? wireWith(UNLOCKED) : options.wire;
  app = mount(VaultPage, { target: host, props: { connection, wire, mark: null } });
  flushSync();
  return { host, dispatched, platform: fake, connection, emit: emitter(listeners) };
}

/** Open the vault page through the harness whose home wire the test can move. */
function openLive(initial: HomeWire, options: Omit<OpenOptions, 'wire'> = {}): LiveOpened {
  const dispatched: unknown[] = [];
  const listeners = new Set<(message: ServerMessage) => void>();
  const fake = platformWith(options.platform);
  const connection = fakeConnection(listeners, options, dispatched);
  host = document.createElement('div');
  document.body.append(host);
  app = mount(VaultLive, { target: host, props: { connection, initial, mark: null } });
  flushSync();
  const live = app as unknown as { setWire: (next: HomeWire) => void };
  return {
    host,
    dispatched,
    platform: fake,
    connection,
    emit: emitter(listeners),
    setWire: (next) => live.setWire(next),
  };
}

function text(scope: HTMLElement): string {
  return (scope.textContent ?? '').replace(/\s+/g, ' ').trim();
}

/** The refusal line under the clients block, or null when it draws none. */
function clientsRefusal(scope: HTMLElement): string | null {
  const block = [...scope.querySelectorAll<HTMLElement>('section.block')][1];
  return block?.querySelector<HTMLElement>('.refusal[role="alert"]')?.textContent ?? null;
}

function button(scope: HTMLElement, label: string): HTMLButtonElement | null {
  return (
    [...scope.querySelectorAll<HTMLButtonElement>('button')].find(
      (candidate) => (candidate.textContent ?? '').replace(/\s+/g, ' ').trim() === label,
    ) ?? null
  );
}

/** The local record and gate are dropped and the this-client row offers enrol. */
function expectOwnCleanupRan(scope: HTMLElement, platform: FakePlatform): void {
  expect(forget.material, 'held material is forgotten on the late fold').toHaveBeenCalled();
  expect(forget.rotation, 'the kept rotation is forgotten too').toHaveBeenCalled();
  expect(
    platform.calls.some((call) => call.method === 'biometricRemove' && call.args[0] === 'vault'),
    'the gate record is dropped on the late fold',
  ).toBe(true);
  expect(globalThis.localStorage.getItem(ENROLMENT_KEY)).toBeNull();
  const clientRow = [...scope.querySelectorAll<HTMLElement>('.rowcard')][1];
  expect(text(clientRow ?? scope)).toContain('not enrolled');
  expect(button(scope, 'enrol this client')).not.toBeNull();
}

function field(scope: HTMLElement, id: string): HTMLInputElement {
  const found = scope.querySelector<HTMLInputElement>(`#${id}`);
  if (found === null) throw new Error(`the page drew no field #${id}`);
  return found;
}

function typeInto(input: HTMLInputElement, value: string): void {
  input.value = value;
  input.dispatchEvent(new Event('input', { bubbles: true }));
  flushSync();
}

async function settled(): Promise<void> {
  for (let turn = 0; turn < 8; turn += 1) await Promise.resolve();
  await new Promise((resolve) => setTimeout(resolve, 0));
  for (let turn = 0; turn < 8; turn += 1) await Promise.resolve();
  flushSync();
}

async function until(what: () => boolean, why: string): Promise<void> {
  const deadline = Date.now() + 4_000;
  for (;;) {
    if (what()) return;
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${why}`);
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
}

/**
 * Advance fake timers and flush the page until `done` holds, so a cleanup
 * chain with one more await than a fixed turn count still settles.
 */
async function settleTimers(done: () => boolean, why: string): Promise<void> {
  for (let turn = 0; turn < 64; turn += 1) {
    await vi.advanceTimersByTimeAsync(0);
    flushSync();
    if (done()) return;
  }
  throw new Error(`timed out waiting for ${why}`);
}

function commandName(command: unknown): string | null {
  if (typeof command === 'string') return command;
  if (command === null || typeof command !== 'object') return null;
  return Object.keys(command)[0] ?? null;
}

function errorNamed(name: string, message: string): Error {
  const error = new Error(message);
  error.name = name;
  return error;
}

function deferred<T>(): { promise: Promise<T>; resolve: (value: T) => void } {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((yes) => {
    resolve = yes;
  });
  return { promise, resolve };
}

describe('the page shell', () => {
  it('draws the header, the session row and this client row, and the back link home', async () => {
    const { host } = open();
    await settled();

    expect(host.querySelector('main.wrap.vault-page')).not.toBeNull();
    expect(host.querySelector('h1')?.textContent).toBe('vault');
    const header = text(host.querySelector('header.top.pagetop') ?? host);
    expect(header).toContain('the shared session and the clients enrolled against it');
    expect(header).toContain('this client \u{b7} clients');
    const back = host.querySelector<HTMLAnchorElement>('a.back');
    expect(back?.getAttribute('href')).toBe('/');
    expect(back?.textContent).toContain('home');

    const session = host.querySelector<HTMLElement>('.rowcard');
    expect(text(session ?? host)).toContain('session');
    expect(text(session ?? host)).toContain('unlocked');
    expect(text(session ?? host)).toContain('locks after 15 minutes without use');
    expect(button(host, 'lock')).not.toBeNull();
    expect(text(host)).toContain('this client');
    expect(text(host)).toContain('not enrolled');
    expect(text(host)).toContain('no key for the vault is held on this device yet');
  });

  it('draws the loading line while the home wire has not arrived', () => {
    const { host } = open({ wire: null });
    expect(text(host)).toContain('Reading the vault...');
    expect(host.querySelector('header.top.pagetop')).toBeNull();
    expect(host.querySelector('.block')).toBeNull();
    expect(host.querySelector('main.vault-page')).not.toBeNull();
  });

  it('draws the no-vault sentence in place of the blocks', () => {
    const { host } = open({ wire: wireWith(null) });
    expect(text(host)).toContain(
      'No [vault] is configured, so there is no session to enrol against.',
    );
    expect(host.querySelector('header.top.pagetop')).not.toBeNull();
    expect(host.querySelector('.block')).toBeNull();
    expect(host.querySelector('.clients-card')).toBeNull();
  });
});

describe('the session row and lock action', () => {
  it('draws the locked session with the gesture-or-password line and no lock action', async () => {
    const { host } = open({ wire: wireWith(LOCKED) });
    await settled();

    const session = host.querySelector<HTMLElement>('.rowcard');
    expect(text(session ?? host)).toContain('locked');
    expect(text(session ?? host)).toContain(
      'the next vault call asks for a device gesture or the Vaultwarden password',
    );
    expect(button(host, 'lock')).toBeNull();
  });

  it('sends vault_lock when the session lock is pressed', async () => {
    const { host, dispatched } = open({ wire: wireWith(UNLOCKED) });
    await settled();

    button(host, 'lock')?.click();
    await settled();

    expect(dispatched).toEqual(['vault_lock']);
  });

  it('draws the refusal instead of throwing when the lock dispatch fails', async () => {
    const shapes: { name: string; dispatch: () => Promise<unknown> }[] = [
      {
        name: 'a synchronous throw',
        dispatch: () => {
          throw new Error('the socket is not open');
        },
      },
      {
        name: 'a rejected promise',
        dispatch: () => Promise.reject(new Error('the socket is not open')),
      },
    ];
    for (const shape of shapes) {
      const page = open({ wire: wireWith(UNLOCKED), dispatch: shape.dispatch });
      await settled();
      const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
      try {
        expect(
          () => button(page.host, 'lock')?.click(),
          `${shape.name} does not escape the press`,
        ).not.toThrow();
        await settled();

        expect(page.host.querySelector('.refusal')?.textContent, shape.name).toBe(
          'the socket is not open',
        );
        expect(
          warned.mock.calls.some((call) => String(call[0]).includes('the vault lock was not sent')),
          `${shape.name} is reported`,
        ).toBe(true);
      } finally {
        warned.mockRestore();
      }
      if (app !== null) await unmount(app);
      app = null;
      page.host.remove();
      host = null;
      document.body.innerHTML = '';
    }
  });
});

describe("this client's row", () => {
  it('starts checking this client before the gate read resolves', async () => {
    const pending = deferred<{ available: boolean; biometric: boolean }>();
    const { host } = open({
      platform: { biometricAvailability: () => pending.promise },
    });

    expect(text(host)).toContain('checking this client');

    pending.resolve({ available: true, biometric: true });
    await settled();
    expect(text(host)).toContain('not enrolled');
    expect(text(host)).not.toContain('checking this client');
  });

  it('draws an enrolled client with the gesture line and its device name', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host, platform } = open({
      wire: wireWith(UNLOCKED, [
        enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
      ]),
    });
    await settled();

    const row = [...host.querySelectorAll<HTMLElement>('.rowcard')][1];
    expect(text(row ?? host)).toContain('enrolled');
    expect(text(row ?? host)).toContain('the gesture unlocks the vault here');
    expect(text(row ?? host)).toContain('Chrome on macOS (3f2a9c1b)');
    expect(button(host, 'unlock'), 'an open vault has no unlock press').toBeNull();
    expect(button(host, 'enrol this client')).toBeNull();
    expect(
      platform.calls.some((call) => call.method === 'biometricAvailability'),
      'the gate was read on mount',
    ).toBe(true);
  });

  it('offers unlock only while an enrolled client faces a locked vault', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host } = open({
      wire: wireWith(LOCKED, [enrolment(LOCAL_ID, 'macOS app (7d1e4f20)', [{ purpose: 'vault' }])]),
    });
    await settled();

    expect(button(host, 'unlock')).not.toBeNull();
    expect(text(host)).toContain('macOS app (7d1e4f20)');
  });

  it('names the fallback device name and never claims a missing row when the list read failed', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host } = open({
      wire: {
        ...wireWith(UNLOCKED),
        biometric: { outcome: 'failed', value: 'the table is down' },
      },
      platform: { biometricDeviceName: () => 'this device (11111111)' },
    });
    await settled();

    expect(text(host)).toContain('enrolled');
    expect(text(host)).toContain('this device (11111111)');
    expect(text(host), 'a failed read never claims the server row is gone').not.toContain(
      'the server has no row',
    );
  });

  it('reads an enrolled client whose server row is gone, and offers enrol again', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host } = open({ wire: wireWith(LOCKED, []) });
    await settled();

    expect(text(host)).toContain('enrolled here');
    expect(text(host)).toContain('the server has no row - enrol again');
    const again = button(host, 'enrol again');
    expect(again).not.toBeNull();
    again?.click();
    flushSync();
    expect(text(host)).toContain('unlock to enrol this client');
  });

  it('draws the unavailable state and keeps the password unlock while locked', async () => {
    const { host } = open({
      wire: wireWith(LOCKED),
      platform: {
        biometricAvailability: () =>
          Promise.resolve({
            available: false,
            biometric: false,
            reason: 'no biometric is enrolled on this device',
          }),
      },
    });
    await settled();

    expect(text(host)).toContain('unavailable');
    expect(text(host)).toContain(
      "cannot use this device's gesture: no biometric is enrolled on this device",
    );
    expect(button(host, 'enrol this client')).toBeNull();
    expect(button(host, 'unlock')).not.toBeNull();
  });

  it('draws the enrolling state with its action disabled while the press runs', async () => {
    const pending = deferred<void>();
    const { host } = open({
      platform: { biometricStore: () => pending.promise },
    });
    await settled();

    button(host, 'enrol this client')?.click();
    flushSync();

    expect(text(host)).toContain('enrolling');
    expect(text(host)).toContain('enrolling this client');
    const action = button(host, 'enrol this client');
    expect(action?.disabled, 'the enrol action is disabled in flight').toBe(true);

    pending.resolve();
    await settled();
  });

  it('draws a failed enrolment in the bad tone with the retry press', async () => {
    const { host } = open({
      platform: {
        biometricStore: () => Promise.reject(new Error('the keychain refused the item')),
      },
    });
    await settled();

    button(host, 'enrol this client')?.click();
    await until(() => text(host).includes('the enrolment did not land'), 'the failed state');

    expect(text(host)).toContain('not enrolled');
    expect(text(host)).toContain('the enrolment did not land: the keychain refused the item');
    expect(host.querySelector('.rmeta.bad')).not.toBeNull();
    expect(button(host, 'enrol again')).not.toBeNull();
  });
});

describe('the clients block', () => {
  it('draws the empty list as the dashed box and keeps the count at zero', async () => {
    const { host } = open({ wire: wireWith(UNLOCKED, []) });
    await settled();

    expect(host.querySelector('.hd4 .ct')?.textContent).toBe('0');
    const empty = host.querySelector<HTMLElement>('.empty');
    expect(empty).not.toBeNull();
    expect(empty?.querySelector('.emark svg')).not.toBeNull();
    expect(text(empty ?? host)).toContain('No client has enrolled');
    expect(text(empty ?? host)).toContain(
      "Enrol this client while the vault is unlocked; later starts can unlock the vault with this device's gesture instead of the password.",
    );
    expect(host.querySelector('.clients-card')).toBeNull();
  });

  it('draws an unreadable list in the bad tone, hides the count and drops the row-gone claim', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host } = open({
      wire: {
        ...wireWith(UNLOCKED),
        biometric: { outcome: 'failed', value: 'the table is down' },
      },
    });
    await settled();

    expect(text(host)).toContain('The enrolment list could not be read: the table is down');
    expect(host.querySelector('.refusal')).not.toBeNull();
    expect(host.querySelector('.hd4 .ct'), 'the count is omitted').toBeNull();
    expect(host.querySelector('.clients-card')).toBeNull();
    expect(host.querySelector('.empty')).toBeNull();
    expect(text(host)).not.toContain('the server has no row');
  });

  it('draws each client with its purposes, stamps, this-client chip and revoke labels', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host } = open({
      wire: wireWith(UNLOCKED, [
        enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [
          { purpose: 'vault', usedSecs: 300 },
          { purpose: 'sso', usedSecs: null },
        ]),
        enrolment('other-id', 'macOS app (7d1e4f20)', [{ purpose: 'vault', usedSecs: 7_200 }]),
      ]),
    });
    await settled();

    expect(host.querySelector('.hd4 .ct')?.textContent).toBe('2');
    const cards = [...host.querySelectorAll<HTMLElement>('.client')];
    expect(cards).toHaveLength(2);
    const mine = cards[0];
    const other = cards[1];
    expect(text(mine ?? host)).toContain('Chrome on macOS (3f2a9c1b)');
    expect(mine?.querySelector('.mine')?.textContent).toBe('this client');
    expect(text(mine ?? host)).toContain('enrolled 2h ago');
    expect([...(mine?.querySelectorAll('.pcode') ?? [])].map((p) => p.textContent)).toEqual([
      'vault',
      'sso',
    ]);
    expect([...(mine?.querySelectorAll('.use') ?? [])].map((p) => p.textContent)).toEqual([
      'last used 5m ago',
      'never used',
    ]);
    const revokes = [...(mine?.querySelectorAll<HTMLButtonElement>('.rev') ?? [])];
    expect(revokes.map((entry) => entry.getAttribute('aria-label'))).toEqual([
      'revoke vault on Chrome on macOS (3f2a9c1b)',
      'revoke sso on Chrome on macOS (3f2a9c1b)',
    ]);
    expect(other?.querySelector('.mine')).toBeNull();
    expect(text(other ?? host)).toContain('macOS app (7d1e4f20)');
    expect(text(other ?? host)).toContain('last used 2h ago');
    expect(text(host)).toContain(
      'A revoked device falls back to the Vaultwarden password on its next start until someone enrols it again.',
    );
    expect(host.querySelector('.note code')?.textContent).toBe('forge.toml');
  });

  it('puts the busy word in the revoke press accessible name and marks aria-busy', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const own = enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]);
    const other = enrolment('other-id', 'macOS app (7d1e4f20)', [{ purpose: 'vault' }]);
    const { host, setWire } = openLive(wireWith(UNLOCKED, [own, other]));
    await settled();

    const revokes = (): HTMLButtonElement[] => [
      ...host.querySelectorAll<HTMLButtonElement>('.clients-card button.rev'),
    ];
    expect(revokes()[0]?.getAttribute('aria-busy')).toBeNull();
    expect(revokes()[0]?.getAttribute('aria-label')).toBe(
      'revoke vault on Chrome on macOS (3f2a9c1b)',
    );

    revokes()[1]?.click();
    await settled();

    const busy = revokes().find((entry) => entry.textContent === 'revoking...');
    expect(busy, 'the pressed row draws its busy label').not.toBeUndefined();
    expect(busy?.getAttribute('aria-busy')).toBe('true');
    expect(busy?.getAttribute('aria-label')).toBe('revoking vault on macOS app (7d1e4f20)');
    const idle = revokes().find((entry) => entry.textContent === 'revoke');
    expect(idle?.getAttribute('aria-busy'), 'the other row is not busy').toBeNull();
    expect(idle?.getAttribute('aria-label')).toBe('revoke vault on Chrome on macOS (3f2a9c1b)');

    setWire(wireWith(UNLOCKED, [own]));
    await settled();
    expect(revokes()[0]?.getAttribute('aria-busy')).toBeNull();
    expect(revokes()[0]?.getAttribute('aria-label')).toBe(
      'revoke vault on Chrome on macOS (3f2a9c1b)',
    );
  });

  it('keeps the pressed revoke focusable and guards every other control while revoking', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const own = enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]);
    const other = enrolment('other-id', 'macOS app (7d1e4f20)', [{ purpose: 'vault' }]);
    const { host, dispatched, setWire } = openLive(wireWith(LOCKED, [own, other]));
    await settled();

    const cards = (): HTMLElement[] => [...host.querySelectorAll<HTMLElement>('.client')];
    const otherRevoke = cards()[1]?.querySelector<HTMLButtonElement>('button.rev');
    if (otherRevoke === null || otherRevoke === undefined) throw new Error('no revoke press');
    otherRevoke.focus();
    otherRevoke.click();
    flushSync();

    expect(document.activeElement, 'the pressed press keeps the keyboard').toBe(otherRevoke);
    expect(otherRevoke.disabled, 'the press is not natively disabled').toBe(false);
    expect(otherRevoke.getAttribute('aria-disabled'), 'the busy press is aria-disabled').toBe(
      'true',
    );
    expect(otherRevoke.getAttribute('aria-busy')).toBe('true');

    const ownRevoke = cards()[0]?.querySelector<HTMLButtonElement>('button.rev');
    expect(ownRevoke?.disabled, 'another revoke press is not natively disabled').toBe(false);
    expect(ownRevoke?.getAttribute('aria-disabled')).toBe('true');
    ownRevoke?.click();
    await settled();
    expect(dispatched, 'a guarded revoke press sends nothing').toHaveLength(1);

    const unlock = button(host, 'unlock');
    expect(unlock?.disabled, 'the row action is not natively disabled').toBe(false);
    expect(unlock?.getAttribute('aria-disabled')).toBe('true');
    unlock?.click();
    await settled();
    expect(host.querySelector('form.vform'), 'a guarded row action opens nothing').toBeNull();
    expect(text(host)).not.toContain('unlock the vault');

    setWire(wireWith(LOCKED, [own]));
    await settled();
    expect(button(host, 'revoking...')).toBeNull();
  });

  it('moves focus to the clients heading when the revoking row leaves', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const own = enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]);
    const other = enrolment('other-id', 'macOS app (7d1e4f20)', [{ purpose: 'vault' }]);
    const { host, setWire } = openLive(wireWith(UNLOCKED, [own, other]));
    await settled();
    const heading = (): HTMLElement | null =>
      [...host.querySelectorAll<HTMLElement>('h2.hd4')][1] ?? null;
    expect(heading()?.getAttribute('tabindex'), 'the clients heading can take focus').toBe('-1');

    const otherRevoke = [
      ...host.querySelectorAll<HTMLElement>('.client'),
    ][1]?.querySelector<HTMLButtonElement>('button.rev');
    otherRevoke?.focus();
    otherRevoke?.click();
    await settled();
    expect(document.activeElement).toBe(otherRevoke);

    setWire(wireWith(UNLOCKED, [own]));
    await settled();
    expect(button(host, 'revoking...')).toBeNull();
    expect(document.activeElement, 'the keyboard lands on the clients heading').toBe(heading());
  });

  it('does not steal focus when the revoking row did not hold it', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const own = enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]);
    const other = enrolment('other-id', 'macOS app (7d1e4f20)', [{ purpose: 'vault' }]);
    const { host, setWire } = openLive(wireWith(UNLOCKED, [own, other]));
    await settled();

    const otherRevoke = [
      ...host.querySelectorAll<HTMLElement>('.client'),
    ][1]?.querySelector<HTMLButtonElement>('button.rev');
    otherRevoke?.click();
    await settled();
    expect(document.activeElement).toBe(document.body);

    setWire(wireWith(UNLOCKED, [own]));
    await settled();
    expect(button(host, 'revoking...')).toBeNull();
    expect(document.activeElement, 'focus stays where it was').toBe(document.body);
  });

  it('moves focus to the clients heading when the revoke row leaves after the answer timer', async () => {
    vi.useFakeTimers();
    try {
      globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
      const own = enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]);
      const other = enrolment('other-id', 'macOS app (7d1e4f20)', [{ purpose: 'vault' }]);
      const { host, setWire } = openLive(wireWith(LOCKED, [own, other]));
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      const heading = (): HTMLElement | null =>
        [...host.querySelectorAll<HTMLElement>('h2.hd4')][1] ?? null;

      const ownRevoke = host.querySelector<HTMLButtonElement>('.client button.rev');
      ownRevoke?.focus();
      ownRevoke?.click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      await vi.advanceTimersByTimeAsync(15_000);
      flushSync();
      expect(button(host, 'revoking...')).toBeNull();
      expect(clientsRefusal(host)).toBe('the revoke did not answer');

      setWire(wireWith(LOCKED, [other]));
      await settleTimers(() => button(host, 'enrol this client') !== null, 'the late fold cleanup');

      expect(document.activeElement, 'the keyboard lands on the clients heading').toBe(heading());
    } finally {
      vi.useRealTimers();
    }
  });

  it('moves focus to the clients heading when the list turns failed under a pending revoke', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const own = enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]);
    const other = enrolment('other-id', 'macOS app (7d1e4f20)', [{ purpose: 'vault' }]);
    const { host, setWire } = openLive(wireWith(LOCKED, [own, other]));
    await settled();
    const heading = (): HTMLElement | null =>
      [...host.querySelectorAll<HTMLElement>('h2.hd4')][1] ?? null;

    const otherRevoke = [
      ...host.querySelectorAll<HTMLElement>('.client'),
    ][1]?.querySelector<HTMLButtonElement>('button.rev');
    otherRevoke?.focus();
    otherRevoke?.click();
    await settled();
    expect(document.activeElement).toBe(otherRevoke);

    setWire({
      ...wireWith(LOCKED, [own, other]),
      biometric: { outcome: 'failed', value: 'the table is down' },
    });
    await settled();

    expect(
      host.querySelector('.clients-card'),
      'the card with the pressed row unmounted',
    ).toBeNull();
    expect(document.activeElement, 'the keyboard lands on the clients heading').toBe(heading());
  });

  it('clears the busy name and aria-busy when the revoke is refused', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host, emit } = open({
      wire: wireWith(LOCKED, [
        enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
      ]),
    });
    await settled();

    host.querySelector<HTMLButtonElement>('.client button.rev')?.click();
    await settled();
    expect(host.querySelector('.client button.rev')?.getAttribute('aria-busy')).toBe('true');

    emit({ kind: 'error', what: 'dispatch', why: 'refused', seat: null });
    await settled();
    const rev = host.querySelector<HTMLButtonElement>('.client button.rev');
    expect(rev?.textContent).toBe('revoke');
    expect(rev?.getAttribute('aria-busy')).toBeNull();
    expect(rev?.getAttribute('aria-label')).toBe('revoke vault on Chrome on macOS (3f2a9c1b)');
  });

  it('draws the refusal and keeps the local record when a revoke press throws', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host, platform } = open({
      wire: wireWith(LOCKED, [
        enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
      ]),
      dispatch: () => {
        throw new Error('the socket is not open');
      },
    });
    await settled();
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      expect(() =>
        host.querySelector<HTMLButtonElement>('.client button.rev')?.click(),
      ).not.toThrow();
      await settled();

      expect(clientsRefusal(host)).toBe('the socket is not open');
      expect(
        warned.mock.calls.some((call) => String(call[0]).includes('the revoke was not sent')),
        'the closed socket is reported',
      ).toBe(true);
      expect(button(host, 'revoking...'), 'the failed send clears its pending state').toBeNull();
      expect(
        globalThis.localStorage.getItem(ENROLMENT_KEY),
        'the minted id survives a send that never crossed',
      ).toBe(LOCAL_ID);
      expect(
        platform.calls.some((call) => call.method === 'biometricRemove'),
        'the gate record survives a send that never crossed',
      ).toBe(false);
      expect(forget.material, 'held material is kept for the retry').not.toHaveBeenCalled();
      expect(forget.rotation, 'the kept rotation is kept for the retry').not.toHaveBeenCalled();
      expect(text(host)).toContain('enrolled');
    } finally {
      warned.mockRestore();
    }
  });

  it('draws the revoke busy status when the list turns failed', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const own = enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]);
    const other = enrolment('other-id', 'macOS app (7d1e4f20)', [{ purpose: 'vault' }]);
    const { host, setWire } = openLive(wireWith(UNLOCKED, [own, other]));
    await settled();
    const otherRevoke = [
      ...host.querySelectorAll<HTMLElement>('.client'),
    ][1]?.querySelector<HTMLButtonElement>('button.rev');
    otherRevoke?.click();
    await settled();
    expect(button(host, 'revoking...')).not.toBeNull();

    setWire({
      ...wireWith(UNLOCKED, [own, other]),
      biometric: { outcome: 'failed', value: 'the table is down' },
    });
    await settled();

    const clients = [...host.querySelectorAll<HTMLElement>('section.block')][1];
    expect(clients?.querySelector('.clients-card'), 'the pressed row is gone').toBeNull();
    expect(button(host, 'revoking...'), 'and so is its busy button').toBeNull();
    const status = clients?.querySelector<HTMLElement>('[role="status"]');
    expect(status, 'the status line draws in its place').not.toBeNull();
    expect(text(status ?? host), 'and names the pending revoke').toBe('revoking vault...');
  });

  it('draws a revoke refusal alert when the list read is failed', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const own = enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]);
    const { host, emit, setWire } = openLive(wireWith(LOCKED, [own]));
    await settled();
    host.querySelector<HTMLButtonElement>('.client button.rev')?.click();
    await settled();
    setWire({
      ...wireWith(LOCKED, [own]),
      biometric: { outcome: 'failed', value: 'the table is down' },
    });
    await settled();

    emit({
      kind: 'error',
      what: 'dispatch',
      why: 'the connection has not unlocked the vault',
      seat: null,
    });
    await settled();

    const clients = [...host.querySelectorAll<HTMLElement>('section.block')][1];
    const alerts = [...(clients?.querySelectorAll<HTMLElement>('.refusal[role="alert"]') ?? [])];
    expect(alerts.map((alert) => alert.textContent)).toEqual([
      'the connection has not unlocked the vault',
    ]);
    expect(clientsRefusal(host)).toBe('the connection has not unlocked the vault');
    expect(button(host, 'revoking...'), 'the refusal ends the pending revoke').toBeNull();
  });

  it('holds the revoking state on another row until the wire folds the row away', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const own = enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]);
    const other = enrolment('other-id', 'macOS app (7d1e4f20)', [{ purpose: 'vault' }]);
    const { host, dispatched, platform, setWire } = openLive(wireWith(UNLOCKED, [own, other]));
    await settled();

    const otherRevoke = [
      ...host.querySelectorAll<HTMLElement>('.client'),
    ][1]?.querySelector<HTMLButtonElement>('button.rev');
    otherRevoke?.click();
    await settled();

    expect(dispatched).toEqual([{ biometric_revoke: { enrolment: 'other-id', purpose: 'vault' } }]);
    expect(button(host, 'revoking...'), 'the revoke press says it is revoking').not.toBeNull();
    expect(
      globalThis.localStorage.getItem(ENROLMENT_KEY),
      'another device revoke leaves this device id alone',
    ).toBe(LOCAL_ID);
    expect(forget.material).not.toHaveBeenCalled();
    expect(forget.rotation).not.toHaveBeenCalled();
    expect(
      platform.calls.some((call) => call.method === 'biometricRemove'),
      'another device revoke leaves this device record alone',
    ).toBe(false);

    const ownRevoke = [
      ...host.querySelectorAll<HTMLElement>('.client'),
    ][0]?.querySelector<HTMLButtonElement>('button.rev');
    ownRevoke?.click();
    await settled();
    expect(dispatched, 'a second press while one revokes is ignored').toHaveLength(1);

    setWire(wireWith(UNLOCKED, [own]));
    await settled();

    expect(button(host, 'revoking...'), 'the busy label clears when the list folds').toBeNull();
    expect(text(host)).not.toContain('macOS app (7d1e4f20)');
    expect(dispatched).toHaveLength(1);
    expect(forget.material).not.toHaveBeenCalled();
  });

  it('ignores a prompt dispatch refusal while a vault revoke waits', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host, emit } = open({
      wire: wireWith(LOCKED, [
        enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
      ]),
    });
    await settled();
    host.querySelector<HTMLButtonElement>('.client button.rev')?.click();
    await settled();
    expect(button(host, 'revoking...')).not.toBeNull();

    emit({
      kind: 'error',
      what: 'dispatch',
      why: 'prompt refused',
      seat: null,
      dispatch_id: 7,
    });
    flushSync();
    expect(button(host, 'revoking...'), 'the pending revoke stays pending').not.toBeNull();
    expect(host.querySelector('.client button.rev')?.getAttribute('aria-busy')).toBe('true');
    expect(clientsRefusal(host), 'and no refusal draws').toBeNull();

    emit({
      kind: 'error',
      what: 'dispatch',
      why: 'the revoke was refused',
      seat: null,
      dispatch_id: null,
    });
    await settled();
    expect(button(host, 'revoking...'), 'a real revoke refusal settles it').toBeNull();
    expect(clientsRefusal(host)).toBe('the revoke was refused');
  });

  it('draws the refusal error frame and skips the local cleanup', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host, platform, emit } = open({
      wire: wireWith(LOCKED, [
        enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
      ]),
    });
    await settled();

    host.querySelector<HTMLButtonElement>('.client button.rev')?.click();
    await settled();
    expect(button(host, 'revoking...')).not.toBeNull();

    emit({
      kind: 'error',
      what: 'dispatch',
      why: 'another seat refused',
      seat: { org: 'Busytools', project: 'forge', label: 'thread' },
    });
    flushSync();
    expect(clientsRefusal(host), 'a refusal naming a seat is not this revoke').toBeNull();
    expect(button(host, 'revoking...')).not.toBeNull();

    emit({
      kind: 'error',
      what: 'dispatch',
      why: 'the connection has not unlocked the vault',
      seat: null,
    });
    await settled();

    expect(clientsRefusal(host)).toBe('the connection has not unlocked the vault');
    expect(button(host, 'revoking...'), 'the refusal ends the pending revoke').toBeNull();
    expect(globalThis.localStorage.getItem(ENROLMENT_KEY)).toBe(LOCAL_ID);
    expect(
      platform.calls.some((call) => call.method === 'biometricRemove'),
      'a refused revoke keeps the gate record',
    ).toBe(false);
    expect(forget.material).not.toHaveBeenCalled();
    expect(forget.rotation).not.toHaveBeenCalled();
    expect(text(host)).toContain('enrolled');
  });

  it("cleans up this client's own record only after the wire folds the row away", async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host, dispatched, platform, setWire } = openLive(
      wireWith(LOCKED, [enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }])]),
    );
    await settled();

    host.querySelector<HTMLButtonElement>('.client button.rev')?.click();
    await settled();

    expect(dispatched).toEqual([{ biometric_revoke: { enrolment: LOCAL_ID, purpose: 'vault' } }]);
    expect(button(host, 'revoking...'), 'the press holds until the wire folds').not.toBeNull();
    expect(
      globalThis.localStorage.getItem(ENROLMENT_KEY),
      'the id survives until the server row is gone',
    ).toBe(LOCAL_ID);
    expect(
      platform.calls.some((call) => call.method === 'biometricRemove'),
      'the gate record is not dropped before the wire answers',
    ).toBe(false);
    expect(forget.material).not.toHaveBeenCalled();
    expect(forget.rotation).not.toHaveBeenCalled();
    const row = [...host.querySelectorAll<HTMLElement>('.rowcard')][1];
    expect(text(row ?? host)).toContain('enrolled');
    expect(
      host.querySelector('.client .mine'),
      'the list still draws the row until folded',
    ).not.toBeNull();

    setWire(wireWith(LOCKED, []));
    await settled();

    expect(forget.material, 'held material is forgotten with the folded row').toHaveBeenCalled();
    expect(
      forget.rotation,
      'any kept rotation is forgotten with the folded row',
    ).toHaveBeenCalled();
    expect(
      platform.calls.some((call) => call.method === 'biometricRemove' && call.args[0] === 'vault'),
      'the gate record is dropped with the folded row',
    ).toBe(true);
    expect(
      globalThis.localStorage.getItem(ENROLMENT_KEY),
      'the minted enrolment id is forgotten with the record',
    ).toBeNull();
    const clientRow = [...host.querySelectorAll<HTMLElement>('.rowcard')][1];
    expect(text(clientRow ?? host)).toContain('not enrolled');
    expect(button(host, 'enrol this client'), 'the row offers enrol').not.toBeNull();
    expect(button(host, 'unlock'), 'the gesture unlock press is gone').toBeNull();
    expect(button(host, 'revoking...')).toBeNull();
    expect(text(host)).toContain('No client has enrolled');
  });

  it('clears the pending revoke and draws a neutral refusal when no answer arrives', async () => {
    vi.useFakeTimers();
    try {
      globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
      const { host, dispatched, platform } = openLive(
        wireWith(LOCKED, [
          enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
        ]),
      );
      await vi.advanceTimersByTimeAsync(0);
      flushSync();

      host.querySelector<HTMLButtonElement>('.client button.rev')?.click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      expect(dispatched).toHaveLength(1);
      expect(button(host, 'revoking...')).not.toBeNull();

      await vi.advanceTimersByTimeAsync(15_000);
      flushSync();

      expect(button(host, 'revoking...'), 'the fallback clears the pending state').toBeNull();
      expect(clientsRefusal(host)).toBe('the revoke did not answer');
      expect(globalThis.localStorage.getItem(ENROLMENT_KEY)).toBe(LOCAL_ID);
      expect(forget.material).not.toHaveBeenCalled();
      expect(platform.calls.some((call) => call.method === 'biometricRemove')).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it('runs the owed own-device cleanup when the wire folds the row after the revoke timer', async () => {
    vi.useFakeTimers();
    try {
      globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
      const { host, platform, setWire } = openLive(
        wireWith(LOCKED, [
          enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
        ]),
      );
      await vi.advanceTimersByTimeAsync(0);
      flushSync();

      host.querySelector<HTMLButtonElement>('.client button.rev')?.click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      await vi.advanceTimersByTimeAsync(15_000);
      flushSync();
      expect(clientsRefusal(host)).toBe('the revoke did not answer');

      setWire(wireWith(LOCKED, []));
      await settleTimers(
        () => forget.material.mock.calls.length > 0 && button(host, 'enrol this client') !== null,
        'the late fold cleanup',
      );

      expect(forget.material, 'held material is forgotten on the late fold').toHaveBeenCalled();
      expect(forget.rotation, 'the kept rotation is forgotten too').toHaveBeenCalled();
      expect(
        platform.calls.some(
          (call) => call.method === 'biometricRemove' && call.args[0] === 'vault',
        ),
        'the gate record is dropped on the late fold',
      ).toBe(true);
      expect(
        globalThis.localStorage.getItem(ENROLMENT_KEY),
        'the minted enrolment id is forgotten',
      ).toBeNull();
      const clientRow = [...host.querySelectorAll<HTMLElement>('.rowcard')][1];
      expect(text(clientRow ?? host)).toContain('not enrolled');
      expect(button(host, 'enrol this client')).not.toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it('keeps this client record when an own revoke is refused after the answer timer', async () => {
    vi.useFakeTimers();
    try {
      globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
      const { host, platform, emit, setWire } = openLive(
        wireWith(LOCKED, [
          enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
        ]),
      );
      await vi.advanceTimersByTimeAsync(0);
      flushSync();

      host.querySelector<HTMLButtonElement>('.client button.rev')?.click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      await vi.advanceTimersByTimeAsync(15_000);
      flushSync();
      expect(clientsRefusal(host)).toBe('the revoke did not answer');

      emit({
        kind: 'error',
        what: 'dispatch',
        why: 'the connection has not unlocked the vault',
        seat: null,
      });
      flushSync();
      expect(clientsRefusal(host), 'the refusal replaces the timeout sentence').toBe(
        'the connection has not unlocked the vault',
      );
      setWire(wireWith(LOCKED, []));
      await settleTimers(
        () => button(host, 'enrol again') !== null,
        'the list to draw the gone row',
      );

      expect(globalThis.localStorage.getItem(ENROLMENT_KEY)).toBe(LOCAL_ID);
      expect(forget.material).not.toHaveBeenCalled();
      expect(forget.rotation).not.toHaveBeenCalled();
      expect(
        platform.calls.some((call) => call.method === 'biometricRemove'),
        'a refused revoke keeps the gate record',
      ).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it('keeps the owed own-device cleanup standing when another row is refused after the timer', async () => {
    vi.useFakeTimers();
    try {
      globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
      const own = enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]);
      const other = enrolment('other-id', 'macOS app (7d1e4f20)', [{ purpose: 'vault' }]);
      const { host, platform, emit, setWire } = openLive(wireWith(LOCKED, [own, other]));
      await vi.advanceTimersByTimeAsync(0);
      flushSync();

      host.querySelector<HTMLButtonElement>('.client button.rev')?.click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      await vi.advanceTimersByTimeAsync(15_000);
      flushSync();
      expect(clientsRefusal(host)).toBe('the revoke did not answer');

      const otherRevoke = [
        ...host.querySelectorAll<HTMLElement>('.client'),
      ][1]?.querySelector<HTMLButtonElement>('button.rev');
      otherRevoke?.click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      expect(button(host, 'revoking...')).not.toBeNull();

      emit({
        kind: 'error',
        what: 'dispatch',
        why: 'the connection has not unlocked the vault',
        seat: null,
      });
      flushSync();

      setWire(wireWith(LOCKED, [other]));
      await settleTimers(
        () => forget.material.mock.calls.length > 0 && button(host, 'enrol this client') !== null,
        'the owed cleanup after the own fold',
      );

      expectOwnCleanupRan(host, platform);
    } finally {
      vi.useRealTimers();
    }
  });

  it('keeps the owed own-device cleanup standing when another row folds away', async () => {
    vi.useFakeTimers();
    try {
      globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
      const own = enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]);
      const other = enrolment('other-id', 'macOS app (7d1e4f20)', [{ purpose: 'vault' }]);
      const { host, platform, setWire } = openLive(wireWith(LOCKED, [own, other]));
      await vi.advanceTimersByTimeAsync(0);
      flushSync();

      host.querySelector<HTMLButtonElement>('.client button.rev')?.click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      await vi.advanceTimersByTimeAsync(15_000);
      flushSync();
      expect(clientsRefusal(host)).toBe('the revoke did not answer');

      const otherRevoke = [
        ...host.querySelectorAll<HTMLElement>('.client'),
      ][1]?.querySelector<HTMLButtonElement>('button.rev');
      otherRevoke?.click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      expect(button(host, 'revoking...')).not.toBeNull();

      setWire(wireWith(LOCKED, [own]));
      await settleTimers(() => button(host, 'revoking...') === null, 'the other row to fold away');

      expect(
        globalThis.localStorage.getItem(ENROLMENT_KEY),
        'the own record waits for its own fold',
      ).toBe(LOCAL_ID);
      expect(
        host.querySelector('.client .mine'),
        'the own row stays drawn while the other row folds',
      ).not.toBeNull();
      expect(forget.material).not.toHaveBeenCalled();
      expect(forget.rotation).not.toHaveBeenCalled();
      expect(
        platform.calls.some((call) => call.method === 'biometricRemove'),
        'the other row folding away leaves the own gate record',
      ).toBe(false);

      setWire(wireWith(LOCKED, []));
      await settleTimers(
        () => forget.material.mock.calls.length > 0 && button(host, 'enrol this client') !== null,
        'the owed cleanup after the own fold',
      );

      expectOwnCleanupRan(host, platform);
      expect(forget.material).toHaveBeenCalledTimes(1);
      expect(forget.rotation).toHaveBeenCalledTimes(1);
      expect(
        platform.calls.filter(
          (call) => call.method === 'biometricRemove' && call.args[0] === 'vault',
        ),
      ).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it('runs the owed own-device cleanup when a refused repeat press names the same row', async () => {
    vi.useFakeTimers();
    try {
      globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
      const { host, platform, emit, setWire } = openLive(
        wireWith(LOCKED, [
          enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
        ]),
      );
      await vi.advanceTimersByTimeAsync(0);
      flushSync();

      host.querySelector<HTMLButtonElement>('.client button.rev')?.click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      await vi.advanceTimersByTimeAsync(15_000);
      flushSync();
      expect(clientsRefusal(host)).toBe('the revoke did not answer');

      host.querySelector<HTMLButtonElement>('.client button.rev')?.click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      expect(button(host, 'revoking...')).not.toBeNull();

      emit({
        kind: 'error',
        what: 'dispatch',
        why: 'the connection has not unlocked the vault',
        seat: null,
      });
      flushSync();
      expect(clientsRefusal(host)).toBe('the connection has not unlocked the vault');
      expect(
        button(host, 'revoking...'),
        'the refused repeat press settles its own pending state',
      ).toBeNull();

      setWire(wireWith(LOCKED, []));
      await settleTimers(
        () => forget.material.mock.calls.length > 0 && button(host, 'enrol this client') !== null,
        'the owed cleanup after the own fold',
      );

      expectOwnCleanupRan(host, platform);
    } finally {
      vi.useRealTimers();
    }
  });

  it('cleans up this client once when a repeat own revoke folds after the first press timed out', async () => {
    vi.useFakeTimers();
    try {
      globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
      const { host, platform, setWire } = openLive(
        wireWith(LOCKED, [
          enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
        ]),
      );
      await vi.advanceTimersByTimeAsync(0);
      flushSync();

      host.querySelector<HTMLButtonElement>('.client button.rev')?.click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      await vi.advanceTimersByTimeAsync(15_000);
      flushSync();
      expect(clientsRefusal(host)).toBe('the revoke did not answer');

      host.querySelector<HTMLButtonElement>('.client button.rev')?.click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      expect(button(host, 'revoking...'), 'the repeat press holds').not.toBeNull();

      setWire(wireWith(LOCKED, []));
      await settleTimers(
        () => forget.material.mock.calls.length > 0 && button(host, 'enrol this client') !== null,
        'the repeat fold cleanup',
      );
      // Extra drain turns let a second cleanup from the owed record surface (under the old double-cleanup code) so the times(1) assertions catch it.
      for (let turn = 0; turn < 8; turn += 1) {
        await vi.advanceTimersByTimeAsync(0);
        flushSync();
      }

      expect(forget.material).toHaveBeenCalledTimes(1);
      expect(forget.rotation).toHaveBeenCalledTimes(1);
      expect(
        platform.calls.filter(
          (call) => call.method === 'biometricRemove' && call.args[0] === 'vault',
        ),
      ).toHaveLength(1);
      expect(globalThis.localStorage.getItem(ENROLMENT_KEY)).toBeNull();
      const clientRow = [...host.querySelectorAll<HTMLElement>('.rowcard')][1];
      expect(text(clientRow ?? host)).toContain('not enrolled');
      expect(button(host, 'enrol this client')).not.toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it('runs the owed own-device cleanup once when a repeat own revoke times out', async () => {
    vi.useFakeTimers();
    try {
      globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
      const { host, platform, setWire } = openLive(
        wireWith(LOCKED, [
          enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
        ]),
      );
      await vi.advanceTimersByTimeAsync(0);
      flushSync();

      host.querySelector<HTMLButtonElement>('.client button.rev')?.click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      await vi.advanceTimersByTimeAsync(15_000);
      flushSync();
      expect(clientsRefusal(host)).toBe('the revoke did not answer');
      expect(button(host, 'revoking...'), 'the first timeout clears the pending press').toBeNull();

      host.querySelector<HTMLButtonElement>('.client button.rev')?.click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      expect(button(host, 'revoking...'), 'the repeat press holds').not.toBeNull();
      await vi.advanceTimersByTimeAsync(15_000);
      flushSync();

      expect(button(host, 'revoking...'), 'the repeat timeout clears its pending press').toBeNull();
      expect(clientsRefusal(host), 'the repeat timeout redraws the refusal').toBe(
        'the revoke did not answer',
      );
      expect(host.querySelector('.client .mine'), 'the own row is still drawn').not.toBeNull();
      expect(globalThis.localStorage.getItem(ENROLMENT_KEY)).toBe(LOCAL_ID);
      expect(forget.material).not.toHaveBeenCalled();

      setWire(wireWith(LOCKED, []));
      await settleTimers(
        () => forget.material.mock.calls.length > 0 && button(host, 'enrol this client') !== null,
        'the owed cleanup after the repeat timeout fold',
      );

      expectOwnCleanupRan(host, platform);
      expect(forget.material).toHaveBeenCalledTimes(1);
      expect(forget.rotation).toHaveBeenCalledTimes(1);
      expect(
        platform.calls.filter(
          (call) => call.method === 'biometricRemove' && call.args[0] === 'vault',
        ),
      ).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it('does nothing local when another device revoke times out and its row folds away', async () => {
    vi.useFakeTimers();
    try {
      globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
      const own = enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]);
      const other = enrolment('other-id', 'macOS app (7d1e4f20)', [{ purpose: 'vault' }]);
      const { host, platform, setWire } = openLive(wireWith(UNLOCKED, [own, other]));
      await vi.advanceTimersByTimeAsync(0);
      flushSync();

      const otherRevoke = [
        ...host.querySelectorAll<HTMLElement>('.client'),
      ][1]?.querySelector<HTMLButtonElement>('button.rev');
      otherRevoke?.click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      await vi.advanceTimersByTimeAsync(15_000);
      flushSync();
      expect(button(host, 'revoking...')).toBeNull();
      expect(clientsRefusal(host)).toBe('the revoke did not answer');

      setWire(wireWith(UNLOCKED, [own]));
      await settleTimers(
        () => !text(host).includes('macOS app (7d1e4f20)'),
        'the folded row to leave the list',
      );

      expect(globalThis.localStorage.getItem(ENROLMENT_KEY)).toBe(LOCAL_ID);
      expect(forget.material).not.toHaveBeenCalled();
      expect(forget.rotation).not.toHaveBeenCalled();
      expect(platform.calls.some((call) => call.method === 'biometricRemove')).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it('revokes another device without touching this device record', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const own = enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]);
    const other = enrolment('other-id', 'macOS app (7d1e4f20)', [{ purpose: 'vault' }]);
    const { host, dispatched, platform, setWire } = openLive(wireWith(UNLOCKED, [own, other]));
    await settled();

    const otherRevoke = [
      ...host.querySelectorAll<HTMLElement>('.client'),
    ][1]?.querySelector<HTMLButtonElement>('button.rev');
    otherRevoke?.click();
    await settled();

    expect(dispatched).toEqual([{ biometric_revoke: { enrolment: 'other-id', purpose: 'vault' } }]);
    setWire(wireWith(UNLOCKED, [own]));
    await settled();
    expect(
      platform.calls.some((call) => call.method === 'biometricRemove'),
      'another device revoke leaves this device record alone',
    ).toBe(false);
    expect(forget.material).not.toHaveBeenCalled();
    expect(forget.rotation).not.toHaveBeenCalled();
  });

  it('leaves the local record alone when revoking another purpose on this client', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host, dispatched, platform } = open({
      wire: wireWith(LOCKED, [
        enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'sso' }]),
      ]),
    });
    await settled();

    host.querySelector<HTMLButtonElement>('.client button.rev')?.click();
    await settled();

    expect(dispatched).toEqual([{ biometric_revoke: { enrolment: LOCAL_ID, purpose: 'sso' } }]);
    expect(platform.calls.some((call) => call.method === 'biometricRemove')).toBe(false);
    expect(forget.material).not.toHaveBeenCalled();
    expect(forget.rotation).not.toHaveBeenCalled();
  });
});

describe('stale refusals', () => {
  it("clears the lock refusal when the wire's lock state changes", async () => {
    const { host, setWire } = openLive(wireWith(UNLOCKED, []), {
      dispatch: () => {
        throw new Error('the socket is not open');
      },
    });
    await settled();
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      button(host, 'lock')?.click();
      await settled();
      expect(host.querySelector('section.block .refusal')?.textContent).toBe(
        'the socket is not open',
      );

      setWire(wireWith(UNLOCKED, []));
      await settled();
      expect(
        host.querySelector('section.block .refusal')?.textContent,
        'a wire with the same lock state keeps the refusal',
      ).toBe('the socket is not open');

      setWire(wireWith(LOCKED, []));
      await settled();
      expect(
        host.querySelector('section.block .refusal'),
        'the lock refusal clears when the lock state moves',
      ).toBeNull();
    } finally {
      warned.mockRestore();
    }
  });

  it("clears the revoke refusal when the wire's biometric list changes", async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const own = enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]);
    const other = enrolment('other-id', 'macOS app (7d1e4f20)', [{ purpose: 'vault' }]);
    const { host, setWire } = openLive(wireWith(LOCKED, [own, other]), {
      dispatch: () => {
        throw new Error('the socket is not open');
      },
    });
    await settled();
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      host.querySelector<HTMLButtonElement>('.client button.rev')?.click();
      await settled();
      expect(clientsRefusal(host)).toBe('the socket is not open');

      setWire(wireWith(LOCKED, [own, other]));
      await settled();
      expect(clientsRefusal(host), 'a wire with the same list keeps the refusal').toBe(
        'the socket is not open',
      );

      setWire(wireWith(LOCKED, [own]));
      await settled();
      expect(clientsRefusal(host), 'the revoke refusal clears when the list changes').toBeNull();
    } finally {
      warned.mockRestore();
    }
  });
});

describe('the page clock', () => {
  it('re-ages the enrolled and last-used stamps as the clock moves', async () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-27T00:00:00Z'));
    try {
      const row = enrolment(LOCAL_ID, 'macOS app', [{ purpose: 'vault', usedSecs: 300 }]);
      const { host, setWire } = openLive(wireWith(UNLOCKED, [row]));
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      expect(text(host)).toContain('enrolled 2h ago');
      expect(text(host)).toContain('last used 5m ago');

      vi.advanceTimersByTime(3 * 3_600 * 1_000);
      setWire(wireWith(LOCKED, [row]));
      flushSync();

      expect(text(host), 'the live page re-ages its rows').toContain('enrolled 5h ago');
      expect(text(host)).toContain('last used 3h ago');

      const controlHost = document.createElement('div');
      document.body.append(controlHost);
      const controlConnection = {
        dispatch: () => Promise.resolve(null),
        claimVaultEnrolment: () => {},
        onMessage: () => () => {},
      } as unknown as Connection;
      const control = mount(VaultPage, {
        target: controlHost,
        props: {
          connection: controlConnection,
          wire: wireWith(LOCKED, [row]),
          mark: null,
        },
      });
      flushSync();
      expect(text(controlHost), 'a fresh mount at the same clock agrees').toContain(
        'enrolled 5h ago',
      );
      void unmount(control);
      controlHost.remove();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe('enrolling this client', () => {
  it('enrols directly when the vault is open, after the material and enrol dispatches', async () => {
    const { host, dispatched, platform } = open({
      wire: wireWith(UNLOCKED, []),
      answers: (command) => {
        const name = commandName(command);
        if (name === 'vault_enrolment_material') return MATERIAL;
        if (name === 'biometric_enrol') return true;
        return null;
      },
    });
    await settled();

    button(host, 'enrol this client')?.click();
    await until(() => text(host).includes('enrolled here'), 'the enrolled state');

    expect(dispatched.map(commandName)).toEqual(['vault_enrolment_material', 'biometric_enrol']);
    const enrolled = dispatched[1] as {
      biometric_enrol: { enrolment: string; device: string; purpose: string; blob: string };
    };
    expect(enrolled.biometric_enrol.enrolment).toMatch(/^[0-9a-f-]{36}$/);
    expect(enrolled.biometric_enrol.device).toBe(
      `Chrome on macOS (${enrolled.biometric_enrol.enrolment.slice(0, 8)})`,
    );
    expect(enrolled.biometric_enrol.purpose).toBe('vault');
    expect(globalThis.localStorage.getItem(ENROLMENT_KEY)).toBe(enrolled.biometric_enrol.enrolment);
    expect(enrolled.biometric_enrol.blob).not.toBe('');
    expect(
      platform.calls.some((call) => call.method === 'biometricStore' && call.args[0] === 'vault'),
      'the wrapping key went to the gate',
    ).toBe(true);
    expect(host.querySelector('form.vform'), 'no form opened for the unlocked press').toBeNull();
    expect(text(host)).toContain('enrolled here');
    expect(text(host)).toContain('the server has no row - enrol again');
  });

  it('opens the enrol form while locked and continues through unlock into enrol', async () => {
    const { host, dispatched } = open({
      wire: wireWith(LOCKED, []),
      answers: (command) => {
        const name = commandName(command);
        if (name === 'vault_unlock') return { outcome: 'unlocked' };
        if (name === 'vault_enrolment_material') return MATERIAL;
        if (name === 'biometric_enrol') return true;
        return null;
      },
    });
    await settled();

    button(host, 'enrol this client')?.click();
    await settled();

    expect(text(host)).toContain('unlock to enrol this client');
    expect(text(host)).toContain(
      'Enrolling binds a key to this device, and the vault must be open to read its material. Enter the Vaultwarden master password; add the 2FA code when your account asks for one.',
    );
    expect(field(host, 'vault-enrol-password').type).toBe('password');
    expect(text(host)).toContain('master password');
    expect(text(host)).toContain('2FA code (optional)');
    expect(field(host, 'vault-enrol-code').getAttribute('placeholder')).toBe('6 digits');
    expect(document.activeElement, 'the keyboard lands in the master password').toBe(
      field(host, 'vault-enrol-password'),
    );
    expect(button(host, 'Unlock and enrol')).not.toBeNull();
    expect(button(host, 'cancel')).not.toBeNull();

    typeInto(field(host, 'vault-enrol-password'), 'open sesame');
    typeInto(field(host, 'vault-enrol-code'), '123456');
    button(host, 'Unlock and enrol')?.click();
    await until(
      () => host.querySelector('form.vform') === null && text(host).includes('enrolled here'),
      'the enrol to finish and the form to close',
    );

    expect(dispatched.map(commandName)).toEqual([
      'vault_unlock',
      'vault_enrolment_material',
      'biometric_enrol',
    ]);
    expect(dispatched[0]).toEqual({
      vault_unlock: { password: 'open sesame', two_factor: '123456' },
    });
    expect(host.querySelector('form.vform'), 'the form closed after enrolling').toBeNull();
  });

  it('draws the working state while the enrol form unlock is in flight', async () => {
    const pending = deferred<unknown>();
    const { host } = open({
      wire: wireWith(LOCKED, []),
      dispatch: (command) =>
        commandName(command) === 'vault_unlock' ? pending.promise : Promise.resolve(null),
    });
    await settled();

    button(host, 'enrol this client')?.click();
    await settled();
    typeInto(field(host, 'vault-enrol-password'), 'open sesame');
    button(host, 'Unlock and enrol')?.click();
    await settled();

    const working = button(host, 'unlocking...');
    expect(working, 'the enrol submit says it is unlocking').not.toBeNull();
    expect(working?.disabled, 'and cannot be pressed twice').toBe(true);

    pending.resolve({ outcome: 'refused', reason: 'The username or password is incorrect.' });
    await settled();
    expect(text(host)).toContain('The username or password is incorrect.');
  });

  it('keeps the enrol form open with the server refusal when the unlock is refused', async () => {
    const { host, dispatched } = open({
      wire: wireWith(LOCKED, []),
      answers: (command) =>
        commandName(command) === 'vault_unlock'
          ? { outcome: 'refused', reason: 'The username or password is incorrect.' }
          : null,
    });
    await settled();

    button(host, 'enrol this client')?.click();
    await tick();
    typeInto(field(host, 'vault-enrol-password'), 'wrong');
    button(host, 'Unlock and enrol')?.click();
    await settled();

    const alert = host.querySelector('form.vform .refusal[role="alert"]');
    expect(alert?.textContent).toBe('The username or password is incorrect.');
    expect(host.querySelector('form.vform')).not.toBeNull();
    expect(dispatched.map(commandName)).toEqual(['vault_unlock']);
  });

  it('keeps the form open asking for the master password when an unlocked press gets no material', async () => {
    const { host, dispatched } = open({
      wire: wireWith(UNLOCKED, []),
      answers: () => null,
    });
    await settled();

    button(host, 'enrol this client')?.click();
    await until(
      () => host.querySelector('form.vform .refusal') !== null,
      'the no-material refusal',
    );

    expect(dispatched.map(commandName)).toEqual(['vault_enrolment_material']);
    expect(host.querySelector('form.vform .refusal')?.textContent).toBe(
      'this connection has not unlocked the vault: enter the master password to enrol this client',
    );
    expect(text(host)).toContain('unlock to enrol this client');
    expect(field(host, 'vault-enrol-password')).not.toBeNull();
  });

  it('moves to the failed row state when the unlocked session has no refresh token', async () => {
    const { host, dispatched, setWire } = openLive(wireWith(LOCKED, []), {
      answers: (command) =>
        commandName(command) === 'vault_unlock' ? { outcome: 'unlocked' } : null,
    });
    await settled();
    button(host, 'enrol this client')?.click();
    await settled();
    typeInto(field(host, 'vault-enrol-password'), 'open sesame');
    setWire(wireWith(UNLOCKED, []));
    await settled();
    button(host, 'Unlock and enrol')?.click();
    await until(
      () => text(host).includes('the unlocked vault session holds no refresh token'),
      'the no-refresh-token failed state',
    );

    expect(dispatched.map(commandName)).toEqual(['vault_unlock', 'vault_enrolment_material']);
    expect(host.querySelector('form.vform'), 'the form closes rather than looping').toBeNull();
    expect(text(host)).toContain('not enrolled');
    expect(text(host)).toContain(
      'the enrolment did not land: the unlocked vault session holds no refresh token to enrol this client with',
    );
    expect(host.querySelector('.rmeta.bad')).not.toBeNull();
    expect(button(host, 'enrol again')).not.toBeNull();
  });

  it('keeps the enrol form open when the wire locks during the unlocked material read', async () => {
    const material = deferred<unknown>();
    const { host, dispatched } = open({
      wire: wireWith(LOCKED, []),
      dispatch: (command) => {
        const name = commandName(command);
        if (name === 'vault_unlock') return Promise.resolve({ outcome: 'unlocked' });
        if (name === 'vault_enrolment_material') return material.promise;
        return Promise.resolve(null);
      },
    });
    await settled();
    button(host, 'enrol this client')?.click();
    await settled();
    typeInto(field(host, 'vault-enrol-password'), 'open sesame');
    button(host, 'Unlock and enrol')?.click();
    await until(() => dispatched.length === 2, 'the material ask to go out');
    material.resolve(null);
    await until(() => text(host).includes('the vault locked again'), 'the relocked refusal');

    expect(dispatched.map(commandName)).toEqual(['vault_unlock', 'vault_enrolment_material']);
    expect(host.querySelector('form.vform'), 'the form stays open').not.toBeNull();
    expect(host.querySelector('form.vform .refusal[role="alert"]')?.textContent).toBe(
      'the vault locked again; unlock it to enrol',
    );
    expect(text(host)).toContain('not enrolled');
    expect(text(host), 'the row does not move to failed').not.toContain(
      'the enrolment did not land',
    );
    expect(host.querySelector('.rmeta.bad')).toBeNull();
    expect(button(host, 'enrol this client')).not.toBeNull();
  });

  it('says the vault locked again when the wire locks before a direct enrol answer arrives', async () => {
    const material = deferred<unknown>();
    const { host, setWire } = openLive(wireWith(UNLOCKED, []), {
      dispatch: (command) =>
        commandName(command) === 'vault_enrolment_material'
          ? material.promise
          : Promise.resolve(null),
    });
    await settled();

    button(host, 'enrol this client')?.click();
    await settled();
    setWire(wireWith(LOCKED, []));
    await settled();
    material.resolve(null);
    await until(() => text(host).includes('the vault locked again'), 'the relocked refusal');

    expect(host.querySelector('form.vform .refusal')?.textContent).toBe(
      'the vault locked again; unlock it to enrol',
    );
    expect(host.querySelector('form.vform')).not.toBeNull();
  });

  it('draws the unavailable outcome with its reason and no form', async () => {
    const { host } = open({ wire: wireWith(UNLOCKED, []) });
    await settled();
    vi.stubGlobal('crypto', undefined);

    button(host, 'enrol this client')?.click();
    await until(() => text(host).includes('unavailable'), 'the unavailable state');

    expect(text(host)).toContain(
      "cannot use this device's gesture: this browser cannot make a wrapping key",
    );
    expect(host.querySelector('form.vform')).toBeNull();
  });

  it('keeps the enrolled state with the gate sentence beside the row on a focus refusal', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host, dispatched } = open({
      wire: wireWith(UNLOCKED, []),
      platform: {
        biometricStore: () =>
          Promise.reject(
            errorNamed(
              'FocusRefused',
              'the page was not focused when the passkey prompt opened; click again with this page focused',
            ),
          ),
      },
    });
    await settled();
    expect(text(host)).toContain('enrolled here');

    button(host, 'enrol again')?.click();
    await settled();

    expect(dispatched, 'the focus refusal never reached the core').toEqual([]);
    expect(text(host)).toContain('enrolled here');
    expect(text(host)).toContain('the server has no row - enrol again');
    const note = host.querySelector('[role="status"]');
    expect(note?.textContent).toContain(
      'the page was not focused when the passkey prompt opened; click again with this page focused',
    );
    expect(button(host, 'enrol again')).not.toBeNull();
  });

  it('moves a ready client to the failed state on a focus refusal', async () => {
    const { host, dispatched } = open({
      wire: wireWith(UNLOCKED, []),
      platform: {
        biometricStore: () =>
          Promise.reject(
            errorNamed(
              'FocusRefused',
              'the page was not focused when the passkey prompt opened; click again with this page focused',
            ),
          ),
      },
    });
    await settled();
    expect(text(host)).toContain('not enrolled');

    button(host, 'enrol this client')?.click();
    await until(() => text(host).includes('the enrolment did not land'), 'the failed state');

    expect(dispatched, 'the focus refusal never reached the core').toEqual([]);
    expect(text(host)).toContain(
      'the enrolment did not land: the page was not focused when the passkey prompt opened; click again with this page focused',
    );
    expect(host.querySelector('.rmeta.bad')).not.toBeNull();
    expect(button(host, 'enrol again')).not.toBeNull();
  });
});

describe('the form while a request runs', () => {
  it('disables cancel while the unlock request is pending', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const pending = deferred<unknown>();
    const { host } = open({
      wire: wireWith(LOCKED, [
        enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
      ]),
      dispatch: (command) =>
        commandName(command) === 'vault_unlock' ? pending.promise : Promise.resolve(null),
    });
    await settled();

    button(host, 'unlock')?.click();
    await settled();
    button(host, 'use the Vaultwarden password')?.click();
    await settled();
    typeInto(field(host, 'vault-unlock-password'), 'open sesame');
    button(host, 'Unlock')?.click();
    await settled();

    const cancel = button(host, 'cancel');
    expect(cancel, 'the open unlock form draws its cancel').not.toBeNull();
    expect(cancel?.disabled, 'cancel is disabled while the request runs').toBe(true);

    pending.resolve({ outcome: 'refused', reason: 'The username or password is incorrect.' });
    await settled();
    expect(button(host, 'cancel')?.disabled, 'cancel returns when the request ends').toBe(false);
  });

  it('disables the row action and the revoke buttons while busy', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const pending = deferred<unknown>();
    const { host } = open({
      wire: wireWith(LOCKED, [
        enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
      ]),
      dispatch: (command) =>
        commandName(command) === 'vault_unlock' ? pending.promise : Promise.resolve(null),
    });
    await settled();

    button(host, 'unlock')?.click();
    await settled();
    button(host, 'use the Vaultwarden password')?.click();
    await settled();
    typeInto(field(host, 'vault-unlock-password'), 'open sesame');
    button(host, 'Unlock')?.click();
    await settled();

    expect(button(host, 'unlock')?.disabled, 'the row action waits while busy').toBe(true);
    const revoke = host.querySelector<HTMLButtonElement>('.clients-card button.rev');
    expect(revoke, 'the clients card drew its revoke').not.toBeNull();
    expect(revoke?.disabled, 'the revoke press waits while busy').toBe(true);

    pending.resolve({ outcome: 'refused', reason: 'nope' });
    await settled();
    expect(button(host, 'unlock')?.disabled).toBe(false);
    expect(host.querySelector<HTMLButtonElement>('.clients-card button.rev')?.disabled).toBe(false);
  });
});

describe('the unlock form', () => {
  it('leads with the gesture, releases the material and sends it to vault_unlock', async () => {
    const key = cryptoKey();
    const sealed = await sealVaultMaterial(MATERIAL, key);
    if (sealed === null) throw new Error('the fixture material did not seal');
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host, dispatched } = open({
      wire: wireWith(LOCKED, [
        enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
      ]),
      platform: {
        biometricRelease: () => Promise.resolve({ outcome: 'released', blob: key }),
      },
      answers: (command) => {
        const name = commandName(command);
        if (name === 'biometric_release') return { blob: sealed };
        if (name === 'vault_unlock') return { outcome: 'unlocked' };
        return null;
      },
    });
    await settled();

    button(host, 'unlock')?.click();
    await settled();

    expect(text(host)).toContain('unlock the vault');
    expect(text(host)).toContain(
      'The vault is locked. Release it with this device, or enter the Vaultwarden password.',
    );
    const gestureButton = button(host, 'Unlock with this device');
    expect(gestureButton).not.toBeNull();
    expect(document.activeElement).toBe(gestureButton);
    expect(button(host, 'use the Vaultwarden password')).not.toBeNull();
    expect(button(host, 'cancel')).not.toBeNull();
    expect(
      host.querySelector('#vault-unlock-password'),
      'fields stay hidden until asked',
    ).toBeNull();

    gestureButton?.click();
    await until(() => host.querySelector('form.vform') === null, 'the unlock to finish');

    expect(dispatched.map(commandName)).toEqual(['biometric_release', 'vault_unlock']);
    expect(dispatched[0]).toEqual({
      biometric_release: { enrolment: LOCAL_ID, purpose: 'vault' },
    });
    expect(dispatched[1]).toEqual({ vault_unlock: { released: MATERIAL } });
  });

  it('draws the working state while the gesture prompt is up', async () => {
    const pending = deferred<{ outcome: 'released'; blob: string }>();
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host } = open({
      wire: wireWith(LOCKED, [
        enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
      ]),
      platform: { biometricRelease: () => pending.promise },
      answers: (command) =>
        commandName(command) === 'biometric_release' ? { blob: 'sealed' } : null,
    });
    await settled();

    button(host, 'unlock')?.click();
    await settled();
    button(host, 'Unlock with this device')?.click();
    await settled();

    const working = button(host, 'waiting for this device...');
    expect(working, 'the working state names what it waits for').not.toBeNull();
    expect(working?.disabled).toBe(true);

    pending.resolve({ outcome: 'released', blob: 'not-the-key' });
    await settled();
    expect(text(host)).toContain('the stored unlock could not be opened on this device');
  });

  it('draws the working state while the password unlock is in flight', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const pending = deferred<unknown>();
    const { host } = open({
      wire: wireWith(LOCKED, [
        enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
      ]),
      dispatch: (command) =>
        commandName(command) === 'vault_unlock' ? pending.promise : Promise.resolve(null),
    });
    await settled();

    button(host, 'unlock')?.click();
    await settled();
    button(host, 'use the Vaultwarden password')?.click();
    await settled();
    typeInto(field(host, 'vault-unlock-password'), 'open sesame');
    button(host, 'Unlock')?.click();
    await settled();

    const working = button(host, 'unlocking...');
    expect(working, 'the password submit says it is unlocking').not.toBeNull();
    expect(working?.disabled, 'and cannot be pressed twice').toBe(true);

    pending.resolve({ outcome: 'unlocked' });
    await settled();
    expect(host.querySelector('form.vform')).toBeNull();
  });

  it('names the device password when the gate has no biometric', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host } = open({
      wire: wireWith(LOCKED, [enrolment(LOCAL_ID, 'macOS app (7d1e4f20)', [{ purpose: 'vault' }])]),
      platform: {
        biometricAvailability: () => Promise.resolve({ available: true, biometric: false }),
      },
    });
    await settled();

    button(host, 'unlock')?.click();
    await settled();

    expect(button(host, 'Unlock with the device password')).not.toBeNull();
    expect(button(host, 'Unlock with this device')).toBeNull();
  });

  it('draws the reason and offers the password when the device has nothing enrolled', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host } = open({
      wire: wireWith(LOCKED, [
        enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
      ]),
      answers: (command) => (commandName(command) === 'biometric_release' ? null : null),
    });
    await settled();

    button(host, 'unlock')?.click();
    await settled();
    button(host, 'Unlock with this device')?.click();
    await settled();

    const alert = host.querySelector('form.vform .refusal[role="alert"]');
    expect(alert?.textContent).toBe('this device has nothing enrolled; use the password');
    expect(button(host, 'use the Vaultwarden password')).not.toBeNull();
  });

  it('moves this client off enrolled when the gesture finds nothing enrolled', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host } = open({
      wire: wireWith(LOCKED, [
        enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
      ]),
      answers: () => null,
    });
    await settled();
    const clientWord = (): string =>
      (
        [...host.querySelectorAll<HTMLElement>('.rowcard')][1]?.querySelector('.rnm')
          ?.textContent ?? ''
      ).trim();
    expect(clientWord()).toBe('enrolled');

    button(host, 'unlock')?.click();
    await settled();
    button(host, 'Unlock with this device')?.click();
    await until(() => clientWord() === 'not enrolled', 'the row to leave enrolled');

    expect(globalThis.localStorage.getItem(ENROLMENT_KEY)).toBeNull();
    expect(host.querySelector('form.vform .refusal[role="alert"]')?.textContent).toBe(
      'this device has nothing enrolled; use the password',
    );
    expect(button(host, 'use the Vaultwarden password')).not.toBeNull();
  });

  it('reveals the password fields and unlocks with the password through the form submit', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host, dispatched } = open({
      wire: wireWith(LOCKED, [
        enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
      ]),
      answers: (command) =>
        commandName(command) === 'vault_unlock' ? { outcome: 'unlocked' } : null,
    });
    await settled();

    button(host, 'unlock')?.click();
    await settled();
    button(host, 'use the Vaultwarden password')?.click();
    await settled();
    const password = field(host, 'vault-unlock-password');
    expect(document.activeElement, 'the keyboard lands in the revealed password').toBe(password);
    expect(text(host)).toContain('master password');
    expect(text(host)).toContain('2FA code (optional)');
    expect(field(host, 'vault-unlock-code').getAttribute('placeholder')).toBe('6 digits');
    typeInto(password, 'open sesame');
    typeInto(field(host, 'vault-unlock-code'), '123456');

    const form = host.querySelector<HTMLFormElement>('form.vform');
    form?.requestSubmit();
    await settled();

    expect(dispatched).toEqual([
      { vault_unlock: { password: 'open sesame', two_factor: '123456' } },
    ]);
    expect(host.querySelector('form.vform')).toBeNull();
  });

  it('omits the gesture and opens on the password when the gate cannot answer', async () => {
    const { host, dispatched } = open({
      wire: wireWith(LOCKED),
      platform: {
        biometricAvailability: () =>
          Promise.resolve({
            available: false,
            biometric: false,
            reason: 'this app is not signed for the keychain',
          }),
      },
      answers: (command) =>
        commandName(command) === 'vault_unlock' ? { outcome: 'unlocked' } : null,
    });
    await settled();

    button(host, 'unlock')?.click();
    await settled();

    expect(text(host)).toContain(
      'This device has no gesture to offer, so enter the Vaultwarden password.',
    );
    expect(
      [...host.querySelectorAll('button')].some((entry) =>
        (entry.textContent ?? '').includes('Unlock with'),
      ),
      'no gesture button is drawn',
    ).toBe(false);
    const password = field(host, 'vault-unlock-password');
    expect(document.activeElement).toBe(password);
    expect(button(host, 'Unlock')).not.toBeNull();

    typeInto(password, 'open sesame');
    button(host, 'Unlock')?.click();
    await settled();

    expect(dispatched).toEqual([{ vault_unlock: { password: 'open sesame' } }]);
    expect(host.querySelector('form.vform')).toBeNull();
  });

  it('focuses the first field when a form opens and returns the keyboard to the trigger on cancel', async () => {
    const { host } = open({ wire: wireWith(LOCKED) });
    await settled();

    const enrolTrigger = button(host, 'enrol this client');
    enrolTrigger?.click();
    await settled();
    expect(document.activeElement).toBe(field(host, 'vault-enrol-password'));
    button(host, 'cancel')?.click();
    flushSync();
    expect(host.querySelector('form.vform')).toBeNull();
    expect(document.activeElement).toBe(enrolTrigger);
  });

  it('focuses the unlock gesture on open and returns the keyboard to the trigger on cancel', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host } = open({
      wire: wireWith(LOCKED, [
        enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
      ]),
    });
    await settled();

    const unlockTrigger = button(host, 'unlock');
    unlockTrigger?.click();
    await settled();
    expect(document.activeElement).toBe(button(host, 'Unlock with this device'));
    button(host, 'cancel')?.click();
    flushSync();
    expect(host.querySelector('form.vform')).toBeNull();
    expect(document.activeElement).toBe(unlockTrigger);
  });
});

describe('the focus after a form closes', () => {
  it('lands on the session lock when the unlock row action unmounts', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const pending = deferred<unknown>();
    const { host, setWire } = openLive(
      wireWith(LOCKED, [enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }])]),
      {
        dispatch: (command) =>
          commandName(command) === 'vault_unlock' ? pending.promise : Promise.resolve(null),
      },
    );
    await settled();

    button(host, 'unlock')?.click();
    await settled();
    button(host, 'use the Vaultwarden password')?.click();
    await settled();
    typeInto(field(host, 'vault-unlock-password'), 'open sesame');
    button(host, 'Unlock')?.click();
    await settled();

    // The unlocked wire lands first, so the row action the form opened from
    // is gone before the unlock answer closes the form.
    setWire(
      wireWith(UNLOCKED, [
        enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
      ]),
    );
    await settled();
    expect(button(host, 'unlock'), 'the row action unmounted with the unlock').toBeNull();

    pending.resolve({ outcome: 'unlocked' });
    await settled();
    expect(host.querySelector('form.vform')).toBeNull();
    expect(document.activeElement, 'focus lands on the stable lock control').toBe(
      button(host, 'lock'),
    );
  });

  it('lands on the home link when no lock control is drawn either', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const pending = deferred<unknown>();
    const { host, setWire } = openLive(
      wireWith(LOCKED, [enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }])]),
      {
        dispatch: (command) =>
          commandName(command) === 'vault_unlock' ? pending.promise : Promise.resolve(null),
      },
    );
    await settled();

    button(host, 'unlock')?.click();
    await settled();
    button(host, 'use the Vaultwarden password')?.click();
    await settled();
    typeInto(field(host, 'vault-unlock-password'), 'open sesame');
    button(host, 'Unlock')?.click();
    await settled();

    setWire(wireWith(null));
    await settled();
    expect(button(host, 'lock')).toBeNull();

    pending.resolve({ outcome: 'unlocked' });
    await settled();
    expect(document.activeElement, 'focus lands on the home link').toBe(
      host.querySelector('a.back'),
    );
  });
});

describe('the page under axe', () => {
  async function clean(scene: HTMLElement): Promise<void> {
    expect(await violationsOf(scene.innerHTML)).toEqual([]);
  }

  it('draws the locked, enrolled page and the open unlock form with no violations', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const { host } = open({
      wire: wireWith(LOCKED, [
        enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]),
      ]),
    });
    await settled();

    expect(text(host)).toContain('enrolled');
    expect(button(host, 'unlock')).not.toBeNull();
    await clean(host);

    button(host, 'unlock')?.click();
    await settled();

    expect(text(host)).toContain('unlock the vault');
    expect(button(host, 'Unlock with this device')).not.toBeNull();
    await clean(host);
  });

  it('draws the ready, locked page and the open enrol form with no violations', async () => {
    const { host } = open({ wire: wireWith(LOCKED, []) });
    await settled();

    expect(text(host)).toContain('not enrolled');
    expect(button(host, 'enrol this client')).not.toBeNull();
    await clean(host);

    button(host, 'enrol this client')?.click();
    await settled();

    expect(text(host)).toContain('unlock to enrol this client');
    expect(field(host, 'vault-enrol-password')).not.toBeNull();
    await clean(host);
  });

  it('draws the unavailable gate with no violations', async () => {
    const { host } = open({
      wire: wireWith(LOCKED, []),
      platform: {
        biometricAvailability: () =>
          Promise.resolve({ available: false, biometric: false, reason: 'no sensor' }),
      },
    });
    await settled();

    expect(text(host)).toContain('unavailable');
    expect(text(host)).toContain("cannot use this device's gesture: no sensor");
    await clean(host);
  });

  it('draws the revoking clients state with no violations', async () => {
    globalThis.localStorage.setItem(ENROLMENT_KEY, LOCAL_ID);
    const own = enrolment(LOCAL_ID, 'Chrome on macOS (3f2a9c1b)', [{ purpose: 'vault' }]);
    const other = enrolment('other-id', 'macOS app (7d1e4f20)', [{ purpose: 'vault' }]);
    const { host } = openLive(wireWith(LOCKED, [own, other]));
    await settled();

    const otherRevoke = [
      ...host.querySelectorAll<HTMLElement>('.client'),
    ][1]?.querySelector<HTMLButtonElement>('button.rev');
    otherRevoke?.focus();
    otherRevoke?.click();
    await settled();

    expect(button(host, 'revoking...')).not.toBeNull();
    expect(otherRevoke?.getAttribute('aria-busy')).toBe('true');
    await clean(host);
  });
});

/** A valid wrapping key for the gate release fixture. */
function cryptoKey(): string {
  const bytes = new Uint8Array(32).fill(7);
  return btoa(String.fromCharCode(...bytes));
}
