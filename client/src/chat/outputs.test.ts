import { describe, expect, it } from 'vitest';

import { outputs } from './outputs.svelte';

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
    expect(outputs.ask('seat-a', 'tu-ask-answer', 0)).toBe(true);
    expect(outputs.ask('seat-a', 'tu-ask-answer', 1000)).toBe(false);
    outputs.post('seat-a', 'tu-ask-answer', { kind: 'no_path' });
    expect(outputs.ask('seat-a', 'tu-ask-answer', 1001)).toBe(true);
    outputs.clear('seat-a');
  });

  it('a release re-grants the ask at once', () => {
    expect(outputs.ask('seat-a', 'tu-ask-release', 0)).toBe(true);
    outputs.release('tu-ask-release');
    expect(outputs.ask('seat-a', 'tu-ask-release', 0)).toBe(true);
    outputs.clear('seat-a');
  });

  it('an ask goes stale after five seconds', () => {
    expect(outputs.ask('seat-a', 'tu-ask-stale', 0)).toBe(true);
    expect(outputs.ask('seat-a', 'tu-ask-stale', 4999)).toBe(false);
    expect(outputs.ask('seat-a', 'tu-ask-stale', 5000)).toBe(true);
    outputs.clear('seat-a');
  });

  it('a final ask supersedes a pending one', () => {
    expect(outputs.ask('seat-a', 'tu-ask-final', 0)).toBe(true);
    expect(outputs.ask('seat-a', 'tu-ask-final', 1, true)).toBe(true);
    outputs.clear('seat-a');
  });

  it('clear drops the seats answers and its outstanding asks', () => {
    outputs.post('seat-a', 'tu-clear-answer', { kind: 'no_path' });
    expect(outputs.ask('seat-a', 'tu-clear-a', 0)).toBe(true);
    expect(outputs.ask('seat-b', 'tu-clear-b', 0)).toBe(true);
    outputs.clear('seat-a');
    expect(outputs.of('tu-clear-answer')).toBeUndefined();
    expect(outputs.ask('seat-a', 'tu-clear-a', 1)).toBe(true);
    expect(outputs.ask('seat-b', 'tu-clear-b', 1)).toBe(false);
    outputs.clear('seat-a');
    outputs.clear('seat-b');
  });
});
