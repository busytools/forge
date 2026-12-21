import { describe, expect, it } from 'vitest';

import { trackTops, type TrackItem } from './track';

describe('trackTops', () => {
  it('places each note at its anchor when nothing collides', () => {
    const items: TrackItem[] = [
      { ordinal: 1, anchorTop: 40, height: 30 },
      { ordinal: 2, anchorTop: 120, height: 20 },
    ];
    const tops = trackTops(items, 12);
    expect(tops.get(1)).toBe(40);
    expect(tops.get(2)).toBe(120);
  });

  it('clamps a note below the previous note plus the gap', () => {
    const items: TrackItem[] = [
      { ordinal: 1, anchorTop: 40, height: 50 },
      { ordinal: 2, anchorTop: 60, height: 20 },
      { ordinal: 3, anchorTop: 70, height: 20 },
    ];
    const tops = trackTops(items, 12);
    expect(tops.get(1)).toBe(40);
    expect(tops.get(2)).toBe(102);
    expect(tops.get(3)).toBe(134);
  });

  it('orders by ordinal regardless of the input order', () => {
    const items: TrackItem[] = [
      { ordinal: 3, anchorTop: 10, height: 10 },
      { ordinal: 1, anchorTop: 20, height: 30 },
      { ordinal: 2, anchorTop: 25, height: 10 },
    ];
    const tops = trackTops(items, 8);
    expect(tops.get(1)).toBe(20);
    expect(tops.get(2)).toBe(58);
    expect(tops.get(3)).toBe(76);
    expect([...tops.keys()]).toEqual([1, 2, 3]);
  });

  it('never places a note above the track origin', () => {
    const tops = trackTops([{ ordinal: 1, anchorTop: -20, height: 10 }], 12);
    expect(tops.get(1)).toBe(0);
  });

  it('returns an empty map for no notes', () => {
    expect(trackTops([], 12).size).toBe(0);
  });
});
