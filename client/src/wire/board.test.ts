import { readFileSync } from 'node:fs';

import { describe, expect, it } from 'vitest';

import boardFixture from '../dev/fixtures/board.json';
import { repoPath } from '../repo';
import {
  BOARD_VARIANTS,
  applyDetail,
  applyTasks,
  boardFrom,
  carryDetail,
  coversBoard,
  type BoardWire,
} from './board';
import type { SessionSlot } from './types';

const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

/** A Rust variant name as the wire spells it. */
function snake(name: string): string {
  return name.replace(/([a-z0-9])([A-Z])/g, '$1_$2').toLowerCase();
}

/**
 * The variants the server's `Subject::Board::covers` hears, read out of its
 * own source: the arm itself, plus the two helper lists it calls.
 *
 * **The client's list is a second copy**, and nothing else ties it to the
 * server's - `coversHome` has its own source read in `fleet.test.ts`, and a
 * variant that reaches the board on one side and not the other is a mark
 * that stops moving silently.
 */
function serverBoardVariants(): { names: string[]; arm: number; seat: number } {
  const source = readFileSync(repoPath('crates/forge-server/src/transport/envelope.rs'), 'utf8');
  // The board's arm names the project it serves (`Self::Board { org, name }`),
  // so the prefix before the `=>` is not the marker; the brace is.
  const armStart = source.indexOf('Self::Board {');
  const armEnd = source.indexOf('Self::Session(', armStart);
  if (armStart < 0 || armEnd < 0) {
    throw new Error('envelope.rs no longer holds the `Self::Board` cover arm');
  }
  const helper = (name: string): string => {
    const start = source.indexOf(`fn ${name}(`);
    if (start < 0) throw new Error(`envelope.rs no longer holds \`${name}\``);
    return source.slice(start, source.indexOf('\n}\n', start));
  };
  const collect = (body: string): string[] =>
    [...body.matchAll(/SessionUpdate::([A-Za-z0-9]+)/g)]
      .map((match) => match[1])
      .filter((name): name is string => name !== undefined)
      .map(snake);

  const inArm = collect(source.slice(armStart, armEnd));
  const seat = collect(helper('seat_liveness'));
  const detail = collect(helper('board_detail'));
  return {
    names: [...new Set([...inArm, ...seat, ...detail])],
    arm: inArm.length,
    seat: seat.length,
  };
}

/**
 * The board parse is the one place a task's newer fields enter, and a field
 * it drops draws nothing: no mark, no reserved chip, no parked wait. These
 * pin the parse rather than the renderer, so a regression here fails by
 * name instead of quietly losing the board's words (#2423).
 */
function parsedTask(task: Record<string, unknown>): Record<string, unknown> {
  const raw = {
    projects: [
      { project: { org: 'TestOrg', name: 'proj' }, work: { gate: 'in_repo' }, rows: [{ task }] },
    ],
  } as unknown as BoardWire;
  const parsed = boardFrom(raw);
  if (parsed === null) throw new Error('the board record did not parse');
  const taskRow = parsed.projects[0]?.rows[0]?.task;
  if (taskRow === undefined) throw new Error('the row did not parse');
  return taskRow as unknown as Record<string, unknown>;
}

describe('the board hears exactly the variants that move it (#2517)', () => {
  it('takes its own three and the seat events its rows read', () => {
    expect(coversBoard({ tasks_changed: { key: ORCHESTRATOR, tasks: [] } })).toBe(true);
    expect(coversBoard({ cron_schedules_changed: { key: ORCHESTRATOR, crons: [] } })).toBe(true);
    expect(
      coversBoard({
        connector_subscriptions_changed: { key: ORCHESTRATOR, gotify: [], slack: [] },
      }),
    ).toBe(true);
    // A row's owner-gone chip is read from seat liveness, so these reach it.
    for (const variant of [
      'spawning',
      'connected',
      'session_replaced',
      'releasing',
      'connection_failed',
      'thread_status_changed',
    ]) {
      expect(coversBoard({ [variant]: { key: ORCHESTRATOR } }), `${variant} was dropped`).toBe(
        true,
      );
    }
    expect(coversBoard({ accounts_changed: {} })).toBe(false);
    expect(coversBoard('catalog_loaded')).toBe(false);
    // A turn frame moves no board row's marks.
    expect(coversBoard({ turn_complete: { key: ORCHESTRATOR } })).toBe(false);
  });

  /**
   * The mirror, read off the server's own source rather than this file's
   * idea of it: a variant the server sends to the board and this list does
   * not know is a mark that stops moving, silently.
   */
  it('knows every variant the server sends the board, read from envelope.rs', () => {
    const { names, arm, seat } = serverBoardVariants();
    // Controls: an extractor that read nothing would pass the loop below.
    expect(arm, 'the Board arm was not read out of envelope.rs').toBeGreaterThanOrEqual(1);
    expect(seat, 'seat_liveness was not read out of envelope.rs').toBeGreaterThanOrEqual(6);
    expect(names.length, 'the Board cover set was not read at all').toBeGreaterThanOrEqual(9);

    for (const name of names) {
      expect(
        coversBoard({ [name]: { key: ORCHESTRATOR } }),
        `${name} reaches the board on the server`,
      ).toBe(true);
    }
    for (const name of BOARD_VARIANTS) {
      expect(names, `${name} is the client's alone`).toContain(name);
    }
  });
});

describe('the task fields the board marks', () => {
  it('keeps the attestation, the reservation and a parked wait', () => {
    const task = parsedTask({
      id: 't-1',
      project_name: 'proj',
      subject: 'a look',
      status: 'completed',
      attested: {
        evidence: 'Looks right - merge',
        at: { secs_since_epoch: 1, nanos_since_epoch: 0 },
      },
      reserved: 'user',
      waiting_on: { kind: 'user', detail: null, on: [], verification: false, parked: true },
    });
    const attested = task['attested'] as { evidence?: string } | null;
    expect(attested?.evidence, 'the quoted approval reached the row').toBe('Looks right - merge');
    expect(task['reserved'], 'the reserved pick reached the row').toBe('user');
    const wait = task['waiting_on'] as { parked?: boolean } | null;
    expect(wait?.parked, 'the parked flag reached the wait').toBe(true);
  });

  it("carries an orchestrator wait's question through the parser", () => {
    const task = parsedTask({
      id: 't-2',
      project_name: 'proj',
      subject: 'a block on the orchestrator',
      status: 'waiting',
      waiting_on: {
        kind: 'orchestrator',
        detail: null,
        question: 'ship the additive shape?',
        on: [],
        verification: false,
      },
    });
    const wait = task['waiting_on'] as { kind?: string; question?: string | null } | null;
    expect(wait?.kind, 'the new kind survives the narrowing').toBe('orchestrator');
    expect(wait?.question, "the ask's words reach the row").toBe('ship the additive shape?');
  });

  it('narrows an unknown wait kind and the wait strings at the boundary', () => {
    // A server newer than this client, or a malformed record: the kind
    // reads as none (the plain `waiting` chip) and non-string fields read
    // as none, so no renderer holds a value the declared union excludes.
    const task = parsedTask({
      id: 't-4',
      project_name: 'proj',
      subject: 'a future wait',
      status: 'waiting',
      waiting_on: {
        kind: 'something-new',
        detail: 9,
        question: 7,
        on: 5,
        verification: 'yes',
      },
    });
    const wait = task['waiting_on'] as {
      kind?: string | null;
      detail?: string | null;
      question?: string | null;
      on?: string[];
      verification?: boolean;
    } | null;
    expect(wait?.kind, 'an unknown kind reads as none').toBeNull();
    expect(wait?.detail, 'a non-string detail reads as none').toBeNull();
    expect(wait?.question, 'a non-string question reads as none').toBeNull();
    // The blocked line words `on`; a non-array must never reach it.
    expect(wait?.on, 'a non-array on reads as none').toEqual([]);
    expect(wait?.verification, 'a non-boolean verification reads as false').toBe(false);

    // A legacy single id on the wire is not an array either: it reads as no
    // blockers rather than becoming a list of one character.
    const legacy = parsedTask({
      id: 't-4b',
      project_name: 'proj',
      subject: 'a legacy wait',
      status: 'waiting',
      waiting_on: { kind: 'dependency', detail: null, on: 't-9', verification: false },
    });
    expect((legacy['waiting_on'] as { on?: string[] } | null)?.on).toEqual([]);

    // The array keeps its string ids and drops anything else.
    const listed = parsedTask({
      id: 't-4c',
      project_name: 'proj',
      subject: 'a multi-blocker wait',
      status: 'waiting',
      waiting_on: { kind: 'dependency', detail: null, on: ['t-9', 7, 't-10'], verification: false },
    });
    expect((listed['waiting_on'] as { on?: string[] } | null)?.on).toEqual(['t-9', 't-10']);
  });

  it('reads a malformed deadline, deferral and stamp as absent instead of throwing', () => {
    // The window reads `due.at` and `snoozed.until.at` past a chain that
    // guards only the outer key; the boundary is where they are made readable
    // or none.
    const broken = parsedTask({
      id: 't-5',
      project_name: 'proj',
      subject: 'a broken wait',
      status: 'waiting',
      waiting_on: {
        kind: 'user',
        detail: null,
        on: [],
        verification: false,
        since: 'soon',
        due: { at: 5, default: 'explode' },
        acknowledged_at: { secs_since_epoch: 'x', nanos_since_epoch: 0 },
        snoozed: { until: {}, since: 'soon' },
      },
    });
    const wait = broken['waiting_on'] as {
      since?: unknown;
      due?: unknown;
      acknowledged_at?: unknown;
      snoozed?: unknown;
    } | null;
    expect(wait?.since ?? null, 'a non-time stamp reads as none').toBeNull();
    expect(wait?.due ?? null, 'an unreadable deadline reads as none').toBeNull();
    expect(wait?.acknowledged_at ?? null, 'a malformed stamp reads as none').toBeNull();
    expect(wait?.snoozed ?? null, 'an unreadable deferral reads as none').toBeNull();

    // A state the wire states readably survives the same narrowing.
    const stated = parsedTask({
      id: 't-6',
      project_name: 'proj',
      subject: 'a stated wait',
      status: 'waiting',
      waiting_on: {
        kind: 'user',
        detail: null,
        on: [],
        verification: false,
        due: {
          at: { secs_since_epoch: 100, nanos_since_epoch: 0 },
          default: 'escalate',
        },
        snoozed: {
          until: 'activity',
          since: { secs_since_epoch: 50, nanos_since_epoch: 0 },
        },
      },
    });
    const held = stated['waiting_on'] as {
      due?: { default?: string } | null;
      snoozed?: { until?: unknown } | null;
    } | null;
    expect(held?.due?.default).toBe('escalate');
    expect(held?.snoozed?.until).toBe('activity');
  });

  it('narrows a non-string parent subject to none', () => {
    // The backlog names a group from it and runs it through a trim; a
    // non-string must read as none at the boundary, never reach the draw.
    const raw = {
      projects: [
        {
          project: { org: 'TestOrg', name: 'proj' },
          rows: [
            {
              task: { id: 't', project_name: 'proj', subject: 'a row', status: 'pending' },
              parent_subject: 42,
            },
          ],
        },
      ],
    } as unknown as BoardWire;
    const parsed = boardFrom(raw);
    expect(parsed?.projects[0]?.rows[0]?.parent_subject).toBeNull();
  });

  it("carries the orchestrator's verification under its own key", () => {
    const task = parsedTask({
      id: 't-3',
      project_name: 'proj',
      subject: 'a vouched row',
      status: 'completed',
      evidence: {
        commit: null,
        path: null,
        orchestrator_verified: 'read the sibling repo; the five port rows pass',
        excerpt: 'the excerpt',
        verified_at: { secs_since_epoch: 1, nanos_since_epoch: 0 },
        problem: null,
      },
    });
    const evidence = task['evidence'] as { orchestrator_verified?: string } | null;
    expect(
      evidence?.orchestrator_verified,
      "the orchestrator's words cross the wire under `orchestrator_verified`, not folded into the excerpt",
    ).toBe('read the sibling repo; the five port rows pass');
  });

  it('defaults absent newer fields rather than dropping the row', () => {
    // A payload that states none of the newer fields: no attestation, no
    // reservation, and a wait that is not parked.
    const task = parsedTask({
      id: 't-2',
      project_name: 'proj',
      subject: 'an older row',
      status: 'waiting',
      waiting_on: { kind: 'user', detail: null, on: [], verification: false },
    });
    expect(task['attested']).toBeNull();
    expect(task['reserved']).toBeNull();
    const wait = task['waiting_on'] as { parked?: boolean } | null;
    expect(wait?.parked, 'an older server sent no parked flag').toBe(false);
  });
});

/**
 * The drawer's own read: the bulk board carries the window's fields only, so
 * a `task_detail` frame lands here - one row whole, with its brief and its
 * history - and replaces what the bulk read said about it.
 */
describe("the drawer's row", () => {
  function row(over: Record<string, unknown>, history: unknown[] = []): Record<string, unknown> {
    return {
      task: {
        id: 't-1',
        project_name: 'proj',
        subject: 'the row',
        status: 'in_progress',
        links: [],
        created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
        updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
        ...over,
      },
      worked_secs: 0,
      updated_secs_ago: 0,
      owner_live: true,
      marks: { ready: false, in_review: false, overdue: false, stale: false, to_close: false },
      rollup: null,
      parent_subject: null,
      history,
      history_total: history.length,
    };
  }

  /** The narrowing answers this fixture; a null would be the fixture stale. */
  const narrowed = (data: unknown): BoardWire => {
    const out = boardFrom(data as BoardWire);
    if (out === null) throw new Error('the fixture is not a board record');
    return out;
  };
  const wire = (): BoardWire =>
    narrowed({
      projects: [
        {
          project: { org: 'TestOrg', name: 'proj' },
          rows: [row({})],
          crons: [],
          connectors: { gotify: [], slack: [] },
        },
      ],
    });

  it('replaces the bulk row with the whole record', () => {
    const step = {
      task_id: 't-1',
      project_name: 'proj',
      from: 'pending',
      to: 'in_progress',
      at: { secs_since_epoch: 5, nanos_since_epoch: 0 },
      by: 'system',
    };
    const applied = applyDetail(
      wire(),
      { org: 'TestOrg', name: 'proj' },
      row({ detail: 'the brief the drawer reads' }, [step]),
    );
    const held = applied?.projects[0]?.rows[0];
    expect(held?.task.detail).toBe('the brief the drawer reads');
    expect(held?.history, 'the history rode the frame').toHaveLength(1);
    expect(applied?.projects[0]?.rows, 'the row was replaced, not duplicated').toHaveLength(1);
  });

  it('keeps a closed row out of the lanes, in the drawer set, and a null answer changes nothing', () => {
    const closed = applyDetail(
      wire(),
      { org: 'TestOrg', name: 'proj' },
      row({ id: 't-9', subject: 'an ended row', status: 'completed' }),
    );
    expect(closed?.projects[0]?.rows, 'a closed row stays out of the lanes').toHaveLength(1);
    // The shelf's subject asks for the closed row whole; the page's drawer
    // draws it from this set, since the bulk read never carries it.
    expect(closed?.projects[0]?.detail?.map((entry) => entry.task.id)).toEqual(['t-9']);
    expect(applyDetail(wire(), { org: 'TestOrg', name: 'proj' }, null)).toBeNull();
  });

  it('carries the drawer set across a whole read, and keeps it over a stripped live row', () => {
    const first = applyDetail(
      wire(),
      { org: 'TestOrg', name: 'proj' },
      row({ id: 't-9', subject: 'an ended row', status: 'completed' }),
    );
    const reread = wire();
    const carried = carryDetail(first, reread);
    expect(
      carried.projects[0]?.detail?.map((entry) => entry.task.id),
      "a whole read never carries the drawer's rows, and must not drop them",
    ).toEqual(['t-9']);
    // A bulk read that carries the row only as a window copy - no brief, no
    // history - must not shadow the whole copy the drawer holds.
    const stripped = narrowed({
      projects: [
        {
          project: { org: 'TestOrg', name: 'proj' },
          rows: [row({ id: 't-9', status: 'in_progress' })],
          crons: [],
          connectors: { gotify: [], slack: [] },
        },
      ],
    });
    expect(
      carryDetail(first, stripped).projects[0]?.detail?.map((entry) => entry.task.id),
      'the stripped live copy left the drawer without its brief',
    ).toEqual(['t-9']);
    // A live copy that is itself WHOLE is the fresher one: the detail copy
    // steps aside.
    const liveAgain = narrowed({
      projects: [
        {
          project: { org: 'TestOrg', name: 'proj' },
          rows: [row({ id: 't-9', status: 'in_progress', detail: 'the brief' })],
          crons: [],
          connectors: { gotify: [], slack: [] },
        },
      ],
    });
    expect(carryDetail(first, liveAgain).projects[0]?.detail).toEqual([]);
  });

  it('keeps a real whole copy over a history-less row a task frame refreshed', () => {
    const project = { org: 'TestOrg', name: 'proj' };
    const step = {
      from: 'pending',
      to: 'waiting',
      at: { secs_since_epoch: 5, nanos_since_epoch: 0 },
      by: 'user',
    };
    const whole = row({ id: 't-1', status: 'waiting', detail: 'the brief' }, [step]);
    const hybrid = row({ id: 't-1', status: 'waiting', detail: 'the brief' });
    const previous = narrowed({
      projects: [
        {
          project,
          rows: [hybrid],
          detail: [whole],
          crons: [],
          connectors: { gotify: [], slack: [] },
        },
      ],
    });
    const next = narrowed({
      projects: [
        {
          project,
          rows: [row({ id: 't-1', status: 'waiting' })],
          crons: [],
          connectors: { gotify: [], slack: [] },
        },
      ],
    });
    const carried = carryDetail(previous, next);
    expect(carried.projects[0]?.detail?.map((entry) => entry.task.id)).toEqual(['t-1']);
    expect(
      carried.projects[0]?.detail?.[0]?.history_total,
      'the history-less hybrid shadowed the whole copy',
    ).toBe(1);
    expect(carried.projects[0]?.detail?.[0]?.history).toHaveLength(1);
  });

  /**
   * **A genuine whole copy with no recorded history still survives a read.**
   * A row stored before the history trail existed carries a brief and zero
   * moves; once a bulk read replaces the lanes with window rows, the drawer's
   * copy must be carried into `detail` like any other whole row.
   */
  it('carries a detail-bearing zero-history whole row into the drawer set across a read', () => {
    const project = { org: 'TestOrg', name: 'proj' };
    const previous = narrowed({
      projects: [
        {
          project,
          rows: [row({ id: 't-1', status: 'waiting', detail: 'the brief' })],
          crons: [],
          connectors: { gotify: [], slack: [] },
        },
      ],
    });
    const next = narrowed({
      projects: [
        {
          project,
          rows: [row({ id: 't-1', status: 'waiting' })],
          crons: [],
          connectors: { gotify: [], slack: [] },
        },
      ],
    });
    const carried = carryDetail(previous, next);
    expect(carried.projects[0]?.detail?.map((entry) => entry.task.id)).toEqual(['t-1']);
    expect(carried.projects[0]?.detail?.[0]?.task.detail).toBe('the brief');
    expect(carried.projects[0]?.detail?.[0]?.history_total).toBe(0);
  });

  it('updates a drawer row in place rather than growing the set', () => {
    const first = applyDetail(
      wire(),
      { org: 'TestOrg', name: 'proj' },
      row({ id: 't-9', subject: 'an ended row', status: 'completed', detail: 'first' }),
    );
    const next = applyDetail(
      first,
      { org: 'TestOrg', name: 'proj' },
      row({ id: 't-9', subject: 'an ended row', status: 'completed', detail: 'second' }),
    );
    expect(next?.projects[0]?.detail, 'one entry per row').toHaveLength(1);
    expect(next?.projects[0]?.detail?.[0]?.task.detail).toBe('second');
  });

  it('apply_tasks_keeps_blocks_until_the_patch_lands', () => {
    const project = { org: 'TestOrg', name: 'proj' };
    const held = {
      ...row({ id: 't-1', subject: 'the blocker', status: 'in_progress' }),
      blocks: ['w-1', 'w-2'],
    };
    const wire = narrowed({
      projects: [
        {
          project,
          rows: [held],
          crons: [],
          connectors: { gotify: [], slack: [] },
        },
      ],
    });
    expect(wire.projects[0]?.rows[0]?.blocks, 'the whole read carried the blocks').toEqual([
      'w-1',
      'w-2',
    ]);
    // A task frame swaps the task in and keeps the board-derived fields until
    // the board patch lands.
    const applied = applyTasks(
      wire,
      project,
      [
        {
          id: 't-1',
          project_name: 'proj',
          subject: 'the blocker renamed',
          status: 'in_progress',
          links: [],
          created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
          updated_at: { secs_since_epoch: 1, nanos_since_epoch: 0 },
        },
      ],
      500,
    );
    expect(applied?.projects[0]?.rows[0]?.task.subject).toBe('the blocker renamed');
    expect(applied?.projects[0]?.rows[0]?.blocks, 'the frame kept the prior blocks').toEqual([
      'w-1',
      'w-2',
    ]);
    // The board patch that follows carries the fresh blocks from rowFrom.
    const patched = narrowed({
      projects: [
        {
          project,
          rows: [{ ...held, blocks: ['w-3'] }],
          crons: [],
          connectors: { gotify: [], slack: [] },
        },
      ],
    });
    expect(patched.projects[0]?.rows[0]?.blocks, 'the patch refreshed the blocks').toEqual(['w-3']);
  });

  /**
   * **A task frame's brief does not paint onto a window-shaped lane row.**
   * The frame carries the full task, while the lanes' bulk read strips
   * `detail` (`window_row`). A history-less lane row that gained the brief
   * would look like a whole copy the drawer holds and shadow the real one.
   * A row that already holds a whole copy takes the frame's fresh brief.
   */
  it('keeps a lane row window-shaped when a task frame carries a brief', () => {
    const project = { org: 'TestOrg', name: 'proj' };
    const wire = narrowed({
      projects: [
        {
          project,
          rows: [
            row({ id: 'w1', subject: 'the waiter', status: 'waiting' }),
            row({ id: 'w2', subject: 'a whole row', status: 'waiting', detail: 'its brief' }),
          ],
          crons: [],
          connectors: { gotify: [], slack: [] },
        },
      ],
    });
    const frameTask = (id: string, subject: string, detail: string | null) => ({
      id,
      project_name: 'proj',
      subject,
      status: 'waiting',
      detail,
      links: [],
      created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
      updated_at: { secs_since_epoch: 1, nanos_since_epoch: 0 },
    });
    const applied = applyTasks(
      wire,
      project,
      [
        frameTask('w1', 'the waiter renamed', 'the brief the frame carries'),
        frameTask('w2', 'a whole row renamed', 'a newer brief'),
        frameTask('w3', 'a row the frame introduces', 'the brief the frame carries'),
      ],
      500,
    );
    const rows = applied?.projects[0]?.rows ?? [];
    const byId = (id: string) => rows.find((entry) => entry.task.id === id);
    expect(byId('w1')?.task.subject).toBe('the waiter renamed');
    expect(
      byId('w1')?.task.detail,
      'the frame painted its brief onto a window-shaped lane row',
    ).toBeNull();
    expect(byId('w2')?.task.detail, 'a whole row takes the frame fresh brief').toBe(
      'a newer brief',
    );
    expect(
      byId('w3')?.task.detail,
      'a row the frame introduces is window-shaped, not a whole copy',
    ).toBeNull();
  });

  it('clears a whole lane row brief when a task frame clears it', () => {
    const project = { org: 'TestOrg', name: 'proj' };
    const wire = narrowed({
      projects: [
        {
          project,
          rows: [row({ id: 'w1', subject: 'a whole row', status: 'waiting', detail: 'its brief' })],
          crons: [],
          connectors: { gotify: [], slack: [] },
        },
      ],
    });
    const applied = applyTasks(
      wire,
      project,
      [
        {
          id: 'w1',
          project_name: 'proj',
          subject: 'a whole row',
          status: 'waiting',
          detail: null,
          links: [],
          created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
          updated_at: { secs_since_epoch: 1, nanos_since_epoch: 0 },
        },
      ],
      500,
    );
    expect(
      applied?.projects[0]?.rows[0]?.task.detail,
      'a cleared brief stayed on the lane row',
    ).toBeNull();
  });

  /**
   * **The drawer's copy follows the frame too.** When the page holds a whole
   * copy in `detail` - the lanes hold a window row - a later `tasks_changed`
   * frame's brief edit or clear must refresh that copy, so a following whole
   * read cannot resurrect the old words.
   */
  it('refreshes the drawer copy when a task frame edits and clears the brief', () => {
    const project = { org: 'TestOrg', name: 'proj' };
    const step = {
      from: 'pending',
      to: 'waiting',
      at: { secs_since_epoch: 5, nanos_since_epoch: 0 },
      by: 'user',
    };
    const asked = applyDetail(
      wire(),
      project,
      row({ id: 't-1', status: 'waiting', detail: 'the old brief' }, [step]),
    );
    if (asked === null) throw new Error('the detail answer did not apply');
    const stripped = narrowed({
      projects: [
        {
          project,
          rows: [row({ id: 't-1', status: 'waiting' })],
          crons: [],
          connectors: { gotify: [], slack: [] },
        },
      ],
    });
    const carried = carryDetail(asked, stripped);
    expect(
      carried.projects[0]?.detail?.[0]?.task.detail,
      'the whole copy did not land in detail',
    ).toBe('the old brief');
    const frameTask = (detail: string | null) => ({
      id: 't-1',
      project_name: 'proj',
      subject: 'the row',
      status: 'waiting',
      detail,
      links: [],
      created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
      updated_at: { secs_since_epoch: 1, nanos_since_epoch: 0 },
    });
    const edited = applyTasks(carried, project, [frameTask('the new brief')], 500);
    expect(edited?.projects[0]?.rows[0]?.task.detail, 'the lane row kept the old brief').toBe(
      'the new brief',
    );
    expect(
      edited?.projects[0]?.detail?.[0]?.task.detail,
      'the drawer copy kept the old brief',
    ).toBe('the new brief');
    expect(
      edited?.projects[0]?.detail?.[0]?.history_total,
      'the drawer copy lost its history',
    ).toBe(1);

    const cleared = applyTasks(edited, project, [frameTask(null)], 600);
    expect(cleared?.projects[0]?.rows[0]?.task.detail, 'the lane brief was not cleared').toBeNull();
    expect(
      cleared?.projects[0]?.detail?.[0]?.task.detail,
      'the drawer copy brief was not cleared',
    ).toBeNull();

    const after = carryDetail(cleared, stripped);
    expect(
      after.projects[0]?.detail?.[0]?.task.detail,
      'a following read resurrected the old brief',
    ).toBeNull();
    expect(after.projects[0]?.rows[0]?.task.detail).toBeNull();
  });

  /** **A project entry this build cannot draw is a record it cannot read.**
   *  The page draws that failure (rule 22); letting the narrowing throw
   *  would leave the board drawn stale with nothing said. An array is no
   *  record (`typeof []` is `object`), and an entry with no `project`
   *  object has no identity for the page to place. */
  it('reads a project entry that is not a record as unreadable', () => {
    expect(boardFrom({ projects: [null] } as unknown as BoardWire)).toBeNull();
    expect(boardFrom({ projects: [7] } as unknown as BoardWire)).toBeNull();
    expect(boardFrom({ projects: [[]] } as unknown as BoardWire)).toBeNull();
    expect(boardFrom({ projects: [{}] } as unknown as BoardWire)).toBeNull();
    expect(boardFrom({ projects: [{ project: null }] } as unknown as BoardWire)).toBeNull();
    expect(boardFrom({ projects: [{ project: [] }] } as unknown as BoardWire)).toBeNull();
  });

  /**
   * **The server's fixture pins the one field the page reads that is not a
   * row**: `rows_total`. The copy in `dev/fixtures` is byte-identical to the
   * server's own (`salvage.test.ts`), so a rename on the server moves this
   * file too and fails here - rather than leaving the page drawing "N rows"
   * over a capped board.
   */
  it('pins rows_total in the server-built board fixture', () => {
    const fixture = boardFixture as unknown as BoardWire;
    const project = fixture.projects[0];
    expect(project, 'the fixture holds a project').toBeDefined();
    expect(Object.keys(project ?? {})).toContain('rows_total');
    // The narrowing keeps the key, so the page's reader sees the server's
    // number rather than falling back to the drawn count.
    expect(boardFrom(fixture)?.projects[0]?.rows_total).toBe(project?.rows_total);
  });
});
