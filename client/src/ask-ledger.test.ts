import { describe, expect, it } from 'vitest';

import {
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

    expect(retireFor(connection, page(SEAT))).toEqual({ token: first, state: 'live' });
    expect(pendingAsksFor(connection, KEY)).toBe(1);
    expect(retireFor(connection, page(SEAT))).toEqual({ token: second, state: 'live' });
    expect(pendingAsksFor(connection, KEY)).toBe(0);
    expect(retireFor(connection, page(SEAT))).toBeNull();
    expect(pendingAsksFor(connection, OTHER_KEY)).toBe(1);
    expect(retireFor(connection, page(OTHER))).toEqual({ token: other, state: 'live' });
  });

  it('is idempotent per message object so every listener reads the same token', () => {
    const connection = {};
    const first = noteAsk(connection, KEY);
    const second = noteAsk(connection, KEY);
    const message = page(SEAT);

    expect(retireFor(connection, message)).toEqual({ token: first, state: 'live' });
    expect(retireFor(connection, message)).toEqual({ token: first, state: 'live' });
    expect(pendingAsksFor(connection, KEY)).toBe(1);
    expect(retireFor(connection, page(SEAT))).toEqual({ token: second, state: 'live' });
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
    expect(retireFor(connection, refusal(SEAT))).toEqual({ token: fresh, state: 'live' });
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
    expect(retireFor(connection, page(SEAT))).toEqual({ token: kept, state: 'live' });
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
    expect(retireFor(two, page(SEAT))).toEqual({ token: kept, state: 'live' });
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
    expect(retireFor(connection, page(SEAT))).toEqual({ token: first, state: 'forgotten' });
    expect(pendingAsksFor(connection, KEY)).toBe(1);
    expect(retireFor(connection, page(SEAT))).toEqual({ token: second, state: 'forgotten' });
    expect(pendingAsksFor(connection, KEY)).toBe(0);
    expect(retireFor(connection, page(OTHER))).toEqual({ token: other, state: 'live' });
  });

  it('marks a seat superseded when a snapshot or catch-up supersedes its asks', () => {
    const connection = {};
    const first = noteAsk(connection, KEY);
    const second = noteAsk(connection, KEY);

    forgetAsks(connection, KEY, 'superseded');

    expect(pendingAsksFor(connection, KEY)).toBe(2);
    expect(liveAsksFor(connection, KEY)).toBe(0);
    expect(retireFor(connection, page(SEAT))).toEqual({ token: first, state: 'superseded' });
    expect(retireFor(connection, page(SEAT))).toEqual({ token: second, state: 'superseded' });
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
    expect(retireFor(connection, page(SEAT))).toEqual({ token: first, state: 'forgotten' });
    expect(retireFor(connection, page(SEAT))).toEqual({ token: second, state: 'superseded' });
    expect(retireFor(connection, page(SEAT))).toEqual({ token: third, state: 'forgotten' });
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

    expect(retireFor(connection, page(SEAT))).toEqual({ token: first, state: 'live' });
    expect(retireFor(connection, page(SEAT))).toEqual({ token: second, state: 'superseded' });
    expect(retireFor(connection, page(SEAT))).toEqual({ token: third, state: 'live' });
    expect(pendingAsksFor(connection, KEY)).toBe(0);
    expect(pendingAsksFor(connection, OTHER_KEY)).toBe(1);
    expect(retireFor(connection, page(OTHER))).toEqual({ token: other, state: 'live' });
  });

  it('keeps a successor ask queued behind forgotten tombstones so it pairs with its own answer', () => {
    const connection = {};
    const old = noteAsk(connection, KEY);
    forgetAsks(connection, KEY, 'forgotten');
    const successor = noteAsk(connection, KEY);

    expect(pendingAsksFor(connection, KEY)).toBe(2);
    expect(liveAsksFor(connection, KEY)).toBe(1);
    expect(retireFor(connection, page(SEAT))).toEqual({ token: old, state: 'forgotten' });
    expect(retireFor(connection, page(SEAT))).toEqual({ token: successor, state: 'live' });
  });

  it('forgets an absent token as a no-op', () => {
    const connection = {};
    const first = noteAsk(connection, KEY);

    expect(forgetAsk(connection, KEY, first + 1000)).toBe(false);
    expect(forgetAsk(connection, OTHER_KEY, first)).toBe(false);
    expect(pendingAsksFor(connection, KEY)).toBe(1);
    expect(liveAsksFor(connection, KEY)).toBe(1);
    expect(retireFor(connection, page(SEAT))).toEqual({ token: first, state: 'live' });
  });
});
