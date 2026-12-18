/**
 * The share intake's wire sheet, narrowed once where it enters: a pushed
 * share payload, and the delivery number it may carry.
 *
 * A leaf: the store and the Tauri platform both read these, so neither has to
 * import the other.
 */

import type { Shared } from './upload';

/** A payload as a share, or `null` when it names no share at all. */
export function shareOf(value: unknown): Shared | null {
  if (typeof value !== 'object' || value === null) return null;
  const held = value as Record<string, unknown>;
  const files = Array.isArray(held['files']) ? held['files'] : null;
  if (files === null) return null;
  const rows = files.flatMap((row) => {
    if (typeof row !== 'object' || row === null) return [];
    const file = row as Record<string, unknown>;
    if (typeof file['path'] !== 'string' || typeof file['name'] !== 'string') return [];
    return [
      {
        path: file['path'],
        name: file['name'],
        size: typeof file['size'] === 'number' ? file['size'] : 0,
        mime: typeof file['mime'] === 'string' ? file['mime'] : null,
      },
    ];
  });
  const error = typeof held['error'] === 'string' ? held['error'] : null;
  const empty = held['empty'] === true;
  const text = typeof held['text'] === 'string' && held['text'].trim() !== '' ? held['text'] : null;
  // **A payload whose rows all failed the narrowing is a refusal too**: the
  // sheet says so rather than opening on a share with nothing in it.
  if (rows.length === 0 && files.length > 0 && error === null) {
    return {
      files: [],
      error: 'this share named files this client cannot read',
      empty: false,
      text,
    };
  }
  return { files: rows, error, empty, text };
}

/** The delivery number a pushed share carries, or `null` when it names none. */
export function seqOf(value: unknown): number | null {
  if (typeof value !== 'object' || value === null) return null;
  const held = value as Record<string, unknown>;
  const seq = held['seq'];
  return typeof seq === 'number' && Number.isFinite(seq) ? seq : null;
}
