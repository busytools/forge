import { flushSync } from 'svelte';

import { PROTOCOL_VERSION, type ServerMessage } from '../../protocol';
import type { Connection, ConnectionStatus } from '../../socket';
import type { SessionSlot } from '../../wire/types';

/** One dispatch page ask the stub recorded. */
export interface DispatchPageAsk {
  conversation: SessionSlot;
  dispatch: string;
  before: string | null;
}

/** One dispatch watch ask the stub recorded. */
export interface WatchDispatchAsk {
  conversation: SessionSlot;
  dispatch: string;
  watch: boolean;
}

/** One dispatch ask or watch ask, in the order the connection received it. */
export type DispatchAskOrder =
  { kind: 'page'; before: string | null } | { kind: 'watch'; watch: boolean };

/** Options for the stub's greeting. */
export interface ChatStubOptions {
  /** The server protocol the stub reports; defaults to this client's own. */
  protocol?: number | null;
}

/**
 * A connection a Chat mount test drives by hand, answering only what a mount
 * asks, and the page it can be handed.
 */
export function chatStub(
  conversation: SessionSlot,
  options: ChatStubOptions = {},
): {
  connection: Connection;
  page: (turns: unknown[]) => void;
  send: (message: ServerMessage) => void;
  status: (next: ConnectionStatus) => void;
  refusePage: (next: boolean) => void;
  setProtocol: (next: number | null) => void;
  asks: {
    dispatchPage: DispatchPageAsk[];
    watchDispatch: WatchDispatchAsk[];
    order: DispatchAskOrder[];
  };
} {
  const listeners = new Set<(message: ServerMessage) => void>();
  const watchers = new Set<(status: ConnectionStatus) => void>();
  const asks = {
    dispatchPage: [] as DispatchPageAsk[],
    watchDispatch: [] as WatchDispatchAsk[],
    order: [] as DispatchAskOrder[],
  };
  let open = true;
  let refusePages = false;
  let protocol = options.protocol === undefined ? PROTOCOL_VERSION : options.protocol;
  const connection = {
    subscribe: () => ({ state: () => ({ kind: 'ready' as const }) }),
    unsubscribe: () => undefined,
    refresh: () => undefined,
    dispatch: () => null,
    more: () => true,
    dispatchPage: (at: SessionSlot, dispatch: string, before: string | null) => {
      if (!open || refusePages) return false;
      asks.dispatchPage.push({ conversation: at, dispatch, before });
      asks.order.push({ kind: 'page', before });
      return true;
    },
    watchDispatch: (at: SessionSlot, dispatch: string, watch: boolean) => {
      if (!open) return false;
      asks.watchDispatch.push({ conversation: at, dispatch, watch });
      asks.order.push({ kind: 'watch', watch });
      return true;
    },
    onMessage: (fn: (message: ServerMessage) => void) => {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
    onStatus: (fn: (status: ConnectionStatus) => void) => {
      watchers.add(fn);
      return () => watchers.delete(fn);
    },
    store: () => undefined,
    settings: () => null,
    serverProtocol: () => protocol,
    status: () => (open ? ('open' as const) : ('closed' as const)),
    close: () => undefined,
  } as unknown as Connection;
  const send = (message: ServerMessage): void => {
    for (const fn of listeners) fn(message);
    flushSync();
  };
  return {
    connection,
    asks,
    send,
    status(next: ConnectionStatus): void {
      open = next === 'open';
      for (const fn of watchers) fn(next);
      flushSync();
    },
    refusePage(next: boolean): void {
      refusePages = next;
    },
    setProtocol(next: number | null): void {
      protocol = next;
    },
    page(turns: unknown[]): void {
      send({ kind: 'page', conversation, turns, cursor: null });
    },
  };
}
