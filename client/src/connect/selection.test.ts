// @vitest-environment jsdom
/**
 * Which connection the door dials, pinned.
 *
 * **One socket on every client**: the page holds the connection itself
 * whether it runs in a browser, the desktop shell or the phone shell. The
 * Tauri marker changes nothing.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';

const invoke = vi.hoisted(() => vi.fn(() => Promise.resolve(undefined)));
const listen = vi.hoisted(() => vi.fn(() => Promise.resolve(() => undefined)));

vi.mock('@tauri-apps/api/core', () => ({ invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen, emit: () => Promise.resolve() }));

import { connectTo } from './attempt';

const marker = (): Record<string, unknown> => window as unknown as Record<string, unknown>;

afterEach(() => {
  invoke.mockClear();
  listen.mockClear();
  delete marker()['__TAURI_INTERNALS__'];
  vi.restoreAllMocks();
});

describe('the connection the door dials', () => {
  it('dials the page socket with or without the shell marker', async () => {
    for (const shell of [false, true]) {
      if (shell) marker()['__TAURI_INTERNALS__'] = {};
      else delete marker()['__TAURI_INTERNALS__'];
      const opened = vi.spyOn(globalThis, 'WebSocket');
      // No greeting will come from a dead address, so the door gives up on
      // its own deadline - which is the point: what is asserted is WHICH way
      // it dialled, not what answered.
      await connectTo('127.0.0.1:1', 50).catch(() => undefined);
      expect(opened, `a client keeps the page socket (shell=${String(shell)})`).toHaveBeenCalled();
      opened.mockRestore();
      expect(invoke, 'no client dials through the shell half').not.toHaveBeenCalledWith(
        'client_connect',
        expect.anything(),
      );
    }
  });
});
