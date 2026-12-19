import { existsSync, readdirSync, readFileSync } from 'node:fs';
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

/** Non-test, non-dev, non-testing source files under client/src. */
function sourceFiles(): string[] {
  return filesUnder(SRC).filter((file) => {
    const rel = path.relative(SRC, file).split(path.sep).join('/');
    if (rel.includes('.test.')) return false;
    if (rel.startsWith('testing/') || rel.includes('/testing/')) return false;
    if (rel.startsWith('dev/')) return false;
    return rel.endsWith('.ts') || rel.endsWith('.svelte');
  });
}

function read(rel: string): string {
  return readFileSync(path.join(SRC, rel), 'utf8');
}

/**
 * Every read-shaped call inside a timer's own line or the eight lines after it.
 *
 * A timer that only paces, animates, clocks, reconnects or probes is allowed.
 * One that calls a read is a re-ask or a poll. **The window's limit:** a timer
 * whose callback is a named function defined elsewhere is not visible here; it
 * is covered by the identifier assertions below, not by the window.
 */
function timerWindowHits(file: string, text: string): string[] {
  const hits: string[] = [];
  const lines = text.split('\n');
  const call = /\b(refresh|subscribe|reread|more|ask|request)\s*\(/g;
  for (let at = 0; at < lines.length; at += 1) {
    const line = lines[at] ?? '';
    if (!/\bset(?:Timeout|Interval)\s*\(/.test(line)) continue;
    const window = lines.slice(at, at + 9);
    for (let offset = 0; offset < window.length; offset += 1) {
      const candidate = window[offset] ?? '';
      call.lastIndex = 0;
      for (let match = call.exec(candidate); match !== null; match = call.exec(candidate)) {
        const before = candidate.slice(0, match.index);
        // A declaration beside a timer is not a call; only a function
        // declaration has this shape, so a method on an object still counts.
        if (/\bfunction\s*\*?\s*$/.test(before)) continue;
        hits.push(`${file}:${at + 1} -> ${file}:${at + offset + 1}: ${match[0].trim()}`);
      }
    }
  }
  return hits;
}

describe('no timed re-ask remains in the client source', () => {
  it('has no read-bound module or retry symbols left', () => {
    expect(existsSync(path.join(SRC, 'read-bound.ts')), 'read-bound.ts is deleted').toBe(false);
    const forbidden = [
      'ReadBounds',
      'READ_BOUND_MS',
      'SLOW_RETRY_MS',
      'rearmLoading',
      'refreshHeld',
      'REFUSED_RETRY_MS',
      'retrySeat',
      'retryAsk',
      'LIVE_TAIL_MS',
      'answersReplacements',
      'AskLost',
      'ask_lost',
      'seat_anchors',
    ];
    const hits: string[] = [];
    for (const file of sourceFiles()) {
      const rel = path.relative(SRC, file).split(path.sep).join('/');
      const text = readFileSync(file, 'utf8');
      for (const symbol of forbidden) {
        if (new RegExp(`\\b${symbol}\\b`).test(text)) {
          hits.push(`${rel}: ${symbol}`);
        }
      }
    }
    expect(hits).toEqual([]);
  });

  it('sets no timer in Call.svelte or the archive, and keeps conversation pacing separate', () => {
    expect(read('chat/Call.svelte'), 'Call.svelte sets no interval').not.toMatch(
      /\bsetInterval\s*\(/,
    );
    expect(read('board/archive.ts'), 'the archive sets no timeout').not.toMatch(
      /\bsetTimeout\s*\(|\bclearTimeout\s*\(/,
    );
    const conversation = read('chat/conversation.ts');
    expect(conversation, 'no refused-page retry symbol').not.toMatch(/\bretryAsk\b/);
    const pacingOnly = conversation.split('EMPTY_RETRY_MS').join('');
    expect(pacingOnly, 'no RETRY_MS other than the named empty-page pacing constant').not.toMatch(
      /\bRETRY_MS\b/,
    );
    expect(conversation, 'the empty-page pacing constant stays at 2,000 ms').toMatch(
      /\bEMPTY_RETRY_MS\s*=\s*2_000\b/,
    );
  });

  it('keeps no timer window that calls a read', () => {
    const hits: string[] = [];
    for (const file of sourceFiles()) {
      const rel = path.relative(SRC, file).split(path.sep).join('/');
      hits.push(...timerWindowHits(rel, readFileSync(file, 'utf8')));
    }
    expect(hits, 'a timer calls a read; pacing, animation and liveness timers call none').toEqual(
      [],
    );
  });

  it('reports a planted timer that calls a read', () => {
    const planted = 'setTimeout(() => connection.refresh(what), 1000);\n';
    const hits = timerWindowHits('planted.ts', planted);
    expect(hits, 'the scanner stopped matching a timer read').toHaveLength(1);
    expect(hits[0], 'the planted refresh call was not the one reported').toContain('refresh(');
    expect(
      timerWindowHits('quiet.ts', 'setTimeout(() => tick(), 1000);\n'),
      'the scanner reports a timer that reads nothing',
    ).toEqual([]);
  });
});
