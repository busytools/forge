import { describe, expect, it } from 'vitest';

import { heldReserve, seedSizes, sizes } from './row-sizes';

describe('the column memory of what each row measured', () => {
  it('keeps a height across the send cycle that removes and re-adds the row', () => {
    const rows = sizes();
    rows.remember('t9', 512);
    // The queue hold removes the row on the send and re-adds it on the drain;
    // the height must be there for the re-add, which is the frame the shake
    // rode (#1890).
    expect(rows.sizeOf('t9'), 'the row comes back at the height it had').toBe(512);
  });

  it('ignores a zero-size render, which is a layout in flight rather than a fact', () => {
    const rows = sizes();
    rows.remember('t1', 400);
    rows.remember('t1', 0);
    expect(rows.sizeOf('t1'), 'the earlier measurement stands').toBe(400);
  });

  it('forgets the rows the conversation no longer holds', () => {
    const rows = sizes();
    rows.remember('t1', 300);
    rows.remember('t2', 500);
    rows.prune(['t2', 't3']);
    expect(rows.sizeOf('t1'), 'a dropped turn goes').toBeUndefined();
    expect(rows.sizeOf('t2'), 'a held one stays').toBe(500);
  });

  it('does not forget a neighbour column, which shares no store', () => {
    const mine = sizes();
    const theirs = sizes();
    mine.remember('t1', 300);
    theirs.remember('t1', 700);
    mine.prune(['other']);
    expect(theirs.sizeOf('t1'), 'the other column keeps its own measurement').toBe(700);
  });

  it('has nothing to say about a key it never saw', () => {
    const rows = sizes();
    expect(rows.sizeOf('never')).toBeUndefined();
    expect(rows.sizeOf(null)).toBeUndefined();
  });
});

describe('the middle height a page is sized by', () => {
  it('is the middle value of an odd count, not the mean', () => {
    // The mean of these three is 800, so a mean implementation reads 800.
    const rows = sizes();
    for (const [key, height] of [
      ['a', 300],
      ['b', 600],
      ['c', 1500],
    ] as const) {
      rows.remember(key, height);
    }
    expect(rows.median(), 'the middle measurement, not a mean').toBe(600);
  });

  it('is the mean of the two middles on an even count, not the mean of all', () => {
    // The mean of all four is 1100, so a mean implementation reads 1100.
    const rows = sizes();
    for (const [key, height] of [
      ['a', 300],
      ['b', 600],
      ['c', 1500],
      ['d', 2000],
    ] as const) {
      rows.remember(key, height);
    }
    expect(rows.median(), 'the pair either side of the middle').toBe(1050);
  });

  it('says nothing before any row measured, so a caller keeps its own default', () => {
    expect(sizes().median(), 'no measurements, no median').toBeUndefined();
  });

  it('is one giant turn among many and not the page after it', () => {
    // The transcript's own shape: most turns short, one enormous tool output.
    const rows = sizes();
    for (let at = 0; at < 9; at += 1) rows.remember(`t${at}`, 300);
    rows.remember('giant', 20000);
    expect(rows.median(), 'a median is what a page can be sized by').toBe(300);
  });
});

describe('the list cache seed', () => {
  it('maps each row key to its remembered height in the row order given', () => {
    const remembered = new Map([
      ['t2', 180],
      ['t1', 64],
    ]);
    const [heights, fallback] = seedSizes(
      [{ key: 't1' }, { key: 't3' }, { key: 't2' }],
      remembered,
      120,
    );
    expect(heights, 'each row lands at its own index').toEqual([64, -1, 180]);
    expect(fallback, 'the default size rides beside them').toBe(120);
  });

  it('gives an unmeasured row -1, which the list reads as unknown', () => {
    const [heights] = seedSizes([{ key: 'never' }], new Map(), 120);
    expect(heights).toEqual([-1]);
  });
});

describe('what a held row reserves', () => {
  it('comes back at the height it measured, which is the shake the hold exists for', () => {
    expect(heldReserve(512), 'a measured row holds its own space').toBe('512px');
  });

  it('reserves nothing for a row that never measured, so no estimate draws as a plane', () => {
    // The maintainer, 2026-10-11: an unmeasured held row reserved the 386px estimate as
    // an EMPTY box and stood as a black plane for the whole queue wait - the
    // queued words are the pile's to draw, and an estimate is not a size the
    // row ever had.
    expect(heldReserve(undefined), 'nothing measured, nothing reserved').toBeUndefined();
  });
});
