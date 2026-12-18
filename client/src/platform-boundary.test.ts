import { readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { describe, expect, it } from 'vitest';

import { repoPath } from './repo';

const SRC = repoPath('client/src');

/** Every file under `dir`, at any depth. */
function filesUnder(dir: string): string[] {
  const found: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) found.push(...filesUnder(full));
    else found.push(full);
  }
  return found;
}

/** Non-test source files everywhere but the platform seam itself. */
function sourceFiles(): string[] {
  return filesUnder(SRC).filter((file) => {
    const rel = path.relative(SRC, file).split(path.sep).join('/');
    if (rel.includes('.test.')) return false;
    if (rel.startsWith('platform/')) return false;
    return rel.endsWith('.ts') || rel.endsWith('.svelte');
  });
}

const FORBIDDEN = ['@tauri-apps', '__TAURI_INTERNALS__', 'isTauri', 'canHost('];

describe('the platform boundary', () => {
  it('keeps every Tauri import and platform check inside client/src/platform', () => {
    const offenders: string[] = [];
    for (const file of sourceFiles()) {
      const rel = path.relative(SRC, file).split(path.sep).join('/');
      const text = readFileSync(file, 'utf8');
      for (const token of FORBIDDEN) {
        if (text.includes(token)) offenders.push(`${rel}: ${token}`);
      }
    }
    expect(offenders, 'platform-only tokens appear outside client/src/platform').toEqual([]);
  });
});
