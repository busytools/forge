// @vitest-environment jsdom
/**
 * A device's name for the enrolment list: what tells two devices of one
 * platform apart, which browser holds a passkey on the web, and which app
 * family a shell client enrols under.
 */
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { deviceName } from './name';

const ID = '3f2a9c1b-8d4e-4f0a-9b7c-1d2e3f4a5b6c';

interface NavigatorFacts {
  userAgentData?: unknown;
  platform?: string;
  userAgent?: string;
}

const FACTS = ['userAgentData', 'platform', 'userAgent'] as const;
let saved: { key: (typeof FACTS)[number]; descriptor: PropertyDescriptor | undefined }[] = [];

/** Replace the navigator facts the naming reads. */
function withNavigator(held: NavigatorFacts): void {
  Object.defineProperty(globalThis.navigator, 'userAgentData', {
    configurable: true,
    value: held.userAgentData,
  });
  Object.defineProperty(globalThis.navigator, 'platform', {
    configurable: true,
    value: held.platform ?? '',
  });
  Object.defineProperty(globalThis.navigator, 'userAgent', {
    configurable: true,
    value: held.userAgent ?? '',
  });
}

beforeEach(() => {
  saved = FACTS.map((key) => ({
    key,
    descriptor: Object.getOwnPropertyDescriptor(globalThis.navigator, key),
  }));
  withNavigator({});
});

afterEach(() => {
  for (const { key, descriptor } of saved) {
    if (descriptor === undefined) Reflect.deleteProperty(globalThis.navigator, key);
    else Object.defineProperty(globalThis.navigator, key, descriptor);
  }
});

describe('a web device name', () => {
  it('names the browser and the platform, with the serial the list needs', () => {
    withNavigator({
      userAgentData: {
        platform: 'macOS',
        brands: [{ brand: 'Chromium' }, { brand: 'Google Chrome' }, { brand: 'Not_A Brand' }],
      },
    });

    expect(deviceName(ID, false)).toBe('Chrome on macOS (3f2a9c1b)');
  });

  /// **The most specific brand wins.** Brave advertises Chromium too, and a
  /// row reading "Chromium" would hide which browser holds the passkey.
  it('prefers the specific brand over Chromium', () => {
    withNavigator({
      userAgentData: {
        platform: 'macOS',
        brands: [{ brand: 'Chromium' }, { brand: 'Brave' }, { brand: 'Not_A Brand' }],
      },
    });

    expect(deviceName(ID, false)).toBe('Brave on macOS (3f2a9c1b)');
  });

  it('reads the user agent when the browser reports no brands', () => {
    withNavigator({
      platform: 'MacIntel',
      userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) Version/18.0 Safari/605.1.15',
    });

    expect(deviceName(ID, false)).toBe('Safari on macOS (3f2a9c1b)');
  });

  it('names an Android browser from its platform', () => {
    withNavigator({
      userAgentData: { platform: 'Android', brands: [{ brand: 'Google Chrome' }] },
    });

    expect(deviceName(ID, false)).toBe('Chrome on Android (3f2a9c1b)');
  });

  it('falls back when the browser says nothing', () => {
    expect(deviceName(ID, false)).toBe('browser on this device (3f2a9c1b)');
  });

  /// **The serial is the first eight characters of the id**, never the whole
  /// uuid: it tells two devices apart in the list without printing the id.
  it('prints only the first eight characters of the enrolment id', () => {
    const other = 'a83c2b11-1111-2222-3333-444455556666';

    expect(deviceName(other, false)).toBe('browser on this device (a83c2b11)');
    expect(deviceName(other, false)).not.toContain('1111');
  });
});

describe('a shell device name', () => {
  /// **The shell names the app family**, matching the clients list, not the
  /// browser it would be on the web.
  it('names the macOS app from the user agent', () => {
    withNavigator({
      userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36',
      platform: 'MacIntel',
    });

    expect(deviceName('7d1e4f20-0000-7000-8000-000000000001', true)).toBe('macOS app (7d1e4f20)');
  });

  it('names the macOS app from the platform when the agent says nothing', () => {
    withNavigator({ platform: 'MacIntel', userAgent: '' });

    expect(deviceName(ID, true)).toBe('macOS app (3f2a9c1b)');
  });

  it('names the Android app from the user agent', () => {
    withNavigator({
      userAgent: 'Mozilla/5.0 (Linux; Android 15; Pixel 9) AppleWebKit/537.36',
      platform: 'Linux armv8l',
    });

    expect(deviceName('a83c2b11-0000-7000-8000-000000000002', true)).toBe('Android app (a83c2b11)');
  });

  it('keeps the browser name out of the shell name', () => {
    withNavigator({
      userAgentData: {
        platform: 'macOS',
        brands: [{ brand: 'Google Chrome' }],
      },
      userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36',
      platform: 'MacIntel',
    });

    const name = deviceName(ID, true);

    expect(name).toBe('macOS app (3f2a9c1b)');
    expect(name).not.toContain('Chrome');
  });

  it('uses the platform string for any other platform', () => {
    withNavigator({ platform: 'Win32', userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64)' });

    expect(deviceName(ID, true)).toBe('Win32 (3f2a9c1b)');
  });

  it('falls back to this device when the platform says nothing', () => {
    withNavigator({ platform: '', userAgent: '' });

    expect(deviceName(ID, true)).toBe('this device (3f2a9c1b)');
  });
});
