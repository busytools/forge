import { describe, expect, it } from 'vitest';

import { callOutputWatches, readCallOutput } from './call-read';
import { Outputs } from './outputs.svelte';
import { subjectKey } from '../protocol';
import type { Connection, ConnectionStatus } from '../socket';
import type { SessionSlot } from '../wire/types';

const slot: SessionSlot = { org: 'org', project: 'proj', label: 'seat' };
const seat = subjectKey({ session: slot });

type Dispatch = Pick<Connection, 'dispatch'>['dispatch'];
type Call = { command: Parameters<Dispatch>[0]; at: Parameters<Dispatch>[1] };

/** A connection whose dispatch calls are recorded and answered by `respond`. */
function recorder(respond: () => Promise<unknown> = () => Promise.resolve(null)): {
  connection: Pick<Connection, 'dispatch'>;
  calls: Call[];
} {
  const calls: Call[] = [];
  return {
    calls,
    connection: {
      dispatch: (command, at) => {
        calls.push({ command, at });
        return respond();
      },
    },
  };
}

describe('reading a call output through the page wiring', () => {
  it('dispatches once while the ask for a call is outstanding', () => {
    const { connection, calls } = recorder();
    const outputs = new Outputs();
    readCallOutput(outputs, connection, slot, 'tu-1');
    readCallOutput(outputs, connection, slot, 'tu-1');
    expect(calls).toHaveLength(1);
  });

  it('dispatches again once the answer has been posted', () => {
    const { connection, calls } = recorder();
    const outputs = new Outputs();
    readCallOutput(outputs, connection, slot, 'tu-1');
    expect(calls).toHaveLength(1);
    outputs.post(seat, 'tu-1', { kind: 'no_path' });
    readCallOutput(outputs, connection, slot, 'tu-1');
    expect(calls).toHaveLength(2);
  });

  it('a final ask supersedes an outstanding tick ask and dispatches', () => {
    const { connection, calls } = recorder();
    const outputs = new Outputs();
    readCallOutput(outputs, connection, slot, 'tu-1');
    readCallOutput(outputs, connection, slot, 'tu-1', true);
    expect(calls).toHaveLength(2);
  });

  it('a final ask with no outstanding mark dispatches once', () => {
    const { connection, calls } = recorder();
    const outputs = new Outputs();
    readCallOutput(outputs, connection, slot, 'tu-1', true);
    expect(calls).toHaveLength(1);
  });

  it('two final asks in a row dispatch once until answered', () => {
    const { connection, calls } = recorder();
    const outputs = new Outputs();
    readCallOutput(outputs, connection, slot, 'tu-1', true);
    readCallOutput(outputs, connection, slot, 'tu-1', true);
    expect(calls).toHaveLength(1);
    outputs.post(seat, 'tu-1', { kind: 'no_path' });
    readCallOutput(outputs, connection, slot, 'tu-1', true);
    expect(calls).toHaveLength(2);
  });

  it('a synchronous throw from dispatch releases the mark', () => {
    const { connection, calls } = recorder((): Promise<unknown> => {
      throw new Error('socket closed');
    });
    const outputs = new Outputs();
    readCallOutput(outputs, connection, slot, 'tu-1');
    expect(calls).toHaveLength(1);
    readCallOutput(outputs, connection, slot, 'tu-1');
    expect(calls).toHaveLength(2);
  });

  it('a rejected dispatch promise releases the mark', async () => {
    const { connection, calls } = recorder(() => Promise.reject(new Error('lost')));
    const outputs = new Outputs();
    readCallOutput(outputs, connection, slot, 'tu-1');
    expect(calls).toHaveLength(1);
    await Promise.resolve();
    readCallOutput(outputs, connection, slot, 'tu-1');
    expect(calls).toHaveLength(2);
  });

  it('sends the slot as the key and the session slot the command is addressed to', () => {
    const { connection, calls } = recorder();
    const outputs = new Outputs();
    readCallOutput(outputs, connection, slot, 'tu-key');
    expect(calls).toEqual([
      { command: { read_call_output: { key: slot, call_id: 'tu-key' } }, at: slot },
    ]);
  });
});

describe('watching a call output through the page wiring', () => {
  type Watch = { slot: SessionSlot; callId: string; watch: boolean };

  /** A connection that records watches and lets a test announce status changes. */
  function watching(): {
    connection: Pick<Connection, 'watchCallOutput' | 'onStatus'>;
    watches: Watch[];
    status(next: ConnectionStatus): void;
  } {
    const watches: Watch[] = [];
    const listeners = new Set<(status: ConnectionStatus) => void>();
    return {
      watches,
      connection: {
        watchCallOutput: (at, callId, watch) => {
          watches.push({ slot: at, callId, watch });
        },
        onStatus: (fn) => {
          listeners.add(fn);
          return () => listeners.delete(fn);
        },
      },
      status(next) {
        for (const fn of [...listeners]) fn(next);
      },
    };
  }

  it('re-arms a watched row when the connection reopens and stops on dispose', () => {
    const conn = watching();
    const { connection, watches } = conn;
    const held = callOutputWatches(connection, slot);
    held.set('tu-1', true);
    held.set('tu-2', true);
    held.set('tu-1', false);
    expect(watches, 'each set sends its watch').toEqual([
      { slot, callId: 'tu-1', watch: true },
      { slot, callId: 'tu-2', watch: true },
      { slot, callId: 'tu-1', watch: false },
    ]);

    watches.length = 0;
    conn.status('closed');
    expect(watches, 'a drop sends nothing').toEqual([]);
    conn.status('open');
    expect(watches, 'a reopen re-arms the row still watched').toEqual([
      { slot, callId: 'tu-2', watch: true },
    ]);

    watches.length = 0;
    held.dispose();
    expect(watches, 'dispose stops the watch it still held').toEqual([
      { slot, callId: 'tu-2', watch: false },
    ]);
    watches.length = 0;
    conn.status('open');
    expect(watches, 'and a later reopen arms nothing: the listener is gone').toEqual([]);
  });
});
