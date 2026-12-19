// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { writable } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { homeWire } from '../dev/fixture.data';
import { PROTOCOL_VERSION } from '../protocol';
import type { Connection } from '../socket';
import type { Store, StoreValue } from '../stores';
import type { HomeWire } from '../wire/home';
import type { SessionSlot } from '../wire/types';
import { closeSeat, forgetClosed } from './close';
import SpawnHarness from './SpawnHarness.svelte';

const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

/**
 * A store for one subscription, still waiting for its answer.
 *
 * The seat subscribes as part of drawing, so the subscription is answered with
 * an empty store rather than refused: what this file is about is the command
 * the page sends, and refusing the read would fail every case for a reason
 * that has nothing to do with it.
 */
function held(): Store {
  const value = writable<StoreValue>({
    snapshot: null,
    updates: [],
    state: { kind: 'loading' },
    dropped: 0,
    version: null,
    unexpected: [],
  });
  return {
    subject: { session: ORCHESTRATOR },
    value,
    snapshot: () => null,
    updates: () => [],
    state: () => ({ kind: 'loading' }),
    dropped: () => 0,
    version: () => null,
    unexpected: () => [],
    set: () => {},
    applied: () => {},
    gap: () => {},
    unplaced: () => {},
    push: () => {},
    compact: () => {},
    compacted: () => false,
    generation: () => 0,
    takeAudio: () => [],
    refuse: () => {},
  };
}

/** A connection that records what the page asked it to do. */
function recording(): { connection: Connection; sent: Record<string, unknown>[] } {
  const sent: Record<string, unknown>[] = [];
  const connection: Connection = {
    subscribe: () => held(),
    unsubscribe: () => {},
    holds: () => true,
    refresh: () => true,
    showing: () => undefined,
    claimVaultEnrolment: () => undefined,
    relist: () => undefined,
    declare: () => undefined,
    release: () => undefined,
    dispatch: (command) => {
      sent.push({ command });
      return Promise.resolve(null);
    },
    more: () => false,
    commitDiff: () => false,
    fileContent: () => false,
    readDocument: () => false,
    seatRange: () => false,
    frame: () => false,
    sendChunk: () => Promise.resolve(false),
    watchCallOutput: () => {},
    browserInput: () => false,
    browserFileAnswer: () => false,
    onBrowserFrame: () => () => {},
    onMessage: () => () => {},
    onStatus: () => () => {},
    onAsk: () => () => {},
    store: () => undefined,
    settings: () => null,
    skew: () => null,
    serverProtocol: () => PROTOCOL_VERSION,
    status: () => 'open',
    lastHeard: () => null,
    onHeard: () => () => {},
    probe: () => {},
    close: () => {},
  };
  return { connection, sent };
}

/** The fixture's home with the orchestrator row kept or dropped, which is a
 * seat that is up or one nothing is running. */
function home(orchestrator: boolean): HomeWire {
  return { ...homeWire, agents: orchestrator ? homeWire.agents : [] };
}

/** The fixture's home with its orchestrator row in the lifecycle named. */
function homeAs(lifecycle: HomeWire['agents'][number]['lifecycle'], died = false): HomeWire {
  const template = homeWire.agents[0];
  if (template === undefined) throw new Error('the fixture holds no agent');
  return { ...homeWire, agents: [{ ...template, lifecycle, died }] };
}

let app: Record<string, unknown> | null = null;

beforeEach(() => {
  // The close marks are module state; an empty roster forgets all of them.
  forgetClosed({ ...homeWire, agents: [] });
});

afterEach(() => {
  if (app !== null) void unmount(app);
  app = null;
  document.body.innerHTML = '';
});

function openWith(wire: HomeWire, slot: SessionSlot = ORCHESTRATOR) {
  const { connection, sent } = recording();
  app = mount(SpawnHarness, {
    target: document.body,
    props: { slot, connection, home: wire },
  });
  flushSync();
  return { sent, page: () => (app as unknown as { page: { home: HomeWire } }).page };
}

function open(withLead: boolean, slot: SessionSlot = ORCHESTRATOR) {
  return openWith(home(withLead), slot);
}

describe("starting a project's orchestrator from its own page", () => {
  /**
   * The rail's click is a link to the seat, and a seat nothing is running
   * behind used to draw "not running" and start nothing. The same click in
   * the view this client replaced spawned the project; so does landing here.
   */
  it('asks the core to start an orchestrator nothing is running behind', () => {
    const { sent } = open(false);

    expect(sent, 'one ask, for the project the seat names').toEqual([
      {
        command: {
          spawn_project: { project_name: 'proj', launch_settings: {} },
        },
      },
    ]);
  });

  it('asks for nothing when the seat is already up', () => {
    const { sent } = open(true);

    expect(sent, 'a seat the roster names is a project already started').toEqual([]);
  });

  /**
   * A project's orchestrator is the one seat the core can start by name: a
   * thread is spawned by the orchestrator that owns it, so a thread seat with nothing behind it
   * asks for nothing rather than for a spawn the core cannot place.
   */
  it('asks for nothing when the seat is a thread', () => {
    const { sent } = open(false, { ...ORCHESTRATOR, label: 'implementer' });

    expect(sent, 'only an orchestrator is a spawn the core can place').toEqual([]);
  });

  /**
   * The ask is an effect, so it re-runs on every frame that touches the
   * roster - and the roster names the seat only once `Spawning` has landed.
   * Without the latch the page would ask again on each of those frames, which
   * the view this client replaced refused a second click for.
   */
  it('asks once, however many frames pass before the seat lands', () => {
    const { sent, page } = open(false);

    for (let frame = 0; frame < 3; frame += 1) {
      page().home = home(false);
      flushSync();
    }
    page().home = home(true);
    flushSync();

    expect(sent, 'one ask for the whole approach, not one per frame').toHaveLength(1);
    const drawn = document.body.textContent ?? '';
    expect(drawn, 'and the seat stops drawing as one nothing runs').not.toContain('not running');
  });

  /**
   * A named orchestrator the roster has landed asleep is the same wake (#1704's rule:
   * opening the page starts it), and the page's own words promise the spawn -
   * so the ask goes rather than the words standing over nothing.
   */
  it('asks the core to start an orchestrator the roster names asleep', () => {
    const { sent } = openWith(homeAs('Sleeping'));

    expect(sent, 'a sleeping orchestrator was opened and nothing asked').toEqual([
      {
        command: {
          spawn_project: { project_name: 'proj', launch_settings: {} },
        },
      },
    ]);
  });

  it('asks the core to start an orchestrator the roster names logged out', () => {
    const { sent } = openWith(homeAs('LoggedOut'));

    expect(sent, 'a logged-out orchestrator was opened and nothing asked').toHaveLength(1);
  });

  /**
   * An orchestrator whose session DIED is the third wake: the failure on its row is
   * a crash the reader has not been shown, and the page is where it comes
   * back - and the respawn is not silent, since the row carried the failure
   * and the recovery announces itself.
   */
  it('asks the core to start an orchestrator whose session died', () => {
    const { sent } = openWith(homeAs('Failed', true));

    expect(sent, 'an orchestrator that died is a seat to start again').toEqual([
      {
        command: {
          spawn_project: { project_name: 'proj', launch_settings: {} },
        },
      },
    ]);
  });

  /**
   * And a seat that only failed to START is not one of them: an auth or
   * config failure stays parked with its reason rather than being woken in
   * a loop, which is what the recorded death tells apart.
   */
  it('asks for nothing at an orchestrator that only failed to start', () => {
    const { sent } = openWith(homeAs('Failed', false));

    expect(sent, 'a spawn failure is not a wake').toEqual([]);
  });

  /**
   * The latch is cleared the moment the seat is up, so a seat that comes up
   * and goes away again in the same mount is a FRESH wake: holding the latch
   * past the landing would leave the second wake with a promise nothing
   * keeps.
   */
  it('asks again when a seat that landed goes away again in the same mount', () => {
    const { sent, page } = open(false);

    page().home = home(true);
    flushSync();
    page().home = home(false);
    flushSync();

    expect(sent, 'the second wake was never asked for').toHaveLength(2);
  });

  /**
   * The promise has a state it must not make: a seat this client just closed
   * carries the mark because the click was made here, and a roster landing it
   * asleep is that close arriving - not a wake for this page to start again.
   */
  it('asks for nothing at a seat this client just closed', () => {
    const wire = homeAs('Sleeping');
    const moved = closeSeat({ dispatch: () => null } as unknown as Connection, wire, ORCHESTRATOR, {
      ...ORCHESTRATOR,
      label: 'w1',
    });
    expect(moved, 'the close never went').toBe(true);

    const { sent } = openWith(wire);

    expect(sent, 'a close read as a wake and started the seat again').toEqual([]);
  });
});
