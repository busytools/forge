import { describe, expect, it, vi } from 'vitest';

import type { Connection } from '../socket';
import type { Anchor } from './anchor';
import {
  Places,
  conversationsFor,
  releaseConversation,
  takeAbandoned,
  trackShown,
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

const keyAt = (n: number): string => `session:TestOrg/proj/held-${n}`;

/** Seed one fake held conversation, with its own stop spy. */
function holdSeat(connection: Connection, key: string, pending = 0): ReturnType<typeof vi.fn> {
  const held = conversationsFor(connection);
  const stop = vi.fn();
  held.live.set(key, {
    connection,
    chat: { pendingAsks: () => pending } as never,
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

  it('carries an evicted conversation pending asks to the fresh one', () => {
    const connection = {} as unknown as Connection;
    for (let i = 0; i < 8; i += 1) {
      holdSeat(connection, keyAt(i), i === 0 ? 2 : 0);
      trackShown(connection, keyAt(i));
    }
    holdSeat(connection, keyAt(8));
    trackShown(connection, keyAt(8));

    const held = conversationsFor(connection);
    expect(held.live.has(keyAt(0))).toBe(false);
    expect(takeAbandoned(connection, keyAt(0)), 'the evicted asks are owed').toBe(2);
    expect(takeAbandoned(connection, keyAt(0)), 'taken once and cleared').toBe(0);
    expect(held.abandoned.has(keyAt(0))).toBe(false);
  });

  it('releaseConversation clears the carried asks with the seat', () => {
    const connection = {} as unknown as Connection;
    for (let i = 0; i < 8; i += 1) {
      holdSeat(connection, keyAt(i), i === 0 ? 2 : 0);
      trackShown(connection, keyAt(i));
    }
    holdSeat(connection, keyAt(8));
    trackShown(connection, keyAt(8));
    const held = conversationsFor(connection);
    expect(held.evicted.has(keyAt(0)), 'precondition: the ask was carried').toBe(true);

    releaseConversation(connection, keyAt(0));

    expect(takeAbandoned(connection, keyAt(0)), 'a released seat keeps no asks').toBe(0);
  });
});
