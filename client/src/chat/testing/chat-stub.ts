import { flushSync } from 'svelte';

import type { ServerMessage } from '../../protocol';
import type { Connection, ConnectionStatus } from '../../socket';
import type { SessionSlot } from '../../wire/types';

/**
 * A connection a Chat mount test drives by hand, answering only what a mount
 * asks, and the page it can be handed.
 */
export function chatStub(conversation: SessionSlot): {
  connection: Connection;
  page: (turns: unknown[]) => void;
} {
  const listeners = new Set<(message: ServerMessage) => void>();
  const connection = {
    subscribe: () => ({ state: () => ({ kind: 'ready' as const }) }),
    unsubscribe: () => undefined,
    refresh: () => undefined,
    dispatch: () => null,
    more: () => true,
    onMessage: (fn: (message: ServerMessage) => void) => {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
    onStatus: (_fn: (status: ConnectionStatus) => void) => () => undefined,
    store: () => undefined,
    settings: () => null,
    status: () => 'open' as const,
    close: () => undefined,
  } as unknown as Connection;
  return {
    connection,
    page(turns: unknown[]): void {
      for (const fn of listeners) {
        fn({ kind: 'page', conversation, turns, cursor: null });
      }
      flushSync();
    },
  };
}
