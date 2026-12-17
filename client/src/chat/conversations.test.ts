import { describe, expect, it } from 'vitest';

import type { Connection } from '../socket';
import type { Anchor } from './anchor';
import {
  Places,
  conversationsFor,
  releaseConversation,
  rowHeightsFor,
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
