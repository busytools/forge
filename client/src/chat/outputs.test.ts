import { describe, expect, it } from 'vitest';

import { outputs } from './outputs.svelte';

/** The token an ask granted, failing the test when it was refused. */
function granted(token: number | null): number {
  if (typeof token !== 'number') throw new Error(`expected an ask token, got ${String(token)}`);
  return token;
}

describe('the answers a call-output read leaves behind', () => {
  it('hands a call its answer back by the id it asked with', () => {
    outputs.post('seat-a', 'tu-1', { kind: 'lines', lines: ['one'] });
    expect(outputs.of('tu-1')).toEqual({ kind: 'lines', lines: ['one'] });
  });

  it('lets a later answer take the place of an earlier one', () => {
    // The on-open read re-asks every open, so a file that went away between
    // two opens must be able to say so on the second.
    outputs.post('seat-a', 'tu-2', { kind: 'lines', lines: ['fresh'] });
    outputs.post('seat-a', 'tu-2', { kind: 'file_gone' });
    expect(outputs.of('tu-2')).toEqual({ kind: 'file_gone' });
  });

  it('drops one seat without touching another', () => {
    // A swap replaces the conversation, and the old occupant's answers are
    // about calls the new one never made.
    outputs.post('seat-a', 'tu-3', { kind: 'no_path' });
    outputs.post('seat-b', 'tu-4', { kind: 'no_path' });
    outputs.clear('seat-a');
    expect(outputs.of('tu-3')).toBeUndefined();
    expect(outputs.of('tu-4')).toEqual({ kind: 'no_path' });
    outputs.clear('seat-b');
  });
});

describe('the asks a call-output read keeps outstanding', () => {
  it('one ask per call is outstanding until its answer arrives', () => {
    expect(granted(outputs.ask('seat-a', 'tu-ask-answer', 0))).toEqual(expect.any(Number));
    expect(outputs.ask('seat-a', 'tu-ask-answer', 1000)).toBeNull();
    outputs.post('seat-a', 'tu-ask-answer', { kind: 'no_path' });
    expect(outputs.ask('seat-a', 'tu-ask-answer', 1001)).not.toBeNull();
    outputs.clear('seat-a');
  });

  it('a release re-grants the ask at once', () => {
    const token = granted(outputs.ask('seat-a', 'tu-ask-release', 0));
    outputs.release('seat-a', 'tu-ask-release', token);
    expect(outputs.ask('seat-a', 'tu-ask-release', 0)).not.toBeNull();
    outputs.clear('seat-a');
  });

  it('an ask goes stale after five seconds', () => {
    expect(outputs.ask('seat-a', 'tu-ask-stale', 0)).not.toBeNull();
    expect(outputs.ask('seat-a', 'tu-ask-stale', 4999)).toBeNull();
    expect(outputs.ask('seat-a', 'tu-ask-stale', 5000)).not.toBeNull();
    outputs.clear('seat-a');
  });

  it('a clock that went backwards is stale rather than fresh', () => {
    // A negative age must not look like an ask that just went out.
    const first = granted(outputs.ask('seat-a', 'tu-ask-backward', 1000));
    const second = granted(outputs.ask('seat-a', 'tu-ask-backward', 999));
    expect(second).not.toBe(first);
    expect(outputs.ask('seat-a', 'tu-ask-backward', 1000)).toBeNull();
    outputs.clear('seat-a');
  });

  it('a final ask supersedes a pending one', () => {
    const first = granted(outputs.ask('seat-a', 'tu-ask-final', 0));
    const second = granted(outputs.ask('seat-a', 'tu-ask-final', 1, true));
    expect(second).not.toBe(first);
    outputs.clear('seat-a');
  });

  it('a late answer for a superseded grant leaves the newer grant standing', () => {
    granted(outputs.ask('seat-a', 'tu-ask-superseded', 0));
    granted(outputs.ask('seat-a', 'tu-ask-superseded', 1, true));
    outputs.post('seat-a', 'tu-ask-superseded', { kind: 'no_path' });
    expect(outputs.ask('seat-a', 'tu-ask-superseded', 2)).toBeNull();
    outputs.post('seat-a', 'tu-ask-superseded', { kind: 'no_path' });
    expect(outputs.ask('seat-a', 'tu-ask-superseded', 3)).not.toBeNull();
    outputs.clear('seat-a');
  });

  it('a late answer after a stale re-ask leaves the newer grant standing', () => {
    granted(outputs.ask('seat-a', 'tu-ask-resigned', 0));
    granted(outputs.ask('seat-a', 'tu-ask-resigned', 5000));
    outputs.post('seat-a', 'tu-ask-resigned', { kind: 'no_path' });
    expect(outputs.ask('seat-a', 'tu-ask-resigned', 5001)).toBeNull();
    outputs.post('seat-a', 'tu-ask-resigned', { kind: 'no_path' });
    expect(outputs.ask('seat-a', 'tu-ask-resigned', 5002)).not.toBeNull();
    outputs.clear('seat-a');
  });

  it('a final ask is refused while a fresh final grant is outstanding', () => {
    granted(outputs.ask('seat-a', 'tu-ask-final-twice', 0, true));
    expect(outputs.ask('seat-a', 'tu-ask-final-twice', 1, true)).toBeNull();
    expect(outputs.ask('seat-a', 'tu-ask-final-twice', 1)).toBeNull();
    outputs.post('seat-a', 'tu-ask-final-twice', { kind: 'no_path' });
    expect(outputs.ask('seat-a', 'tu-ask-final-twice', 2, true)).not.toBeNull();
    outputs.clear('seat-a');
  });

  it('a final ask with no outstanding grant is granted', () => {
    expect(granted(outputs.ask('seat-a', 'tu-ask-final-fresh', 0, true))).toEqual(
      expect.any(Number),
    );
    outputs.clear('seat-a');
  });

  it('a late release with an older token leaves the newer ask standing', () => {
    const first = granted(outputs.ask('seat-a', 'tu-ask-token', 0));
    const second = granted(outputs.ask('seat-a', 'tu-ask-token', 1, true));
    outputs.release('seat-a', 'tu-ask-token', first);
    expect(outputs.ask('seat-a', 'tu-ask-token', 2)).toBeNull();
    outputs.release('seat-a', 'tu-ask-token', second);
    expect(outputs.ask('seat-a', 'tu-ask-token', 2)).not.toBeNull();
    outputs.clear('seat-a');
  });

  it('a seat answer or release leaves another seat ask for the same call standing', () => {
    const askedA = granted(outputs.ask('seat-a', 'tu-ask-shared', 0));
    granted(outputs.ask('seat-b', 'tu-ask-shared', 0));
    outputs.post('seat-b', 'tu-ask-shared', { kind: 'no_path' });
    expect(outputs.ask('seat-a', 'tu-ask-shared', 1)).toBeNull();
    outputs.release('seat-b', 'tu-ask-shared', askedA);
    expect(outputs.ask('seat-a', 'tu-ask-shared', 1)).toBeNull();
    outputs.clear('seat-a');
    outputs.clear('seat-b');
  });

  it('clear drops the seats answers and its outstanding asks', () => {
    outputs.post('seat-a', 'tu-clear-answer', { kind: 'no_path' });
    expect(outputs.ask('seat-a', 'tu-clear-a', 0)).not.toBeNull();
    expect(outputs.ask('seat-b', 'tu-clear-b', 0)).not.toBeNull();
    outputs.clear('seat-a');
    expect(outputs.of('tu-clear-answer')).toBeUndefined();
    expect(outputs.ask('seat-a', 'tu-clear-a', 1)).not.toBeNull();
    expect(outputs.ask('seat-b', 'tu-clear-b', 1)).toBeNull();
    outputs.clear('seat-a');
    outputs.clear('seat-b');
  });
});
