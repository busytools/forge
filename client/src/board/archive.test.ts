import { writable, type Writable } from 'svelte/store';
import { describe, expect, it, vi } from 'vitest';

import { archivedFrom, readArchived } from './archive';
import type { Connection, ConnectionStatus } from '../socket';
import type { StoreValue } from '../stores';

describe('the closed view as the toggle narrows it', () => {
  it('reads each project with its rows', () => {
    const wire = archivedFrom({
      projects: [
        {
          project: { org: 'TestOrg', name: 'proj' },
          rows: [{ id: 't1', project_name: 'proj', subject: 'a closed row', status: 'completed' }],
        },
      ],
    });
    expect(wire.refused).toBeNull();
    expect(wire.projects).toHaveLength(1);
    expect(wire.projects[0]?.rows.map((row) => row.id)).toEqual(['t1']);
  });

  it('draws a malformed project entry as a failure, not a shorter shelf', () => {
    const wire = archivedFrom({
      projects: [{ project: { org: 'TestOrg', name: 'proj' }, rows: [] }, { rows: [] }],
    });
    expect(wire.refused).toBe('the archive carried a project this client could not read');
    expect(wire.projects.map((project) => project.project.name)).toEqual(['proj']);
  });

  it("keeps the server's own refusal as the refusal", () => {
    const wire = archivedFrom({ refused: 'the task archive could not be read: disk' });
    expect(wire.refused).toBe('the task archive could not be read: disk');
  });
});

/** A connection holding one controllable store value and its status listeners. */
function fakeArchive(): {
  connection: Connection;
  state: Writable<StoreValue>;
  statuses: Set<(status: ConnectionStatus) => void>;
  unsubscribed: () => number;
} {
  const state = writable<StoreValue>({
    snapshot: null,
    updates: [],
    state: { kind: 'loading' },
    dropped: 0,
    version: null,
    unexpected: [],
  });
  const statuses = new Set<(status: ConnectionStatus) => void>();
  let unsubscribed = 0;
  const connection = {
    subscribe: () => ({
      value: state,
      unsubscribe: () => {},
    }),
    unsubscribe: () => {
      unsubscribed += 1;
    },
    onStatus: (fn: (status: ConnectionStatus) => void) => {
      statuses.add(fn);
      return () => statuses.delete(fn);
    },
  } as unknown as Connection;
  return { connection, state, statuses, unsubscribed: () => unsubscribed };
}

describe('reading the closed view once', () => {
  it('an archive read settles on snapshot, refusal or close', async () => {
    const snap = fakeArchive();
    const pending = readArchived(snap.connection);
    snap.state.set({
      snapshot: {
        projects: [
          {
            project: { org: 'TestOrg', name: 'proj' },
            rows: [
              { id: 't1', project_name: 'proj', subject: 'a closed row', status: 'completed' },
            ],
          },
        ],
      },
      updates: [],
      state: { kind: 'ready' },
      dropped: 0,
      version: 1,
      unexpected: [],
    });
    const wire = await pending;
    expect(wire.refused).toBeNull();
    expect(wire.wire?.projects.map((project) => project.project.name)).toEqual(['proj']);
    expect(snap.unsubscribed(), 'the snapshot read unsubscribes once').toBe(1);
    expect(snap.statuses.size, 'and stops listening for a close').toBe(0);

    const refused = fakeArchive();
    const refusal = readArchived(refused.connection);
    refused.state.set({
      snapshot: null,
      updates: [],
      state: { kind: 'refused', why: 'disk' },
      dropped: 0,
      version: null,
      unexpected: [],
    });
    expect(await refusal, 'a refusal is kept as the reason').toEqual({
      wire: null,
      refused: 'disk',
    });
    expect(refused.unsubscribed(), 'the refused read unsubscribes once').toBe(1);
    expect(refused.statuses.size, 'and stops listening for a close').toBe(0);

    const closed = fakeArchive();
    const waiting = readArchived(closed.connection);
    for (const fn of closed.statuses) fn('closed');
    expect(await waiting, 'closing the connection ends the wait').toEqual({
      wire: null,
      refused: 'the connection closed before the archive answered',
    });
    expect(closed.unsubscribed(), 'the closed read unsubscribes once').toBe(1);
    expect(closed.statuses.size, 'and releases its close listener').toBe(0);
  });

  it('settles a read on a pre-closed connection without leaking its status listener', async () => {
    const statuses = new Set<(status: ConnectionStatus) => void>();
    let unsubscribed = 0;
    const refused = writable<StoreValue>({
      snapshot: null,
      updates: [],
      state: { kind: 'refused', why: 'this connection is closed' },
      dropped: 0,
      version: null,
      unexpected: [],
    });
    const connection = {
      // A closed connection answers subscribe with a refused store whose
      // value fires synchronously, before subscribe returns.
      subscribe: () => ({ value: refused, unsubscribe: () => {} }),
      unsubscribe: () => {
        unsubscribed += 1;
      },
      onStatus: (fn: (status: ConnectionStatus) => void) => {
        statuses.add(fn);
        return () => statuses.delete(fn);
      },
    } as unknown as Connection;

    await expect(readArchived(connection)).resolves.toEqual({
      wire: null,
      refused: 'this connection is closed',
    });
    expect(statuses.size, 'the status listener added after the synchronous answer leaked').toBe(0);
    expect(unsubscribed, 'the refused read unsubscribes once').toBe(1);
  });

  it('sets no timer and stays pending while the connection stays open', async () => {
    vi.useFakeTimers();
    try {
      const held = fakeArchive();
      let outcome: unknown = null;
      void readArchived(held.connection).then((value) => {
        outcome = value;
      });
      await vi.advanceTimersByTimeAsync(60_000);
      expect(outcome, 'no timer gives up on the read').toBeNull();
      expect(held.unsubscribed(), 'and nothing unsubscribes while it waits').toBe(0);
      for (const fn of held.statuses) fn('closed');
      await Promise.resolve();
      expect(outcome).toEqual({
        wire: null,
        refused: 'the connection closed before the archive answered',
      });
      expect(held.unsubscribed()).toBe(1);
    } finally {
      vi.useRealTimers();
    }
  });
});
