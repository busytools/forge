// @vitest-environment jsdom
/**
 * The web update check composes the served manifest with the `isNewer` guard.
 * `state.test.ts` mocks `checkForUpdate` and `check.test.ts` stubs fetch to
 * reject, so neither exercises `webPlatform.checkUpdate`'s comparison against
 * this build.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { webPlatform } from '../platform/web';
import { CLIENT_VERSION } from '../protocol';
import { versionParts } from './version';

const mockFetch = vi.fn();

/** A version relative to this build, with the build stamp dropped. */
function aroundBuild(delta: 'equal' | 'older' | 'newer'): string {
  const parts = versionParts(CLIENT_VERSION);
  if (parts === null) throw new Error('the build names no version');
  const [major = 0, minor = 0, patch = 0] = parts;
  if (delta === 'equal') return `${major}.${minor}.${patch}`;
  if (delta === 'newer') return `${major}.${minor}.${patch + 1}`;
  if (patch > 0) return `${major}.${minor}.${patch - 1}`;
  if (minor > 0) return `${major}.${minor - 1}.99`;
  return `${Math.max(0, major - 1)}.99.99`;
}

/** Serve a latest.json manifest naming `version`. */
function serve(version: string): void {
  mockFetch.mockResolvedValue({
    ok: true,
    json: () => Promise.resolve({ version }),
  });
}

beforeEach(() => {
  mockFetch.mockReset();
  vi.stubGlobal('fetch', mockFetch);
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('the web update check', () => {
  it('answers the published version when it is newer than this build', async () => {
    const newer = aroundBuild('newer');
    const cases: { name: string; version: string; answer: string | null }[] = [
      { name: 'newer', version: newer, answer: newer },
      { name: 'this build', version: aroundBuild('equal'), answer: null },
      { name: 'older', version: aroundBuild('older'), answer: null },
      { name: 'not a version', version: 'not-a-version', answer: null },
    ];
    for (const c of cases) {
      serve(c.version);
      await expect(webPlatform.checkUpdate(), `${c.name}: the published answer`).resolves.toBe(
        c.answer,
      );
    }
  });
});
