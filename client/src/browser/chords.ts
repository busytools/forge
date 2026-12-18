/**
 * The takeover's keyboard chords: which exact-Command combinations the page
 * claims for itself and which it forwards to the remote page.
 *
 * **Only EXACTLY Command is the takeover's.** Cmd+Shift+W, Cmd+Option+W and
 * Cmd+Control+W belong to the app, as they do outside the takeover, and so
 * does every chord not named here. Matching is on the character rather than
 * the physical key, the way the native menu matches its own equivalents.
 */

/** The page chords an exact Command press claims. */
export type BrowserChord = '[' | ']' | 'a' | 'c' | 'v' | 'w' | 'x' | 'z';

const CHORDS: readonly string[] = ['[', ']', 'a', 'c', 'v', 'w', 'x', 'z'];

/** A chord the macOS shell forwarded while the page canvas had the keyboard. */
export interface BrowserChordEvent {
  chord: BrowserChord;
  /** Pasteboard text for a Cmd+V the shell claimed, `null` otherwise. */
  text: string | null;
}

/** Whether a string names one of the takeover's command chords. */
export function isBrowserChord(value: string): value is BrowserChord {
  return CHORDS.includes(value);
}

/** The page chord an exact-Command keydown names, or `null` when it defers. */
export function browserChordOf(event: {
  key: string;
  metaKey: boolean;
  altKey: boolean;
  ctrlKey: boolean;
  shiftKey: boolean;
}): BrowserChord | null {
  if (!event.metaKey || event.altKey || event.ctrlKey || event.shiftKey) return null;
  const key = event.key.toLowerCase();
  return isBrowserChord(key) ? key : null;
}

/** Whether a keydown is the pane move: exactly Command+Option and an arrow. */
export function isPaneChord(event: {
  key: string;
  metaKey: boolean;
  altKey: boolean;
  ctrlKey: boolean;
  shiftKey: boolean;
}): boolean {
  return (
    event.metaKey &&
    event.altKey &&
    !event.shiftKey &&
    !event.ctrlKey &&
    (event.key === 'ArrowUp' || event.key === 'ArrowDown')
  );
}

/** A shell chord event's payload, or `null` when it names no known chord. */
export function browserChordEventOf(payload: unknown): BrowserChordEvent | null {
  if (typeof payload !== 'object' || payload === null) return null;
  const fields = payload as Record<string, unknown>;
  const chord = fields['chord'];
  if (typeof chord !== 'string' || !isBrowserChord(chord)) return null;
  const text = fields['text'];
  return { chord, text: typeof text === 'string' ? text : null };
}

/** The key pair an editing chord sends to the remote page. */
export function editingKeyOf(chord: 'a' | 'c' | 'x' | 'z'): {
  key: string;
  code: string;
  windows_vk: number;
} {
  const upper = chord.toUpperCase();
  return { key: chord, code: `Key${upper}`, windows_vk: upper.charCodeAt(0) };
}
