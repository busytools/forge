import { describe, expect, it } from 'vitest';

import { readCallOutput } from './call-read';
import { Outputs } from './outputs.svelte';
import { subjectKey } from '../protocol';
import type { Connection } from '../socket';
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
