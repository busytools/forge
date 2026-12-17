import { describe, expect, it, vi } from 'vitest';

import type { Connection } from '../socket';
import type { Anchor } from './anchor';
import {
  Places,
  conversationsFor,
  releaseConversation,
  rowHeightsFor,
  trackShown,
  turnSizesFor,
} from './conversations';

const anchor = (key: string): Anchor => ({ key, into: 10 });

describe('the saved places', () => {
  /**
   * **The announced id decides, and only a moved id takes the place.** The
   * column drops a shown seat's place itself when the occupant changes, so
   * this store's own delete is what covers a seat nobody is drawing - the
   * comparison is the rule either way, and this pins it without a Chat.
   */
  it('keeps the place for the same occupant and drops it for a moved one', () => {
    const places = new Places();
    places.keep('seat', 's1', anchor('t1:r'));

    places.settle('seat', 's1');
    expect(places.of('seat'), 'the same conversation keeps it').toBeDefined();

    places.settle('seat', 's2');
    expect(places.of('seat'), 'a moved id takes it').toBeUndefined();
  });

  it('keeps a place an announcement names no id for', () => {
    const places = new Places();
    places.keep('seat', 's1', anchor('t1:r'));

    places.settle('seat', null);

    expect(places.of('seat'), 'nothing was announced to settle it').toBeDefined();
  });

  it('drops a place recorded before any id when an id is announced', () => {
    const places = new Places();
    places.keep('seat', null, anchor('t1:r'));

    places.settle('seat', 's1');

    expect(places.of('seat'), 'a replacement is the only word it has').toBeUndefined();
  });
});

describe('the per-seat row memories', () => {
  const connection = {} as Connection;

  it('keeps each seat its own turn sizes and item heights across a switch', () => {
    turnSizesFor(connection, 'a').remember('t1', 300);
    rowHeightsFor(connection, 'a').set('t1:r', 300);
    turnSizesFor(connection, 'b').remember('t1', 500);
    rowHeightsFor(connection, 'b').set('t1:r', 500);

    expect(turnSizesFor(connection, 'a').sizeOf('t1'), 'A keeps its size').toBe(300);
    expect(rowHeightsFor(connection, 'a').get('t1:r'), 'A keeps its item height').toBe(300);
    expect(turnSizesFor(connection, 'a'), 'A and B do not share a store').not.toBe(
      turnSizesFor(connection, 'b'),
    );
    expect(rowHeightsFor(connection, 'a'), 'nor a height map').not.toBe(
      rowHeightsFor(connection, 'b'),
    );
  });

  it('prunes one seat without touching a neighbour', () => {
    const a = turnSizesFor(connection, 'a');
    const b = turnSizesFor(connection, 'b');
    const ah = rowHeightsFor(connection, 'a');
    const bh = rowHeightsFor(connection, 'b');
    a.remember('t1', 300);
    b.remember('t1', 500);
    ah.set('t1:r', 300);
    bh.set('t1:r', 500);

    b.prune(['other']);
    bh.delete('t1:r');

    expect(a.sizeOf('t1'), "B's prune forgot A's turn").toBe(300);
    expect(ah.get('t1:r'), "B's prune forgot A's item height").toBe(300);
  });

  it('drops both memories when the seat is released, leaving a neighbour alone', () => {
    const sizes = turnSizesFor(connection, 'a');
    const heights = rowHeightsFor(connection, 'a');
    sizes.remember('t1', 300);
    heights.set('t1:r', 300);
    turnSizesFor(connection, 'b').remember('t1', 500);
    rowHeightsFor(connection, 'b').set('t1:r', 500);

    releaseConversation(connection, 'a');

    expect(turnSizesFor(connection, 'a'), 'a released seat starts empty').not.toBe(sizes);
    expect(turnSizesFor(connection, 'a').sizeOf('t1')).toBeUndefined();
    expect(rowHeightsFor(connection, 'a'), 'and its height map goes with it').not.toBe(heights);
    expect(rowHeightsFor(connection, 'a').size).toBe(0);
    expect(turnSizesFor(connection, 'b').sizeOf('t1'), "the neighbour's memory stays").toBe(500);
    expect(rowHeightsFor(connection, 'b').get('t1:r')).toBe(500);
    expect(conversationsFor(connection).turnSizes.has('b')).toBe(true);
  });
});

const keyAt = (n: number): string => `session:TestOrg/proj/held-${n}`;

/** Seed one fake held conversation, with its own stop spy. */
function holdSeat(connection: Connection, key: string): ReturnType<typeof vi.fn> {
  const held = conversationsFor(connection);
  const stop = vi.fn();
  held.live.set(key, {
    connection,
    chat: {
      evictCarry: () => ({
        waiting: [],
        drained: [],
        plainDrawn: [],
        emptied: [],
        unturned: [],
        rows: [],
        released: [],
      }),
      evictPendingFrames: () => [],
    } as never,
    stop,
  });
  held.kept.set(key, {} as never);
  return stop;
}

describe('the held conversation working set', () => {
  it('holds the conversations of the eight most recently shown seats', () => {
    const connection = {} as unknown as Connection;
    const stops = Array.from({ length: 8 }, (_, i) => holdSeat(connection, keyAt(i)));
    for (let i = 0; i < 8; i += 1) {
      expect(trackShown(connection, keyAt(i))).toBe(false);
    }
    const held = conversationsFor(connection);
    expect(held.live.size).toBe(8);
    expect(held.kept.size).toBe(8);
    for (const stop of stops) expect(stop).not.toHaveBeenCalled();
  });

  it('evicts the least recently shown conversation on the ninth seat', () => {
    const connection = {} as unknown as Connection;
    const stops = Array.from({ length: 9 }, (_, i) => holdSeat(connection, keyAt(i)));
    for (let i = 0; i < 9; i += 1) {
      expect(trackShown(connection, keyAt(i))).toBe(false);
    }
    const held = conversationsFor(connection);
    expect(held.live.has(keyAt(0))).toBe(false);
    expect(held.kept.has(keyAt(0))).toBe(false);
    expect(stops[0]).toHaveBeenCalledOnce();
    for (let i = 1; i < 9; i += 1) expect(stops[i]).not.toHaveBeenCalled();
    expect(held.evicted.has(keyAt(0))).toBe(true);
    expect(held.recent).toEqual([1, 2, 3, 4, 5, 6, 7, 8].map(keyAt));
  });

  it('a visit moves its seat to most recent', () => {
    const connection = {} as unknown as Connection;
    for (let i = 0; i < 8; i += 1) {
      holdSeat(connection, keyAt(i));
      trackShown(connection, keyAt(i));
    }
    expect(trackShown(connection, keyAt(0))).toBe(false);
    holdSeat(connection, keyAt(8));
    expect(trackShown(connection, keyAt(8))).toBe(false);
    const held = conversationsFor(connection);
    expect(held.live.has(keyAt(1))).toBe(false);
    expect(held.live.has(keyAt(0))).toBe(true);
  });

  it('an evicted seat reports an evicted return once and is held again', () => {
    const connection = {} as unknown as Connection;
    for (let i = 0; i < 9; i += 1) {
      holdSeat(connection, keyAt(i));
      trackShown(connection, keyAt(i));
    }
    const held = conversationsFor(connection);
    expect(held.recent).toEqual([1, 2, 3, 4, 5, 6, 7, 8].map(keyAt));
    expect(held.evicted.has(keyAt(0))).toBe(true);

    expect(trackShown(connection, keyAt(0))).toBe(true);
    expect(held.recent).toEqual([2, 3, 4, 5, 6, 7, 8, 0].map(keyAt));
    expect(held.evicted.has(keyAt(1))).toBe(true);
    expect(held.evicted.has(keyAt(0))).toBe(false);

    holdSeat(connection, keyAt(0));
    expect(trackShown(connection, keyAt(0))).toBe(false);
    expect(held.recent).toEqual([2, 3, 4, 5, 6, 7, 8, 0].map(keyAt));
    expect(held.evicted).toEqual(new Set([keyAt(1)]));
  });

  it('releaseConversation forgets the recency entry and the evicted flag', () => {
    const connection = {} as unknown as Connection;
    for (let i = 0; i < 9; i += 1) {
      holdSeat(connection, keyAt(i));
      trackShown(connection, keyAt(i));
    }
    const held = conversationsFor(connection);
    expect(held.recent, 'precondition: the released key is in the recency order').toContain(
      keyAt(4),
    );

    releaseConversation(connection, keyAt(4));
    expect(held.recent, 'the released key leaves the recency order').not.toContain(keyAt(4));
    expect(held.evicted.has(keyAt(4))).toBe(false);
    expect(held.live.size).toBe(7);

    holdSeat(connection, keyAt(9));
    trackShown(connection, keyAt(9));
    expect(held.live.size, 'the working set still holds eight conversations').toBe(8);
    expect(held.live.has(keyAt(1)), 'the true oldest stays held').toBe(true);
    expect(held.recent).toEqual([1, 2, 3, 5, 6, 7, 8, 9].map(keyAt));

    releaseConversation(connection, keyAt(0));
    expect(held.evicted.has(keyAt(0)), 'a released evicted key loses its flag').toBe(false);
  });
});
