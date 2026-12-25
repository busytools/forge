import { readFileSync } from 'node:fs';

import { describe, expect, it } from 'vitest';

import { repoPath } from '../repo';
import { reviewableKind, TEXT_EXTENSIONS } from './testing';

/**
 * The server's commentable extension set, read out of its source.
 *
 * **A mirror that is checked is not a drift risk.** `doc/testing.ts` answers what the
 * server answers a document read with; reading the server's `TEXT_EXTENSIONS` here
 * means a server extension added without the double reddens this build rather
 * than leaving a test that proves hand-off behaviour the binary does not have.
 */
function serverTextExtensions(): string[] {
  const source = readFileSync(repoPath('crates/forge-env/src/documents.rs'), 'utf8');
  const block = /const TEXT_EXTENSIONS: &\[&str\] = &\[([\s\S]*?)\];/.exec(source);
  if (block === null) {
    throw new Error(
      'documents.rs no longer declares TEXT_EXTENSIONS as a string array, so this pin reads nothing',
    );
  }
  const list = block[1];
  if (list === undefined) {
    throw new Error('documents.rs TEXT_EXTENSIONS parsed an empty body, so this pin reads nothing');
  }
  const extensions: string[] = [];
  for (const match of list.matchAll(/"([^"]+)"/g)) {
    const name = match[1];
    if (name !== undefined) extensions.push(name);
  }
  return extensions;
}

describe('the document test double mirrors the server reviewable set', () => {
  it('names and answers the extension set documents.rs declares', () => {
    const server = serverTextExtensions();
    expect(server, 'the pin parsed the server TEXT_EXTENSIONS').not.toHaveLength(0);
    expect([...TEXT_EXTENSIONS].sort(), 'the double names every server extension').toEqual(
      [...server].sort(),
    );
    for (const ext of server) {
      expect(reviewableKind({ other: ext }), `${ext} is reviewable`).toBe(true);
    }
    expect(reviewableKind({ other: 'exe' }), 'an unlisted extension opens read-only').toBe(false);
    for (const kind of ['markdown', 'text', 'html', 'svg'] as const) {
      expect(reviewableKind(kind), `${kind} is reviewable`).toBe(true);
    }
    expect(reviewableKind('pdf'), 'a PDF opens read-only').toBe(false);
  });
});
