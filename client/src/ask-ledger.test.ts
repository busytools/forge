import { describe, expect, it } from 'vitest';

import { dropAsks, forgetAsks, noteAsk, pendingAsksFor, retireFor } from './ask-ledger';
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

    expect(retireFor(connection, page(SEAT))).toBe(first);
    expect(pendingAsksFor(connection, KEY)).toBe(1);
    expect(retireFor(connection, page(SEAT))).toBe(second);
    expect(pendingAsksFor(connection, KEY)).toBe(0);
    expect(retireFor(connection, page(SEAT))).toBeNull();
    expect(pendingAsksFor(connection, OTHER_KEY)).toBe(1);
    expect(retireFor(connection, page(OTHER))).toBe(other);
  });

  it('is idempotent per message object so every listener reads the same token', () => {
    const connection = {};
    const first = noteAsk(connection, KEY);
    const second = noteAsk(connection, KEY);
    const message = page(SEAT);

    expect(retireFor(connection, message)).toBe(first);
    expect(retireFor(connection, message)).toBe(first);
    expect(pendingAsksFor(connection, KEY)).toBe(1);
    expect(retireFor(connection, page(SEAT))).toBe(second);
  });

  it('retires a seat-bearing more refusal and ignores a seatless one', () => {
    const connection = {};
    const first = noteAsk(connection, KEY);
    const second = noteAsk(connection, KEY);

    expect(retireFor(connection, refusal(null))).toBeNull();
    expect(pendingAsksFor(connection, KEY)).toBe(2);
    expect(retireFor(connection, refusal(SEAT))).toBe(first);
    expect(pendingAsksFor(connection, KEY)).toBe(1);

    const subscribe: ServerMessage = {
      kind: 'error',
      what: 'subscribe',
      why: 'no',
      seat: SEAT,
    };
    expect(retireFor(connection, subscribe)).toBeNull();
    expect(pendingAsksFor(connection, KEY)).toBe(1);
    expect(retireFor(connection, page(SEAT))).toBe(second);
  });

  it('drops every ask a connection had and keeps connections separate', () => {
    const one = {};
    const two = {};
    noteAsk(one, KEY);
    noteAsk(one, OTHER_KEY);
    const kept = noteAsk(two, KEY);

    dropAsks(one);

    expect(pendingAsksFor(one, KEY)).toBe(0);
    expect(pendingAsksFor(one, OTHER_KEY)).toBe(0);
    expect(pendingAsksFor(two, KEY)).toBe(1);
    expect(retireFor(two, page(SEAT))).toBe(kept);
  });

  it('forgets one seat alone', () => {
    const connection = {};
    noteAsk(connection, KEY);
    const other = noteAsk(connection, OTHER_KEY);

    forgetAsks(connection, KEY);

    expect(pendingAsksFor(connection, KEY)).toBe(0);
    expect(pendingAsksFor(connection, OTHER_KEY)).toBe(1);
    expect(retireFor(connection, page(OTHER))).toBe(other);
  });
});
