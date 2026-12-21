/**
 * The margin track's card layout: each note sits beside its anchor, clamped
 * down to keep a gap below the note before it so two notes on the same
 * paragraph never overlap.
 */

export interface TrackItem {
  /** The note's document ordinal: its place in the track. */
  ordinal: number;
  /** Where its anchor sits, relative to the track's origin. */
  anchorTop: number;
  /** The note's own height. */
  height: number;
}

/** Clamp each note to its anchor top while keeping a gap below the previous note. */
export function trackTops(items: readonly TrackItem[], gap: number): Map<number, number> {
  const ordered = [...items].sort((a, b) => a.ordinal - b.ordinal);
  const tops = new Map<number, number>();
  let floor = 0;
  for (const item of ordered) {
    const top = Math.max(item.anchorTop, floor);
    tops.set(item.ordinal, top);
    floor = top + item.height + gap;
  }
  return tops;
}
