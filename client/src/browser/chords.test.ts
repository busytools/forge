import { describe, expect, it } from 'vitest';

import { browserChordEventOf, browserChordOf, editingKeyOf, isPaneChord } from './chords';

/** A keydown carrying only the fields the chord matcher reads. */
function key(
  name: string,
  modifiers: Partial<{
    metaKey: boolean;
    shiftKey: boolean;
    altKey: boolean;
    ctrlKey: boolean;
  }> = {},
): {
  key: string;
  metaKey: boolean;
  shiftKey: boolean;
  altKey: boolean;
  ctrlKey: boolean;
} {
  return {
    key: name,
    metaKey: modifiers.metaKey ?? false,
    shiftKey: modifiers.shiftKey ?? false,
    altKey: modifiers.altKey ?? false,
    ctrlKey: modifiers.ctrlKey ?? false,
  };
}

describe('the takeover command chords', () => {
  /// **Only EXACTLY Command is the takeover's**, and only the eight chords
  /// the page claims: anything else defers to the app.
  it('claims the eight exact-Command chords and nothing else', () => {
    for (const name of ['a', 'c', 'v', 'w', 'x', 'z', '[', ']']) {
      expect(browserChordOf(key(name, { metaKey: true })), name).toBe(name);
    }
    expect(browserChordOf(key('b', { metaKey: true })), "Cmd+B is the app's").toBeNull();
    expect(browserChordOf(key('w')), 'a bare letter is typing').toBeNull();
  });

  it('defers any chord with another modifier', () => {
    expect(browserChordOf(key('w', { metaKey: true, shiftKey: true }))).toBeNull();
    expect(browserChordOf(key('w', { metaKey: true, altKey: true }))).toBeNull();
    expect(browserChordOf(key('w', { metaKey: true, ctrlKey: true }))).toBeNull();
    expect(browserChordOf(key('a', { ctrlKey: true }))).toBeNull();
  });

  /// **Matching is on the character, not the physical key**, and an upper-case
  /// character from CapsLock still names the same chord.
  it('lower-cases the character before matching', () => {
    expect(browserChordOf(key('W', { metaKey: true }))).toBe('w');
    expect(browserChordOf(key('A', { metaKey: true }))).toBe('a');
  });
});

describe('the takeover pane chords', () => {
  it('claims exactly Command+Option with an arrow', () => {
    expect(isPaneChord(key('ArrowUp', { metaKey: true, altKey: true }))).toBe(true);
    expect(isPaneChord(key('ArrowDown', { metaKey: true, altKey: true }))).toBe(true);
    expect(isPaneChord(key('ArrowUp', { metaKey: true }))).toBe(false);
    expect(isPaneChord(key('ArrowUp', { altKey: true }))).toBe(false);
    expect(isPaneChord(key('ArrowLeft', { metaKey: true, altKey: true }))).toBe(false);
    expect(isPaneChord(key('ArrowUp', { metaKey: true, altKey: true, shiftKey: true }))).toBe(
      false,
    );
    expect(isPaneChord(key('ArrowUp', { metaKey: true, altKey: true, ctrlKey: true }))).toBe(false);
  });
});

describe('the shell chord event payload', () => {
  it('reads a chord and its optional paste text', () => {
    expect(browserChordEventOf({ chord: 'a' })).toEqual({ chord: 'a', text: null });
    expect(browserChordEventOf({ chord: 'v', text: 'hello' })).toEqual({
      chord: 'v',
      text: 'hello',
    });
  });

  it('refuses anything that does not name a known chord', () => {
    expect(browserChordEventOf(null)).toBeNull();
    expect(browserChordEventOf('a')).toBeNull();
    expect(browserChordEventOf({ chord: 'q' })).toBeNull();
    expect(browserChordEventOf({ chord: 7 })).toBeNull();
    expect(browserChordEventOf({ chord: 'v', text: 7 })).toEqual({ chord: 'v', text: null });
  });
});

describe('the editing keys sent to the remote page', () => {
  it('names the DOM key, its code and the Windows virtual key', () => {
    expect(editingKeyOf('a')).toEqual({ key: 'a', code: 'KeyA', windows_vk: 65 });
    expect(editingKeyOf('x')).toEqual({ key: 'x', code: 'KeyX', windows_vk: 88 });
    expect(editingKeyOf('c')).toEqual({ key: 'c', code: 'KeyC', windows_vk: 67 });
    expect(editingKeyOf('z')).toEqual({ key: 'z', code: 'KeyZ', windows_vk: 90 });
  });
});
