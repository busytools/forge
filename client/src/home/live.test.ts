import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { ServerMessage, Subject } from '../protocol';
import { PROTOCOL_VERSION } from '../protocol';
import type { Connection, ConnectionStatus } from '../socket';
import { Stores } from '../stores';
import type { AgentRow, FleetRow, HomeWire, ProjectWire, Task } from '../wire/home';
import type { BoardWire } from '../wire/board';
import { applyPatchFor } from '../wire/patch';
import type { SessionSlot } from '../wire/types';
import { railFooter, railGroups, seatConnectorRows, seatState, seatTree } from '../session/view';
import { projectRows } from './view';
import { homeWire } from '../dev/fixture.data';
import { watchHome, type HomeRead } from './live';
import { homeView } from './view';

const HOME: Subject = 'home';
const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

/** The account the pool fixture names, which the rail chip resolves to. */
const POOL_ACCOUNT = 'OpenRouter';

/** One usage row for `POOL_ACCOUNT` at `balance`. */
function poolUsage(balance: number) {
  return {
    display_name: POOL_ACCOUNT,
    snapshot: {
      source: 'OpenRouterKey',
      fetched_at: { secs_since_epoch: 1, nanos_since_epoch: 0 },
      five_hour: null,
      seven_day: null,
      seven_day_opus: null,
      seven_day_sonnet: null,
      extra_usage: null,
      spend: {
        daily: 1.5,
        weekly: 2,
        monthly: 3,
        limit: 10,
        limit_remaining: 8,
        limit_reset: null,
        expires_at: null,
      },
      balance,
    },
  };
}

/** The pool's non-usage facts: one ready account, the listener bound. */
const POOL_FACTS = {
  loading: [
    {
      display_name: POOL_ACCOUNT,
      state: 'ready',
      auth: 'oauth',
    },
  ],
  all_loaded: true,
  gateway: { ready: true, port: 8787, bind_error: null },
};

/** A pool as a frame carries it: the facts above, balance 7.25. */
const POOL = { ...POOL_FACTS, usage: [poolUsage(7.25)] };

/** The same facts with an older usage row, as the record before the frame. */
const POOL_OLD = { ...POOL_FACTS, usage: [poolUsage(7.0)] };

/** A home whose one project chips `POOL_ACCOUNT`, so the rail footer resolves it. */
const POOL_HOME = {
  agents: [],
  projects: [
    {
      project: {
        key: 'k',
        name: 'proj',
        org: 'TestOrg',
        accounts: [POOL_ACCOUNT],
        fallback_accounts: [],
        has_model: true,
        last_activity: null,
      },
      work: { branch: 'main', changed: 0, gate: 'in_repo' },
      would_bind: true,
      chip: { account_name: POOL_ACCOUNT, state: 'normal' },
    },
  ],
  unseen: [],
  accounts: POOL,
  dictate: { snapshot: { models: [] } },
};

/** The same home with the older usage row; its facts match `POOL`. */
const POOL_HOME_OLD = { ...POOL_HOME, accounts: POOL_OLD };

/**
 * The fixture's seat, idle with no ask, so the lifecycle fold owns its mark.
 * `stateOf` promotes a pending ask and a background task over the lifecycle,
 * so the cases that move the lifecycle clear both.
 */
const IDLE_AGENT: AgentRow = {
  slot: ORCHESTRATOR,
  label: 'orchestrator',
  lifecycle: 'Idle' as const,
  heal_attempt: null,
  heal_attempts: null,
  has_background_work: false,
  pending: null,
  pending_depth: 0,
  pending_seq: 0,
  last_activity: null,
  reason: null,
  failed_turn: null,
  died: false,
  engine: null,
  tree: null,
  work: { branch: null, changed: null, gate: 'gone' },
};

/** A home whose one seat is idle, for the folds that move its mark. */
function idleHome(): HomeWire {
  return { ...homeWire, agents: [{ ...IDLE_AGENT }] };
}

/** The same record with its one seat rewritten. */
function withAgent(record: HomeWire, patch: (agent: AgentRow) => AgentRow): HomeWire {
  return { ...record, agents: record.agents.map((agent, at) => (at === 0 ? patch(agent) : agent)) };
}

/** A seat mid-heal, whose row draws the attempt count. */
const RESTARTING_HOME: HomeWire = withAgent(idleHome(), (agent) => ({
  ...agent,
  lifecycle: 'Restarting',
  heal_attempt: 1,
  heal_attempts: 3,
}));

/** A project nobody has started, whose row draws when it last ran. */
const NO_SEAT_HOME: HomeWire = {
  ...idleHome(),
  agents: [],
  projects: homeWire.projects.map((row, at) =>
    at === 0 ? { ...row, project: { ...row.project, last_activity: null } } : row,
  ),
};

/** A second seat, for the identity cases: a patch moves one and not the other. */
const SECOND: SessionSlot = { org: 'TestOrg', project: 'other', label: 'lead' };

/** Two seats, two projects and two fleet rows, so one patch has neighbours to
 *  leave alone. */
function twoSeatHome(): HomeWire {
  const project = homeWire.projects[0] as ProjectWire;
  const fleet = homeWire.fleet[0] as FleetRow;
  return {
    ...homeWire,
    agents: [{ ...IDLE_AGENT }, { ...IDLE_AGENT, slot: SECOND, label: 'lead' }],
    projects: [project, { ...project, project: { ...project.project, key: 'k2', name: 'other' } }],
    fleet: [fleet, { ...fleet, project: 'other' }],
  };
}

/** The seat `twoSeatHome` adds, as a patch names it. */
function secondAgent(): AgentRow {
  return { ...IDLE_AGENT, slot: SECOND, label: 'lead' };
}

/** A board whose one project carries a Gotify subscription, for the
 *  connector row's liveness suffix. */
const GOTIFY_BOARD = {
  projects: [
    {
      project: { org: 'TestOrg', name: 'proj' },
      rows: [],
      crons: [],
      connectors: {
        gotify: [{ id: 'g1', team_role: null, min_priority: null, applications: ['any'] }],
        slack: [],
      },
    },
  ],
};

/**
 * Every value the session page draws, with the record after a patch that
 * moves it and the value the page draws from it.
 *
 * **The drawn value is the point, not the wire field**: a case that only
 * asserted the record moved would pass for a field nothing on the page reads.
 * A field of the home that this page does not read is not a case here -
 * `dictate`, `vault` and `biometric` are the home band's and the vault
 * page's, and `service_status` is the report line - because the store
 * publishes on the whole record, so their news reaches the page wherever it
 * is drawn.
 */
const DRAWN_FIELDS: {
  field: string;
  base?: () => unknown;
  next: (record: HomeWire) => HomeWire;
  drawn: (wire: HomeWire) => unknown;
}[] = [
  {
    field: 'agents[].lifecycle',
    next: (record) => withAgent(record, (agent) => ({ ...agent, lifecycle: 'Running' })),
    drawn: (wire) => seatState(wire, ORCHESTRATOR).lifecycle,
  },
  {
    field: 'agents[].pending',
    next: (record) => withAgent(record, (agent) => ({ ...agent, pending: 'permission' })),
    drawn: (wire) => seatState(wire, ORCHESTRATOR).mark,
  },
  {
    field: 'agents[].has_background_work',
    next: (record) => withAgent(record, (agent) => ({ ...agent, has_background_work: true })),
    drawn: (wire) => seatState(wire, ORCHESTRATOR).mark,
  },
  {
    field: 'agents[].failed_turn',
    next: (record) =>
      withAgent(record, (agent) => ({
        ...agent,
        failed_turn: { secs_since_epoch: 1_700_000_000, nanos_since_epoch: 0 },
      })),
    drawn: (wire) => seatState(wire, ORCHESTRATOR).mark,
  },
  {
    field: 'agents[].died',
    next: (record) => withAgent(record, (agent) => ({ ...agent, died: true })),
    drawn: (wire) => seatState(wire, ORCHESTRATOR).mark,
  },
  {
    field: 'agents[].reason',
    next: (record) => withAgent(record, (agent) => ({ ...agent, reason: 'the launch failed' })),
    drawn: (wire) => seatState(wire, ORCHESTRATOR).reason,
  },
  {
    field: 'agents[].pending_depth',
    next: (record) => withAgent(record, (agent) => ({ ...agent, pending_depth: 3 })),
    drawn: (wire) => seatState(wire, ORCHESTRATOR).pendingDepth,
  },
  {
    field: 'agents[].tree',
    next: (record) => withAgent(record, (agent) => ({ ...agent, tree: '~/Projects/modelworks' })),
    drawn: (wire) => seatTree(wire, ORCHESTRATOR),
  },
  {
    field: 'agents[].engine',
    next: (record) => withAgent(record, (agent) => ({ ...agent, engine: 'cli' })),
    drawn: (wire) => projectRows(wire, wire.projects[0] as ProjectWire, null).orchestrator.engine,
  },
  {
    field: 'agents[].heal_attempts',
    base: () => RESTARTING_HOME,
    next: (record) => withAgent(record, (agent) => ({ ...agent, heal_attempts: 5 })),
    drawn: (wire) =>
      railGroups(wire, null, ORCHESTRATOR)
        .flatMap((group) => group.projects)
        .find((project) => project.name === 'proj')?.why?.line ?? null,
  },
  {
    field: 'agents[].last_activity',
    next: (record) =>
      withAgent(record, (agent) => ({
        ...agent,
        last_activity: { secs_since_epoch: 1_700_000_000, nanos_since_epoch: 0 },
      })),
    drawn: (wire) =>
      projectRows(wire, wire.projects[0] as ProjectWire, null).orchestrator.lastActivity,
  },
  {
    field: 'unseen',
    next: (record) => ({ ...record, unseen: record.agents.map((agent) => agent.slot) }),
    drawn: (wire) => seatState(wire, ORCHESTRATOR).mark,
  },
  {
    field: 'projects[].project.name',
    next: (record) => ({
      ...record,
      projects: record.projects.map((row, at) =>
        at === 0 ? { ...row, project: { ...row.project, name: 'renamed' } } : row,
      ),
    }),
    drawn: (wire) => projectRows(wire, wire.projects[0] as ProjectWire, null).orchestrator.name,
  },
  {
    field: 'projects[].project.org',
    next: (record) => ({
      ...record,
      projects: record.projects.map((row, at) =>
        at === 0 ? { ...row, project: { ...row.project, org: 'OtherOrg' } } : row,
      ),
    }),
    drawn: (wire) =>
      railGroups(wire, null, ORCHESTRATOR)
        .flatMap((group) => group.projects)
        .map((project) => project.org)
        .join(','),
  },
  {
    field: 'projects[].project.last_activity',
    base: () => NO_SEAT_HOME,
    next: (record) => ({
      ...record,
      projects: record.projects.map((row, at) =>
        at === 0
          ? {
              ...row,
              project: {
                ...row.project,
                last_activity: { secs_since_epoch: 1_700_000_000, nanos_since_epoch: 0 },
              },
            }
          : row,
      ),
    }),
    drawn: (wire) =>
      projectRows(wire, wire.projects[0] as ProjectWire, null).orchestrator.state.kind,
  },
  {
    field: 'fleet[].attention',
    next: (record) => ({
      ...record,
      fleet: record.fleet.map((row, at) =>
        at === 0
          ? {
              ...row,
              attention: [
                {
                  task: 't1',
                  owner: 'orchestrator',
                  subject: 'a row',
                  words: 'answer me',
                  at: { secs_since_epoch: 1, nanos_since_epoch: 0 },
                  raised_at: { secs_since_epoch: 2, nanos_since_epoch: 0 },
                },
              ],
            }
          : row,
      ),
    }),
    drawn: (wire) => projectRows(wire, wire.projects[0] as ProjectWire, null).waits.length,
  },
  {
    field: 'connectors',
    next: (record) => ({
      ...record,
      connectors: { gotify: { connected: true } },
    }),
    drawn: (wire) =>
      seatConnectorRows(wire, GOTIFY_BOARD as unknown as BoardWire, ORCHESTRATOR)
        .map((row) => row.value)
        .join(','),
  },
  {
    field: 'voice.enabled',
    next: (record) => ({ ...record, voice: { ...record.voice, enabled: true } }),
    drawn: (wire) => wire.voice.enabled,
  },
  {
    field: 'forge_version_short',
    next: (record) => ({ ...record, forge_version_short: 'next' }),
    drawn: (wire) => railFooter(wire, ORCHESTRATOR).versions.serverForge,
  },
  {
    field: 'projects[].chip',
    base: () => POOL_HOME,
    next: (record) => ({
      ...record,
      projects: record.projects.map((row, at) =>
        at === 0 ? { ...row, chip: { account_name: POOL_ACCOUNT, state: 'rate_limited' } } : row,
      ),
    }),
    drawn: (wire) => railFooter(wire, ORCHESTRATOR).account.state,
  },
  {
    field: 'accounts.loading[].display_name',
    base: () => POOL_HOME,
    next: (record) => ({
      ...record,
      accounts: {
        ...record.accounts,
        loading: record.accounts.loading.map((row, at) =>
          at === 0 ? { ...row, display_name: 'Other' } : row,
        ),
      },
    }),
    drawn: (wire) => railFooter(wire, ORCHESTRATOR).account.tone,
  },
  {
    field: 'accounts.loading[].state',
    base: () => POOL_HOME,
    next: (record) => ({
      ...record,
      accounts: {
        ...record.accounts,
        loading: record.accounts.loading.map((row, at) =>
          at === 0 ? { ...row, state: 'bailed' } : row,
        ),
      },
    }),
    drawn: (wire) => railFooter(wire, ORCHESTRATOR).account.tone,
  },
  {
    field: 'accounts.usage[].snapshot',
    base: () => POOL_HOME,
    next: (record) => ({
      ...record,
      accounts: {
        ...record.accounts,
        usage: record.accounts.usage.map((row, at) =>
          at === 0
            ? {
                ...row,
                snapshot: {
                  ...(row.snapshot as Record<string, unknown>),
                  // A window-billed source, so the footer draws the windows
                  // rather than the spend figures a key bills.
                  source: 'OAuth',
                  five_hour: { utilization: 42, resets_at: null, status: null },
                },
              }
            : row,
        ),
      },
    }),
    drawn: (wire) =>
      railFooter(wire, ORCHESTRATOR)
        .windows.map((window) => window.text)
        .join(','),
  },
  {
    field: 'accounts.usage[].snapshot.balance',
    base: () => POOL_HOME,
    next: (record) => ({
      ...record,
      accounts: {
        ...record.accounts,
        usage: record.accounts.usage.map((row, at) =>
          at === 0
            ? {
                ...row,
                snapshot: {
                  ...(row.snapshot as Record<string, unknown>),
                  balance: 123.45,
                },
              }
            : row,
        ),
      },
    }),
    drawn: (wire) =>
      railFooter(wire, ORCHESTRATOR).figures.find((figure) => figure.label === 'balance')?.value,
  },
  {
    field: 'projects[].chip.account_name',
    base: () => POOL_HOME,
    next: (record) => ({
      ...record,
      projects: record.projects.map((row, at) =>
        at === 0 ? { ...row, chip: { account_name: 'Other', state: 'normal' } } : row,
      ),
    }),
    drawn: (wire) => railFooter(wire, ORCHESTRATOR).account.name,
  },
];

/**
 * One prompt-lifecycle frame for the fixture's seat, spelled the way these
 * cases reason about it: a word this build knows maps into the wire's one
 * vocabulary, and anything else crosses as itself so an unknown shape keeps
 * the read.
 */
function life(state: string, uuid = 'p1'): ServerMessage {
  const wire: unknown =
    state === 'queued'
      ? 'queued'
      : state === 'started' || state === 'completed'
        ? 'sent'
        : state === 'cancelled' || state === 'discarded' || state === 'refused'
          ? { not_sent: { reason: `the CLI ${state} it before it ran` } }
          : state;
  return {
    kind: 'update',
    update: { prompt_lifecycle: { key: ORCHESTRATOR, uuid, state: wire, source: 'cli' } },
  };
}

/** One CLI background-registry frame for the fixture's seat. */
function background(tasks: unknown[]): ServerMessage {
  return {
    kind: 'update',
    update: {
      chat_appended: {
        key: ORCHESTRATOR,
        msg: { type: 'system', subtype: 'background_tasks_changed', tasks },
      },
    },
  } as unknown as ServerMessage;
}

/**
 * A connection a test drives by hand: what the home asked it to do, and a way
 * to hand it a frame. The stores are the real ones, because a subscription's
 * lifecycle is what this fakes around rather than anything about a store.
 */
function fakeConnection() {
  const stores = new Stores();
  const subscribed: Subject[] = [];
  const options: { answering?: boolean }[] = [];
  const unsubscribed: Subject[] = [];
  const refreshed: Subject[] = [];
  const messages = new Set<(message: ServerMessage) => void>();
  const statuses = new Set<(status: ConnectionStatus) => void>();
  let status: ConnectionStatus = 'open';

  const connection: Connection = {
    subscribe(what, chosen) {
      subscribed.push(what);
      options.push(chosen ?? {});
      return stores.open(what);
    },
    unsubscribe(what) {
      unsubscribed.push(what);
      return stores.close(what);
    },
    holds: (what) => stores.get(what) !== undefined,
    refresh(what) {
      refreshed.push(what);
      return true;
    },
    showing() {},
    claimVaultEnrolment() {},
    relist() {},
    declare() {},
    release() {},
    browserInput: () => false,
    browserFileAnswer: () => false,
    onBrowserFrame: () => () => {},
    onMessage(fn) {
      messages.add(fn);
      return () => {
        messages.delete(fn);
      };
    },
    onStatus(fn) {
      statuses.add(fn);
      return () => {
        statuses.delete(fn);
      };
    },
    onAsk: () => () => {},
    dispatch: () => Promise.resolve(null),
    more: () => false,
    dispatchPage: () => false,
    watchDispatch: () => false,
    commitDiff: () => false,
    fileContent: () => false,
    readDocument: () => false,
    seatRange: () => false,
    frame: () => false,
    sendChunk: () => Promise.resolve(false),
    watchCallOutput: () => {},
    store: () => undefined,
    settings: () => null,
    skew: () => null,
    serverProtocol: () => PROTOCOL_VERSION,
    status: () => status,
    lastHeard: () => null,
    onHeard: () => () => {},
    probe: () => {},
    close: () => {},
  };

  return {
    connection,
    stores,
    subscribed,
    options,
    unsubscribed,
    refreshed,
    /** Everything still attached to the connection. */
    listening: () => messages.size + statuses.size,
    /** One frame as the server sent it, into whatever is still listening. */
    arrive(message: ServerMessage) {
      for (const fn of [...messages]) fn(message);
    },
    /** The connection's status moved, as the socket reports it. */
    setStatus(next: ConnectionStatus) {
      status = next;
      for (const fn of [...statuses]) fn(next);
    },
  };
}

/** Deliver a whole read through the store, as the socket does. */
function answer(forge: ReturnType<typeof fakeConnection>, data: unknown, version = 1): void {
  forge.stores.get(HOME)?.set(data, version);
}

/** Deliver a patch through the store, as the socket does after applying it. */
function patched(forge: ReturnType<typeof fakeConnection>, data: unknown, version = 2): void {
  forge.stores.get(HOME)?.applied(version, data);
}

/** Let the page's own notifications settle; a store write redraws it at once. */
async function settle(): Promise<void> {
  await Promise.resolve();
}

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
});

describe('the home over a connection', () => {
  /**
   * **The connection declares itself answerable, usually on its first
   * subscribe.** The role belongs to the connection and only ever rises, and
   * this subscribe is usually the first the app makes.
   */
  it('declares the connection answerable, usually on its first subscribe', () => {
    const forge = fakeConnection();
    const stop = watchHome(forge.connection).subscribe(() => {});

    expect(forge.subscribed, 'the home was not subscribed').toEqual([HOME]);
    expect(forge.options[0]?.answering, 'the connection declares nothing to answer with').toBe(
      true,
    );

    stop();
  });

  /**
   * **The page draws the store, and a patch redraws it.** A whole read seeds
   * the record; a patch the socket applied in place moves it - with no ask
   * for a home read anywhere in the path.
   */
  it('draws the record and every patch the socket applied, reading nothing', async () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));

    answer(forge, POOL_HOME_OLD, 1);
    expect(seen.at(-1)?.wire?.accounts, 'the whole read did not draw').toBeDefined();

    // The socket writes the patch's fields over the record before the page
    // sees it; this is that merged record.
    patched(forge, { ...POOL_HOME_OLD, accounts: POOL }, 2);
    await settle();
    const rows = seen.at(-1)?.wire?.accounts.usage ?? [];
    expect(
      rows.find((row) => row.display_name === POOL_ACCOUNT)?.snapshot,
      'the patch did not move the pool',
    ).toMatchObject({ balance: 7.25 });
    expect(forge.refreshed, 'a read was asked for').toEqual([]);
    stop();
  });

  /**
   * **A patch that draws the same home publishes nothing.** A patch's JSON is
   * fresh objects even where every value is the record's - a reconnect
   * re-read, a whole field re-sent with one fact the page does not draw - and
   * a record narrowed back to the drawn one is no news. Publishing it would
   * invalidate every derived value the page holds and re-lay-out the document
   * for a record it already draws.
   */
  it('does not republish a patch that draws the same home', async () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
    answer(forge, idleHome(), 1);
    const drew = seen.length;
    const before = seen.at(-1);

    patched(forge, JSON.parse(JSON.stringify(idleHome())) as unknown, 2);
    await settle();
    expect(seen.length, 'an unchanged record republished the home').toBe(drew);
    expect(seen.at(-1), 'the drawn record was replaced').toBe(before);

    // **A value this build narrows away is no draw either.** The builder
    // knows nine lifecycles, and two it cannot name are both the Idle row it
    // does know - so the second is not news.
    patched(
      forge,
      withAgent(idleHome(), (agent) => ({
        ...agent,
        lifecycle: 'Paused' as unknown as AgentRow['lifecycle'],
      })),
      3,
    );
    await settle();
    expect(seen.length, 'a value this build narrows away republished').toBe(drew);
    stop();
  });

  /**
   * **The server's refusal is a draw of its own.** The socket refuses a
   * subject after the store has already published the empty draw, so a gate
   * that compared only the wire would suppress the refusal and leave the
   * page empty with no reason on it.
   */
  it('draws the refusal the server sent, over the empty draw', () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
    expect(seen.at(-1)?.refused, 'the empty draw was not published first').toBeNull();
    expect(seen.at(-1)?.wire).toBeNull();

    forge.stores.get(HOME)?.refuse('forge holds no home for this client');
    expect(seen.at(-1)?.refused, 'the refusal was not drawn').toBe(
      'forge holds no home for this client',
    );
    expect(seen.at(-1)?.wire, 'the refusal drew a record').toBeNull();
    stop();
  });

  /**
   * **A Restarting row that states no attempt draws no restart line.** A
   * server older than the heal states neither count, and an `undefined` that
   * reached the line would draw "undefined of 3" on the rail.
   */
  it('draws no restart line for a Restarting row that states no attempt', () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
    answer(
      forge,
      withAgent(idleHome(), (agent) => ({
        ...agent,
        lifecycle: 'Restarting',
        heal_attempt: undefined as unknown as number | null,
        heal_attempts: 3,
      })),
      1,
    );
    const wire = seen.at(-1)?.wire ?? null;
    if (wire === null) throw new Error('the record did not draw');
    const project = railGroups(wire, null, ORCHESTRATOR)
      .flatMap((group) => group.projects)
      .find((row) => row.name === 'proj');
    expect(wire.agents[0]?.heal_attempt, 'the absent attempt did not narrow to null').toBeNull();
    expect(project?.why?.line, 'an absent attempt drew a counted restart line').toBe('restarting');
    expect(project?.why?.line ?? '', 'an absent attempt drew an undefined count').not.toContain(
      'undefined',
    );
    stop();
  });

  /**
   * **A whole read that draws the same home publishes nothing.** The store
   * installs a fresh held-patch list on every `set`, so a gate that compared
   * that list by identity would republish a reconnect's answer for a record
   * the page already holds; the drawn fact is how many patches it holds.
   */
  it('does not republish a whole read that draws the same home', async () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
    answer(forge, idleHome(), 1);
    const drew = seen.length;
    const before = seen.at(-1);

    answer(forge, JSON.parse(JSON.stringify(idleHome())) as unknown, 2);
    await settle();
    expect(seen.length, 'a content-equal whole read republished the home').toBe(drew);
    expect(seen.at(-1), 'the content-equal read replaced the drawn record').toBe(before);
    stop();
  });

  /**
   * **Every row a patch did not carry keeps its identity.** The server sends
   * only the entries that moved; a narrowing that rebuilt the rest would hand
   * every derived value on the page a new object for a record that did not
   * change. This applies a real `home` patch, as the socket does.
   */
  it('keeps every row a patch did not carry, through a real patch', () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
    const store = forge.stores.get(HOME);
    if (store === undefined) throw new Error('the home store is not held');
    answer(forge, twoSeatHome(), 1);
    const first = seen.at(-1)?.wire ?? null;
    if (first === null) throw new Error('the base record did not draw');

    const applied = applyPatchFor('home', store.snapshot(), {
      agents: [{ op: 'set', id: SECOND, record: { ...secondAgent(), lifecycle: 'Running' } }],
    });
    if (applied === null) throw new Error('the patch did not apply');
    store.applied(2, applied);
    const second = seen.at(-1)?.wire ?? null;
    if (second === null) throw new Error('the patch drew no record');

    expect(second.agents[0], 'a seat the patch did not carry was rebuilt').toBe(first.agents[0]);
    expect(second.projects[0], 'a project the patch did not carry was rebuilt').toBe(
      first.projects[0],
    );
    expect(second.projects[1], 'the second project was rebuilt').toBe(first.projects[1]);
    expect(second.fleet[0], 'a fleet row the patch did not carry was rebuilt').toBe(first.fleet[0]);
    expect(second.fleet[1], 'the second fleet row was rebuilt').toBe(first.fleet[1]);
    expect(second.agents[1], 'the seat the patch carried kept its record').not.toBe(
      first.agents[1],
    );
    stop();
  });

  /**
   * **A project patch moves only the fields it carries.** The server sends
   * a partial project record; the store merges it over the entry it patches,
   * and the draw rebuilds that one entry while its sibling keeps its object.
   */
  it('merges a partial project patch into the live store', () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
    const store = forge.stores.get(HOME);
    if (store === undefined) throw new Error('the home store is not held');
    answer(forge, twoSeatHome(), 1);
    const first = seen.at(-1)?.wire ?? null;
    if (first === null) throw new Error('the base record did not draw');
    const firstProject = first.projects[0];
    if (firstProject === undefined) throw new Error('the base record holds no first project');

    const at = { secs_since_epoch: 1_700_000_000, nanos_since_epoch: 0 };
    const applied = applyPatchFor('home', store.snapshot(), {
      projects: [
        {
          op: 'set',
          id: { org: 'TestOrg', name: 'proj' },
          record: {
            chip: { account_name: 'Acct', state: 'rate_limited' },
            would_bind: false,
            project: { ...firstProject.project, last_activity: at },
          },
        },
      ],
    });
    if (applied === null) throw new Error('the patch did not apply');
    store.applied(2, applied);
    const second = seen.at(-1)?.wire ?? null;
    if (second === null) throw new Error('the patch drew no record');

    const moved = second.projects[0];
    if (moved === undefined) throw new Error('the patched record holds no first project');
    expect(moved, 'the patched project kept the base entry object').not.toBe(firstProject);
    expect(firstProject.chip).toBeNull();
    expect(firstProject.project.last_activity).toBeNull();
    expect(moved.chip).toEqual({ account_name: 'Acct', state: 'rate_limited' });
    expect(moved.would_bind).toBe(false);
    expect(moved.project.last_activity).toEqual(at);
    expect(second.projects[1], 'the untouched sibling was rebuilt').toBe(first.projects[1]);
    stop();
  });

  /**
   * **A content-equal read must leave the narrowing pointed at the drawn
   * tree.** Otherwise the next patch's untouched entries narrow into the
   * fresh tree the equal read built, and the page pays a rebuild for rows
   * that did not move.
   */
  it('keeps the drawn objects for the next patch after a content-equal read', async () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
    const store = forge.stores.get(HOME);
    if (store === undefined) throw new Error('the home store is not held');
    answer(forge, twoSeatHome(), 1);
    const drawn = seen.at(-1)?.wire ?? null;
    if (drawn === null) throw new Error('the base record did not draw');

    answer(forge, JSON.parse(JSON.stringify(twoSeatHome())) as unknown, 2);
    await settle();
    expect(seen.at(-1)?.wire, 'the content-equal read replaced the drawn record').toBe(drawn);

    const applied = applyPatchFor('home', store.snapshot(), {
      agents: [{ op: 'set', id: SECOND, record: { ...secondAgent(), lifecycle: 'Running' } }],
    });
    if (applied === null) throw new Error('the patch did not apply');
    store.applied(3, applied);
    const after = seen.at(-1)?.wire ?? null;
    if (after === null) throw new Error('the patch drew no record');

    expect(after.agents[0], 'the untouched seat was rebuilt').toBe(drawn.agents[0]);
    expect(after.projects[0], 'the untouched project was rebuilt').toBe(drawn.projects[0]);
    expect(after.fleet[0], 'the untouched fleet row was rebuilt').toBe(drawn.fleet[0]);
    stop();
  });

  /**
   * **The catching-up line is a drawn fact of its own.** A gap must stand
   * until an answer lands, and an answer that draws the same record must
   * still clear it - a content gate that skipped that publish would leave
   * "Catching up with the server..." on screen forever.
   */
  it('draws the catching-up line for a gap and clears it on an identical answer', async () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
    answer(forge, idleHome(), 1);
    const drawn = seen.at(-1)?.wire ?? null;

    forge.stores.get(HOME)?.gap('a skipped version');
    expect(seen.at(-1)?.catchingUp, 'the gap was not drawn').toBe(true);

    answer(forge, idleHome(), 2);
    await settle();
    expect(seen.at(-1)?.catchingUp, 'the identical answer did not settle the line').toBe(false);
    expect(seen.at(-1)?.wire, 'the identical answer replaced the drawn record').toBe(drawn);
    stop();
  });

  /** **A home that states no voice section draws voice off**, not a failed
   *  read: a section is optional, and `null` is a server saying none. */
  it('reads a null voice section as the off default', () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
    answer(forge, { ...idleHome(), voice: null }, 1);
    expect(seen.at(-1)?.failed, 'a null voice section failed the read').toBeNull();
    expect(seen.at(-1)?.wire?.voice, 'a null voice section did not draw voice off').toEqual({
      enabled: false,
    });
    stop();
  });

  /**
   * **Every field the session page draws publishes when it moves.** The rail,
   * the header and the footer read one record, so a patch that moved a drawn
   * field and published nothing would leave the old value on screen with
   * nothing to notice it. Each case names the field, the record after the
   * patch, and the value the page draws from it: a field added to that page
   * without a case here is the gap this table exists to catch.
   */
  it('republishes each field the session page draws', async () => {
    for (const drawn of DRAWN_FIELDS) {
      const forge = fakeConnection();
      const seen: HomeRead[] = [];
      const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
      const base = drawn.base !== undefined ? drawn.base() : idleHome();
      answer(forge, base, 1);
      const before = seen.at(-1)?.wire ?? null;
      if (before === null) throw new Error(`${drawn.field}: the base record did not draw`);
      const drew = seen.length;

      patched(forge, drawn.next(base as HomeWire), 2);
      await settle();
      expect(seen.length, `${drawn.field}: a moved drawn field did not republish`).toBeGreaterThan(
        drew,
      );
      const after = seen.at(-1)?.wire ?? null;
      if (after === null) throw new Error(`${drawn.field}: the patch drew no record`);
      expect(drawn.drawn(after), `${drawn.field}: the page still draws the old value`).not.toEqual(
        drawn.drawn(before),
      );
      stop();
    }
  });

  /** **An update that lands mid-record is not dropped (#1885).** The task
   * frame folds into the drawn fleet row at once; the patch follows. */
  it('counts a task frame into the fleet row without a read', async () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe(($next) => {
      seen.push($next);
    });
    answer(forge, homeWire);

    forge.arrive({
      kind: 'update',
      update: {
        tasks_changed: {
          key: ORCHESTRATOR,
          tasks: [
            { id: 't1', project_name: 'proj', status: 'pending', owner: null },
            { id: 't2', project_name: 'proj', status: 'pending', owner: null },
            {
              id: 't3',
              project_name: 'proj',
              status: 'waiting',
              owner: null,
              waiting_on: { kind: 'user', detail: null, on: [], verification: false },
            },
          ],
        },
      },
    });
    await settle();
    expect(forge.refreshed, 'a task write asked for a whole home read').toEqual([]);
    const row = seen.at(-1)?.wire?.fleet.find((entry) => entry.project === 'proj');
    expect(row?.queue, 'the frame did not move the ready count').toBe(2);
    expect(row?.waiting_on_user, 'the decision wait was not counted').toBe(1);
    expect(row?.rows, 'the row count is the set').toBe(3);
    expect(row?.live_threads, 'the server-derived figure moved').toBe(1);
    stop();
  });

  /** **A prompt's life folds into the drawn row**, counted by uuid, so a
   * queued prompt behind a running one is a second entry. */
  it("folds a prompt's life into the drawn row without a read", async () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
    answer(forge, idleHome());

    forge.arrive(life('queued', 'p1'));
    // The same prompt announced again is no second one.
    forge.arrive(life('queued', 'p1'));
    expect(forge.refreshed, 'a duplicate uuid asked for a read').toEqual([]);
    forge.arrive(life('queued', 'p2'));
    await settle();
    const agents = seen.at(-1)?.wire?.agents ?? [];
    expect(agents[0]?.lifecycle, 'two queued prompts did not draw the row running').toBe('Running');

    // **`sent` is the terminal now**: the prompt left the queue when the CLI
    // took it. A fold moves a row to Running and never to Idle - the patch the
    // server derives from the same write is what states the settled row - so
    // no prompt leaving asks for a read.
    forge.arrive(life('started', 'p1'));
    await settle();
    expect(forge.refreshed, 'a prompt leaving asked for a whole home read').toEqual([]);
    expect(seen.at(-1)?.wire?.agents[0]?.lifecycle).toBe('Running');
    forge.arrive(life('started', 'p2'));
    await settle();
    expect(forge.refreshed, 'the last prompt leaving asked for a whole home read').toEqual([]);

    // A terminal for a prompt this page never counted folds nothing and asks
    // for no read either: the patch carries the settled row.
    forge.arrive(life('completed', 'p3'));
    await settle();
    expect(forge.refreshed, 'a terminal for an uncounted prompt asked for a read').toEqual([]);
    stop();
  });

  /**
   * **A snapshot answer must not clobber a count the frames built.** A prompt
   * queued behind a running turn is a second uuid; an answer that lands while
   * both are live keeps it, so the running prompt's terminal does not draw
   * Idle under a queued turn. A reconnect forgets the set, so the next
   * terminal names a prompt this page never counted and folds nothing.
   */
  it('keeps a second queued prompt across a snapshot, and forgets it on a reconnect', async () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
    answer(forge, idleHome());

    forge.arrive(life('queued', 'p1'));
    forge.arrive(life('queued', 'p1'));
    forge.arrive(life('queued', 'p2'));
    await settle();
    const agents = seen.at(-1)?.wire?.agents ?? [];
    expect(agents[0]?.lifecycle, 'two queued prompts did not draw the row running').toBe('Running');

    // A snapshot answer lands while both prompts are still counted. The seat
    // it vouches for is running, so the answer keeps the uuids this page has
    // seen rather than re-basing them away. The snapshot carries a changed
    // drawn field, so its answer draws rather than matching the wire already
    // on screen.
    const running = {
      ...idleHome(),
      agents: [{ ...IDLE_AGENT, lifecycle: 'Running', has_background_work: true }],
    };
    answer(forge, running, 2);
    await settle();
    const redrawn = seen.at(-1)?.wire?.agents[0];
    expect(redrawn?.has_background_work, 'the snapshot answer did not draw').toBe(true);
    expect(redrawn?.lifecycle, 'the snapshot did not draw the running seat').toBe('Running');
    expect(redrawn?.last_activity, 'precondition: no terminal has stamped the row').toBeNull();

    forge.arrive(life('completed', 'p1'));
    await settle();
    const afterOne = seen.at(-1)?.wire?.agents[0];
    expect(afterOne?.lifecycle, 'the row went idle while a second prompt was queued').toBe(
      'Running',
    );
    // The terminal folded against the retained set and stamped the row; an
    // answer that re-based the set away would leave this null.
    expect(
      afterOne?.last_activity,
      'the snapshot clobbered the second queued prompt, so the terminal folded nothing',
    ).not.toBeNull();

    forge.arrive(life('started', 'p2'));
    await settle();
    forge.arrive(life('completed', 'p2'));
    await settle();
    expect(seen.at(-1)?.wire?.agents[0]?.lifecycle).toBe('Running');

    // A reconnect forgets every set. Two prompts are queued before the drop; a
    // terminal for one after it folds nothing and leaves the row unstamped,
    // whereas a retained set would still hold the other prompt and stamp it.
    forge.arrive(life('queued', 'p3'));
    forge.arrive(life('queued', 'p4'));
    await settle();
    forge.setStatus('connecting');
    forge.setStatus('open');
    const rebased = { ...idleHome(), agents: [{ ...IDLE_AGENT, lifecycle: 'Running' }] };
    answer(forge, rebased, 3);
    await settle();
    expect(forge.refreshed, 'the reconnect asked for no read').toEqual([]);
    const reconnected = seen.at(-1)?.wire?.agents[0];
    expect(
      reconnected?.last_activity,
      'precondition: the reconnected seat is unstamped',
    ).toBeNull();
    forge.arrive(life('completed', 'p3'));
    await settle();
    expect(
      seen.at(-1)?.wire?.agents[0]?.last_activity,
      'a reconnect kept the queued prompts, so the terminal folded against them',
    ).toBeNull();
    stop();
  });

  /** **A record replacement re-bases the prompt set**, and a drop clears it,
   * so a reconnect's first answer starts from the snapshot alone. */
  it('keeps a second queued prompt across a record, and forgets it on a reconnect', async () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
    answer(forge, idleHome(), 1);
    forge.arrive(life('queued', 'p1'));
    forge.arrive(life('queued', 'p2'));

    // A newer record says the seat is running; the uuids this page saw stay.
    answer(forge, { ...idleHome(), agents: [{ ...IDLE_AGENT, lifecycle: 'Running' }] }, 2);
    const beforeFold = seen.at(-1)?.wire?.agents[0];
    expect(beforeFold?.last_activity, 'precondition: no terminal has stamped the row').toBeNull();
    forge.arrive(life('completed', 'p1'));
    await settle();
    const afterOne = seen.at(-1)?.wire?.agents[0];
    expect(afterOne?.lifecycle, 'one terminal emptied a set that still held another prompt').toBe(
      'Running',
    );
    // The terminal folded against the retained set and stamped the row; an
    // answer that re-based the set away would leave this null.
    expect(
      afterOne?.last_activity,
      'the record replacement clobbered the second queued prompt, so the terminal folded nothing',
    ).not.toBeNull();

    // Queue a second prompt before the drop so a retained set would still
    // hold one after a terminal folds and stamp the row.
    forge.arrive(life('queued', 'p3'));
    forge.setStatus('connecting');
    answer(forge, { ...idleHome(), agents: [{ ...IDLE_AGENT, lifecycle: 'Running' }] }, 3);
    await settle();
    expect(forge.refreshed, 'the reconnect asked for no read').toEqual([]);
    const reconnected = seen.at(-1)?.wire?.agents[0];
    expect(
      reconnected?.last_activity,
      'precondition: the reconnected seat is unstamped',
    ).toBeNull();
    forge.arrive(life('completed', 'p2'));
    await settle();
    expect(
      seen.at(-1)?.wire?.agents[0]?.last_activity,
      'a reconnect kept the queued prompts, so the terminal folded against them',
    ).toBeNull();
    stop();
  });

  /** The CLI's background registry folds into the drawn row. */
  it('folds the CLI background registry into the drawn row without a read', async () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
    answer(forge, idleHome());
    forge.arrive(background([{ id: 'b1', command: 'sleep 30' }]));
    await settle();
    expect(seen.at(-1)?.wire?.agents[0]?.has_background_work).toBe(true);
    expect(forge.refreshed).toEqual([]);
    stop();
  });

  /** The service report, the vault lock and the enrolment list are fields
   * the frames carry whole, so the band redraws without a read. */
  it("folds the core's service report, a vault lock and the enrolments", async () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
    answer(forge, { ...idleHome(), vault: { locked: true, idle_minutes: 5 } });

    forge.arrive({
      kind: 'update',
      update: { service_status: { severity: 'error', message: 'the core is down' } },
    });
    await settle();
    expect(seen.at(-1)?.report?.message).toBe('the core is down');

    forge.arrive({ kind: 'update', update: { vault_lock_changed: { locked: false } } });
    await settle();
    expect(seen.at(-1)?.wire?.vault, 'the lock did not land').toEqual({
      locked: false,
      idle_minutes: 5,
    });

    forge.arrive({
      kind: 'update',
      update: {
        biometric_enrolments_changed: {
          enrolments: [
            {
              id: 'd1',
              device: 'Mac Studio',
              created_at: { secs_since_epoch: 1, nanos_since_epoch: 0 },
              purposes: [],
            },
          ],
        },
      },
    });
    await settle();
    expect(seen.at(-1)?.wire?.biometric.value).toHaveLength(1);
    expect(forge.refreshed, 'a fold asked for a whole read').toEqual([]);
    stop();
  });

  /** **A re-announced task set is no redraw** (#2540); only a moved set is. */
  it('skips a task set that has not moved', async () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
    answer(forge, idleHome());
    const task = {
      id: 't1',
      project_name: 'proj',
      subject: 'a row',
      status: 'pending',
    } as unknown as Task;
    const same: ServerMessage = {
      kind: 'update',
      update: { tasks_changed: { key: ORCHESTRATOR, tasks: [task] } },
    };
    const moved: ServerMessage = {
      kind: 'update',
      update: { tasks_changed: { key: ORCHESTRATOR, tasks: [{ ...task, status: 'completed' }] } },
    };

    forge.arrive(same);
    await settle();
    const first = seen.at(-1)?.wire?.fleet.find((entry) => entry.project === 'proj')?.queue;
    forge.arrive({
      ...same,
      update: { tasks_changed: { key: ORCHESTRATOR, tasks: [{ ...task }] } },
    });
    await settle();
    const second = seen.at(-1)?.wire?.fleet.find((entry) => entry.project === 'proj')?.queue;
    expect(second, 'an unchanged set moved the row').toBe(first);

    forge.arrive(moved);
    await settle();
    const third = seen.at(-1)?.wire?.fleet.find((entry) => entry.project === 'proj')?.queue;
    expect(third, 'a moved set did not move the row').toBe(0);
    expect(forge.refreshed).toEqual([]);
    stop();
  });

  /** **A pool frame folds, and draws exactly what the same pool read from a
   * record draws** - rule 25's read/live parity. */
  it('draws the same band and rail chip from a folded frame as from a record', async () => {
    const a = fakeConnection();
    const seenA: HomeRead[] = [];
    const stopA = watchHome(a.connection).subscribe((read) => seenA.push(read));
    answer(a, POOL_HOME);
    await settle();

    const b = fakeConnection();
    const seenB: HomeRead[] = [];
    const stopB = watchHome(b.connection).subscribe((read) => seenB.push(read));
    answer(b, POOL_HOME_OLD);
    await settle();
    b.arrive({ kind: 'update', update: { accounts_changed: POOL } } as unknown as ServerMessage);
    await settle();

    const wireA = seenA.at(-1)?.wire ?? null;
    const wireB = seenB.at(-1)?.wire ?? null;
    if (wireA === null || wireB === null) throw new Error('a read did not publish a wire');
    const band = (wire: typeof wireA) => homeView(wire, '127.0.0.1:8790').band;
    expect(band(wireB), 'the folded pool drew a different band').toEqual(band(wireA));
    expect(band(wireA).find((entry) => entry.title === 'accounts')?.value).toBe('1 ready');
    expect(
      railFooter(wireA, ORCHESTRATOR).account.tone,
      'the chip did not resolve the pool row',
    ).toBe('ok');
    stopA();
    stopB();
  });

  /** **A frame no fold can place is left to the patch.** Nothing asks for a
   * read: the server marked the home dirty and its patch redraws the store. */
  it('leaves a frame it cannot fold to the patch, asking nothing', async () => {
    const forge = fakeConnection();
    const stop = watchHome(forge.connection).subscribe(() => {});
    answer(forge, idleHome());
    forge.arrive({
      kind: 'update',
      update: { task_verdict: { key: ORCHESTRATOR } },
    } as unknown as ServerMessage);
    await settle();
    expect(forge.refreshed, 'an unfoldable frame bought a read').toEqual([]);
    stop();
  });

  it('draws a malformed read as failed rather than an empty home', () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
    answer(forge, { projects: 'not a list' });
    const failure = seen.at(-1)?.failed ?? '';
    expect(failure).toContain('projects');
    expect(seen.at(-1)?.wire, 'a malformed read drew a wire').toBeNull();
    stop();
  });

  it('draws a project whose last_activity is missing or unreadable as failed', () => {
    const cases: {
      name: string;
      wireMessage: string;
      at?: unknown;
      omit?: boolean;
    }[] = [
      {
        name: 'draws an old-shape project without last_activity as failed',
        wireMessage: 'an old-shape snapshot drew a wire',
        omit: true,
      },
      ...[-1, 1.5].map((secs_since_epoch) => ({
        name: 'draws a project whose last_activity is not a readable wire time as failed',
        wireMessage: 'a malformed snapshot drew a wire',
        at: { secs_since_epoch, nanos_since_epoch: 0 },
      })),
      ...[{ secs_since_epoch: 1 }, { secs_since_epoch: '1', nanos_since_epoch: 0 }, 'x', 5].map(
        (at) => ({
          name: 'draws a project whose last_activity is the wrong type as failed',
          wireMessage: 'a malformed snapshot drew a wire',
          at,
        }),
      ),
    ];
    for (const c of cases) {
      const forge = fakeConnection();
      const seen: HomeRead[] = [];
      const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
      const base = idleHome();
      answer(forge, {
        ...base,
        projects: base.projects.map((row) => ({
          ...row,
          project:
            c.omit === true
              ? {
                  key: row.project.key,
                  name: row.project.name,
                  org: row.project.org,
                  accounts: row.project.accounts,
                  fallback_accounts: row.project.fallback_accounts,
                  has_model: row.project.has_model,
                  sessions: [],
                }
              : { ...row.project, last_activity: c.at },
        })),
      });
      const failure = seen.at(-1)?.failed ?? '';
      const accepted =
        c.omit === true
          ? 'the old-shape project was accepted'
          : `last_activity ${JSON.stringify(c.at)} was accepted`;
      expect(failure, `${c.name}: ${accepted}`).toContain('projects[].project.last_activity');
      expect(seen.at(-1)?.wire, `${c.name}: ${c.wireMessage}`).toBeNull();
      stop();
    }
  });

  it('draws a project entry whose project is null or not an object as failed', () => {
    const bad: unknown[] = [null, 'x'];
    for (const project of bad) {
      const forge = fakeConnection();
      const seen: HomeRead[] = [];
      const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
      const base = idleHome();
      answer(forge, {
        ...base,
        projects: base.projects.map((row) => ({ ...row, project })),
      });
      const failure = seen.at(-1)?.failed ?? '';
      expect(failure, `project ${JSON.stringify(project)} was accepted`).toContain(
        'projects[].project was missing or not an object',
      );
      expect(seen.at(-1)?.wire, 'a malformed snapshot drew a wire').toBeNull();
      stop();
    }
  });

  it('clears the failure when a good record lands', async () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
    answer(forge, { projects: 'not a list' }, 1);
    expect(seen.at(-1)?.failed).not.toBeNull();
    answer(forge, idleHome(), 2);
    await settle();
    expect(seen.at(-1)?.failed, 'the failure outlived the good record').toBeNull();
    expect(seen.at(-1)?.wire, 'the good record did not draw').not.toBeNull();
    stop();
  });

  it('draws a ready store with no snapshot as failed, not loading', () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
    forge.stores.get(HOME)?.set(null, 1);
    expect(seen.at(-1)?.failed).toBe('the snapshot was empty');
    stop();
  });

  /**
   * **A patch the page could not place is drawn, not dropped.** Rule 25: the
   * socket holds it in the store and the page says so with a count.
   */
  it('draws a held patch the page could not place', async () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe((read) => seen.push(read));
    answer(forge, idleHome());

    forge.stores.get(HOME)?.unplaced({ a_field: 'unreadable' });
    await settle();
    expect(seen.at(-1)?.heldPatches, 'the held patch was not drawn').toHaveLength(1);
    expect(forge.refreshed, 'a held patch asked for a read').toEqual([]);
    stop();
  });

  /** **A fold never repaints a failed read as healthy** (rule 22). */
  it('does not repaint a failed read with a fold', async () => {
    const forge = fakeConnection();
    const seen: HomeRead[] = [];
    const stop = watchHome(forge.connection).subscribe(($next) => {
      seen.push($next);
    });
    answer(forge, idleHome(), 1);
    expect(seen.at(-1)?.wire, 'the good read did not land').not.toBeNull();

    answer(forge, null, 2);
    expect(seen.at(-1)?.failed, 'the empty answer did not draw a failure').not.toBeNull();

    forge.arrive({
      kind: 'update',
      update: { service_status: { severity: 'error', message: 'the core is down' } },
    });
    await settle();
    expect(seen.at(-1)?.wire, 'a fold repainted the record the failure replaced').toBeNull();
    expect(seen.at(-1)?.failed, 'a fold erased the failure state').not.toBeNull();
    stop();
  });

  /** **No beat, no timer, no read for a frame.** A watched home whose record
   * does not move is silent for half an hour. */
  it('sends nothing and arms nothing across half an hour of an unchanged home', async () => {
    const forge = fakeConnection();
    let draws = 0;
    const stop = watchHome(forge.connection).subscribe(() => {
      draws += 1;
    });
    answer(forge, idleHome());
    const drawn = draws;
    await vi.advanceTimersByTimeAsync(30 * 60_000);
    expect(forge.refreshed, 'the home re-read itself').toEqual([]);
    expect(draws, 'the home redrew without news').toBe(drawn);
    expect(vi.getTimerCount(), 'a timer was left armed behind the page').toBe(0);
    stop();
  });

  it('stops asking for the home once the last subscriber goes', () => {
    const forge = fakeConnection();
    const stop = watchHome(forge.connection).subscribe(() => {});
    stop();
    expect(forge.unsubscribed).toEqual([HOME]);
    expect(forge.listening(), 'listeners outlived the last reader').toBe(0);
  });
});
