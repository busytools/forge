// @vitest-environment jsdom
/**
 * The board's subscription lives as long as its route needs it.
 *
 * **A subscription is a stream: one whole read, then updates** (rule 32, and
 * the server's board patch carries only what moved). The board is held by the
 * Router, so a seat move, a seat's own frames and the reader's own scrolling
 * are all updates to a subscription that is already open - not reasons to
 * release it and buy the whole board again.
 */

import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { homeWire } from '../dev/fixture.data';
import { currentRoute, goTo } from '../routes';
import {
  PROTOCOL_VERSION,
  slotOf,
  subjectKey,
  type ServerMessage,
  type Subject,
} from '../protocol';
import type { ConnectionStatus } from '../socket';
import { Stores } from '../stores';
import { coversHome } from '../wire/fleet';
import type { SessionSlot } from '../wire/types';
import RouteHost from '../testing/RouteHost.svelte';
import { refusingConnection } from './testing/router-mount';

const FIRST: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
const SECOND: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'thread' };
const OTHER: SessionSlot = { org: 'TestOrg', project: 'other', label: 'orchestrator' };

let app: Record<string, unknown> | null = null;

beforeEach(() => {
  currentRoute.set({ name: 'home' });
});

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
  currentRoute.set({ name: 'home' });
});

/**
 * A connection that records every subscription and ask, and holds the real
 * stores so a frame's own fold is exercised.
 */
function recording() {
  const stores = new Stores();
  const asked: { kind: 'subscribe' | 'unsubscribe' | 'refresh'; subject: Subject }[] = [];
  const listeners = new Set<(message: ServerMessage) => void>();
  const quiet = (): (() => void) => () => {};
  const connection = refusingConnection(
    'the board stream mount reached a part of the connection it should not have',
    {
      subscribe: (what: Subject) => {
        asked.push({ kind: 'subscribe', subject: what });
        return stores.open(what);
      },
      unsubscribe: (what: Subject) => {
        asked.push({ kind: 'unsubscribe', subject: what });
        return stores.close(what);
      },
      refresh: (what: Subject) => {
        asked.push({ kind: 'refresh', subject: what });
        return true;
      },
      holds: (what: Subject) => stores.get(what) !== undefined,
      showing: () => {},
      relist: () => {},
      declare: () => {},
      claimVaultEnrolment: () => {},
      release: () => {},
      dispatch: () => Promise.resolve(null),
      more: () => false,
      commitDiff: () => false,
      fileContent: () => false,
      readDocument: () => false,
      seatRange: () => false,
      frame: () => false,
      browserInput: () => false,
      onBrowserFrame: quiet,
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
      settings: () => null,
      skew: () => null,
      serverProtocol: () => PROTOCOL_VERSION,
      status: () => 'open' as const,
      lastHeard: () => null,
      onHeard: quiet,
      probe: () => {},
      close: () => {},
    },
  );
  // **The transport's own dictate subscription is part of opening**, as it is
  // on both real connections, so a dictate frame here lands on a held store
  // rather than on nothing.
  connection.subscribe('dictate');
  return {
    connection,
    stores,
    asked,
    /** Every whole read of `what`, however it was asked. */
    reads: (what: Subject) =>
      asked.filter(
        (entry) =>
          subjectKey(entry.subject) === subjectKey(what) &&
          (entry.kind === 'subscribe' || entry.kind === 'refresh'),
      ).length,
    deliver(message: ServerMessage) {
      // **The transport's own routing, not a bare listener call.** An update
      // reaches the seat's store, and the home's when its covering rule says
      // so (`Connection::route`), so a store-fold regression reds this test
      // rather than slipping past a listener that saw the frame.
      if (message.kind === 'update') {
        const seat = slotOf(message.update);
        if (seat !== null) stores.get({ session: seat })?.push(message.update);
        if (coversHome(message.update)) stores.get('home')?.push(message.update);
      }
      for (const fn of [...listeners]) fn(message);
    },
  };
}

const BOARD: Subject = { board: { org: 'TestOrg', name: 'proj' } };
const OTHER_BOARD: Subject = { board: { org: 'TestOrg', name: 'other' } };

describe('the board stream across a seat', () => {
  it('keeps one subscription across a seat move, not one per seat', () => {
    const forge = recording();
    goTo({ name: 'session', slot: FIRST });
    app = mount(RouteHost, {
      target: document.body,
      props: {
        connection: forge.connection,
        home: { wire: homeWire, refused: null, failed: null, report: null },
      },
    });
    flushSync();
    expect(forge.reads(BOARD), 'the seat route did not open the board').toBe(1);

    goTo({ name: 'session', slot: SECOND });
    flushSync();
    expect(forge.reads(BOARD), 'a seat move re-read the whole board').toBe(1);
    expect(
      forge.asked.filter((entry) => entry.kind === 'unsubscribe'),
      'a seat move released the board',
    ).toEqual([]);
  });

  /**
   * **A route whose PROJECT changes subscribes that project's board and
   * releases the one it left.** The subject names one project, so a move
   * across projects cannot keep the old read; the same key rule that keeps a
   * seat move from re-subscribing is what makes this one re-subscribe.
   */
  it("re-subscribes the board when the route's project changes", () => {
    const forge = recording();
    goTo({ name: 'session', slot: FIRST });
    app = mount(RouteHost, {
      target: document.body,
      props: {
        connection: forge.connection,
        home: { wire: homeWire, refused: null, failed: null, report: null },
      },
    });
    flushSync();
    expect(forge.reads(BOARD), 'the seat route did not open its project board').toBe(1);

    goTo({ name: 'session', slot: OTHER });
    flushSync();
    expect(forge.reads(OTHER_BOARD), 'the new project did not open its board').toBe(1);
    expect(forge.reads(BOARD), 'the old project re-read its board').toBe(1);
    expect(
      forge.asked.filter((entry) => entry.kind === 'unsubscribe'),
      'the project the route left was not released',
    ).toEqual([{ kind: 'unsubscribe', subject: BOARD }]);
  });

  /**
   * **A seat's own frames and the reader's scrolling are updates**, and the
   * board's read is 700 KB: none may release a subscription or ask for a
   * whole read. This is a tripwire, not a reproduction - the page's watchers
   * and the transport depend on the connection and the route, never on a
   * frame or a scroll - and the whole home+board reads the rows first named
   * turned out to be reconnects and the shell's stale-beat path, not page
   * activity (7c0541f7's own finding, owned by #3152).
   */
  it('asks nothing of the connection for a seat frame, a dictate beat or a scroll', () => {
    const forge = recording();
    goTo({ name: 'session', slot: FIRST });
    app = mount(RouteHost, {
      target: document.body,
      props: {
        connection: forge.connection,
        home: { wire: homeWire, refused: null, failed: null, report: null },
      },
    });
    flushSync();
    const opened = forge.asked.length;

    forge.deliver({
      kind: 'update',
      update: { dictate_started: { key: FIRST, floor_db: -50, generation: 1 } },
    } as unknown as ServerMessage);
    forge.deliver({
      kind: 'update',
      update: { chat_appended: { key: FIRST, msg: { type: 'assistant' } } },
    });
    window.dispatchEvent(new Event('scroll'));
    document.dispatchEvent(new Event('scroll'));
    flushSync();

    expect(forge.asked.slice(opened), 'an activity beat re-armed a subscription').toEqual([]);
    expect(forge.reads(BOARD), 'the board was read again on a beat').toBe(1);
  });
});
