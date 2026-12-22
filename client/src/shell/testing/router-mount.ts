/**
 * The connection and home read the Router mount tests hand the real Router.
 *
 * The home and wire mounts each drive Router over the same stub connection
 * and loading-record shape, so both import them from here. The other mounts
 * answer only the connection methods their branch reaches and import the
 * shared refusing base from here too.
 */

import { homeWire } from '../../dev/fixture.data';
import type { HomeRead } from '../../home/live';
import { PROTOCOL_VERSION, type Subject } from '../../protocol';
import type { Connection, ConnectionStatus } from '../../socket';
import { Stores } from '../../stores';
import { DEFAULT_SETTINGS } from '../../wire/types';

/** A home read carrying `wire`, or the loading state when `wire` is null. */
export function reading(wire: HomeRead['wire']): HomeRead {
  return { wire, refused: null, failed: null, report: null };
}

/** The home wire with every dictation model ready, which is what offers the mic. */
export function offeredHome(): typeof homeWire {
  return {
    ...homeWire,
    dictate: {
      ...homeWire.dictate,
      snapshot: {
        ...homeWire.dictate.snapshot,
        models: homeWire.dictate.snapshot.models.map((model) => ({
          ...model,
          state: 'ready' as const,
        })),
      },
    },
  };
}

/**
 * A connection whose every method refuses by name unless the caller answers it.
 *
 * A Router mount drives the real Router over a connection scoped to what its
 * branch reaches: a method the test did not answer is one the page should not
 * reach at all, and throwing is what makes a newly-reached one fail loudly
 * rather than pass quietly.
 */
export function refusingConnection(
  what: string,
  answers: Partial<Record<keyof Connection, unknown>> & Record<string, unknown>,
): Connection {
  const refuse = (): never => {
    throw new Error(what);
  };
  return {
    subscribe: refuse,
    unsubscribe: refuse,
    holds: refuse,
    refresh: refuse,
    showing: refuse,
    claimVaultEnrolment: refuse,
    relist: refuse,
    declare: refuse,
    release: refuse,
    dispatch: refuse,
    more: refuse,
    commitDiff: refuse,
    fileContent: refuse,
    readDocument: refuse,
    seatRange: refuse,
    frame: refuse,
    sendChunk: refuse,
    watchCallOutput: refuse,
    browserInput: refuse,
    browserFileAnswer: refuse,
    onBrowserFrame: refuse,
    onMessage: refuse,
    onAsk: refuse,
    onStatus: refuse,
    store: refuse,
    settings: refuse,
    skew: refuse,
    serverProtocol: refuse,
    status: refuse,
    lastHeard: refuse,
    onHeard: refuse,
    probe: refuse,
    close: refuse,
    ...answers,
  } as unknown as Connection;
}

/**
 * A connection the server render never reaches: the session page subscribes
 * in an effect, and `render` from `svelte/server` runs none.
 *
 * Every method throws so a page that did reach it fails loudly rather than
 * drawing on nothing, except the three readings that answer an idle link
 * rather than refusing the page: `serverProtocol`, which the rail's footer
 * reads as it renders, and `lastHeard` and `onHeard`, which the shell's
 * silence line seeds and watches the link's inbound clock through.
 */
export function untouched(): Connection {
  return refusingConnection('the server render reached the connection', {
    serverProtocol: () => PROTOCOL_VERSION,
    lastHeard: () => null,
    onHeard: () => () => {},
  });
}

/** A connection that answers only what these routes reach. */
export function connectionStub(): Connection {
  const stores = new Stores();
  const quiet = (): (() => void) => () => {};
  return refusingConnection(
    'the router mount reached a part of the connection it should not have',
    {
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
      onAsk: quiet,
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
}
