// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it } from 'vitest';

import { boardWire, homeWire } from '../dev/fixture.data';
import type { ServerMessage, Subject } from '../protocol';
import { PROTOCOL_VERSION } from '../protocol';
import type { Connection } from '../socket';
import { Stores } from '../stores';
import type { BoardWire } from '../wire/board';
import type { Task } from '../wire/home';
import { DEFAULT_SETTINGS } from '../wire/types';
import Router from './Router.svelte';

/**
 * The board's edits reach the socket.
 *
 * The page builds the command and hands it to the router; the router is
 * what puts it on the connection. This pins that last hop: a control the
 * app forgot to wire draws and does nothing, which reads exactly like a
 * core that refused it.
 */
let app: Record<string, unknown> | null = null;

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
});

const ORCHESTRATOR = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
const BOARD: Subject = { board: { org: 'TestOrg', name: 'proj' } };

/**
 * A connection whose `dispatch` records, whose board read is already
 * answered, and whose every other call refuses.
 */
function recording(
  sent: Record<string, unknown>[],
  board: BoardWire | null,
): {
  connection: Connection;
  stores: Stores;
  deliver: (message: ServerMessage) => void;
} {
  const refuse = (): never => {
    throw new Error('this render reached a part of the connection it should not have');
  };
  const stores = new Stores();
  const listeners = new Set<(message: ServerMessage) => void>();
  const opened = stores.open(BOARD);
  if (board !== null) opened.set(board);
  const connection = {
    subscribe: (what: Subject) => stores.open(what),
    unsubscribe: (what: Subject) => stores.close(what),
    refresh: () => true,
    showing: () => {},
    relist: () => {},
    release: () => {},
    dispatch: (command: Record<string, unknown>) => {
      sent.push(command);
      return null;
    },
    more: refuse,
    frame: refuse,
    onMessage: (fn: (message: ServerMessage) => void) => {
      listeners.add(fn);
      return () => {
        listeners.delete(fn);
      };
    },
    onStatus: () => () => {},
    store: refuse,
    settings: refuse,
    skew: refuse,
    serverProtocol: () => PROTOCOL_VERSION,
    status: refuse,
    close: refuse,
  } as unknown as Connection;
  return {
    connection,
    stores,
    deliver: (message: ServerMessage) => {
      for (const fn of listeners) fn(message);
    },
  };
}

/** The fixture's board, with one row waiting on the reader's look. */
function boardWithWaiting(): BoardWire {
  const first = boardWire.projects[0];
  if (first === undefined) throw new Error('the fixture holds no project');
  const waiting: Task = {
    id: 't1',
    project_name: 'proj',
    subject: 'a row waiting on the reader',
    active_form: null,
    detail: null,
    status: 'waiting',
    owner: null,
    parent: null,
    waiting_on: { kind: 'user', detail: null, on: [], verification: true },
    estimate: null,
    rank: null,
    verify: 'user',
    // A parked look carries the evidence the gate verified before it
    // parked; the card holds the approve door without one.
    evidence: {
      orchestrator_verified: null,
      excerpt: 'the window draws needs, flight, blocked, next and the folded backlog',
      verified_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
      problem: null,
    },
    links: [],
    kind: 'finite',
    version: 1,
    archived_at: null,
    created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
    updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
  };
  return {
    ...homeWire,
    projects: [
      {
        ...first,
        rows_total: 1,
        rows: [
          {
            task: waiting,
            worked_secs: 60,
            updated_secs_ago: 60,
            owner_live: true,
            wait_secs: null,
            marks: {
              ready: false,
              in_review: false,
              overdue: false,
              stale: false,
              to_close: false,
            },
            rollup: null,
            parent_subject: null,
            blocks: [],
            history: [],
            history_total: 0,
          },
        ],
      },
    ],
  };
}

function summon(sent: Record<string, unknown>[]): void {
  const { connection } = recording(sent, boardWithWaiting());
  app = mount(Router, {
    target: document.body,
    props: {
      route: { name: 'board', org: 'TestOrg', project: 'proj' },
      settings: DEFAULT_SETTINGS,
      address: '127.0.0.1:8790',
      home: { wire: homeWire, refused: null, failed: null, report: null },
      failure: null,
      connected: true,
      connection,
      notice: null,
      onconnect: () => {},
    },
  });
  flushSync();
}

describe('a board edit through the router', () => {
  it('puts the approve command on the socket with its project', () => {
    const sent: Record<string, unknown>[] = [];
    summon(sent);

    const approve = [...document.querySelectorAll<HTMLElement>('button')].find(
      (button) => button.textContent?.trim() === 'approve',
    );
    if (approve === undefined) throw new Error('the approve control is not on the page');
    approve.click();
    flushSync();

    expect(sent).toEqual([{ task_verdict: { project: 'proj', id: 't1', approve: true } }]);
  });

  it('draws the takeover a board address names', () => {
    summon([]);
    expect(document.querySelector('.b-top')).not.toBeNull();
    expect(document.body.textContent).toContain('proj');
    // The window opens on the app's board route: the look is drawn as a card
    // under the NEEDS YOU heading, with the ask itself as its title.
    expect(document.body.textContent).toContain('NEEDS YOU');
    expect(document.body.textContent).toContain('a look');
    expect(document.body.textContent).toContain(ORCHESTRATOR.label);
  });

  it('stamps the last look for a deep link whose board read lands after mount', async () => {
    // **The bug's own case**: a home -> board move and every deep link mount
    // before the board read, and the old setup-time flag read that as "never
    // drew", so the stamp never went. The read below lands after the mount.
    const sent: Record<string, unknown>[] = [];
    const { connection, stores, deliver } = recording(sent, null);
    app = mount(Router, {
      target: document.body,
      props: {
        route: { name: 'board', org: 'TestOrg', project: 'proj' },
        settings: DEFAULT_SETTINGS,
        address: '127.0.0.1:8790',
        home: { wire: homeWire, refused: null, failed: null, report: null },
        failure: null,
        connected: true,
        connection,
        notice: null,
        onconnect: () => {},
      },
    });
    flushSync();
    expect(document.querySelector('.b-top'), 'the page mounted before its read').not.toBeNull();
    stores.open(BOARD).set(boardWithWaiting());
    deliver({ kind: 'snapshot', subject: BOARD, ask: 1, data: boardWithWaiting() });
    flushSync();
    expect(document.body.textContent, 'the late read drew').toContain('NEEDS YOU');
    await unmount(app);
    app = null;
    expect(sent.at(-1), 'the read landed, so the leave stamps').toEqual({
      board_seen: { project: 'proj' },
    });
  });

  /**
   * A subscription the server turned down is its own state here too: the
   * board still needs the HOME read for its seats and counters, so a refused
   * home read leaves it with nothing - and "Reading the fleet..." forever is
   * the page lying about a read that is never coming.
   */
  it('says so when the home read was refused, rather than reading forever', () => {
    const { connection } = recording([], boardWire);
    app = mount(Router, {
      target: document.body,
      props: {
        route: { name: 'board', org: 'TestOrg', project: 'proj' },
        settings: DEFAULT_SETTINGS,
        address: '127.0.0.1:8790',
        home: { wire: null, refused: 'not this client', failed: null, report: null },
        failure: null,
        connected: true,
        connection,
        notice: null,
        onconnect: () => {},
      },
    });
    flushSync();

    expect(document.body.textContent).toContain('not this client');
    expect(document.body.textContent, 'the page claimed a read was coming').not.toContain(
      'Reading the fleet',
    );
  });
});

describe('a home read this client could not draw', () => {
  /**
   * The read landed and this client could not narrow it: its own state, not
   * an empty fleet and not a wait. The page draws the reason in the fleet's
   * place, because standing on "Reading the fleet..." waits for an answer
   * that already arrived.
   */
  it('draws the reason in the fleet place rather than reading forever', () => {
    const { connection } = recording([], boardWire);
    app = mount(Router, {
      target: document.body,
      props: {
        route: { name: 'home' },
        settings: DEFAULT_SETTINGS,
        address: '127.0.0.1:8790',
        home: { wire: null, refused: null, failed: 'agents was missing', report: null },
        failure: null,
        connected: true,
        connection,
        notice: null,
        onconnect: () => {},
      },
    });
    flushSync();

    expect(document.body.textContent).toContain('agents was missing');
    expect(document.body.textContent, 'the page claimed a read was coming').not.toContain(
      'Reading the fleet',
    );
  });
});
