import { readFileSync } from 'node:fs';

import { describe, expect, it } from 'vitest';

import { boardWire, homeWire } from '../dev/fixture.data';
import { boardFrom, type BoardWire } from '../wire/board';
import type {
  AgentRow,
  AttentionRow,
  BoardRow,
  DictateModel,
  FleetRow,
  HomeWire,
  Lifecycle,
  PendingKind,
  ProjectWire,
  Task,
  TaskStatus,
  WireTime,
  WorkState,
} from '../wire/home';
import { attentionFrom, homeFrom, missFrom } from '../wire/home';

describe('an agent row from a server that names no failure', () => {
  /**
   * The fold's own `?? null`: a server old enough not to state the failure
   * leaves the field out, and it must read as `null` rather than as a
   * failure. The only pin of this branch went with the floor fixture, and it
   * matters more now - a server on another protocol connects and is folded
   * rather than refused.
   */
  it('reads an absent failed_turn as null rather than as a failure', () => {
    const raw = {
      projects: [],
      agents: [
        {
          slot: { org: 'O', project: 'P', label: 'orchestrator' },
          label: 'orchestrator',
          lifecycle: 'Idle',
          has_background_work: false,
          pending: null,
          pending_depth: 0,
          pending_seq: 0,
          last_activity: null,
          reason: null,
          work: null,
        },
      ],
      unseen: [],
      accounts: {
        loading: [],
        all_loaded: true,
        gateway: { ready: true, port: 0, bind_error: null },
        usage: [],
      },
      connectors: null,
      dictate: { enabled: false, snapshot: { models: [], failure: null } },
      cli_version: null,
      forge_version: '1.0.0',
      forge_version_short: '1.0.0',
      service_status: null,
    };
    expect(
      homeFrom(raw as unknown as HomeWire).agents[0]?.failed_turn,
      'an absent failure reads as null',
    ).toBeNull();
  });
});

describe('a decision wait from the wire', () => {
  const wait = {
    task: 't1',
    owner: 'orchestrator',
    subject: 'the parser',
    words: 'sign this off',
    at: { secs_since_epoch: 5, nanos_since_epoch: 0 },
    raised_at: null,
  };

  it('narrows a real item and refuses a malformed one', () => {
    expect(attentionFrom(wait)).toEqual(wait);
    expect(() => attentionFrom({ task: 't1' }), 'a missing field is refused').toThrow(
      'a decision wait this page cannot read',
    );
    expect(
      () => attentionFrom({ ...wait, at: {} }),
      'an object with no numbers is no time, and would draw NaNd',
    ).toThrow('a decision wait this page cannot read');
  });

  it('reads a raised stamp off an attention item and tolerates its absence', () => {
    const raised = { ...wait, raised_at: { secs_since_epoch: 7, nanos_since_epoch: 0 } };
    expect(attentionFrom(raised).raised_at, 'a raised stamp survives the read').toEqual({
      secs_since_epoch: 7,
      nanos_since_epoch: 0,
    });
    const older = {
      task: wait.task,
      owner: wait.owner,
      subject: wait.subject,
      words: wait.words,
      at: wait.at,
    };
    expect(
      attentionFrom(older).raised_at,
      'an older server without the field reads as null',
    ).toBeNull();
    expect(
      attentionFrom({ ...wait, raised_at: 'soon' }).raised_at,
      'a malformed raise stamp reads as null rather than throwing',
    ).toBeNull();
  });

  /// **One unreadable wait does not blank the home.** The bad item is
  /// dropped; the fleet, and every other read, still draws.
  it('keeps the home when one item is unreadable', () => {
    const raw = {
      projects: [],
      agents: [],
      fleet: [
        {
          project: 'proj',
          live_threads: 0,
          slots: 2,
          queue: 0,
          waiting_on_user: 1,
          attention: [wait, { task: 't2' }],
          rows: 0,
          misses: [],
        },
      ],
      unseen: [],
      accounts: {
        loading: [],
        all_loaded: true,
        gateway: { ready: true, port: 0, bind_error: null },
        usage: [],
      },
      connectors: null,
      dictate: { enabled: false, snapshot: { models: [], failure: null } },
      cli_version: null,
      forge_version: '1.0.0',
      forge_version_short: '1.0.0',
      service_status: null,
    };
    const parsed = homeFrom(raw as unknown as HomeWire);
    expect(parsed.fleet[0]?.attention, 'the readable item survives').toEqual([wait]);
  });
});
import { components, extensionsWire } from '../extensions/testing';
import {
  artifactLabel,
  availableVersion,
  chipFor,
  elapsedLabel,
  extensionsCard,
  fleetGroups,
  fleetRows,
  gateLine,
  failureFile,
  failureKind,
  followable,
  homeView,
  markOf,
  modelState,
  projectRows,
  refusal,
  whenOf,
  ageOf,
  type ProjectRows,
  type Row,
  type RowState,
} from './view';

/**
 * Every state a row can draw and the class it carries.
 *
 * `Sleeping` and `LoggedOut` deliberately share `asleep`: both are a session
 * that is not there, and the row says the same thing about each.
 */
const MARKS: [RowState, string][] = [
  [{ kind: 'lifecycle', lifecycle: 'Running' }, 'running'],
  [{ kind: 'lifecycle', lifecycle: 'Spawning' }, 'spawning'],
  [{ kind: 'lifecycle', lifecycle: 'Idle' }, 'idle'],
  [{ kind: 'lifecycle', lifecycle: 'Attention' }, 'needs'],
  [{ kind: 'lifecycle', lifecycle: 'AuthRequired' }, 'auth'],
  [{ kind: 'lifecycle', lifecycle: 'Failed' }, 'failed'],
  [{ kind: 'lifecycle', lifecycle: 'Restarting' }, 'restarting'],
  [{ kind: 'lifecycle', lifecycle: 'Sleeping' }, 'asleep'],
  [{ kind: 'lifecycle', lifecycle: 'LoggedOut' }, 'asleep'],
  [{ kind: 'unseen' }, 'unseen'],
  [{ kind: 'died' }, 'failed'],
  [{ kind: 'never-started' }, 'never'],
];

describe('the row marks', () => {
  it('draws the class its state names, one per meaning', () => {
    for (const [state, expected] of MARKS) {
      expect(markOf(state).class, `${JSON.stringify(state)} draws ${expected}`).toBe(expected);
      expect(markOf(state).dot, `${JSON.stringify(state)} draws a dot`).not.toBe('');
    }
    // Nothing the sheet styles is unreachable, and nothing drawn is unstyled.
    // Read from the sheet rather than a list here, which could only ever fail
    // on a rename inside this table - the inverse of what it is for.
    const sheet = readFileSync(new URL('../assets/web.css', import.meta.url), 'utf8');
    const styled = new Set([...sheet.matchAll(/\.row\.([a-z-]+)/g)].map((match) => match[1]));
    const drawn = new Set(MARKS.map(([, klass]) => klass));
    expect([...styled].sort(), 'the sheet styles a row state nothing draws').toEqual(
      [...drawn].sort(),
    );
  });
});

/** A fleet wide enough to reach the shapes one fixture cannot: two orgs, two projects in one of them, two agents in one project. */
const FLEET: HomeWire = {
  ...homeWire,
  cli_version: { installed: '2.1.280', latest: '2.1.290' },
  projects: [
    project('Busytools', 'forge'),
    project('Busytools', 'notes'),
    project('Personal', 'dotfiles'),
  ],
  agents: [
    agent('Busytools', 'forge', 'orchestrator', 'Running'),
    agent('Busytools', 'forge', 'w1', 'Idle'),
    agent('Busytools', 'notes', 'orchestrator', 'Sleeping'),
    agent('Personal', 'dotfiles', 'orchestrator', 'Idle'),
  ],
  // The glance, one row per project: the fleet row names only its PROJECT,
  // and the org it draws comes from the projects list beside it.
  fleet: [fleetRow('forge', 2), fleetRow('notes', 1), fleetRow('dotfiles', 1)],
};

/** One fleet row's counts, whose project the fixture's orgs resolve. */
function fleetRow(
  project: string,
  live: number,
  rows = 0,
  attention: AttentionRow[] = [],
): FleetRow {
  return {
    project,
    live_threads: live,
    slots: 2,
    queue: 0,
    waiting_on_user: attention.length,
    attention,
    rows,
    misses: [],
  };
}

/** One board row for a task, with no derived facts - what a test overrides. */
function boardRow(task: Task): BoardRow {
  return {
    task,
    worked_secs: 0,
    updated_secs_ago: 0,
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
  };
}

/** One project row: the project, and the per-row reads the home draws it from. */
function project(org: string, name: string, over: Partial<ProjectWire> = {}): ProjectWire {
  return {
    project: {
      key: `${org}-${name}`,
      name,
      org,
      accounts: ['Acct'],
      fallback_accounts: [],
      has_model: true,
      last_activity: null,
    },
    work: { branch: null, changed: null, gate: 'in_repo' },
    would_bind: true,
    chip: null,
    ...over,
  };
}

/**
 * One project row whose catalog remembers a session: the project's newest
 * `last_activity`, the age a seatless project keeps once no live seat is left
 * to read.
 */
function withCatalogActivity(row: ProjectWire, at: WireTime): ProjectWire {
  return { ...row, project: { ...row.project, last_activity: at } };
}

/** One task, held by a project's orchestrator. */
function task(status: TaskStatus, subject: string): Task {
  return {
    id: subject,
    project_name: 'proj',
    subject,
    active_form: null,
    detail: null,
    status,
    owner: { org: 'TestOrg', project: 'proj', label: 'orchestrator' },
    parent: null,
    waiting_on: null,
    estimate: null,
    rank: null,
    verify: null,
    links: [],
    kind: 'finite',
    version: 0,
    archived_at: null,
    created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
    updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
  };
}

function agent(
  org: string,
  project: string,
  label: string,
  lifecycle: Lifecycle,
  work: WorkState | null = null,
  failedTurn: WireTime | null = null,
  died = false,
): AgentRow {
  return {
    slot: { org, project, label },
    label,
    lifecycle,
    heal_attempt: null,
    heal_attempts: null,
    has_background_work: false,
    pending: null,
    pending_depth: 0,
    pending_seq: 0,
    last_activity: null,
    reason: null,
    failed_turn: failedTurn,
    died,
    engine: null,
    tree: null,
    work,
  };
}

/**
 * The first of a list, typed. `noUncheckedIndexedAccess` makes every `[0]` a
 * `T | undefined`, and a spread of one is a partial row rather than the
 * declared type; a cast would say the same thing less honestly.
 */
function first<T>(items: T[], what: string): T {
  const [head] = items;
  if (head === undefined) throw new Error(`the fixture carries no ${what}`);
  return head;
}

/**
 * A project's own rows, from the wire: the orchestrator, and its threads under it.
 *
 * The home's page draws the FLEET (one row per project), and these are what
 * its board and session pages read a project's seats from - so the fixtures
 * below reach them through the same function those pages do rather than
 * through a view shape no production page holds.
 */
function rowsOf(wire: HomeWire, at = 0): ProjectRows {
  return projectRows(wire, first(wire.projects.slice(at), 'project'));
}

/** The first project's orchestrator row, which every fixture here draws. */
function orchestratorOf(wire: HomeWire): Row {
  return rowsOf(wire).orchestrator;
}

const PROJECT = first(homeWire.projects, 'project');
const AGENT = first(homeWire.agents, 'agent');
const LOADING = first(homeWire.accounts.loading, 'account');
const FLEET_AGENT = first(FLEET.agents, 'agent');

/** One complete row, so a test that varies one field needs no cast to say so. */
const LEAD_ROW: Row = {
  slot: { org: 'TestOrg', project: 'proj', label: 'orchestrator' },
  state: { kind: 'lifecycle', lifecycle: 'Idle' },
  name: 'proj',
  place: { branch: null, files: null },
  tree: null,
  gate: null,
  waits: [],
  task: null,
  pending: null,
  reason: null,
  heal: null,
  lastActivity: null,
  failedTurn: null,
  engine: null,
};

/**
 * The thread row carries the tree it runs in, which is what the rail draws
 * beside the label: a thread an orchestrator pointed at a sibling repo reads as
 * running there rather than as one whose branch and directory disagree with
 * its project's.
 */
describe("the row's own tree", () => {
  it("carries a thread's own tree, and none for a project's own rows", () => {
    const wire = {
      ...homeWire,
      agents: [
        AGENT,
        {
          ...AGENT,
          slot: { org: 'TestOrg', project: 'proj', label: 'moved' },
          label: 'moved',
          tree: '~/Projects/nazar',
        },
        {
          ...AGENT,
          slot: { org: 'TestOrg', project: 'proj', label: 'at-home' },
          label: 'at-home',
          tree: null,
        },
      ],
    };
    const rows = rowsOf(wire);
    const thread = (label: string): Row | undefined =>
      rows.threads.find((row) => row.slot.label === label);

    expect(thread('moved')?.tree, "a thread's own tree is carried").toBe('~/Projects/nazar');
    expect(thread('at-home')?.tree, "a thread in its project's tree carries none").toBeNull();
    expect(
      rows.orchestrator.tree,
      'an orchestrator runs in its project, so it carries no tree of its own',
    ).toBeNull();
  });
});

describe('the fleet the snapshot describes', () => {
  /**
   * One fixture is one project with one agent, so a second org, a second
   * project in an org and any thread row are unreachable. Two readings go
   * wrong on a real fleet and none of them on the fixture: the name a thread
   * row carries, and the header's two numbers swapped.
   */
  it('reads every project of every org, and each one its own row', () => {
    const fleet = fleetRows(FLEET);
    expect(fleet.map((row) => `${row.org}/${row.name}`)).toEqual([
      'Busytools/forge',
      'Busytools/notes',
      'Personal/dotfiles',
    ]);
  });

  /// **A decision wait is the person's to answer, and both the project and
  /// the seat it names carry it** (#2756). **The count is the mark's, not the
  /// rank's** (the maintainer, 2026-11-03): a task wait is often future work and its
  /// seat can be asleep, so the mark and its list stay while the row keeps
  /// the group its own state puts it in.
  it('counts the decision waits a project holds, on its row and its seat', () => {
    const wait: AttentionRow = {
      task: 't1',
      owner: 'orchestrator',
      subject: 'the parser',
      words: 'sign this off',
      at: { secs_since_epoch: 5, nanos_since_epoch: 0 },
    };
    const fleet = fleetRows({ ...FLEET, fleet: [fleetRow('forge', 1, 0, [wait])] });
    expect(fleet[0]?.waits.length, 'the project carries the count').toBe(1);
    expect(fleet[0]?.seats[0]?.waits, 'and the seat it names holds the item').toEqual([wait]);
    expect(
      fleetGroups(fleet).map((group) => group.heading),
      'the wait lifted its project out of the group its state names',
    ).toEqual(['working']);

    const rows = rowsOf({ ...FLEET, fleet: [fleetRow('forge', 1, 0, [wait])] });
    expect(rows.waits, 'the rail is handed the wait itself').toEqual([wait]);
    expect(rows.orchestrator.waits, 'and its orchestrator row lists it').toEqual([wait]);
  });

  /// **Two open waits on one seat are two.** A batch collapses into one
  /// notification, and the mark and its popover still carry both.
  it('counts two decision waits on one seat as two', () => {
    const at = (secs: number): WireTime => ({ secs_since_epoch: secs, nanos_since_epoch: 0 });
    const waits: AttentionRow[] = [
      {
        task: 't1',
        owner: 'orchestrator',
        subject: 'the parser',
        words: 'sign this off',
        at: at(5),
      },
      { task: 't2', owner: 'orchestrator', subject: 'the schema', words: 'pick one', at: at(9) },
    ];
    const fleet = fleetRows({ ...FLEET, fleet: [fleetRow('forge', 1, 0, waits)] });
    expect(fleet[0]?.waits.length, 'the project counts both').toBe(2);
    expect(fleet[0]?.seats[0]?.waits, 'with the items behind its count').toEqual(waits);

    const rows = rowsOf({ ...FLEET, fleet: [fleetRow('forge', 1, 0, waits)] });
    expect(rows.orchestrator.waits, 'the rail row lists both').toEqual(waits);
  });

  /// **A wait outlives the seat that raised it** (review focus 5): a
  /// sleeping project draws no thread row, so the project mark is the only
  /// place its decision wait can be seen. It stays a mark: the wait does not
  /// lift the project out of the group its own state names (the maintainer, 2026-11-03).
  it('keeps a seatless wait marked on its project, without lifting its group', () => {
    const wait: AttentionRow = {
      task: 't1',
      owner: 'gone',
      subject: 'the parser',
      words: 'sign this off',
      at: { secs_since_epoch: 5, nanos_since_epoch: 0 },
    };
    const wire: HomeWire = {
      ...FLEET,
      agents: [agent('Busytools', 'forge', 'orchestrator', 'Sleeping')],
      fleet: [fleetRow('forge', 0, 0, [wait])],
    };
    const fleet = fleetRows(wire);
    expect(fleet[0]?.waits.length, 'the project counts a wait whose seat has no row').toBe(1);
    expect(
      fleet[0]?.seats.map((seat) => seat.label),
      'and the fixture draws no row for that seat',
    ).not.toContain('gone');
    expect(
      fleetGroups(fleet).map((group) => group.heading),
      'the wait lifted a sleeping project out of its fold',
    ).toEqual(['asleep']);
    expect(rowsOf(wire).waits, 'the rail is still handed the wait').toEqual([wait]);
  });

  /// **A wait ends when its row leaves waiting** (review focus 2), and looks
  /// spend nothing: the mark is derived from the reads the board already
  /// pushes, so the read without the wait draws no mark.
  it('drops a mark when its wait leaves the board, with nobody having opened the seat', () => {
    const wait: AttentionRow = {
      task: 't1',
      owner: 'orchestrator',
      subject: 'the parser',
      words: 'sign this off',
      at: { secs_since_epoch: 5, nanos_since_epoch: 0 },
    };
    const held = { ...FLEET, fleet: [fleetRow('forge', 1, 0, [wait])] };
    expect(fleetRows(held)[0]?.waits.length, 'the wait is marked').toBe(1);
    const answered = { ...FLEET, fleet: [fleetRow('forge', 1, 0, [])] };
    expect(fleetRows(answered)[0]?.waits.length, 'the answered read draws no mark').toBe(0);
    expect(rowsOf(answered).waits, 'and hands the rail nothing').toEqual([]);
  });

  /**
   * **The fleet row's age is the project's own**: the newest write among the
   * seats it holds, or nothing at all when none of them has written. It is
   * the cell the home drew before the fleet - "3h" at a glance - and the one
   * a reader uses to see a project gone quiet.
   */
  it('carries the newest write a project has, and words the two that are not ages', () => {
    const at = (secs: number) => ({ secs_since_epoch: secs, nanos_since_epoch: 0 });
    const wire: HomeWire = {
      ...FLEET,
      agents: [
        { ...agent('Busytools', 'forge', 'orchestrator', 'Idle'), last_activity: at(1_000) },
        { ...agent('Busytools', 'forge', 'w1', 'Idle'), last_activity: at(3_000) },
        // Never written: not a zero, an absence.
        agent('Busytools', 'notes', 'orchestrator', 'Sleeping'),
        { ...agent('Personal', 'dotfiles', 'orchestrator', 'Idle'), last_activity: at(2_000) },
        // A seat newer than the catalog its project remembers.
        { ...agent('Busytools', 'seats-newer', 'orchestrator', 'Idle'), last_activity: at(5_000) },
        // A catalog entry newer than the seat its project holds.
        {
          ...agent('Busytools', 'catalog-newer', 'orchestrator', 'Idle'),
          last_activity: at(1_500),
        },
      ],
      // A project with no seat left holds its age in its own catalog: a seat
      // exists only while a session does, so the seats alone would word
      // `never` over a project that wrote ten minutes ago - which every
      // project the boot left shut is, after a restart.
      projects: [
        project('Busytools', 'forge'),
        withCatalogActivity(project('Busytools', 'notes'), at(2_500)),
        withCatalogActivity(project('Personal', 'dotfiles'), at(2_000)),
        withCatalogActivity(project('Busytools', 'seats-newer'), at(2_500)),
        withCatalogActivity(project('Busytools', 'catalog-newer'), at(4_000)),
      ],
      fleet: [...FLEET.fleet, fleetRow('seats-newer', 1), fleetRow('catalog-newer', 1)],
    };

    const rows = fleetRows(wire);
    const row = (name: string) => rows.find((entry) => entry.name === name);
    expect(
      row('forge')?.lastActivity?.secs_since_epoch,
      'the newest seat write is the project to know about',
    ).toBe(3_000);
    expect(row('dotfiles')?.lastActivity?.secs_since_epoch).toBe(2_000);
    expect(
      row('notes')?.lastActivity?.secs_since_epoch,
      'a seatless project lost the age its own sessions remember',
    ).toBe(2_500);
    expect(
      row('seats-newer')?.lastActivity?.secs_since_epoch,
      'a seat newer than its project entry wins',
    ).toBe(5_000);
    expect(
      row('catalog-newer')?.lastActivity?.secs_since_epoch,
      "a project entry's catalog session newer than its seat wins",
    ).toBe(4_000);

    // And the words the row draws from it, against the page's clock: the
    // elapsed age, `now` for a live seat with nothing written yet, and
    // `never` only for a project with neither a seat nor a session behind it.
    expect(ageOf(first(rows, 'fleet row'), 3_600_000), 'ten minutes back').toBe('10m');
    expect(ageOf(row('notes') ?? first(rows, 'fleet row'), 3_600_000), 'ten minutes back').toBe(
      '18m',
    );
    const seatless = first(
      fleetRows({
        ...wire,
        agents: [],
        projects: [
          project('Busytools', 'forge'),
          project('Busytools', 'notes'),
          project('Personal', 'dotfiles'),
        ],
      }),
      'fleet row',
    );
    expect(ageOf(seatless, 3_600_000), 'nothing has ever run there').toBe('never');
    // A live seat that has not written yet is `now`, not an absence.
    expect(
      ageOf(
        {
          lastActivity: null,
          seats: [
            {
              label: 'orchestrator',
              state: { kind: 'lifecycle', lifecycle: 'Idle' },
              pending: null,
              waits: [],
              href: '/session/TestOrg/proj/orchestrator',
            },
          ],
        },
        0,
      ),
    ).toBe('now');
  });

  it('marks a seatless project asleep when the catalog remembers a session', () => {
    // After a forge restart only projects the boot reopened get seats, so the
    // fleet is mostly seatless with history. The rail's dormant row already reads
    // that history and draws Sleeping; the home used to seed the same project
    // never-started, so one surface said `never` while the other said asleep
    // - and the home's own age cell read `2h` beside the mark.
    const remembered = fleetRows({
      ...FLEET,
      agents: [],
      projects: [
        project('Busytools', 'forge'),
        withCatalogActivity(project('Busytools', 'notes'), {
          secs_since_epoch: 2_500,
          nanos_since_epoch: 0,
        }),
      ],
    }).find((entry) => entry.name === 'notes');

    expect(
      remembered?.state,
      'a project the catalog remembers is asleep rather than never started',
    ).toEqual({ kind: 'lifecycle', lifecycle: 'Sleeping' });
    expect(
      markOf(remembered?.state ?? { kind: 'never-started' }).class,
      'and not `never` on the row',
    ).toBe('asleep');

    const never = fleetRows({
      ...FLEET,
      agents: [],
      projects: [project('Busytools', 'forge')],
    }).find((entry) => entry.name === 'forge');
    expect(never?.state, 'a project with neither a seat nor a session behind it stays new').toEqual(
      {
        kind: 'never-started',
      },
    );

    // **A live seat's own mark outranks the catalog's.** The dormant seed is
    // only the seed: a project with an idle seat and history behind it draws
    // the seat, never the sleep.
    const seated = fleetRows({
      ...FLEET,
      agents: [
        {
          ...agent('Busytools', 'notes', 'orchestrator', 'Idle'),
          last_activity: { secs_since_epoch: 2_500, nanos_since_epoch: 0 },
        },
      ],
      projects: [
        withCatalogActivity(project('Busytools', 'notes'), {
          secs_since_epoch: 2_500,
          nanos_since_epoch: 0,
        }),
      ],
    }).find((entry) => entry.name === 'notes');
    expect(seated?.state, "a live seat's own state wins over the catalog's sleep").toEqual({
      kind: 'lifecycle',
      lifecycle: 'Idle',
    });
  });

  it('names a thread row for the thread and only the orchestrator for its project', () => {
    const forge = rowsOf(FLEET);
    expect(forge.orchestrator.name).toBe('forge');
    expect(forge.threads.map((thread) => thread.name)).toEqual(['w1']);
    expect(forge.threads[0]?.slot.label).toBe('w1');
  });

  it('counts agents and projects as themselves, not one as the other', () => {
    const header = homeView(FLEET, '').header;
    expect(header.liveAgents, 'the header read the project count as agents').toBe(4);
    expect(header.projects, 'the header read the agent count as projects').toBe(3);
  });

  /**
   * A failed seat is not an agent that is up: a crashed orchestrator keeps its
   * roster row until a reader is shown it, and counting it would name an
   * agent that is not running.
   */
  it('does not count a failed seat as a live agent', () => {
    const first = FLEET.agents[0];
    if (first === undefined) throw new Error('the fixture holds no agent');
    const crashed: HomeWire = {
      ...FLEET,
      agents: [{ ...first, lifecycle: 'Failed' }, ...FLEET.agents.slice(1)],
    };

    expect(homeView(crashed, '').header.liveAgents, 'a failed seat counted as up').toBe(3);
  });

  /**
   * The total is the fleet's: summed over every project the snapshot carries,
   * which is what the server's own home summed. Reading it off the rows on
   * screen instead would count a subset, and the header draws one number for
   * the whole fleet.
   */
  /**
   * The fleet's misses are named, one per shape the wire sends: a stalled
   * queue, a thread holding no row, and a shape this client is older than -
   * which reads as `unknown` rather than vanishing, because a miss nobody
   * can see is the failure this board exists to end.
   */
  it('names each fleet miss', () => {
    const wire: HomeWire = {
      ...homeWire,
      fleet: [
        {
          project: 'proj',
          live_threads: 1,
          slots: 2,
          queue: 3,
          waiting_on_user: 1,
          attention: [],
          rows: 4,
          misses: [
            { kind: 'stalled', label: 'queue is stalling' },
            { kind: 'no-row', label: 'w1 holds no row', thread: 'w1' },
            { kind: 'unknown', label: 'a miss this client does not know' },
          ],
        },
      ],
    };
    const rows = fleetRows(wire);
    expect(rows).toHaveLength(1);
    // The named spots come first, then the project's own refusal - the
    // fixture declares no model, so the row says a spawn here would be
    // refused rather than dropping what the row drew before the fleet.
    expect(rows[0]?.misses.map((miss) => miss.kind)).toEqual([
      'stalled',
      'no-row',
      'unknown',
      'unknown',
    ]);
    expect(rows[0]?.misses[3]?.label).toContain('no model declared');
    // And the raw wire's own shapes narrow to those names.
    expect(missFrom('stalled_queue')).toEqual({ kind: 'stalled', label: 'queue is stalling' });
    expect(missFrom({ unaccounted_thread: 'w1' })).toEqual({
      kind: 'no-row',
      label: 'w1 holds no row',
      thread: 'w1',
    });
    expect(missFrom(7).kind).toBe('unknown');
  });

  it('reads a fleet row a v8 server sent without a row count as none', () => {
    // A v9 client against a v8 server: the row carries no `rows`, and a
    // header that summed `undefined` would draw `NaN tasks`.
    const old = {
      ...homeWire,
      fleet: [
        {
          project: 'proj',
          live_threads: 0,
          slots: 2,
          queue: 0,
          waiting_on_user: 0,
          misses: [],
        },
      ],
    } as unknown as HomeWire;
    const parsed = homeFrom(old);
    expect(parsed.fleet[0]?.rows, 'a missing count read as a number').toBe(0);
    expect(homeView(parsed, '').header.tasks, 'the header summed a missing count').toBe(0);
  });

  it('totals the tasks across every project, not the ones a row happens to show', () => {
    const wire: HomeWire = {
      ...homeWire,
      projects: [
        project('Busytools', 'forge'),
        project('Busytools', 'notes'),
        project('Personal', 'dotfiles'),
      ],
      // The count now rides the fleet's own row rather than each project's
      // board (#2517), so the header reads it off the glance.
      fleet: [fleetRow('forge', 0, 2), fleetRow('notes', 0, 1), fleetRow('dotfiles', 0)],
      agents: [],
    };

    expect(homeView(wire, '').header.tasks, "the total is not the fleet's").toBe(3);
  });

  /**
   * **A refused fleet totals nothing, and says why - but keeps its rows.**
   * The header's task count sums the fleet's rows, and the server sends them
   * with the refusal; a sum over them would draw `0 tasks` over a live
   * queue, so the total is unknown, never zero, while the rows still carry
   * the seat facts and doors the page navigates by.
   */
  it('reads a refused fleet as an unknown total, keeping its rows', () => {
    const refused: HomeWire = {
      ...homeWire,
      fleet_refused: 'the board could not be read at boot: its durable table is unavailable',
    };
    const view = homeView(refused, '');
    expect(view.fleetRefused, "the server's words reach the page").toBe(
      'the board could not be read at boot: its durable table is unavailable',
    );
    expect(view.header.tasks, 'a refused fleet totalled zero').toBeNull();
    expect(view.fleet.length, 'the refused fleet dropped its rows').toBe(homeWire.fleet.length);
    expect(homeView(homeWire, '').fleetRefused, 'a read fleet drew a refusal').toBeNull();
  });

  /**
   * A row's `where` is its OWN tree, a thread's included.
   *
   * `ProjectWire.work` is one read built from the orchestrator's seat, so
   * drawing it on a thread's row puts the project's branch under the thread's
   * name - and `main` there reads as the thread's branch rather than as something
   * missing, which is why this page blanked those rows instead. The seat's
   * own read crosses on the row now, so every started row draws its own and
   * the blank is left to the seats that really have no tree.
   */
  it("draws each row's own tree, a thread's included", () => {
    const wire: HomeWire = {
      ...homeWire,
      projects: [
        project('Busytools', 'forge', {
          work: { branch: 'main', changed: 3, gate: 'in_repo' },
        }),
      ],
      agents: [
        agent('Busytools', 'forge', 'orchestrator', 'Running', {
          branch: 'main',
          changed: 3,
          gate: 'in_repo',
        }),
        agent('Busytools', 'forge', 'w1', 'Idle', {
          branch: 'worktree-em-dash-sweep',
          changed: 1,
          gate: 'in_repo',
        }),
        // A seat forge holds no directory for, which is a despawned thread's
        // row rather than a missing read.
        agent('Busytools', 'forge', 'w2', 'Idle'),
      ],
    };

    const entry = rowsOf(wire);
    expect(entry.orchestrator.place, "the orchestrator's own tree is the read").toEqual({
      branch: 'main',
      files: '3 files',
    });
    expect(first(entry.threads, 'thread').place, "a thread drew its project's tree").toEqual({
      branch: 'worktree-em-dash-sweep',
      files: '1 file',
    });
    expect(entry.threads[1]?.place, 'a seat with no tree borrowed one').toEqual({
      branch: null,
      files: null,
    });
    expect(entry.threads[1]?.gate, 'and says nothing about a tree it does not have').toBeNull();

    // A project nobody has started has no seat to read, so its row keeps the
    // project's own read: the cell is filled for a project that has never run.
    const dormant = rowsOf({ ...wire, agents: [] });
    expect(
      dormant.orchestrator.place,
      "a dormant project's row lost the project's own read",
    ).toEqual({
      branch: 'main',
      files: '3 files',
    });
  });
});

describe('the fleet, grouped as the rail groups it', () => {
  /**
   * A project ranks by its strongest seat, not by its orchestrator: the
   * orchestrator may sit idle while a thread holds a permission ask, and a page that read the orchestrator
   * alone would leave that project out of the section that needs a person.
   */
  it('answers a thread ask before its orchestrator run', () => {
    const asked = {
      ...FLEET,
      agents: FLEET.agents.map((row) =>
        row.slot.project === 'forge' && row.slot.label === 'w1'
          ? { ...row, pending: 'permission' as const }
          : row,
      ),
    };
    const groups = fleetGroups(fleetRows(asked));
    expect(groups.map((group) => group.heading)).toEqual(['needs you', 'working', 'asleep']);
    expect(
      groups[0]?.rows.map((row) => row.name),
      'the ask moves the project',
    ).toEqual(['forge']);
    expect(groups[0]?.count, 'and the heading counts what it holds').toBe(1);
    // The project MOVED: a filter per heading over overlapping predicates
    // would leave it in working as well, and the fleet would draw it twice.
    expect(
      groups[1]?.rows.map((row) => row.name),
      'and it leaves working',
    ).toEqual(['dotfiles']);
    expect(
      groups[2]?.rows.map((row) => row.name),
      'while the sleeping project stays asleep',
    ).toEqual(['notes']);
  });

  /**
   * A project with no live seat is asleep, not working: the fleet sends its
   * rows from the projects list, and a seatless project has no seat to rank.
   * The rule a flat list got wrong is the one that sends it to `working`.
   */
  it('puts a project with no live seat under asleep', () => {
    const groups = fleetGroups(fleetRows({ ...FLEET, agents: [] }));
    expect(groups, 'no section without rows').toHaveLength(1);
    expect(groups[0]?.heading).toBe('asleep');
    expect(groups[0]?.rows.map((row) => row.name)).toEqual(['forge', 'notes', 'dotfiles']);
    expect(groups[0]?.mark, 'the fold wears a dot class, not a row class').toBe('off');
  });

  it('drops a group the fleet has nothing for', () => {
    expect(fleetGroups(fleetRows({ ...FLEET, fleet: [], projects: [], agents: [] }))).toEqual([]);
  });
});

describe('a row over the fleet', () => {
  it('names the orchestrator row for the project', () => {
    const view = homeView(homeWire, '127.0.0.1:8790');
    expect(view.fleet).toHaveLength(1);
    // The orchestrator's label is its identity, not what the row is called here.
    expect(orchestratorOf(homeWire).name).toBe('proj');
    expect(orchestratorOf(homeWire).slot.label).toBe('orchestrator');
  });

  it('reads the fixture the server pinned, with only the ask promoted', () => {
    const view = homeView(homeWire, 'ws://127.0.0.1:8790/socket');
    const orchestrator = rowsOf(homeWire).orchestrator;
    // The fixture's orchestrator holds a permission prompt beside an Idle lifecycle -
    // a pairing this fixture was hand-made with - and the ask is what the row
    // reads (#1885).
    expect(orchestrator?.state).toEqual({ kind: 'lifecycle', lifecycle: 'Attention' });
    expect(orchestrator?.pending).toBe('permission');
    expect(view.header).toEqual({
      liveAgents: 1,
      tasks: 0,
      projects: 1,
      installed: '1.0.0',
      update: '1.1.0',
      // The forge build serving the socket, which the header draws rather
      // than this app's own version.
      version: '<forge-version-short>',
    });
  });

  it('draws the band with the address a reader recognises, not the socket URL', () => {
    const view = homeView(homeWire, 'ws://127.0.0.1:8790/socket');
    // **The server card is a way in** (the maintainer, 2026-10-12): it names the forge
    // this client is on, and the whole card opens the connect screen - the
    // pattern the dictation and extensions cards share.
    const server = view.band.find((card) => card.title === 'server');
    expect(server?.value).toBe('127.0.0.1:8790');
    expect(server?.detail).toBe('connect elsewhere');
    expect(server?.href, 'the whole card is the door').toBe('/connect');
    expect(view.band.map((card) => card.title)).toEqual([
      'gateway',
      'server',
      'dictation',
      'accounts',
    ]);
  });

  it('draws a project nothing has ever run in as never-started rather than asleep', () => {
    const withCatalogActivity = (last_activity: WireTime | null): HomeWire => ({
      ...homeWire,
      agents: [],
      projects: [{ ...PROJECT, project: { ...PROJECT.project, last_activity } }],
    });

    const orchestrator = orchestratorOf(withCatalogActivity(null));
    expect(orchestrator.state).toEqual({ kind: 'never-started' });
    expect(whenOf(orchestrator)).toBe('never');

    // The same project with a session behind it is asleep instead: a forge
    // restart leaves every project in that case, so reading the lifecycle
    // alone would call the whole fleet new.
    const stamp = { secs_since_epoch: 2_500, nanos_since_epoch: 0 };
    const asleep = orchestratorOf(withCatalogActivity(stamp));
    expect(asleep.state).toEqual({ kind: 'lifecycle', lifecycle: 'Sleeping' });
    expect(asleep.lastActivity).toEqual(stamp);
    expect(whenOf(asleep)).toEqual(stamp);
  });

  it('promotes a backgrounded task to running, and leaves idle alone without one', () => {
    // The fixture's orchestrator holds a permission prompt, which outranks this
    // promotion: this case is about the backgrounded task alone.
    const wire = (has_background_work: boolean): HomeWire => ({
      ...homeWire,
      agents: [{ ...AGENT, pending: null, has_background_work }],
    });
    expect(rowsOf(wire(true)).orchestrator.state).toEqual({
      kind: 'lifecycle',
      lifecycle: 'Running',
    });
    expect(rowsOf(wire(false)).orchestrator.state).toEqual({
      kind: 'lifecycle',
      lifecycle: 'Idle',
    });
  });

  it('draws an empty fleet as the empty state rather than a broken page', () => {
    expect(fleetRows({ ...homeWire, projects: [], agents: [], fleet: [] })).toEqual([]);
  });

  it('names the two refusals, and neither when a spawn would run', () => {
    expect(refusal(false, true)).toBe('no model declared - add `model` to this project');
    expect(refusal(true, false)).toBe('no usable accounts');
    expect(refusal(true, true)).toBeNull();
  });
});

describe('the cells the reshape made drawable', () => {
  /** One project of the fixture fleet, with its row's reads varied. */
  const withRow = (over: Partial<ProjectWire>): HomeWire => ({
    ...homeWire,
    projects: [{ ...PROJECT, ...over }],
  });

  /**
   * The fixture's one agent, with ITS row's reads varied. The tree a row
   * draws is the seat's own, so it is varied here rather than on the project
   * above it.
   */
  const withAgentRow = (over: Partial<AgentRow>): HomeWire => ({
    ...homeWire,
    agents: [{ ...AGENT, ...over }],
  });

  /**
   * A count of zero is not a fact about the tree, so it draws nothing. A
   * `changed` of 0 rendered as `0 files` would say a project has moved
   * nothing, which is what the cell already means when it is empty.
   */
  it('draws the branch and the count, and nothing for a count of zero', () => {
    const place = (changed: number | null) =>
      orchestratorOf(withAgentRow({ work: { branch: 'main', changed, gate: 'in_repo' } })).place;
    expect(place(3)).toEqual({ branch: 'main', files: '3 files' });
    expect(place(1)).toEqual({ branch: 'main', files: '1 file' });
    expect(place(0)).toEqual({ branch: 'main', files: null });
    expect(place(null)).toEqual({ branch: 'main', files: null });
  });

  /**
   * The task a row shows is the one furthest from done, not the first the
   * store returned: a label reused by a new thread can hold the last
   * occupant's finished task, and the row would show it under a state column
   * saying running.
   */
  it('shows the task furthest from done, not the first held', () => {
    const wire = withRow({});
    const project = first(wire.projects, 'project');
    const board = {
      projects: [
        {
          project: project.project,
          rows: [task('completed', 'shipped'), task('in_progress', 'now')].map(boardRow),
          rows_total: 2,
          crons: [],
          connectors: { gotify: [], slack: [] },
        },
      ],
    };
    const held = projectRows(wire, project, board).orchestrator;
    expect(held.task?.subject).toBe('now');
    expect(held.task?.chip).toBe('in progress');
  });

  /**
   * The unseen mark is the one thing telling you a seat you are not looking
   * at has finished something, and nothing in the records reconstructs it.
   * A row reading the lifecycle alone would draw every settled seat as idle.
   */
  it('draws a seat whose turn finished unwatched as unseen', () => {
    const slot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
    const idle = { ...PROJECT, project: { ...PROJECT.project } };
    // No ask on this seat: the case is the unwatched turn alone, and a
    // pending prompt outranks the diamond (#1885).
    const marked: HomeWire = {
      ...homeWire,
      projects: [idle],
      agents: [{ ...AGENT, pending: null }],
      unseen: [slot],
    };

    expect(orchestratorOf(marked).state).toEqual({ kind: 'unseen' });
    // The same seat with nothing unseen is idle, so the mark is the list
    // rather than the lifecycle.
    expect(orchestratorOf({ ...marked, unseen: [] }).state).toEqual({
      kind: 'lifecycle',
      lifecycle: 'Idle',
    });
  });

  /**
   * A failed turn is the row saying "look at this", and the view this client
   * replaced drew it over both the spinner and the unseen diamond. A row
   * reading the lifecycle alone would draw the seat as idle and say nothing.
   */
  it('marks a seat whose newest turn failed, over every other promotion', () => {
    const at = { secs_since_epoch: 1_800_000_000, nanos_since_epoch: 0 };
    const failed = orchestratorOf(withAgentRow({ failed_turn: at }));

    expect(failed.state).toEqual({ kind: 'failed-turn' });
    expect(failed.failedTurn).toEqual(at);
    expect(markOf(failed.state)).toEqual({ class: 'failed', dot: 'bad' });

    // Over the spinner a backgrounded task promotes and over the diamond a
    // completion promotes: the failure is the thing to act on.
    const slot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
    const busy: HomeWire = {
      ...homeWire,
      agents: [{ ...AGENT, failed_turn: at, has_background_work: true }],
      unseen: [slot],
    };
    expect(orchestratorOf(busy).state).toEqual({ kind: 'failed-turn' });
  });

  /**
   * **A seat a session ended on.** The mark is the death's until the seat is
   * opened, and the lifecycle beside it still reads the truth about now: a
   * seat the recovery brought back is drawn with the failure mark and a
   * live lifecycle at once, so what the fleet counts and where a close
   * walks do not inherit a death that is already over.
   */
  it('marks a seat a session ended on, over a live lifecycle', () => {
    const wire = withAgentRow({
      lifecycle: 'Running',
      died: true,
      reason: 'the claude subprocess closed its output stream',
    });
    const recovered = orchestratorOf(wire);

    expect(wire.agents[0]?.lifecycle, 'the lifecycle is the truth about now').toBe('Running');
    expect(recovered.state, 'the death is the row state until the seat is shown').toEqual({
      kind: 'died',
    });
    expect(markOf(recovered.state)).toEqual({ class: 'failed', dot: 'bad' });
    expect(recovered.reason, 'and the reason the seat died with rides it').toBe(
      'the claude subprocess closed its output stream',
    );
  });

  /**
   * A project whose tree is not there says so rather than showing a blank
   * `where` cell that reads as "no branch".
   */
  it('says why a row has no branch to show', () => {
    const row = orchestratorOf(
      withAgentRow({ work: { branch: null, changed: null, gate: 'gone' } }),
    );
    expect(gateLine('gone')).toBe('its working directory is not there');
    // The gate line is what the row's `what` cell falls back to, so a row
    // with no pending, no task and no refusal still says something.
    expect(row.task).toBeNull();
    expect(gateLine('in_repo'), 'a repository is the row that explains nothing').toBeNull();
  });
});

describe('the update notice', () => {
  /**
   * Both sides have to resolve and the published one has to be strictly
   * newer. A probe that resolved only one side cannot say whether an update
   * is available, and a token that will not parse is not a version.
   */
  it('names the published version only when it is strictly newer', () => {
    expect(availableVersion('2.1.280', '2.1.290')).toBe('2.1.290');
    expect(availableVersion('2.0.99', '2.1.0')).toBe('2.1.0');
    expect(availableVersion('2.1.280', '2.1.280')).toBeNull();
    expect(availableVersion('2.1.290', '2.1.280')).toBeNull();
    expect(availableVersion(null, '2.1.290')).toBeNull();
    expect(availableVersion('2.1.280', null)).toBeNull();
    expect(availableVersion('2.1.280', 'latest')).toBeNull();
    expect(availableVersion('2.1.280', '2.x.0')).toBeNull();
  });

  it('compares numbers rather than the strings', () => {
    expect(availableVersion('2.1.9', '2.1.10')).toBe('2.1.10');
  });

  /**
   * A prerelease or build suffix comes off the patch component and not the
   * rest of it: reading the token whole would make npm's own `2.1.290-pre.1`
   * unparseable, so a prerelease would never draw a notice at all.
   */
  it('reads past a prerelease or build suffix on the patch', () => {
    expect(availableVersion('2.1.280', '2.1.290-pre.1')).toBe('2.1.290-pre.1');
    expect(availableVersion('2.1.280', '2.1.290+build.7')).toBe('2.1.290+build.7');
    // Two names for one triple are not an update, which is the port's own
    // rule: the suffix comes off before the comparison, so a prerelease of
    // the version already installed draws nothing.
    expect(availableVersion('2.1.290-pre.1', '2.1.290')).toBeNull();
  });

  it('carries the answer on the header', () => {
    const header = (installed: string, latest: string) =>
      homeView({ ...homeWire, cli_version: { installed, latest } }, '').header;
    expect(header('2.1.280', '2.1.290').update).toBe('2.1.290');
    expect(header('2.1.280', '2.1.280').update).toBeNull();
  });
});

describe('the dictation card', () => {
  /**
   * Two of the seven states cross as objects rather than strings, so a
   * first-run download would otherwise render `pending, [object Object]` on
   * the front page.
   */
  it('words every model state the way the server words it', () => {
    expect(modelState('pending')).toBe('waiting');
    expect(modelState({ downloading: { downloaded: 1, total: 2, resumed_from: null } })).toBe(
      'fetching',
    );
    expect(modelState('verifying')).toBe('verifying');
    expect(modelState('fetched')).toBe('fetched');
    expect(modelState('loading')).toBe('loading');
    expect(modelState('ready')).toBe('loaded');
    expect(modelState({ failed: { other: { message: 'x' } } })).toBe('failed');
  });

  /**
   * A hash mismatch names the file whose bytes are wrong, and a preflight
   * the user stopped says so rather than sending them after a network
   * problem that does not exist.
   */
  it('names the file a mismatch is about, and reads a stop as a stop', () => {
    const mismatch = {
      hash_mismatch: { path: '/models/s1-mini-f16.gguf', expected: 'a', actual: 'b', size: 1 },
    };
    expect(failureKind(mismatch)).toBe('hash mismatch');
    expect(failureFile(mismatch)).toBe('s1-mini-f16.gguf');

    const cancelled = { cancelled: { kept: 1, total: 2 } };
    expect(failureKind(cancelled)).toBe('failed');
    expect(failureFile(cancelled)).toBe('stopped');

    expect(failureFile({ other: { message: 'the disk is full' } })).toBe('the disk is full');
  });

  it('draws the card from the words rather than the wire tokens', () => {
    const band = (dictate: HomeWire['dictate']) => homeView({ ...homeWire, dictate }, '').band;
    const card = (dictate: HomeWire['dictate']) =>
      band(dictate).find((entry) => entry.title === 'dictation');

    // The committed fixture: two models, both pending.
    expect(card(homeWire.dictate)?.detail).toBe('waiting, waiting');
    expect(card(homeWire.dictate)?.value).toBe('0 of 2 loaded');

    const ready = {
      snapshot: {
        models: [
          { role: 'transcribing', file: 'a.gguf', state: 'ready' as const },
          { role: 'normalization', file: 'b.gguf', state: 'ready' as const },
        ],
        failure: null,
      },
      enabled: true,
    };
    expect(card(ready)?.tone).toBe('ready');
    expect(card(ready)?.detail).toBe('loaded, loaded');

    const stopped = {
      snapshot: {
        models: [{ role: 'transcribing', file: 'a.gguf', state: 'pending' as const }],
        failure: { cancelled: { kept: 1, total: 2 } },
      },
      enabled: true,
    };
    expect(card(stopped)?.tone).toBe('bad');
    expect(card(stopped)?.detail).toBe('stopped');
  });
});

describe('the band', () => {
  /**
   * Every decision on the strip: a bind error is bad and names the port it
   * failed on, a listener still coming up is a warning, an account that
   * bailed is bad, and the accounts card counts ready separately from
   * bailed. A stub replacing any of these three cards wholesale is green
   * without this.
   */
  const card = (wire: HomeWire, title: string) =>
    homeView(wire, '127.0.0.1:8790').band.find((entry) => entry.title === title);

  it('reads the gateway listener', () => {
    const gateway = (gateway: HomeWire['accounts']['gateway']) =>
      card({ ...homeWire, accounts: { ...homeWire.accounts, gateway } }, 'gateway');
    expect(gateway({ ready: true, port: 8787, bind_error: null })).toEqual({
      title: 'gateway',
      tone: 'ready',
      value: 'bound :8787',
      detail: 'inference listener',
      href: null,
    });
    expect(gateway({ ready: false, port: 8787, bind_error: null })?.tone).toBe('warn');
    expect(gateway({ ready: true, port: 9, bind_error: 'address in use' })).toEqual({
      title: 'gateway',
      tone: 'bad',
      value: 'failed :9',
      detail: 'address in use',
      href: null,
    });
  });

  it('reads the account pool', () => {
    const accounts = (loading: HomeWire['accounts']['loading'], all_loaded: boolean) =>
      card({ ...homeWire, accounts: { ...homeWire.accounts, loading, all_loaded } }, 'accounts');
    const row = (state: HomeWire['accounts']['loading'][number]['state']) => ({
      display_name: 'Acct',
      state,
      auth: 'token',
      at_cap: false,
      cooling: false,
    });

    expect(accounts([row('ready'), row('ready')], true)).toEqual({
      title: 'accounts',
      tone: 'ready',
      value: '2 ready',
      detail: 'probed',
      href: null,
    });
    expect(accounts([row('loading')], false)?.tone, 'still probing').toBe('warn');
    expect(accounts([row('ready'), row('bailed')], true)).toEqual({
      title: 'accounts',
      tone: 'bad',
      value: '1 ready \u{b7} 1 bailed',
      detail: 'probed',
      href: null,
    });
  });

  /**
   * The band is where a reader looks for each page: dictation opens the
   * models page, and the server card opens the connect screen - its own
   * pattern, and the way to point the client at another forge.
   */
  it('opens the models page and the connect screen from their own cards', () => {
    const cards = homeView(homeWire, '').band;

    expect(cards.map((entry) => entry.title)).toEqual([
      'gateway',
      'server',
      'dictation',
      'accounts',
    ]);
    expect(cards.map((entry) => entry.href)).toEqual([null, '/connect', '/models', null]);
  });

  it('reads dictation as off when the config turned it off', () => {
    expect(
      card(
        {
          ...homeWire,
          dictate: {
            snapshot: { models: [], failure: null },
            enabled: false,
          },
        },
        'dictation',
      ),
    ).toEqual({
      title: 'dictation',
      tone: 'off',
      value: 'off',
      detail: 'enabled = false',
      // The door stays: /models draws the off state and names the key that
      // would switch it on, which is where a reader who is looking for
      // dictation ends up.
      href: '/models',
    });
  });
});

describe('what a row says', () => {
  it('reads a task status as a chip', () => {
    expect(chipFor('in_progress')).toBe('in progress');
    expect(chipFor('completed')).toBe('done');
    expect(chipFor('pending')).toBe('pending');
    // The status a wait is spelled with now, which the fallback words for the
    // strip: the vocabulary moved to `waiting` when it left `blocked` behind.
    expect(chipFor('waiting')).toBe('waiting');
  });

  /**
   * Every one of `homeFrom`'s narrow arms, because each is a value this
   * client is older than turned into a known one where it enters.
   *
   * The lifecycle arm keeps `markOf`'s switch exhaustive. The model-state
   * arm is the one that would otherwise reach a renderer that reads a
   * property off it: an unknown string there is not a card drawn wrongly,
   * it is a page that does not draw.
   */
  /**
   * **Every ask kind survives narrowing.** `homeFrom` narrows an unknown
   * `pending` to `permission`, so a kind missing from `PENDING` would draw
   * the wrong words rather than fail. The table is every kind the server can
   * send; `homeFrom` must hand each back unchanged.
   */
  it('narrows every ask kind the server can send', () => {
    const kinds: PendingKind[] = [
      'question',
      'permission',
      'slack_draft',
      'browser_hand_off',
      'terminal_hand_off',
      'document_hand_off',
      'settings_write',
      'vault',
    ];
    const wire = homeFrom({
      ...FLEET,
      agents: kinds.map((pending, index) => ({
        ...agent('Busytools', 'forge', `w${index}`, 'Attention'),
        pending,
      })),
    });
    expect(wire.agents.map((row) => row.pending)).toEqual(kinds);
  });

  /**
   * A restarting thread is work in flight: the project groups under working
   * rather than needs-you, and its row says which attempt is coming. Catches
   * a row that drops the seat into needs-you, or one that leaves the reader
   * with no word for what is happening.
   */
  it('draws a restarting seat under working with its attempt', () => {
    const restarting = {
      ...agent('Busytools', 'forge', 'w1', 'Restarting'),
      heal_attempt: 1,
      heal_attempts: 3,
    };
    const wire = homeFrom({
      ...FLEET,
      agents: [agent('Busytools', 'forge', 'orchestrator', 'Idle'), restarting],
    });
    const rows = fleetRows(wire);
    const forge = rows.find((row) => row.name === 'forge');
    expect(forge?.restart).toBe('w1 restarting (1 of 3)');

    const groups = fleetGroups(rows);
    expect(
      groups.find((group) => group.heading === 'working')?.rows.map((row) => row.name),
      'a seat between attempts is work in flight',
    ).toContain('forge');
    expect(
      groups.find((group) => group.heading === 'needs you')?.rows.map((row) => row.name) ?? [],
      "nothing is a person's to act on while it comes back",
    ).not.toContain('forge');
  });

  /**
   * **A heal in progress outranks the death it is healing.** Every heal
   * starts from a death the reader has not been shown, so the row carries
   * `died` while it restarts; the mark must be the dashed working one and
   * the row must group under working, not draw a failed seat in needs-you.
   */
  it('draws a restarting row over the standing death it is healing', () => {
    const restarting = {
      ...agent('Busytools', 'forge', 'w1', 'Restarting'),
      died: true,
      heal_attempt: 2,
      heal_attempts: 3,
    };
    const wire = homeFrom({
      ...FLEET,
      agents: [agent('Busytools', 'forge', 'orchestrator', 'Idle'), restarting],
    });
    const rows = fleetRows(wire);
    const forge = rows.find((row) => row.name === 'forge');
    expect(forge?.state, 'the heal outranks the death').toEqual({
      kind: 'lifecycle',
      lifecycle: 'Restarting',
    });
    expect(markOf(forge?.state ?? { kind: 'never-started' })).toEqual({
      class: 'restarting',
      dot: 'restarting',
    });
    expect(forge?.restart, 'and the row still names the attempt').toBe('w1 restarting (2 of 3)');
    expect(
      fleetGroups(rows)
        .find((group) => group.heading === 'working')
        ?.rows.map((row) => row.name),
      "a seat coming back is work, not a person's to act on",
    ).toContain('forge');
  });

  it('narrows a lifecycle it does not know as the snapshot is read', () => {
    const unknown = { ...FLEET, agents: [{ ...FLEET_AGENT, lifecycle: 'Resting' as never }] };
    const orchestrator = rowsOf(homeFrom(unknown)).orchestrator;
    expect(orchestrator?.state).toEqual({ kind: 'lifecycle', lifecycle: 'Idle' });
  });

  /**
   * **The fleet's refusal narrows where it enters.** The page draws the
   * server's words, so a string survives unchanged; an empty string is no
   * refusal, and a shape this client cannot read reads as a fleet that was
   * read rather than as a blank the page cannot word.
   */
  it("narrows the fleet's refusal as the snapshot is read", () => {
    const words = 'the board could not be read at boot: its durable table is unavailable';
    expect(homeFrom({ ...FLEET, fleet_refused: words }).fleet_refused).toBe(words);
    expect(homeFrom({ ...FLEET, fleet_refused: '' }).fleet_refused).toBeNull();
    expect(
      homeFrom({ ...FLEET, fleet_refused: 7 } as unknown as HomeWire).fleet_refused,
      'a non-string refusal reached the page',
    ).toBeNull();
  });

  /**
   * The restarting state and its attempt survive the read: a client that
   * dropped them would draw a seat between attempts as a calm idle row.
   */
  it('narrows a restarting seat with its attempt', () => {
    const restarting = {
      ...FLEET_AGENT,
      lifecycle: 'Restarting' as const,
      heal_attempt: 1,
      heal_attempts: 3,
    };
    const row = homeFrom({ ...FLEET, agents: [restarting] }).agents[0];
    expect(row?.lifecycle).toBe('Restarting');
    expect(row?.heal_attempt).toBe(1);
    expect(row?.heal_attempts).toBe(3);
  });

  /**
   * A server older than the fields states neither, and they read as no
   * attempt rather than as a definite one the row would count.
   */
  it('reads absent heal fields as no attempt', () => {
    const old = { ...FLEET, agents: [{ ...FLEET_AGENT, heal_attempt: undefined }] };
    const row = homeFrom(old as unknown as HomeWire).agents[0];
    expect(row?.heal_attempt).toBe(null);
    expect(row?.heal_attempts).toBe(null);
  });

  /**
   * **A snapshot missing one of its collections must not throw.** The store
   * is already marked `ready` and its bound cleared before the page narrows
   * it, so a throw here leaves the page at "Reading the fleet..." with
   * nothing left to retry it (#2540). The guarded read draws the empty
   * collection instead.
   */
  it('reads a home snapshot missing its collections as empty rather than throwing', () => {
    const partial = {
      ...homeWire,
      agents: undefined,
      projects: undefined,
      fleet: undefined,
      unseen: undefined,
      accounts: undefined,
      dictate: undefined,
    } as unknown as HomeWire;
    expect(() => homeFrom(partial)).not.toThrow();
    const parsed = homeFrom(partial);
    expect(parsed.agents).toEqual([]);
    expect(parsed.projects).toEqual([]);
    expect(parsed.fleet).toEqual([]);
    expect(parsed.unseen).toEqual([]);
    expect(parsed.accounts.loading).toEqual([]);
    expect(parsed.dictate.snapshot.models).toEqual([]);
    // A missing `accounts` used to leave no `gateway`, and the band read
    // `gateway.bind_error`: the throw moved from the read to the render.
    expect(() => homeView(parsed, '')).not.toThrow();
    expect(homeView(parsed, '').band.find((entry) => entry.title === 'accounts')?.value).toBe(
      'none',
    );
  });

  /**
   * A server older than the field states no count, and the whole trail is
   * what it sent: the list's own length is the total then, which is what a
   * drawer reads as nothing withheld.
   */
  it('reads a row with no stated count as carrying its whole trail', () => {
    const base = boardWire.projects[0];
    if (base === undefined) throw new Error('the fixture holds no project');
    const raw = {
      ...boardWire,
      projects: [
        {
          ...base,
          rows: [
            {
              history: [
                {
                  to: 'pending',
                  at: { secs_since_epoch: 5, nanos_since_epoch: 0 },
                  by: 'system',
                },
              ],
            },
          ],
        },
      ],
    } as unknown as BoardWire;
    const parsed = boardFrom(raw);
    if (parsed === null) throw new Error('the board record did not parse');
    const row = parsed.projects[0]?.rows[0];
    expect(row?.history_total, 'no stated count reads as the trail it sent').toBe(1);
  });

  it("narrows a seat's tree gate it does not know", () => {
    const unknown: HomeWire = {
      ...homeWire,
      agents: [{ ...AGENT, work: { branch: 'main', changed: 1, gate: 'unreadable' as never } }],
    };
    // The FIELD, not a rendering of it: `gateLine` switches over the four this
    // client knows, and a fifth would fall out of the switch rather than draw
    // a wrong line - which is a row whose `what` cell is silently empty.
    expect(
      homeFrom(unknown).agents[0]?.work?.gate,
      'a gate this client is older than reached the row',
    ).toBe('in_repo');
  });

  /**
   * The engine a row states is narrowed where it enters: the two words this
   * client knows survive, and a word it is older than reads as no engine,
   * which draws no chip rather than a guessed one.
   */
  it('narrows an engine it does not know as no engine', () => {
    const unknown = { ...FLEET, agents: [{ ...FLEET_AGENT, engine: 'hand' as never }] };
    expect(
      homeFrom(unknown).agents[0]?.engine,
      'an engine this client is older than reached the row',
    ).toBe(null);
    const cli = { ...FLEET, agents: [{ ...FLEET_AGENT, engine: 'cli' as const }] };
    expect(homeFrom(cli).agents[0]?.engine).toBe('cli');
    const forge = { ...FLEET, agents: [{ ...FLEET_AGENT, engine: 'forge' as const }] };
    expect(homeFrom(forge).agents[0]?.engine).toBe('forge');
    // The old spelling is not an engine this client knows any more, so an
    // older server's CLI row draws no chip rather than a wrong one.
    const old = { ...FLEET, agents: [{ ...FLEET_AGENT, engine: 'default' as never }] };
    expect(homeFrom(old).agents[0]?.engine).toBe(null);
  });

  it('narrows a pending kind it does not know', () => {
    const unknown = { ...FLEET, agents: [{ ...FLEET_AGENT, pending: 'elicit' as never }] };
    expect(rowsOf(homeFrom(unknown)).orchestrator.pending).toBe('permission');
  });

  /// **An absent ask identity reads as zero**, not as a crash or as an ask a
  /// client could not have announced: a server older than the field still
  /// draws, and its first ask is announced by its number once one exists.
  it('reads an absent pending_seq as zero', () => {
    const older = {
      ...FLEET,
      agents: [{ ...FLEET_AGENT, pending: 'permission', pending_seq: undefined }],
    };
    expect(
      homeFrom(older as unknown as HomeWire).agents[0]?.pending_seq,
      'a missing identity is zero rather than undefined reaching the marks',
    ).toBe(0);
  });

  /// **An absent run reads as no scope at all**, so a server older than the
  /// field still has its asks seeded by the first read rather than compared
  /// against a mark from a run it never named.
  it('reads an absent boot_id as no scope', () => {
    const older = { ...FLEET, boot_id: undefined };
    expect(homeFrom(older as unknown as HomeWire).boot_id).toBe('');
  });

  /**
   * The held service status is narrowed where it enters, like every arm
   * here: a severity this client is older than is the warning every
   * producer defaults to, and a report with no words is no report - the
   * banner must not draw a line saying nothing.
   */
  it('narrows the service status a read carries', () => {
    const odd = { ...homeWire, service_status: { severity: 'catastrophe', message: 'oy' } };
    expect(homeFrom(odd as unknown as HomeWire).service_status).toEqual({
      severity: 'warning',
      message: 'oy',
    });
    const bad = { ...homeWire, service_status: { severity: 'error', message: 'the API is down' } };
    expect(homeFrom(bad as unknown as HomeWire).service_status).toEqual({
      severity: 'error',
      message: 'the API is down',
    });
    const empty = { ...homeWire, service_status: { severity: 'warning', message: '' } };
    expect(
      homeFrom(empty as unknown as HomeWire).service_status,
      'nothing wordable is nothing to draw',
    ).toBeNull();
  });

  /**
   * **The links reader is total.** A payload carrying `links` as anything but
   * an array of objects - `{}`, a string, `[null]` - is a shape this client
   * has no type for, and throwing inside the read is the one outcome the step
   * back exists to prevent: the whole page draws nothing. Nothing shipped
   * sends one; the point is that nothing draws nothing either.
   */
  it('reads a row whose links are not an array of objects', () => {
    const first = boardWire.projects[0];
    if (first === undefined) throw new Error('the fixture holds no project');
    const base = {
      id: 'odd',
      project_name: 'proj',
      subject: 'a row with odd links',
      active_form: null,
      detail: null,
      status: 'pending',
      owner: null,
      parent: null,
      estimate: null,
      created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
      updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
    };

    for (const links of [{}, 'x', [null], [42]]) {
      const odd = {
        ...boardWire,
        projects: [{ ...first, rows: [{ task: { ...base, links }, worked_secs: 0 }] }],
      } as unknown as BoardWire;
      const parsed = boardFrom(odd);
      if (parsed === null) throw new Error('the board record did not parse');
      expect(
        parsed.projects[0]?.rows[0]?.task.links,
        `a row with links = ${JSON.stringify(links)} read as something else`,
      ).toEqual([]);
    }
  });

  it('reads raised_at off a waiting block and reads a malformed one as null', () => {
    const base = boardWire.projects[0];
    if (base === undefined) throw new Error('the fixture holds no project');
    const raised = { secs_since_epoch: 7, nanos_since_epoch: 0 };
    const waiting = (raisedAt: unknown) => ({
      task: {
        id: 't-wait',
        project_name: 'proj',
        subject: 'a raised wait',
        status: 'waiting',
        links: [],
        created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
        updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
        waiting_on: {
          kind: 'user',
          detail: 'sign this off',
          on: [],
          verification: false,
          raised_at: raisedAt,
        },
      },
      worked_secs: 0,
    });
    const parsed = boardFrom({
      ...boardWire,
      projects: [{ ...base, rows: [waiting(raised), waiting('soon')] }],
    } as unknown as BoardWire);
    if (parsed === null) throw new Error('the board record did not parse');
    expect(
      parsed.projects[0]?.rows[0]?.task.waiting_on?.raised_at,
      'a raised stamp survives the read',
    ).toEqual(raised);
    expect(
      parsed.projects[0]?.rows[1]?.task.waiting_on?.raised_at,
      'a malformed stamp reads as null',
    ).toBeNull();
  });

  it('reads a project a server sends no rows for as an empty board', () => {
    const first = boardWire.projects[0];
    if (first === undefined) throw new Error('the fixture holds no project');
    const neither = {
      ...boardWire,
      projects: [{ ...first, rows: undefined, tasks: undefined }],
    } as unknown as BoardWire;
    const parsed = boardFrom(neither);
    if (parsed === null) throw new Error('the board record did not parse');
    expect(parsed.projects[0]?.rows).toEqual([]);
  });

  it('narrows an account state it does not know', () => {
    const unknown: HomeWire = {
      ...homeWire,
      accounts: { ...homeWire.accounts, loading: [{ ...LOADING, state: 'renewing' as never }] },
    };
    // The FIELD, not a rendering of it. `band()` tells `ready` from `bailed`
    // and nothing else, so an unknown state draws the identical card to the
    // narrowed one and a card assertion cannot see this arm at all.
    expect(homeFrom(unknown).accounts.loading[0]?.state).toBe('loading');
  });

  it('narrows a dictation state it does not know rather than crashing on it', () => {
    const unknown: HomeWire = {
      ...homeWire,
      dictate: {
        ...homeWire.dictate,
        snapshot: {
          models: [
            // The state is deliberately outside the union, which is the whole
            // test, so the cast is the instrument rather than a shortcut.
            { role: 'transcribing', file: 'a.gguf', state: 'warming' } as unknown as DictateModel,
          ],
          failure: null,
        },
      },
    };
    const card = homeView(homeFrom(unknown), '').band.find((entry) => entry.title === 'dictation');
    expect(card?.detail).toBe('waiting');
    expect(card?.value).toBe('0 of 1 loaded');
  });
});

describe('the artifact a row shows', () => {
  it('reads as one short token', () => {
    expect(artifactLabel('https://github.com/o/r/pull/148')).toBe('PR 148');
    expect(artifactLabel('https://github.com/o/r/issues/12')).toBe('#12');
    expect(artifactLabel('/tmp/work/output/report.md')).toBe('report.md');
    expect(artifactLabel('https://example.com/a/b/')).toBe('b');
  });

  it('is followable only as a whole absolute URL', () => {
    expect(followable('https://github.com/o/r/pull/148')).toBe('https://github.com/o/r/pull/148');
    expect(followable(' /tmp/notes ')).toBeNull();
    expect(followable('see https://example.com now')).toBeNull();
    expect(followable('git@github.com:o/r.git')).toBeNull();
  });
});

describe('how long ago a row last wrote', () => {
  const at = (seconds: number) => ({ secs_since_epoch: seconds, nanos_since_epoch: 0 });

  it('rolls over at a minute, an hour and a day', () => {
    const now = 100 * 86400 * 1000;
    expect(elapsedLabel(at(now / 1000), now)).toBe('now');
    expect(elapsedLabel(at(now / 1000 - 59), now)).toBe('now');
    expect(elapsedLabel(at(now / 1000 - 60), now)).toBe('1m');
    expect(elapsedLabel(at(now / 1000 - 3600), now)).toBe('1h');
    expect(elapsedLabel(at(now / 1000 - 86400), now)).toBe('1d');
  });

  it('reads a live session with no transcript as now rather than an absence', () => {
    const row: Row = { ...LEAD_ROW, lastActivity: null };
    expect(whenOf(row)).toBe('now');
  });
});

describe('the extensions card', () => {
  it('opens /extensions and reads the counts off the extensions read', () => {
    const card = extensionsCard(extensionsWire());
    expect(card.href).toBe('/extensions');
    expect(card.tone, 'the fixture carries stale plugins').toBe('warn');
    expect(card.value).toBe('2 plugins');
    expect(card.detail).toBe('2 updates waiting');
  });

  it('reads current as ready, naming the marketplaces it draws nothing of', () => {
    const read = extensionsWire({
      snapshot: {
        installed: [],
        marketplace: [],
        marketplaces: [
          { name: 'one', source: 'github', repo: null, install_location: null },
          { name: 'two', source: 'github', repo: null, install_location: null },
        ],
        components: [components({ available_version: '6.4.1' })],
        marketplace_health: [],
      },
    });
    const card = extensionsCard(read);
    expect(card.tone).toBe('ready');
    expect(card.value).toBe('1 plugin');
    expect(card.detail).toBe('2 marketplaces');
  });

  it('draws no read yet, a refused read, and an unreadable inventory as their own states', () => {
    const reading = extensionsCard(null);
    expect(reading.value, 'before the read lands').toBe('reading');
    expect(reading.tone, 'and it is quiet rather than a claim').toBe('off');
    expect(reading.detail).toBe('plugins · marketplaces');

    const refused = extensionsCard(null, true);
    expect(refused.value, 'a refused subscription').toBe('unread');
    expect(refused.tone).toBe('off');
    expect(refused.detail).toBe('open to see why');

    const unreadable = extensionsCard(extensionsWire({ snapshot: null }));
    expect(unreadable.tone, 'no plugins root').toBe('bad');
    expect(unreadable.value).toBe('unread');
    expect(unreadable.detail, 'and it names what is missing, not the page').toBe(
      'no plugins root resolves',
    );
  });
});
