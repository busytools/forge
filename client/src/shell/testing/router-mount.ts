/**
 * The connection and home read the Router mount tests hand the real Router.
 *
 * The home and wire mounts each drive Router over the same stub connection
 * and loading-record shape, so both import them from here.
 */

import type { HomeRead } from '../../home/live';
import { PROTOCOL_VERSION, type Subject } from '../../protocol';
import type { Connection, ConnectionStatus } from '../../socket';
import { Stores } from '../../stores';
import { DEFAULT_SETTINGS } from '../../wire/types';

/** A home read carrying `wire`, or the loading state when `wire` is null. */
export function reading(wire: HomeRead['wire']): HomeRead {
  return { wire, refused: null, failed: null, report: null };
}

/** A connection that answers only what these routes reach. */
export function connectionStub(): Connection {
  const stores = new Stores();
  const quiet = (): (() => void) => () => {};
  return {
    subscribe: (what: Subject) => stores.open(what),
    unsubscribe: (what: Subject) => stores.close(what),
    holds: () => true,
    refresh: () => true,
    relist: () => {},
    declare: () => {},
    release: () => {},
    showing: () => {},
    dispatch: () => Promise.resolve(null),
    more: () => false,
    onMessage: quiet,
    onStatus: (fn: (status: ConnectionStatus) => void) => {
      fn('open');
      return () => {};
    },
    store: (what: Subject) => stores.get(what),
    settings: () => DEFAULT_SETTINGS,
    skew: () => null,
    serverProtocol: () => PROTOCOL_VERSION,
    status: () => 'open' as const,
    close: () => {},
  } as unknown as Connection;
}
