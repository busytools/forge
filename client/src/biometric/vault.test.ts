/**
 * The vault purpose's blob, which is the consumer's own shape: the gate never
 * looks inside it, so what a later start can read back is this module's
 * contract.
 */
import { afterEach, describe, expect, it, vi } from 'vitest';

import { fromBase64 } from './seal';
import { decodeVaultMaterial, encodeVaultMaterial, newWrappingKey } from './vault';

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('the vault material', () => {
  it('round-trips the refresh token and the user key', () => {
    const material = { refresh_token: 'refresh-1', user_key: 'base64-user-key' };
    expect(decodeVaultMaterial(encodeVaultMaterial(material))).toEqual(material);
  });

  it('refuses a blob that is not this shape', () => {
    expect(decodeVaultMaterial('not json')).toBeNull();
    expect(decodeVaultMaterial('null')).toBeNull();
    expect(decodeVaultMaterial('[]')).toBeNull();
    expect(decodeVaultMaterial('{"refresh_token":"r"}')).toBeNull();
    expect(decodeVaultMaterial('{"user_key":"u"}')).toBeNull();
    expect(decodeVaultMaterial('{"refresh_token":"","user_key":"u"}')).toBeNull();
    expect(decodeVaultMaterial('{"refresh_token":1,"user_key":"u"}')).toBeNull();
  });
});

describe('the wrapping key', () => {
  it('mints a random 256-bit key, base64', () => {
    const key = newWrappingKey();
    if (key === null) throw new Error('a page with a random source mints a key');

    expect(key).toMatch(/^[A-Za-z0-9+/]{43}=$/);
    const raw = fromBase64(key);
    expect(raw?.length, 'the key decodes to 32 bytes').toBe(32);
    expect(newWrappingKey(), 'two presses make two keys').not.toBe(key);
  });

  it('answers null when this page has no random source', () => {
    vi.stubGlobal('crypto', undefined);

    expect(newWrappingKey()).toBeNull();
  });
});
