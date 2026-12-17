import { describe, expect, it } from 'vitest';

import {
  abandonAsks,
  dropAsks,
  forgetAsk,
  forgetAsks,
  liveAsksFor,
  noteAsk,
  pendingAsksFor,
  retireFor,
} from './ask-ledger';
import { subjectKey, type ServerMessage } from './protocol';
import type { SessionSlot } from './wire/types';

const SEAT: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'one' };
const OTHER: SessionSlot = { ...SEAT, label: 'two' };
const KEY = subjectKey({ session: SEAT });
const OTHER_KEY = subjectKey({ session: OTHER });

const page = (slot: SessionSlot, cursor: string | null = null): ServerMessage => ({
  kind: 'page',
  conversation: slot,
  turns: [],
  cursor,
});

const refusal = (slot: SessionSlot | null): ServerMessage => ({
  kind: 'error',
  what: 'more',
  why: 'gone',
  seat: slot,
});

describe('the per-connection ask ledger', () => {
  it('retires pending asks for a seat oldest first and leaves other seats alone', () => {
    const connection = {};
    const first = noteAsk(connection, KEY);
    const second = noteAsk(connection, KEY);
    const other = noteAsk(connection, OTHER_KEY);

    expect(retireFor(connection, page(SEAT))).toEqual({ token: first, state: 'live', meta: null });
    expect(pendingAsksFor(connection, KEY)).toBe(1);
    expect(retireFor(connection, page(SEAT))).toEqual({ token: second, state: 'live', meta: null });
    expect(pendingAsksFor(connection, KEY)).toBe(0);
    expect(retireFor(connection, page(SEAT))).toBeNull();
    expect(pendingAsksFor(connection, OTHER_KEY)).toBe(1);
    expect(retireFor(connection, page(OTHER))).toEqual({ token: other, state: 'live', meta: null });
  });

  it('is idempotent per message object so every listener reads the same token', () => {
    const connection = {};
    const first = noteAsk(connection, KEY);
    const second = noteAsk(connection, KEY);
    const message = page(SEAT);

    expect(retireFor(connection, message)).toEqual({ token: first, state: 'live', meta: null });
    expect(retireFor(connection, message)).toEqual({ token: first, state: 'live', meta: null });
    expect(pendingAsksFor(connection, KEY)).toBe(1);
    expect(retireFor(connection, page(SEAT))).toEqual({ token: second, state: 'live', meta: null });
  });

  it('clears every pending ask on a seatless more refusal and retires one for a seated refusal', () => {
    const connection = {};
    noteAsk(connection, KEY);
    noteAsk(connection, KEY);
    noteAsk(connection, OTHER_KEY);

    const seatless = refusal(null);
    expect(retireFor(connection, seatless)).toBeNull();
    expect(pendingAsksFor(connection, KEY)).toBe(0);
    expect(pendingAsksFor(connection, OTHER_KEY)).toBe(0);
    expect(retireFor(connection, seatless), 'a second read retires nothing more').toBeNull();

    const fresh = noteAsk(connection, KEY);
    expect(retireFor(connection, refusal(SEAT))).toEqual({
      token: fresh,
      state: 'live',
      meta: null,
    });
    expect(pendingAsksFor(connection, KEY)).toBe(0);

    const subscribe: ServerMessage = {
      kind: 'error',
      what: 'subscribe',
      why: 'no',
      seat: SEAT,
    };
    const kept = noteAsk(connection, KEY);
    expect(retireFor(connection, subscribe)).toBeNull();
    expect(pendingAsksFor(connection, KEY)).toBe(1);
    expect(retireFor(connection, page(SEAT))).toEqual({ token: kept, state: 'live', meta: null });
  });

  it('drops every ask a connection had, tombstones included, and keeps connections separate', () => {
    const one = {};
    const two = {};
    noteAsk(one, KEY);
    noteAsk(one, OTHER_KEY);
    const kept = noteAsk(two, KEY);
    forgetAsks(one, KEY);

    dropAsks(one);

    expect(pendingAsksFor(one, KEY)).toBe(0);
    expect(pendingAsksFor(one, OTHER_KEY)).toBe(0);
    expect(pendingAsksFor(two, KEY)).toBe(1);
    expect(retireFor(two, page(SEAT))).toEqual({ token: kept, state: 'live', meta: null });
  });

  it('marks one seat forgotten in place, leaving its queue position and other seats', () => {
    const connection = {};
    const first = noteAsk(connection, KEY);
    const second = noteAsk(connection, KEY);
    const other = noteAsk(connection, OTHER_KEY);

    forgetAsks(connection, KEY);

    expect(pendingAsksFor(connection, KEY), 'the tombstones keep their queue place').toBe(2);
    expect(liveAsksFor(connection, KEY), 'no ask is live').toBe(0);
    expect(pendingAsksFor(connection, OTHER_KEY)).toBe(1);
    expect(retireFor(connection, page(SEAT))).toEqual({
      token: first,
      state: 'forgotten',
      meta: null,
    });
    expect(pendingAsksFor(connection, KEY)).toBe(1);
    expect(retireFor(connection, page(SEAT))).toEqual({
      token: second,
      state: 'forgotten',
      meta: null,
    });
    expect(pendingAsksFor(connection, KEY)).toBe(0);
    expect(retireFor(connection, page(OTHER))).toEqual({ token: other, state: 'live', meta: null });
  });

  it('marks a seat superseded when a snapshot or catch-up supersedes its asks', () => {
    const connection = {};
    const first = noteAsk(connection, KEY);
    const second = noteAsk(connection, KEY);

    forgetAsks(connection, KEY, 'superseded');

    expect(pendingAsksFor(connection, KEY)).toBe(2);
    expect(liveAsksFor(connection, KEY)).toBe(0);
    expect(retireFor(connection, page(SEAT))).toEqual({
      token: first,
      state: 'superseded',
      meta: null,
    });
    expect(retireFor(connection, page(SEAT))).toEqual({
      token: second,
      state: 'superseded',
      meta: null,
    });
  });

  it('leaves existing tombstones with their own disposition when forgetting the seat', () => {
    const connection = {};
    const first = noteAsk(connection, KEY);
    const second = noteAsk(connection, KEY);
    const third = noteAsk(connection, KEY);

    forgetAsk(connection, KEY, second);
    forgetAsks(connection, KEY, 'forgotten');

    expect(pendingAsksFor(connection, KEY)).toBe(3);
    expect(liveAsksFor(connection, KEY)).toBe(0);
    expect(retireFor(connection, page(SEAT))).toEqual({
      token: first,
      state: 'forgotten',
      meta: null,
    });
    expect(retireFor(connection, page(SEAT))).toEqual({
      token: second,
      state: 'superseded',
      meta: null,
    });
    expect(retireFor(connection, page(SEAT))).toEqual({
      token: third,
      state: 'forgotten',
      meta: null,
    });
  });

  it('marks one token superseded in place and lets later asks pair with their own tokens', () => {
    const connection = {};
    const first = noteAsk(connection, KEY);
    const second = noteAsk(connection, KEY);
    const other = noteAsk(connection, OTHER_KEY);

    expect(forgetAsk(connection, KEY, second), 'a live token is marked').toBe(true);
    expect(forgetAsk(connection, KEY, second), 'a tombstoned token is a no-op').toBe(false);

    expect(pendingAsksFor(connection, KEY), 'the queue keeps its length').toBe(2);
    expect(liveAsksFor(connection, KEY)).toBe(1);
    const third = noteAsk(connection, KEY);
    expect(pendingAsksFor(connection, KEY)).toBe(3);
    expect(liveAsksFor(connection, KEY)).toBe(2);

    expect(retireFor(connection, page(SEAT))).toEqual({ token: first, state: 'live', meta: null });
    expect(retireFor(connection, page(SEAT))).toEqual({
      token: second,
      state: 'superseded',
      meta: null,
    });
    expect(retireFor(connection, page(SEAT))).toEqual({ token: third, state: 'live', meta: null });
    expect(pendingAsksFor(connection, KEY)).toBe(0);
    expect(pendingAsksFor(connection, OTHER_KEY)).toBe(1);
    expect(retireFor(connection, page(OTHER))).toEqual({ token: other, state: 'live', meta: null });
  });

  it('keeps a successor ask queued behind forgotten tombstones so it pairs with its own answer', () => {
    const connection = {};
    const old = noteAsk(connection, KEY);
    forgetAsks(connection, KEY, 'forgotten');
    const successor = noteAsk(connection, KEY);

    expect(pendingAsksFor(connection, KEY)).toBe(2);
    expect(liveAsksFor(connection, KEY)).toBe(1);
    expect(retireFor(connection, page(SEAT))).toEqual({
      token: old,
      state: 'forgotten',
      meta: null,
    });
    expect(retireFor(connection, page(SEAT))).toEqual({
      token: successor,
      state: 'live',
      meta: null,
    });
  });

  it('forgets an absent token as a no-op', () => {
    const connection = {};
    const first = noteAsk(connection, KEY);

    expect(forgetAsk(connection, KEY, first + 1000)).toBe(false);
    expect(forgetAsk(connection, OTHER_KEY, first)).toBe(false);
    expect(pendingAsksFor(connection, KEY)).toBe(1);
    expect(liveAsksFor(connection, KEY)).toBe(1);
    expect(retireFor(connection, page(SEAT))).toEqual({ token: first, state: 'live', meta: null });
  });

  it('attaches supersede metadata to the tombstone and returns it on retirement', () => {
    const connection = {};
    const token = noteAsk(connection, KEY);
    const meta = { direction: 'older' as const, before: 'c2' };

    expect(forgetAsk(connection, KEY, token, meta), 'the live ask is superseded').toBe(true);
    expect(retireFor(connection, page(SEAT)), 'its late answer carries the metadata').toEqual({
      token,
      state: 'superseded',
      meta,
    });
  });

  it('abandons a seat across an occupant swap, tombstones included, clearing their metadata', () => {
    const connection = {};
    const first = noteAsk(connection, KEY);
    const second = noteAsk(connection, KEY);
    const other = noteAsk(connection, OTHER_KEY);
    forgetAsk(connection, KEY, first, { direction: 'older', before: 'c1' });

    abandonAsks(connection, KEY);

    expect(pendingAsksFor(connection, KEY), 'the queue keeps its positions').toBe(2);
    expect(liveAsksFor(connection, KEY), 'no old ask is live').toBe(0);
    expect(retireFor(connection, page(SEAT)), 'the old tombstone is forgotten').toEqual({
      token: first,
      state: 'forgotten',
      meta: null,
    });
    expect(retireFor(connection, page(SEAT)), 'the old live ask is forgotten too').toEqual({
      token: second,
      state: 'forgotten',
      meta: null,
    });
    expect(retireFor(connection, page(OTHER)), 'another seat is untouched').toEqual({
      token: other,
      state: 'live',
      meta: null,
    });
  });
});
