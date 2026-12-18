import { afterEach, describe, expect, it, vi } from 'vitest';

import type { Connection } from '../socket';
import type { SessionSlot } from '../wire/types';
import { clearTerminalLink, installTerminal, terminalLink } from './link';

const seat: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

/**
 * A connection with the terminal half recorded: the page's own link is the
 * only seam between the terminal surfaces and the socket, so its calls are
 * what a case reads.
 */
function recorded(): {
  connection: Connection;
  views: { seat: SessionSlot; id: number | null; cols: number | null; rows: number | null }[];
  inputs: { id: number; bytes: Uint8Array }[];
  frames: Set<(frame: { id: number; seq: number; bytes: Uint8Array }) => void>;
} {
  const views: {
    seat: SessionSlot;
    id: number | null;
    cols: number | null;
    rows: number | null;
  }[] = [];
  const inputs: { id: number; bytes: Uint8Array }[] = [];
  const frames = new Set<(frame: { id: number; seq: number; bytes: Uint8Array }) => void>();
  const connection = {
    terminalView: vi.fn(
      (at: SessionSlot, id: number | null, cols: number | null, rows: number | null) => {
        views.push({ seat: at, id, cols, rows });
        return Promise.resolve(id ?? 1);
      },
    ),
    terminalDetach: vi.fn(() => true),
    terminalResize: vi.fn(() => true),
    terminalPause: vi.fn(() => true),
    terminalControl: vi.fn(() => true),
    terminalInput: vi.fn((id: number, bytes: Uint8Array) => {
      inputs.push({ id, bytes });
      return true;
    }),
    onTerminalFrame: vi.fn(
      (fn: (frame: { id: number; seq: number; bytes: Uint8Array }) => void) => {
        frames.add(fn);
        return () => frames.delete(fn);
      },
    ),
    onMessage: vi.fn(() => () => {}),
  } as unknown as Connection;
  return { connection, views, inputs, frames };
}

afterEach(() => {
  clearTerminalLink();
});

describe('the terminal wire link', () => {
  it('passes show, input and frames through to the connection', async () => {
    const { connection, views, inputs, frames } = recorded();
    installTerminal(connection);
    const link = terminalLink();
    expect(link.attachable).toBe(true);

    await expect(link.show(seat, 3, 80, 24)).resolves.toBe(3);
    expect(views, 'terminalView did not carry the seat and grid').toEqual([
      { seat, id: 3, cols: 80, rows: 24 },
    ]);

    const keys = new Uint8Array([0x61, 0x62]);
    link.input(3, keys);
    expect(inputs, 'terminalInput did not carry the id and bytes').toEqual([
      { id: 3, bytes: keys },
    ]);

    const heard: { id: number; seq: number; bytes: Uint8Array }[] = [];
    const stop = link.onFrame((frame) => heard.push(frame));
    const frame = { id: 3, seq: 9, bytes: new Uint8Array([0x1b]) };
    for (const listener of frames) listener(frame);
    expect(heard, 'onTerminalFrame did not reach the link listener').toEqual([frame]);
    stop();
    expect(frames.size, 'the frame listener outlived its unsubscribe').toBe(0);
  });

  it('detaches on hide', async () => {
    const { connection } = recorded();
    installTerminal(connection);
    await terminalLink().hide();
    expect(
      (connection as unknown as { terminalDetach: ReturnType<typeof vi.fn> }).terminalDetach,
      'hide did not detach the terminal',
    ).toHaveBeenCalledTimes(1);
  });
});
