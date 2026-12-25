/**
 * The recording connection a Router mount test runs a seat's page over.
 *
 * **The stores are real** (a frame folds the way it does on the socket), the
 * dispatch records what it was sent, and the test speaks the seat's own
 * messages through `say`. Every other connection method refuses by name, so a
 * branch reaching one fails loudly rather than drawing on nothing.
 */

import type { ServerMessage, Subject } from '../../protocol';
import { PROTOCOL_VERSION, subjectKey } from '../../protocol';
import type { Connection, ConnectionStatus } from '../../socket';
import { Stores } from '../../stores';
import { DEFAULT_SETTINGS } from '../../wire/types';
import { refusingConnection } from './router-mount';

export interface LiveWire {
  connection: Connection;
  say: (message: ServerMessage) => void;
  stores: Stores;
  sent: Record<string, unknown>[];
}

export function live(): LiveWire {
  const stores = new Stores();
  const sent: Record<string, unknown>[] = [];
  /** The subjects the page has actually subscribed: a store alone is not one. */
  const wants = new Set<string>();
  const listeners = new Set<(message: ServerMessage) => void>();
  const quiet = (): (() => void) => () => {};
  const connection = refusingConnection(
    'this palette mount reached a part of the connection it should not have',
    {
      subscribe: (what: Subject) => {
        wants.add(subjectKey(what));
        return stores.open(what);
      },
      unsubscribe: (what: Subject) => {
        wants.delete(subjectKey(what));
        return stores.close(what);
      },
      holds: (what: Subject) => wants.has(subjectKey(what)),
      refresh: () => true,
      showing: () => {},
      relist: () => {},
      release: () => {},
      dispatch: (command: Record<string, unknown>) => {
        sent.push(command);
        return Promise.resolve(null);
      },
      more: () => false,
      seatRange: () => false,
      frame: () => true,
      onBrowserAsk: quiet,
      browserRole: () => true,
      browserRoleKnown: () => true,
      onBrowserRole: quiet,
      onProfilesChanged: quiet,
      takeBrowserRole: () => {},
      onAsk: quiet,
      onMessage: (fn: (message: ServerMessage) => void) => {
        listeners.add(fn);
        return () => {
          listeners.delete(fn);
        };
      },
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
    },
  );
  return {
    stores,
    connection,
    sent,
    say: (message) => {
      for (const fn of listeners) fn(message);
    },
  };
}
