import { describe, expect, it } from 'vitest';

import { FORGE_COMMANDS } from '../composer/forge-commands';
import { boardWire, homeWire } from '../dev/fixture.data';
import session from '../dev/fixtures/session.json';
import { PROTOCOL_VERSION } from '../protocol';
import { rankOf } from '../home/view';
import type { BoardWire, ProjectBoardWire } from '../wire/board';
import type {
  AgentRow,
  ChipState,
  CronEntry,
  HomeWire,
  PendingKind,
  ProjectWire,
  Task,
} from '../wire/home';
import type { SessionSlot } from '../wire/types';
import { applyUpdate } from './apply';
import {
  accountChip,
  chipState,
  compactionFigure,
  engineLabel,
  paletteRows,
  copyReason,
  fleetCount,
  gitStrip,
  markOf,
  headerFacts,
  failedLine,
  mcpRows,
  mcpState,
  memoryLabel,
  monitorLabel,
  monitorRows,
  railFooter,
  railGroups as railGroupsWithBoard,
  railMark,
  reviewRows,
  reviewSets,
  type RailGroup,
  type RailProject,
  seatConnectorRows,
  seatScheduleRows,
  seatState,
  seatTree,
  taskRows,
  untilOf,
} from './view';
import { reviewsFrom, sessionFrom, type SessionRecord } from './wire';

const record: SessionRecord = sessionFrom(session);

/** The fixture's one project, which every home-shaped test starts from. */
function project(): ProjectWire {
  const first = homeWire.projects[0];
  if (first === undefined) throw new Error('the fixture holds no project');
  return first;
}

/** The fixture's orchestrator, which every rail test starts from. */
function orchestratorRow(): AgentRow {
  const first = homeWire.agents[0];
  if (first === undefined) throw new Error('the fixture holds no agent');
  return first;
}

const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

const withHome = (change: Partial<HomeWire>): HomeWire => ({ ...homeWire, ...change });
const withProject = (change: Partial<ProjectWire>): HomeWire =>
  withHome({ projects: [{ ...project(), ...change }] });

/** The fixture's one board project, which every board-shaped test starts from. */
function boardProject(): ProjectBoardWire {
  const first = boardWire.projects[0];
  if (first === undefined) throw new Error('the fixture holds no board project');
  return first;
}
const boardWith = (entries: ProjectBoardWire[]): BoardWire => ({ projects: entries });
/** A board whose one project is the fixture's own, with `change` applied. */
const boardOf = (change: Partial<ProjectBoardWire>): BoardWire =>
  boardWith([{ ...boardProject(), ...change }]);

/**
 * The rail's grouping without a board read: no grouping depends on a row's
 * task cell, and the landing paths that call this have no board to pass.
 */
const railGroups = (
  home: HomeWire,
  current: SessionSlot,
  closing: (slot: SessionSlot) => boolean = () => false,
) => railGroupsWithBoard(home, null, current, closing);

describe('the boundary', () => {
  /**
   * **A value outside the shipped set is narrowed where it enters, and the
   * fallback is the least-alarming member rather than the true one.** The
   * fixture only ever holds values inside the set, so nothing else exercises
   * the arm - and it is the one thing that keeps a client older than its
   * server from drawing a state it cannot name.
   */
  it('turns a state this client is older than into one it knows', () => {
    const ahead = sessionFrom({
      ...(session as unknown as Record<string, unknown>),
      monitors: [
        {
          tool_use_id: 'm1',
          task_id: null,
          description: 'a monitor',
          command: 'ls',
          persistent: false,
          status: 'quantum',
          output_file: null,
          ended_at: null,
        },
      ],
      header: { ...record.header, effort: 'extreme', permission_mode: 'sentient' },
    });
    expect(ahead.monitors[0]?.status, 'a status from the future claimed the work is over').toBe(
      'running',
    );
    expect(ahead.header.effort).toBe('medium');
    expect(ahead.header.permission_mode).toBe('default');
  });

  /**
   * **The tree degrades where it enters too.** The fixture only ever holds
   * a complete tree, so nothing else exercises the arms a thinner or newer
   * server lands on: an unknown status wears the least-alarming class, a
   * commit list without a count states its own length, and a file the wire
   * does not name is dropped rather than drawn blank.
   */
  it('narrows an unknown status and fills what the tree does not state', () => {
    const tree = sessionFrom({
      ...(session as unknown as Record<string, unknown>),
      git: {
        default_branch: 'main',
        worktree: {
          files: [
            { path: 'a.rs', added: 1, removed: 0, status: 'quantum' },
            { added: 2, removed: 0, status: 'added' },
          ],
          total_files: 2,
          total_added: 3,
          total_removed: 0,
        },
        ahead: { commits: [{ sha: 'a1b2c3d', subject: 'one' }] },
      },
    });
    const files = tree.git.worktree?.files ?? [];
    expect(files[0]?.status, 'a status from the future did not narrow').toBe('modified');
    expect(files, 'a file the wire did not name was not dropped').toHaveLength(1);
    expect(tree.git.ahead?.count, 'a commit list without a count did not state its length').toBe(1);
  });
});

describe('the header facts', () => {
  /**
   * The occupant's id rides the header, and it is the reason the field exists:
   * a page attached to a running seat hears no `Connected`, so nothing else on
   * the wire names the session it is showing.
   */
  it("carries the occupant's id, and nothing where the seat has none", () => {
    const named = sessionFrom({
      ...(session as unknown as Record<string, unknown>),
      header: { ...record.header, session_id: 'd4f70669-1f2a' },
    });
    expect(named.header.session_id).toBe('d4f70669-1f2a');
    expect(headerFacts(named.header).sessionId).toBe('d4f70669-1f2a');

    const unstarted = sessionFrom({
      ...(session as unknown as Record<string, unknown>),
      header: { ...record.header, session_id: null },
    });
    expect(unstarted.header.session_id).toBeNull();

    // A value that is not a string is one this client cannot name, and a seat
    // it cannot name draws no id rather than the word `undefined`.
    const wrong = sessionFrom({
      ...(session as unknown as Record<string, unknown>),
      header: { ...record.header, session_id: 7 },
    });
    expect(wrong.header.session_id).toBeNull();
  });

  it('names a model the CLI gave no long name for by its resolved id', () => {
    const facts = headerFacts({
      ...record.header,
      model: { resolved_id: 'claude-opus-5-5', display_name_long: '' },
    });
    expect(facts.model, 'an unnamed model drew an empty cell').toBe('claude-opus-5-5');
  });

  it('draws a dash rather than dropping a fact the session has not stated', () => {
    const facts = headerFacts({
      ...record.header,
      model: null,
      context: { percent: null, max_tokens: null },
    });
    expect(facts.model).toBe('\u{2014}');
    expect(facts.mode, 'a mode nothing has reported claimed a value').toBeNull();
    expect(facts.percent).toBeNull();
  });

  it('carries the mode the session runs in, with the class its colour reads', () => {
    const facts = headerFacts({ ...record.header, permission_mode: 'bypassPermissions' });
    expect(facts.mode).toEqual({ wire: 'bypassPermissions', klass: 'bypass' });
  });
});

/**
 * The compaction figure the header draws beside the context bar, from the
 * conversation's own count rather than the header's - a boundary frame is a
 * `compact_boundary` row in the transcript and the count is what it adds up to.
 */
describe('the compaction figure', () => {
  /**
   * **Nothing at zero, which is the rule the view this client replaced kept
   * for the same reason**: the row already carries five facts, and a
   * `0 compactions` on every fresh session is noise that says nothing a
   * session without a boundary has not already said by being new.
   */
  it('says nothing for a session that has never compacted', () => {
    expect(compactionFigure(0), 'a session with no boundary claimed a count').toBeNull();
  });

  it('agrees its noun with the count', () => {
    expect(compactionFigure(1), 'one compaction read as plural').toBe('1 compaction');
    expect(compactionFigure(54)).toBe('54 compactions');
  });
});

/**
 * The copy control's two failure states, which must not read alike: a page
 * with no clipboard is the page's origin to fix, and a refused write is a
 * permission, so a name that said the same thing for both would send a reader
 * after the wrong one.
 */
describe('the copy control', () => {
  it('names the two failures apart, and says what the click does', () => {
    expect(copyReason('failed'), 'the two failures read alike').not.toBe(
      copyReason('no-clipboard'),
    );
    expect(copyReason('ready')).toContain('session id');
  });
});

describe('the rail', () => {
  /**
   * **A thread's ask lifts the project but writes on the thread's own row.**
   * The group is the strongest row's, so a held thread still moves the
   * project to needs-you; the words name the seat that raised the ask, and
   * only the orchestrator's own ask writes on the project line. A reader must
   * not see "asked you a question" under an orchestrator that asked nothing.
   */
  it('lifts a project by its strongest row, but names a thread on the thread', () => {
    const thread: AgentRow = {
      ...orchestratorRow(),
      slot: { ...orchestratorRow().slot, label: 'held-thread' },
      label: 'held-thread',
      lifecycle: 'Idle',
      pending: null,
      reason: null,
    };
    const held: AgentRow = { ...thread, pending: 'question' };
    const groups = railGroups(
      withHome({ agents: [{ ...orchestratorRow(), pending: null }, held] }),
      ORCHESTRATOR,
    );
    const needs = groups.find((group) => group.heading === 'needs you');
    expect(
      needs?.projects.map((entry) => entry.name),
      'a held thread did not lift its project out of working',
    ).toEqual(['proj']);
    expect(needs?.projects[0]?.why, "a thread's ask wrote on the orchestrator's line").toBeNull();
    expect(
      needs?.projects[0]?.threads.map((row) => [row.slot.label, row.pending]),
      'the ask is carried on the thread row that raised it',
    ).toEqual([['held-thread', 'question']]);
  });

  /// **The orchestrator's own ask keeps the project line.** Only a genuine
  /// orchestrator ask may read on the orchestrator's row; a thread's ask
  /// reads on the thread's own row.
  it("writes the orchestrator's own ask on the project line", () => {
    const held: AgentRow = { ...orchestratorRow(), pending: 'question', reason: null };
    const groups = railGroups(withHome({ agents: [held] }), ORCHESTRATOR);
    const needs = groups.find((group) => group.heading === 'needs you');
    expect(needs?.projects[0]?.why).toEqual({ line: 'asked you a question', bad: false });
  });

  /// **A wait whose seat has no row stays a mark, not a lift.** A sleeping
  /// project's thread leaves no row of its own, so the project's waits are the
  /// only place the ask can be seen - and they are all they are: the project
  /// keeps the group its own state puts it in, with the mark and its list on
  /// the row (the maintainer, 2026-11-03).
  it('keeps a wait with no seat row marked, without lifting the project', () => {
    const home = withHome({
      agents: [{ ...orchestratorRow(), lifecycle: 'Sleeping', pending: null }],
      fleet: [
        {
          project: 'proj',
          live_threads: 1,
          slots: 2,
          queue: 0,
          waiting_on_user: 1,
          attention: [
            {
              task: 't1',
              owner: 'gone',
              subject: 'the parser',
              words: 'sign this off',
              at: { secs_since_epoch: 5, nanos_since_epoch: 0 },
            },
          ],
          rows: 0,
          misses: [],
        },
      ],
    });
    const groups = railGroups(home, ORCHESTRATOR);
    expect(
      groups.find((group) => group.heading === 'needs you'),
      'the wait lifted the project out of its own group',
    ).toBeUndefined();
    const asleep = groups.find((group) => group.heading === 'asleep');
    expect(
      asleep?.projects.map((entry) => entry.name),
      'the project kept its own group',
    ).toEqual(['proj']);
    expect(asleep?.projects[0]?.waits, 'and the mark still lists the wait').toHaveLength(1);
  });

  /// **A wait behind the asleep fold is visible without expanding it.** The
  /// fold opens itself when it hides a decision wait, the way it already does
  /// for the seat the page is showing: a mark inside a closed fold is a
  /// signal the reader cannot see.
  it('opens the asleep fold when it hides a decision wait', () => {
    const elsewhere: SessionSlot = { org: 'Other', project: 'other', label: 'orchestrator' };
    const home = withHome({
      agents: [{ ...orchestratorRow(), lifecycle: 'Sleeping', pending: null }],
      fleet: [
        {
          project: 'proj',
          live_threads: 1,
          slots: 2,
          queue: 0,
          waiting_on_user: 1,
          attention: [
            {
              task: 't1',
              owner: 'orchestrator',
              subject: 'the parser',
              words: 'sign this off',
              at: { secs_since_epoch: 5, nanos_since_epoch: 0 },
            },
          ],
          rows: 0,
          misses: [],
        },
      ],
    });
    const asleep = railGroups(home, elsewhere).find((group) => group.heading === 'asleep');
    expect(asleep?.holds, 'the fold stayed shut over the only signal').toBe(true);
  });

  /** **Every held ask is named as itself on the row**, the terminal hand-off
   *  included - it is the one that drew in the dock and left the row still
   *  saying nothing (#2954). */
  it('names each held ask on the row in its own words', () => {
    const cases: [PendingKind, string][] = [
      ['question', 'asked you a question'],
      ['permission', 'a permission prompt is waiting'],
      ['slack_draft', 'a Slack draft is waiting'],
      ['browser_hand_off', 'the browser hand-off is waiting'],
      ['terminal_hand_off', 'a terminal hand-off is waiting'],
      ['document_hand_off', 'a document hand-off is waiting'],
      ['settings_write', 'a settings write is waiting'],
      ['vault', 'a vault call is waiting'],
    ];
    for (const [kind, words] of cases) {
      const held: AgentRow = { ...orchestratorRow(), pending: kind, reason: null };
      const groups = railGroups(withHome({ agents: [held] }), ORCHESTRATOR);
      const needs = groups.find((group) => group.heading === 'needs you');
      expect(needs?.projects[0]?.why?.line).toBe(words);
    }
  });

  /**
   * **A seat this client has just closed reads asleep AT ONCE** (#1712): the
   * reader's click is what moves it out of their working section, not the
   * seconds the core takes to shut it down. The mark is the client's own, so
   * the caller brings the predicate in.
   */
  it('counts a closing seat as asleep the moment it is closed', () => {
    const orchestrator: AgentRow = {
      ...orchestratorRow(),
      lifecycle: 'Running',
      pending: null,
      reason: null,
    };
    const thread: AgentRow = {
      ...orchestrator,
      slot: { ...orchestrator.slot, label: 'w1' },
      label: 'w1',
    };
    const home = withHome({ agents: [orchestrator, thread] });

    const block = (groups: RailGroup[]): RailProject | undefined =>
      groups.flatMap((group) => group.projects).find((entry) => entry.name === 'proj');
    const working = block(railGroups(home, ORCHESTRATOR, (slot) => slot.label === 'w1'));
    expect(
      working?.threads.map((row) => row.slot.label),
      'the closed thread stayed in the working rows',
    ).toEqual([]);
    expect(
      working?.sleeping.map((row) => row.slot.label),
      'the closed thread did not fold away',
    ).toEqual(['w1']);

    // A orchestrator's close cascades, so both of its rows carry the mark; the
    // project's rank is its strongest row either way.
    const asleep = railGroups(home, ORCHESTRATOR, () => true).find(
      (group) => group.heading === 'asleep',
    )?.projects[0];
    expect(asleep?.name, "a closed orchestrator's project stayed out of asleep").toBe('proj');

    // A closing seat writes on no line: a thread closed while its ask was up
    // draws no row, so its ask is neither on the project's line nor on its own.
    const held: AgentRow = { ...thread, pending: 'question' };
    const closed = block(
      railGroups(
        withHome({ agents: [orchestrator, held] }),
        ORCHESTRATOR,
        (slot) => slot.label === 'w1',
      ),
    );
    expect(closed?.why, 'a closed seat still wrote on the project line').toBeNull();
    expect(closed?.threads, 'a closing thread still drew its own row').toEqual([]);
  });

  /**
   * **A fold keeps the signal it hides** (#1868): the reader collapses a
   * sleeping section, and the one sign of what is inside it - a seat this
   * client has just closed, still settling - went with the rows. The heading
   * carries the strongest signal among them, and draws nothing while they are
   * only quietly asleep, since the quiet ring says nothing the heading has not
   * already said.
   */
  it('carries the signal a folded heading hides, and nothing when it is quiet', () => {
    const sleeping: AgentRow = {
      ...orchestratorRow(),
      lifecycle: 'Sleeping',
      pending: null,
      reason: null,
    };
    const home = withHome({ agents: [sleeping] });

    const quiet = railGroups(home, ORCHESTRATOR).find((group) => group.heading === 'asleep');
    expect(quiet?.mark, 'a quietly asleep fold drew a mark').toBeNull();

    const settling = railGroups(home, ORCHESTRATOR, () => true).find(
      (group) => group.heading === 'asleep',
    );
    expect(settling?.mark, 'a settling seat inside the fold drew no mark').toBe('off settling');
  });

  /**
   * **An ask is the seat's mark, whatever the lifecycle says.** The view this
   * client replaced drew its triangle from the prompt queue itself rather than
   * from a lifecycle it had to trust, and the rail read its mark from the
   * lifecycle alone - so a seat whose question was up while the CLI still
   * called it idle drew no glyph, and the reader could not tell which thread
   * was asking (#1885).
   */
  it('wears the ask mark on the seat that holds the question', () => {
    const mark = (asking: AgentRow): string | null => {
      const row = railGroups(withHome({ agents: [asking] }), ORCHESTRATOR).flatMap(
        (group) => group.projects,
      )[0]?.row;
      return row === undefined ? null : railMark(row.state);
    };

    // **Whatever else the row is doing.** The rank the rail groups by files a
    // pending seat under needs-you from an idle, a running or a backgrounded
    // row, and the mark has to agree with it - a mark read from the lifecycle
    // alone drew running or idle on a seat whose ask was up (#1885). The view
    // this client replaced pinned the same property: its triangle drew over
    // background work, "regardless of lifecycle".
    for (const lifecycle of ['Idle', 'Running'] as const) {
      for (const pending of ['question', 'permission'] as const) {
        for (const has_background_work of [false, true]) {
          expect(
            mark({ ...orchestratorRow(), lifecycle, pending, has_background_work }),
            `holding a ${pending} on a ${lifecycle} seat (background ${String(has_background_work)}) drew no glyph`,
          ).toBe('needs');
        }
      }
    }

    // And a failure still outranks the ask, which is the order the view this
    // client replaced kept: its cross was drawn over everything, ask
    // included.
    expect(
      mark({
        ...orchestratorRow(),
        lifecycle: 'Running',
        pending: 'question',
        failed_turn: { secs_since_epoch: 1_800_000_000, nanos_since_epoch: 0 },
      }),
      'a failed turn gave way to the ask',
    ).toBe('failed');
  });

  /**
   * A failed turn is the seat's own failure, and both surfaces say so from
   * one mapping: the row carries the line and the header takes the failure
   * mark. Each half had its own way to fall silent - the line through
   * `failedLine`, the mark through the promotion - so both are pinned.
   */
  it('names a failed turn on the row and marks it for the header', () => {
    const at = { secs_since_epoch: 1_800_000_000, nanos_since_epoch: 0 };
    const failed: AgentRow = { ...orchestratorRow(), pending: null, failed_turn: at };
    const home = withHome({ agents: [failed] });

    const block = railGroups(home, ORCHESTRATOR)[0]?.projects[0];
    if (block === undefined) throw new Error('the rail drew no block for the failed seat');
    expect(failedLine(block.row), 'the row names the failure').toBe('a turn failed');
    expect(block.why, 'and the line draws under the row').toEqual({
      line: 'a turn failed',
      bad: true,
    });
    expect(seatState(home, ORCHESTRATOR).mark, 'the header draws the failure mark').toBe('failed');
  });

  /**
   * A seat between heal attempts says so on its own line, in the numbers
   * forge is working with, and groups under working rather than needs-you:
   * the reader has nothing to do while it comes back.
   */
  it('names a restarting seat and its attempt on the row', () => {
    const restarting: AgentRow = {
      ...orchestratorRow(),
      lifecycle: 'Restarting',
      heal_attempt: 1,
      heal_attempts: 3,
      pending: null,
    };
    const home = withHome({ agents: [restarting] });

    const groups = railGroups(home, ORCHESTRATOR);
    const working = groups.find((group) => group.heading === 'working');
    const block = working?.projects[0];
    if (block === undefined) throw new Error('the rail drew no working block for the seat');
    expect(failedLine(block.row), 'the row names the attempt').toBe('restarting (1 of 3)');
    expect(
      groups.find((group) => group.heading === 'needs you'),
      "a restart is not a person's to act on",
    ).toBeUndefined();
  });

  /**
   * **The heal's line outranks the standing death on the rail too.** A seat
   * forge is bringing back says which attempt is next, not the reason it
   * died, so a reader is not sent chasing a failure nothing is waiting on
   * them for. The name and the mark take the same precedence.
   */
  it('names the restart over the standing death on the row', () => {
    const restarting: AgentRow = {
      ...orchestratorRow(),
      lifecycle: 'Restarting',
      died: true,
      heal_attempt: 2,
      heal_attempts: 3,
      pending: null,
    };
    const home = withHome({ agents: [restarting] });

    const groups = railGroups(home, ORCHESTRATOR);
    const block = groups.find((group) => group.heading === 'working')?.projects[0];
    if (block === undefined) throw new Error('the rail drew no working block for the seat');
    expect(block.row.state, 'the heal outranks the death').toEqual({
      kind: 'lifecycle',
      lifecycle: 'Restarting',
    });
    expect(failedLine(block.row), 'the row names the attempt, not the death').toBe(
      'restarting (2 of 3)',
    );
    // The ordering itself, independent of what `stateOf` promoted: a row
    // still carrying its death state reads the restart while a heal stands.
    const diedRow = {
      ...block.row,
      state: { kind: 'died' as const },
      heal: { attempt: 2, attempts: 3 },
    };
    expect(failedLine(diedRow), 'the heal outranks the death state').toBe('restarting (2 of 3)');
    expect(block.why, 'the project line is the restart, in the quiet tone').toEqual({
      line: 'restarting (2 of 3)',
      bad: false,
    });
  });

  /**
   * **A failure line is the failing seat's own.** A thread's spawn diagnostic
   * searched onto the project's line put it under the orchestrator's row, reading as
   * the orchestrator having failed while the thread's own row said nothing.
   */
  it("keeps a thread's failure off the project's line", () => {
    const orchestrator: AgentRow = {
      ...orchestratorRow(),
      lifecycle: 'Running',
      pending: null,
      reason: null,
    };
    const failed: AgentRow = {
      ...orchestrator,
      slot: { ...orchestrator.slot, label: 'client-dev' },
      label: 'client-dev',
      lifecycle: 'Failed',
      reason: 'transport closed before initialize',
    };
    const needs = railGroups(withHome({ agents: [orchestrator, failed] }), ORCHESTRATOR).find(
      (group) => group.heading === 'needs you',
    );

    expect(needs?.projects[0]?.why, "a thread's failure rode the project's line").toBeNull();
  });

  /**
   * The orchestrator's own failure IS the project's: a dead orchestrator is what the project's
   * line is for, and a failure the core left no text for still says something.
   */
  it("draws the orchestrator's own failure on the project's line", () => {
    const failed: AgentRow = {
      ...orchestratorRow(),
      lifecycle: 'Failed',
      pending: null,
      reason: 'the subprocess exited',
    };
    const why = (home: HomeWire): RailProject['why'] | undefined =>
      railGroups(home, ORCHESTRATOR).find((group) => group.heading === 'needs you')?.projects[0]
        ?.why;

    expect(why(withHome({ agents: [failed] })), "the orchestrator's failure lost its text").toEqual(
      {
        line: 'the subprocess exited',
        bad: true,
      },
    );
    expect(
      why(withHome({ agents: [{ ...failed, reason: null }] })),
      'a failure with no recorded text claimed nothing',
    ).toEqual({ line: 'spawn failed', bad: true });
    expect(
      why(withHome({ agents: [{ ...failed, lifecycle: 'AuthRequired', reason: null }] })),
      'a seat waiting on sign-in claimed a spawn failed',
    ).toEqual({ line: 'not running', bad: true });
  });

  /**
   * A group that holds the seat the page is showing has to say so: arriving on
   * an asleep seat - a deep link, a click from the roster - draws the marked
   * row inside a closed fold otherwise, and the reader sees the count and no
   * sign of where they are.
   */
  it('says whether the seat the page is showing is one of the rows behind it', () => {
    const sleeping: AgentRow = {
      ...orchestratorRow(),
      lifecycle: 'Sleeping',
      pending: null,
      reason: null,
    };
    const home = withHome({ agents: [sleeping] });
    const asleep = (home: HomeWire, slot: SessionSlot): RailGroup | undefined =>
      railGroups(home, slot).find((group) => group.heading === 'asleep');

    expect(asleep(home, ORCHESTRATOR)?.holds, 'the fold closed over the seat being shown').toBe(
      true,
    );
    expect(
      asleep(home, { ...ORCHESTRATOR, project: 'elsewhere' })?.holds,
      'a group claimed to hold a seat it does not carry',
    ).toBe(false);
    expect(
      railGroups(homeWire, ORCHESTRATOR).find((group) => group.heading === 'needs you')?.holds,
      'a group the page is showing claimed nothing',
    ).toBe(true);
  });

  /**
   * The asleep section folds, and its heading carries what it hides: a folded
   * section with no count reads as an empty one.
   */
  it('counts the rows the asleep heading hides', () => {
    const sleeping: AgentRow = {
      ...orchestratorRow(),
      lifecycle: 'Sleeping',
      pending: null,
      reason: null,
    };
    const thread: AgentRow = { ...sleeping, slot: { ...sleeping.slot, label: 'w1' }, label: 'w1' };
    const home = withHome({
      agents: [{ ...sleeping, slot: { ...sleeping.slot, label: 'orchestrator' } }, thread],
    });
    const asleep = railGroups(home, ORCHESTRATOR).find((group) => group.heading === 'asleep');

    expect(asleep?.hidden, 'the asleep heading hides nothing it does not count').toBe(2);
    expect(
      railGroups(homeWire, ORCHESTRATOR).find((group) => group.heading === 'needs you')?.hidden,
      'a group that does not fold claimed a count',
    ).toBeNull();
  });

  /**
   * A project's sleeping threads fold behind one row of their own: a reader
   * working in a live project is not working in them.
   */
  it("folds a project's sleeping threads behind one row, keeping the awake ones", () => {
    const orchestrator: AgentRow = {
      ...orchestratorRow(),
      lifecycle: 'Running',
      pending: null,
      reason: null,
    };
    const thread = (label: string, lifecycle: AgentRow['lifecycle']): AgentRow => ({
      ...orchestrator,
      slot: { ...orchestrator.slot, label },
      label,
      lifecycle,
    });
    const home = withHome({
      agents: [
        orchestrator,
        thread('w1', 'Running'),
        thread('w2', 'Sleeping'),
        thread('w3', 'LoggedOut'),
      ],
    });
    const project = railGroups(home, ORCHESTRATOR).find((group) => group.heading === 'working')
      ?.projects[0];

    expect(
      project?.threads.map((row) => row.slot.label),
      'an awake thread was folded away',
    ).toEqual(['w1']);
    expect(
      project?.sleeping.map((row) => row.slot.label),
      'the sleeping threads were not folded, in the order the roster lists them',
    ).toEqual(['w2', 'w3']);
    expect(project?.shown, 'folding its threads moved the project out of working').toBe(
      'orchestrator',
    );
  });

  /**
   * The mark is on the ROW the page is showing, not on the project around it:
   * a project box lit its threads with it, so four rows looked selected and
   * none of them said which one was open.
   */
  it('marks the row of the seat being shown, not the project around it', () => {
    const orchestrator: AgentRow = {
      ...orchestratorRow(),
      lifecycle: 'Running',
      pending: null,
      reason: null,
    };
    const thread: AgentRow = {
      ...orchestrator,
      slot: { ...orchestrator.slot, label: 'w1' },
      label: 'w1',
    };
    const home = withHome({ agents: [orchestrator, thread] });
    const project = (slot: SessionSlot): RailProject | undefined =>
      railGroups(home, slot)
        .flatMap((group) => group.projects)
        .find((entry) => entry.name === 'proj');

    expect(project(ORCHESTRATOR)?.shown, 'the orchestrator seat was not the row marked').toBe(
      'orchestrator',
    );
    expect(
      project({ ...ORCHESTRATOR, label: 'w1' })?.shown,
      'the shown thread was not marked',
    ).toBe('w1');
    expect(
      project({ org: 'TestOrg', project: 'elsewhere', label: 'orchestrator' })?.shown,
      'a project the page is not showing marked a row',
    ).toBeNull();
  });

  /**
   * The rail's mark is its own mapping: the home's row draws a class on the
   * row and a dot shape inside it, and this puts the state's name on a bare
   * dot. Sign-in needed is a failure a person has to act on, and neither
   * surface has an auth shape of its own.
   */
  it('draws the same mark for a failed seat and one needing sign-in', () => {
    expect(railMark({ kind: 'lifecycle', lifecycle: 'AuthRequired' })).toBe('failed');
    expect(railMark({ kind: 'lifecycle', lifecycle: 'Failed' })).toBe('failed');
    expect(railMark({ kind: 'lifecycle', lifecycle: 'Sleeping' })).toBe('off');
    expect(railMark({ kind: 'never-started' })).toBe('off');
    expect(railMark({ kind: 'unseen' })).toBe('unseen');
    // A failed turn is the same failure shape, and it ranks with the
    // states that need the reader rather than with the completions.
    expect(railMark({ kind: 'failed-turn' })).toBe('failed');
    expect(rankOf({ kind: 'failed-turn' }, null)).toBe(0);
    expect(rankOf({ kind: 'failed-turn' }, 'question')).toBe(0);
    // A death the reader has not been shown is the rail's own version of
    // the same: one failure mark, ranked with the asks.
    expect(railMark({ kind: 'died' })).toBe('failed');
    expect(rankOf({ kind: 'died' }, null)).toBe(0);
  });

  /**
   * **A death is the mark, not the lifecycle.** A seat the recovery brought
   * back counts live - the row reads the truth about now - and the reason
   * the seat died with is the line it draws under itself until the seat is
   * opened.
   */
  it('carries a death on a seat that counts live, with the reason as its line', () => {
    const why = 'the claude subprocess closed its output stream';
    const recovered = withHome({
      agents: [
        { ...orchestratorRow(), lifecycle: 'Running', pending: null, died: true, reason: why },
      ],
    });

    expect(fleetCount(recovered), 'a recovered seat was not counted live').toBe('1 live / 1');
    const block = railGroups(recovered, ORCHESTRATOR)[0]?.projects[0];
    if (block === undefined) throw new Error('the rail drew no block for the recovered seat');
    expect(failedLine(block.row), 'the death did not draw its reason').toBe(why);
  });

  it('counts the fleet by its seats, not by the rows a group drew', () => {
    expect(fleetCount(homeWire)).toBe('1 live / 1');
    expect(fleetCount(withHome({ projects: [] }))).toBe('0 live / 0');
  });

  /**
   * A failed orchestrator is not up: the roster names a crashed seat's row until a
   * reader is shown it, so counting the name alone would call a project
   * live while its agent is down.
   */
  it('does not count a failed orchestrator as live', () => {
    const crashed = withHome({
      agents: [{ ...orchestratorRow(), lifecycle: 'Failed', pending: null }],
    });

    expect(fleetCount(crashed), 'a project with no agent up counted as live').toBe('0 live / 1');
  });
});

describe('the seat', () => {
  it('reads a seat the roster does not name as one nothing has started', () => {
    const state = seatState(homeWire, { org: 'TestOrg', project: 'proj', label: 'nobody' });
    expect(state.waking, 'a seat with no row claimed a session').toBe(true);
    expect(state.mark).toBe('off');
    expect(state.name).toBe('nobody');
  });

  it('names an orchestrator for its project and a thread for its label', () => {
    expect(seatState(homeWire, ORCHESTRATOR).name).toBe('proj');
    expect(seatState(homeWire, { ...ORCHESTRATOR, label: 'w1' }).name).toBe('w1');
  });
});

/**
 * The seat's tree is looked up on the home by its WHOLE slot, not its label:
 * two projects may carry a thread of the same name, and a label-only lookup
 * would hand one seat the other's tree.
 */
describe("the seat's own tree", () => {
  it('reads it by the whole slot, not the label alone', () => {
    const wire: HomeWire = {
      ...homeWire,
      agents: [
        {
          ...orchestratorRow(),
          slot: { org: 'TestOrg', project: 'proj', label: 'hand' },
          label: 'hand',
          tree: '~/Projects/nazar',
        },
      ],
    };

    expect(seatTree(wire, { org: 'TestOrg', project: 'proj', label: 'hand' })).toBe(
      '~/Projects/nazar',
    );
    expect(
      seatTree(wire, { org: 'TestOrg', project: 'other', label: 'hand' }),
      'a same-labelled seat of another project names no tree',
    ).toBeNull();
  });
});

describe('the tree the strip draws', () => {
  /** The fixture's record with the scan's own view laid over it. */
  const withGit = (
    git: Partial<SessionRecord['git']>,
    over: Partial<SessionRecord> = {},
  ): SessionRecord => ({
    ...record,
    git: {
      defaultBranch: 'main',
      worktree: null,
      ahead: null,
      base: null,
      baseError: null,
      ...git,
    },
    ...over,
  });

  it('leads with the branch, and carries the tree whole: chains, files, marks', () => {
    const stats = {
      files: [
        { path: 'client/src/lib.rs', added: 12, removed: 4, status: 'modified' as const },
        { path: 'docs/new.md', added: 3, removed: 0, status: 'added' as const },
      ],
      totalFiles: 2,
      totalAdded: 15,
      totalRemoved: 4,
    };
    const strip = gitStrip(
      withGit(
        {
          worktree: stats,
          ahead: {
            count: 2,
            commits: [
              { sha: 'a1b2c3d', subject: 'the first commit', stats: null, time: 1_766_000_000 },
              { sha: 'd4e5f6a', subject: 'the second commit', stats: null, time: 1_766_000_100 },
            ],
            stats,
          },
        },
        {
          work: { branch: 'web-home-layout', changed: 2, gate: 'in_repo' },
        },
      ),
      ORCHESTRATOR,
    );

    expect(strip?.label, 'where the branch runs, how far, on which PR, and that it is dirty').toBe(
      'web-home-layout \u{b7} 2 commits \u{b7} PR #1249 \u{b7} dirty',
    );
    expect(strip?.head, 'what the tree IS leads the hover').toBe("the project's tree");
    expect(strip?.ahead, 'the chain, its count, its range and the branch it is ahead of').toEqual({
      count: 2,
      base: 'main',
      commits: [
        { sha: 'a1b2c3d', subject: 'the first commit', stats: null, time: 1_766_000_000 },
        { sha: 'd4e5f6a', subject: 'the second commit', stats: null, time: 1_766_000_100 },
      ],
      stats,
    });
    expect(strip?.uncommitted, 'the uncommitted files with their marks and totals').toEqual(stats);
  });

  it('states the pull request with its state and what it closes', () => {
    const strip = gitStrip(
      withGit(
        {},
        {
          work: { branch: 'web-home-layout', changed: 0, gate: 'in_repo' },
          pr: { number: 1203, url: 'https://example.test/pull/1203', draft: true },
          closes: [{ number: 1200, url: 'https://example.test/issues/1200' }],
        },
      ),
      ORCHESTRATOR,
    );

    expect(strip?.pr).toEqual({
      number: 1203,
      url: 'https://example.test/pull/1203',
      draft: true,
      closes: '#1200',
    });
    expect(strip?.label, 'the toggle names the PR it is on').toContain('PR #1203');
  });

  /**
   * A seat outside a repository has no branch and no count, and the gate line
   * is then the whole of what the row says under its toggle. Drawing nothing
   * would read as a seat with nothing to report rather than as a tree that
   * could not be read.
   */
  it('draws the reason a tree could not be read', () => {
    const strip = gitStrip(
      withGit({}, { work: { branch: null, changed: null, gate: 'gone' }, pr: null, closes: [] }),
      ORCHESTRATOR,
    );
    expect(strip?.label, 'the toggle says there is no branch, not why').toBe('no branch');
    expect(strip?.gate).toBe('its working directory is not there');
  });

  /**
   * **On the default branch with nothing on it there is no row at all.**
   * The branch everything lands on with a clean tree is where work goes, not
   * work: a row there would state that nothing is happening, on every seat,
   * forever. A dirty default branch still draws - there is something to see.
   */
  it('hides itself on the default branch, and draws once the tree is dirty', () => {
    const clean = gitStrip(
      withGit({}, { work: { branch: 'main', changed: 0, gate: 'in_repo' }, pr: null, closes: [] }),
      ORCHESTRATOR,
    );
    expect(clean, 'a clean default branch drew a row').toBeNull();

    // In a clone the default arrives as `origin/main` while the checked-out
    // branch is plain `main`: the same row must stay hidden.
    const clone = gitStrip(
      withGit(
        { defaultBranch: 'origin/main' },
        { work: { branch: 'main', changed: 0, gate: 'in_repo' }, pr: null, closes: [] },
      ),
      ORCHESTRATOR,
    );
    expect(clone, 'a clone on main with a clean tree drew a row').toBeNull();

    // A clean default branch holding an open pull request still draws: the
    // PR is state the row exists for.
    const withPr = gitStrip(
      withGit(
        {},
        {
          work: { branch: 'main', changed: 0, gate: 'in_repo' },
          pr: { number: 1203, url: 'https://example.test/pull/1203', draft: false },
          closes: [],
        },
      ),
      ORCHESTRATOR,
    );
    expect(withPr, 'a default branch holding a PR drew no row').not.toBeNull();

    const dirty = gitStrip(
      withGit(
        {
          worktree: {
            files: [{ path: 'a.rs', added: 1, removed: 0, status: 'modified' }],
            totalFiles: 1,
            totalAdded: 1,
            totalRemoved: 0,
          },
        },
        { work: { branch: 'main', changed: 1, gate: 'in_repo' }, pr: null, closes: [] },
      ),
      ORCHESTRATOR,
    );
    expect(dirty, 'a dirty default branch went unstated').not.toBeNull();
    expect(dirty?.uncommitted?.files).toHaveLength(1);
  });

  it('names the worktree a seat is on, and whose tree it is when it is not one', () => {
    const worktree = gitStrip(
      {
        ...withGit({}, { work: { branch: 'work/schedule-row', changed: 0, gate: 'in_repo' } }),
        state: { scan_cwd: '/w/forge/.claude/worktrees/session-design', voice_listeners: 0 },
        pr: null,
        closes: [],
      },
      { ...ORCHESTRATOR, label: 'session-design' },
    );
    expect(worktree?.head).toBe('worktree \u{b7} session-design');

    const thread = gitStrip(
      withGit(
        {},
        { work: { branch: 'feat/x', changed: 0, gate: 'in_repo' }, pr: null, closes: [] },
      ),
      { ...ORCHESTRATOR, label: 'builder' },
    );
    expect(thread?.head, "a thread's own path is still the thread's").toBe("a thread's tree");

    // A thread an orchestrator pointed at a tree of its own carries that tree's
    // name - the server shortens it the way a project's `display_path` is
    // spelled - so it reads as that tree beside its project's siblings.
    const moved = gitStrip(
      withGit(
        {},
        {
          work: { branch: 'worktree-nazar-hand', changed: 0, gate: 'in_repo' },
          pr: null,
          closes: [],
        },
      ),
      { ...ORCHESTRATOR, label: 'nazar-hand' },
      '~/Projects/nazar',
    );
    expect(moved?.head, "a thread's own tree is named, not described").toBe('~/Projects/nazar');
  });

  it('reads a commit count of one in the singular', () => {
    const strip = gitStrip(
      withGit(
        { ahead: { count: 1, commits: [], stats: null } },
        { work: { branch: 'feat/x', changed: 1, gate: 'in_repo' }, pr: null, closes: [] },
      ),
      ORCHESTRATOR,
    );
    expect(strip?.label, 'one commit reads as one').toBe('feat/x \u{b7} 1 commit \u{b7} dirty');
  });

  it('maps every status to the mark the terminal draws for it', () => {
    expect(markOf('modified')).toEqual({ letter: 'M', klass: 'mark' });
    expect(markOf('added')).toEqual({ letter: 'A', klass: 'ok' });
    expect(markOf('deleted')).toEqual({ letter: 'D', klass: 'bad' });
    expect(markOf('renamed')).toEqual({ letter: 'R', klass: 'mark' });
    expect(markOf('copied')).toEqual({ letter: 'C', klass: 'mark' });
    expect(markOf('typechange')).toEqual({ letter: 'T', klass: 'mark' });
    expect(markOf('unmerged')).toEqual({ letter: '!', klass: 'bad' });
    expect(markOf('untracked')).toEqual({ letter: 'U', klass: 'warn' });
  });
});

describe('the schedule countdown', () => {
  it('reads a time already past as due rather than counting into the past', () => {
    expect(
      untilOf({ secs_since_epoch: 0 }, 1_700_000_000_000),
      'a passed fire read as future',
    ).toBe('due now');
    expect(untilOf({ secs_since_epoch: 1_700_003_600 }, 1_700_000_000_000)).toBe('in 1h');
    expect(untilOf(null, 0)).toBe('due now');
  });
});

describe('the tasks the strip draws', () => {
  it("scopes the rows to the seat, the way the terminal's own section does", () => {
    const base = {
      project_name: 'proj',
      active_form: null,
      detail: null,
      parent: null,
      waiting_on: null,
      estimate: null,
      rank: null,
      verify: null,
      links: [],
      kind: 'finite' as const,
      version: 0,
      archived_at: null,
      created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
      updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
    };
    const tasks: Task[] = [
      { ...base, id: 'top', subject: 'the campaign', status: 'in_progress', owner: null },
      {
        ...base,
        id: 'mine',
        subject: 'my row',
        status: 'in_progress',
        owner: { org: 'TestOrg', project: 'proj', label: 'builder' },
        parent: 'top',
      },
      {
        ...base,
        id: 'child',
        subject: 'a child row',
        status: 'pending',
        owner: null,
        parent: 'top',
      },
    ];

    // An orchestrator draws its campaign board: top-level rows only, so the child of
    // one is not among them.
    const board = taskRows(tasks, ORCHESTRATOR);
    expect(
      board.map((row) => row.id),
      'the orchestrator drew a row that is not top-level',
    ).toEqual(['top']);
    // A thread draws only what it owns.
    const own = taskRows(tasks, { org: 'TestOrg', project: 'proj', label: 'builder' });
    expect(
      own.map((row) => row.id),
      'a thread drew a row that is not its own',
    ).toEqual(['mine']);
  });

  it('reads in-progress first, and keys each row by its own id', () => {
    const rows = taskRows(
      [
        {
          id: 't1',
          project_name: 'proj',
          subject: 'done already',
          active_form: null,
          detail: null,
          status: 'completed',
          owner: null,
          parent: null,
          waiting_on: null,
          estimate: null,
          rank: null,
          verify: null,
          links: [],
          kind: 'finite' as const,
          version: 0,
          archived_at: null,
          created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
          updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
        },
        {
          id: 't2',
          project_name: 'proj',
          subject: 'still going',
          active_form: 'Going still',
          detail: null,
          status: 'in_progress',
          owner: ORCHESTRATOR,
          parent: null,
          waiting_on: null,
          estimate: { words: '2h', secs: 7200 },
          rank: null,
          verify: null,
          links: [
            {
              kind: 'pr',
              label: null,
              target: 'https://example.test/pull/1204',
            },
          ],
          kind: 'finite' as const,
          version: 0,
          archived_at: null,
          created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
          updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
        },
      ],
      ORCHESTRATOR,
    );
    expect(rows[0]?.subject).toBe('still going');
    expect(rows[0]?.display, 'a running row leads with its active form').toBe('Going still');
    expect(rows[1]?.display, 'and a settled one keeps its subject').toBe('done already');
    expect(rows[0]?.status, 'in progress leads, and the row draws its own mark').toBe(
      'in_progress',
    );
    expect(rows[0]?.id, 'the row is keyed by the task its own id').toBe('t2');
    expect(rows[0]?.owner, 'the owner rides its own cell').toBe('orchestrator');
    expect(rows[0]?.meta).toBe('in progress \u{b7} PR 1204 \u{b7} 2h');
    expect(rows[1]?.status).toBe('completed');
  });

  /**
   * A wait outranks the queue and the rows that are already done, which is the
   * order the view this client replaced kept. The map named `blocked` for a
   * release after the vocabulary moved to `waiting`, so a waiting row fell to
   * the end by default - below a completed one - because its state was one the
   * map had forgotten.
   */
  it('reads a wait above the queue and what is done', () => {
    const base = {
      project_name: 'proj',
      active_form: null,
      detail: null,
      owner: null,
      parent: null,
      waiting_on: null,
      estimate: null,
      rank: null,
      verify: null,
      links: [],
      kind: 'finite' as const,
      version: 0,
      archived_at: null,
      created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
      updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
    };
    const rows = taskRows(
      [
        { ...base, id: 'done', subject: 'done', status: 'completed' as const },
        { ...base, id: 'queued', subject: 'queued', status: 'pending' as const },
        { ...base, id: 'held', subject: 'held', status: 'waiting' as const },
      ],
      ORCHESTRATOR,
    );
    expect(
      rows.map((row) => row.status),
      'a wait did not outrank the queue',
    ).toEqual(['waiting', 'pending', 'completed']);
  });
});

describe('the projects chip', () => {
  const agent = (label: string, over: Partial<AgentRow> = {}): AgentRow => ({
    slot: { org: 'TestOrg', project: 'proj', label },
    label,
    lifecycle: 'Idle',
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
    work: null,
    ...over,
  });

  /**
   * **Never a mere change.** A busy or idle seat counts for nothing; the
   * chip is only the seats that want a PERSON, and one such seat - with no
   * failure among them - is the case its click goes straight to it.
   */
  it('counts only the seats that want a person', () => {
    const wire = withHome({
      agents: [agent('busy'), agent('waiter', { pending: 'permission' })],
    });
    expect(chipState(wire), 'a seat that does not want a person counted').toEqual({
      state: 'one',
      count: 1,
      href: '/session/TestOrg/proj/waiter',
      label: '1 seat needs you',
    });
  });

  /** Several, any failure among them, or none: the home is where you pick. */
  it('goes home for several, for any failure and for none', () => {
    const many = chipState(
      withHome({
        agents: [agent('a', { pending: 'permission' }), agent('b', { pending: 'permission' })],
      }),
    );
    expect(many.state, 'two wanting seats did not read as several').toBe('many');
    expect(many.href, 'several did not go home').toBe('/');
    expect(many.label).toBe('2 seats need you');

    const failed = chipState(
      withHome({
        agents: [agent('a', { failed_turn: { secs_since_epoch: 1, nanos_since_epoch: 0 } })],
      }),
    );
    expect(failed, 'a lone failure did not go home').toMatchObject({
      state: 'failed',
      href: '/',
      count: 1,
    });
    expect(failed.label, 'the failure is not in the accessible name').toBe(
      '1 seat needs you, one failed',
    );

    const none = chipState(withHome({ agents: [agent('busy')] }));
    expect(none, 'a quiet fleet did not read as the calm word').toEqual({
      state: 'none',
      count: 0,
      href: '/',
      label: 'projects',
    });
  });
});

describe("the palette's rows", () => {
  const agent = (label: string, over: Partial<AgentRow> = {}): AgentRow => ({
    slot: { org: 'TestOrg', project: 'proj', label },
    label,
    lifecycle: 'Idle',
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
    work: null,
    ...over,
  });

  /**
   * A project's identity is (org, name) here as everywhere else: a namesake
   * in another org must not wear the chip, or Enter lands in the wrong org's
   * seat.
   */
  it('marks the orchestrator by its org and project both', () => {
    const wire = withHome({
      agents: [
        agent('orchestrator', { slot: { org: 'Other', project: 'proj', label: 'orchestrator' } }),
        agent('orchestrator'),
      ],
    });
    const orchestratorRows = paletteRows(wire, ORCHESTRATOR)
      .flatMap((section) => section.rows)
      .filter((row) => row.orchestrator === true);
    expect(orchestratorRows, 'two orgs sharing a project name both wore the chip').toHaveLength(1);
    expect(orchestratorRows[0]?.id, 'the wrong org wore it').toBe('TestOrg/proj/orchestrator');
  });

  /// **A decision wait keeps its seat where its own state puts it**, as the
  /// rail keeps it: a task wait is often future work and its seat can be
  /// asleep, so only a pending ask ranks a seat with the asks (the maintainer,
  /// 2026-11-03).
  it('keeps a seat holding a decision wait in its own group, and a pending ask in needs you', () => {
    const wire = withHome({
      agents: [
        agent('runner', { lifecycle: 'Running' }),
        agent('waiting'),
        agent('asked', { pending: 'question' }),
      ],
      fleet: [
        {
          project: 'proj',
          live_threads: 3,
          slots: 3,
          queue: 0,
          waiting_on_user: 1,
          attention: [
            {
              task: 't1',
              owner: 'waiting',
              subject: 'the parser',
              words: 'sign this off',
              at: { secs_since_epoch: 5, nanos_since_epoch: 0 },
            },
          ],
          rows: 1,
          misses: [],
        },
      ],
    });
    const sections = paletteRows(wire, ORCHESTRATOR);
    expect(
      sections[0]?.rows.map((row) => row.label),
      'the pending ask is the one that needs a person',
    ).toEqual(['asked']);
    expect(
      sections[1]?.rows.map((row) => row.label),
      'the wait lifted its seat out of its own group',
    ).toEqual(['runner', 'waiting']);
    const waiting = sections[1]?.rows.find((row) => row.label === 'waiting')?.detail ?? '';
    expect(waiting, 'the line says the state its lifecycle names').toContain('idle');
    expect(waiting, 'the palette has no mark, so the count must be in the line').toContain(
      '1 wait',
    );
  });

  /**
   * **The fleet grouped its own way**: the seats that want a person, the ones
   * working, the ones asleep - then forge's commands, then the doings. The
   * current project's orchestrator wears `orchestrator`, which is where the
   * cursor starts, so
   * Cmd+K then Enter lands on it.
   */
  it('groups needs-you, working, asleep, commands and doings, in order', () => {
    // The grouping IS rankOf's: an idle live session ranks as working (the
    // rail draws it so), and only a sleeping or logged-out one is asleep.
    const wire = withHome({
      agents: [
        agent('waiter', { lifecycle: 'Attention', pending: 'permission' }),
        agent('runner', { lifecycle: 'Running' }),
        agent('dozer', { lifecycle: 'Sleeping' }),
        agent('orchestrator'),
      ],
    });
    const sections = paletteRows(wire, ORCHESTRATOR);
    expect(sections.map((section) => section.title)).toEqual([
      'needs you',
      'working',
      'asleep',
      'commands',
      'doings',
    ]);
    expect(sections[0]?.rows.map((row) => row.label)).toEqual(['waiter']);
    expect(sections[0]?.rows[0]?.mark, 'a needing seat wears the needs mark').toBe('needs');
    expect(sections[1]?.rows.map((row) => row.label)).toEqual(['runner', 'orchestrator']);
    expect(sections[2]?.rows.map((row) => row.label)).toEqual(['dozer']);
    const orchestratorRow = sections[1]?.rows.find((row) => row.label === 'orchestrator');
    expect(orchestratorRow?.orchestrator, 'the orchestrator is the row the cursor starts on').toBe(
      true,
    );
    expect(orchestratorRow?.href).toBe('/session/TestOrg/proj/orchestrator');
    // The command rows are the composer's own table, whole: a command the
    // box offers cannot be missing here, and nothing extra rides along.
    const commands = sections[3]?.rows ?? [];
    expect(
      commands.map((row) => row.label),
      'the palette and the box disagree on the command set',
    ).toEqual(FORGE_COMMANDS.map((command) => command.name));
    const compact = commands.find((row) => row.label === '/compact');
    expect(compact?.text, 'a command row carries its prompt text').toBe('/compact');
    const doings = sections[4]?.rows.map((row) => row.label) ?? [];
    expect(doings).toContain('peek at the fleet');
    expect(doings).toContain('close this seat');
    const home = sections[4]?.rows.find((row) => row.label === 'go home');
    expect(home?.href, 'the home doing is a href').toBe('/');
  });

  /** A logged-out seat reads asleep, the same way a sleeping one does. */
  it('reads a logged-out seat as asleep', () => {
    const wire = withHome({ agents: [agent('gone', { lifecycle: 'LoggedOut' })] });
    const row = paletteRows(wire, ORCHESTRATOR)[0]?.rows[0];
    expect(row?.detail, 'a logged-out seat did not read asleep').toContain('asleep');
  });
});

describe('process figures', () => {
  it('reads memory in the unit the reader thinks in', () => {
    expect(memoryLabel(0)).toBe('0 B');
    expect(memoryLabel(1024)).toBe('1 KB');
    expect(memoryLabel(1024 * 1024)).toBe('1 MB');
    expect(memoryLabel(1024 * 1024 * 1024)).toBe('1.0 GB');
  });
});

describe('the monitors the strip draws', () => {
  it('keys each row by its own call and states whether it is running', () => {
    const rows = monitorRows(
      [
        {
          tool_use_id: 'm1',
          task_id: null,
          description: 'ci-watch',
          command: 'gh run watch',
          persistent: true,
          status: 'running',
          output_file: null,
          ended_at: null,
        },
        {
          tool_use_id: 'm2',
          task_id: null,
          description: 'log-tail',
          command: 'tail -f forge.log',
          persistent: false,
          status: 'timed_out',
          output_file: null,
          ended_at: null,
        },
        {
          tool_use_id: 'm3',
          task_id: null,
          description: 'done',
          command: 'true',
          persistent: false,
          status: 'completed',
          output_file: null,
          ended_at: null,
        },
      ],
      0,
    );
    expect(rows[0]).toEqual({
      id: 'm1',
      running: true,
      completed: false,
      name: 'ci-watch',
      label: 'persistent',
      command: 'gh run watch',
    });
    expect(rows[1]?.running, 'a settled monitor does not read as live').toBe(false);
    expect(rows[1]?.completed, 'a timed-out watch did not complete').toBe(false);
    expect(rows[1]?.label).toBe('timed out');
    expect(rows[2]?.completed, 'a completed watch did').toBe(true);
  });

  it('draws an age only when the record stated an instant', () => {
    const base = {
      tool_use_id: 'm1',
      task_id: null,
      description: 'ci-watch',
      command: 'gh run watch',
      persistent: false,
      output_file: null,
    };
    expect(monitorLabel({ ...base, status: 'running', ended_at: null }, 0)).toBe('running');
    expect(monitorLabel({ ...base, status: 'completed', ended_at: null }, 0)).toBe('completed');
    expect(
      monitorLabel(
        {
          ...base,
          status: 'completed',
          ended_at: { secs_since_epoch: 1_699_999_880, nanos_since_epoch: 0 },
        },
        1_700_000_000_000,
      ),
    ).toBe('completed 2m');
  });
});

/** The fixture's home with a chipped account and a usage snapshot behind it. */
const withPool = (snapshot: unknown): HomeWire =>
  withHome({
    projects: [{ ...project(), chip: { account_name: 'Acct', state: 'normal' } }],
    accounts: {
      ...homeWire.accounts,
      loading: [
        {
          display_name: 'Acct',
          state: 'ready',
          auth: 'token',
          at_cap: false,
          cooling: false,
        },
      ],
      usage: [{ display_name: 'Acct', snapshot }],
    },
  });

/** The fixture's home with `Acct` chipped in `state` and one usage snapshot. */
const withAccount = (state: ChipState, snapshot: unknown, cooling = false): HomeWire =>
  withHome({
    projects: [{ ...project(), chip: { account_name: 'Acct', state } }],
    accounts: {
      ...homeWire.accounts,
      loading: [
        {
          display_name: 'Acct',
          state: 'ready',
          auth: 'token',
          at_cap: false,
          cooling,
        },
      ],
      usage: [{ display_name: 'Acct', snapshot }],
    },
  });

/**
 * An instant built in the reader's own zone, so the clock a window draws is
 * the same assertion on any machine rather than one timezone's digits.
 */
function localInstant(
  hours: number,
  minutes: number,
  daysAhead = 0,
): {
  secs_since_epoch: number;
  nanos_since_epoch: number;
} {
  const at = new Date(2026, 9, 26 + daysAhead, hours, minutes, 0, 0);
  return { secs_since_epoch: Math.floor(at.getTime() / 1000), nanos_since_epoch: 0 };
}

/** 2026-10-26 08:00, the reader's own clock for the reset labels below. */
const FOOTER_NOW = new Date(2026, 9, 26, 8, 0, 0, 0).getTime();

describe('the rail footer', () => {
  /**
   * The pair, both sides stated whether or not they agree: a mismatch is
   * then a difference the reader sees, not the absence of a notice. The
   * `skewed` flag is that difference, stated once.
   */
  it('states the server and client protocol pair, and marks a mismatch', () => {
    const agreed = railFooter(homeWire, ORCHESTRATOR, PROTOCOL_VERSION);
    expect(agreed.versions).toMatchObject({
      serverProtocol: PROTOCOL_VERSION,
      clientProtocol: PROTOCOL_VERSION,
      skewed: false,
    });

    const oneBack = railFooter(homeWire, ORCHESTRATOR, PROTOCOL_VERSION - 1);
    expect(oneBack.versions.serverProtocol, 'the server did not state its own').toBe(
      PROTOCOL_VERSION - 1,
    );
    expect(oneBack.versions.skewed, 'a mismatch read as agreement').toBe(true);

    const early = railFooter(homeWire, ORCHESTRATOR);
    expect(early.versions.serverProtocol, 'no greeting yet claimed a protocol').toBeNull();
    expect(early.versions.skewed).toBe(false);
  });

  it('states the five figures a spend-billed account reports', () => {
    const footer = railFooter(
      withPool({
        source: 'OpenRouterKey',
        spend: { daily: 1.5, weekly: 10, monthly: 42, limit: 50 },
        balance: 12.25,
      }),
      ORCHESTRATOR,
    );
    expect(footer.figures).toEqual([
      { label: 'day', value: '$1.50', dim: false },
      { label: 'week', value: '$10.00', dim: false },
      { label: 'month', value: '$42.00', dim: false },
      { label: 'balance', value: '$12.25', dim: false },
      { label: 'cap', value: '$50.00', dim: false },
    ]);
  });

  /**
   * The three states the view this client replaced kept for a figure nobody
   * has reported: `$-` for a key that has not been probed, `not set` for one
   * with no cap to fill, and a dash when there is no snapshot at all. A
   * `$0.00` is a reading, and forge has none.
   */
  it('keeps the five rows a snapshot has not filled, rather than dropping any', () => {
    const cold = railFooter(withPool({ source: 'OpenRouterKey' }), ORCHESTRATOR);
    expect(cold.figures.map((figure) => figure.label)).toEqual([
      'day',
      'week',
      'month',
      'balance',
      'cap',
    ]);
    expect(cold.figures.map((figure) => figure.value)).toEqual([
      '$-',
      '$-',
      '$-',
      '$-',
      '\u{2014}',
    ]);

    const probed = railFooter(
      withPool({ source: 'OpenRouterKey', spend: { daily: 1, weekly: 2, monthly: 3 } }),
      ORCHESTRATOR,
    );
    expect(probed.figures.at(-1), 'an uncapped key claimed a cap').toEqual({
      label: 'cap',
      value: 'not set',
      dim: true,
    });
  });

  it('draws the windows rather than the figures for a window-billed account', () => {
    const footer = railFooter(
      withPool({
        source: 'Oauth',
        five_hour: { utilization: 68, reset_description: '1h 48m' },
        seven_day: { utilization: 24, reset_description: '2d 6h' },
      }),
      ORCHESTRATOR,
    );
    expect(footer.figures, 'a window-billed account drew money figures').toEqual([]);
    expect(footer.windows.map((window) => window.label)).toEqual(['5h', '7d']);
  });

  it('names the versions, and the newer CLI only when npm has one', () => {
    const footer = railFooter(withPool(null), ORCHESTRATOR);
    expect(footer.versions.serverForge).toBe(homeWire.forge_version_short);
    expect(footer.versions.clientProtocol, 'the protocol this app speaks').toBe(PROTOCOL_VERSION);
    expect(footer.versions.claude).toBe('1.0.0');
    expect(footer.versions.update, 'a newer claude went unstated').toBe('1.1.0');

    const level = withHome({ cli_version: { installed: '1.1.0', latest: '1.1.0' } });
    expect(
      railFooter(level, ORCHESTRATOR).versions.update,
      'an equal version claimed an update',
    ).toBeNull();
  });

  /** The account reads by its name, with the pool's own word for its health on
   * the dot beside it and nothing else: the chip's billing word is gone. */
  it('names the account and carries no billing word', () => {
    const footer = railFooter(withPool(null), ORCHESTRATOR);
    expect(footer.account).toEqual({ name: 'Acct', tone: 'ok', state: null });
  });

  /**
   * **The chip's own state drives the dot and the word.** A cooling account's
   * loading row is still `ready`, so the pool's state drew a green dot beside
   * a spent window; the chip is what says it is rate-limited.
   */
  it('draws the rate-limited state the chip names, not the loading row', () => {
    const footer = railFooter(
      withAccount(
        'rate_limited',
        {
          source: 'Oauth',
          five_hour: { utilization: 100, status: 'rejected', resets_at: localInstant(23, 10) },
        },
        true,
      ),
      ORCHESTRATOR,
      null,
      FOOTER_NOW,
    );
    expect(footer.account).toEqual({ name: 'Acct', tone: 'wait', state: 'rate limited' });
  });

  /** A project whose chip has not resolved still names the account it
   *  declares, and states the usage it has no reading for rather than a
   *  window shape it has no billing kind to choose. */
  it('names the declared account and states the usage unreported without a chip', () => {
    const footer = railFooter(homeWire, ORCHESTRATOR);
    expect(footer.account, 'a project chipping no account drew no account').toEqual({
      name: 'Acct',
      tone: 'wait',
      state: null,
    });
    expect(footer.figures).toEqual([{ label: 'usage', value: 'not reported', dim: true }]);
    expect(footer.windows, 'a billing kind nobody resolved drew plan windows').toEqual([]);
  });

  it('keeps a window the snapshot reports and places the one it does not', () => {
    const footer = railFooter(
      withPool({ source: 'Oauth', five_hour: { utilization: 68 } }),
      ORCHESTRATOR,
    );
    expect(footer.windows.map((window) => [window.label, window.text, window.dim])).toEqual([
      ['5h', '68%', false],
      ['7d', '-', true],
    ]);
  });

  /**
   * **A rate-limited account still states its windows.** This is the row
   * that read `usage / not reported` while the account was cooling: the
   * chip resolves, and each window carries its percent, the provider's mark
   * on the spent one, and the reset in the reader's own clock.
   */
  it('states both windows and their resets for a rate-limited account', () => {
    const footer = railFooter(
      withAccount(
        'rate_limited',
        {
          source: 'Oauth',
          five_hour: { utilization: 100, status: 'rejected', resets_at: localInstant(23, 10) },
          seven_day: { utilization: 42, status: 'allowed', resets_at: localInstant(9, 0, 3) },
        },
        true,
      ),
      ORCHESTRATOR,
      null,
      FOOTER_NOW,
    );
    expect(footer.figures, 'a rate-limited window account drew the not-reported row').toEqual([]);
    expect(footer.windows.map((window) => [window.label, window.text, window.atLimit])).toEqual([
      ['5h', '100%', true],
      ['7d', '42%', false],
    ]);
    expect(footer.windows.map((window) => window.reset)).toEqual([
      'resets 23:10',
      'resets Thu 09:00',
    ]);
  });

  /**
   * A window the provider itself rejects is spent even below 100% - a
   * request-count limit rather than a token one - so the mark follows the
   * status, not the percentage alone.
   */
  it('marks a window the provider rejects below its cap', () => {
    const footer = railFooter(
      withAccount('rate_limited', {
        source: 'Oauth',
        five_hour: { utilization: 80, status: 'rejected' },
      }),
      ORCHESTRATOR,
      null,
      FOOTER_NOW,
    );
    expect(footer.windows[0]?.atLimit, 'a rejected window under 100% read as clear').toBe(true);
  });

  /** A window with no reading keeps its dash and claims no mark. */
  it('marks nothing on a window nobody has reported', () => {
    const footer = railFooter(
      withPool({ source: 'Oauth', five_hour: { utilization: 68 } }),
      ORCHESTRATOR,
    );
    expect(footer.windows.map((window) => window.atLimit)).toEqual([false, false]);
  });

  /**
   * A 100% window whose reset the clock has passed has rolled: the cached
   * reading is stale, so the row claims no mark and prints no past time.
   */
  it('marks nothing once the window has rolled, and prints no past reset', () => {
    const footer = railFooter(
      withAccount('normal', {
        source: 'Oauth',
        five_hour: { utilization: 100, resets_at: localInstant(7, 0) },
      }),
      ORCHESTRATOR,
      null,
      FOOTER_NOW,
    );
    expect(footer.windows[0]?.atLimit, 'a rolled window read as spent').toBe(false);
    expect(footer.windows[0]?.reset, 'a rolled window printed its past reset').toBe('');
  });

  /**
   * **A rejected window is spent only until its stated reset passes.** A
   * cached 429 reading that outlived its reset must stop drawing the mark.
   */
  it('stops marking a rejected window once its stated reset has passed', () => {
    const footer = railFooter(
      withAccount('normal', {
        source: 'Oauth',
        five_hour: { utilization: 80, status: 'rejected', resets_at: localInstant(7, 0) },
      }),
      ORCHESTRATOR,
      null,
      FOOTER_NOW,
    );
    expect(footer.windows[0]?.atLimit, 'a rolled rejected window read as spent').toBe(false);
  });

  /**
   * A 100% window with no stated reset is not a proven cap: the walk's own
   * `is_currently_limited` needs a reset ahead, so the row claims no mark.
   */
  it('marks no cap that states no reset', () => {
    const footer = railFooter(
      withAccount('normal', { source: 'Oauth', five_hour: { utilization: 100 } }),
      ORCHESTRATOR,
      null,
      FOOTER_NOW,
    );
    expect(footer.windows[0]?.atLimit, 'a cap with no stated reset read as spent').toBe(false);
  });
});

describe('the account chip', () => {
  it('draws nothing for a project that chips no account', () => {
    expect(accountChip(homeWire, ORCHESTRATOR)).toBeNull();
    expect(accountChip(homeWire, { ...ORCHESTRATOR, project: 'nowhere' })).toBeNull();
  });

  it('reads the pool own words for the account the project would bind to', () => {
    const home = withProject({ chip: { account_name: 'Acct', state: 'normal' } });
    const view = accountChip(home, ORCHESTRATOR);
    expect(view?.name).toBe('Acct');
    expect(view?.tone, 'a pool that has not settled does not read as ready').toBe('wait');
    expect(view?.windows, 'a pool with no snapshot behind it drew windows').toEqual([]);
  });

  /**
   * A window the account is past reports above 100, and the bar stops at full
   * while the label does not: an account over its cap is the one case the row
   * has to be readable in, and a label that echoed the bar would hide it.
   */
  it('states the figure a past-cap window reports rather than the bar width', () => {
    const home = withProject({ chip: { account_name: 'Acct', state: 'normal' } });
    const over = {
      ...home,
      accounts: {
        ...home.accounts,
        usage: [
          {
            display_name: 'Acct',
            snapshot: {
              five_hour: { utilization: 101, status: 'rejected', reset_description: 'in 2h' },
            },
          },
        ],
      },
    };
    expect(accountChip(over, ORCHESTRATOR)?.windows[0]).toEqual({
      label: '5h',
      percent: 100,
      text: '101%',
      reset: 'in 2h',
      atLimit: true,
    });
  });

  /**
   * What the poller knows beyond the windows: per-key spend and the account's
   * remaining credit. Both are `Option` on the wire, so a pool that reports
   * neither draws no rows rather than zeroes.
   */
  it('draws the spend and the balance the poller reported, and neither when it did not', () => {
    const home = withProject({ chip: { account_name: 'Acct', state: 'normal' } });
    const billed = {
      ...home,
      accounts: {
        ...home.accounts,
        usage: [
          {
            display_name: 'Acct',
            snapshot: {
              spend: { daily: 1.5, weekly: 10, monthly: 42 },
              balance: 12.25,
            },
          },
        ],
      },
    };
    expect(accountChip(billed, ORCHESTRATOR)?.spend).toEqual({
      daily: '$1.50',
      weekly: '$10.00',
      monthly: '$42.00',
    });
    expect(accountChip(billed, ORCHESTRATOR)?.balance).toBe('$12.25');
    expect(accountChip(home, ORCHESTRATOR)?.spend, 'an absent spend drew as zeroes').toBeNull();
    expect(accountChip(home, ORCHESTRATOR)?.balance).toBeNull();
  });
});

/**
 * The dictation axes a session has overridden, which the composer's panel
 * reads to know what is in force.
 *
 * **They are nested under `state`, which is where the server assembles them and
 * where its own committed fixture carries them** - this file's `session` is
 * that fixture's byte-pinned copy (`salvage.test.ts`), so the path here is the
 * wire's rather than one this test invented.
 */
describe('the dictation overrides', () => {
  /**
   * The fixture's record, with the axes a session set where the wire holds them.
   * The parameter is the wire's shape, not the narrowed one: a case below feeds
   * a value this client is older than.
   */
  const withOverrides = (overrides: Record<string, unknown>): Record<string, unknown> => ({
    ...session,
    state: { ...session.state, dictate_overrides: overrides },
  });

  it("does not read the session's overrides: the axes are this client's own", () => {
    // The wire still carries them, from the `/dictate` overlay of the view
    // this client replaced, and this client captures its own audio - so the
    // axes it dictates with are held here, per seat, and the session's set
    // reaches nothing.
    const held = sessionFrom(
      withOverrides({ styling: 'casual', structure: null, context: 'email' }),
    );
    expect(
      Object.hasOwn(held, 'dictate_overrides'),
      'the record must not carry a field nothing reads',
    ).toBe(false);
  });
});

describe('the review rows the strip draws', () => {
  /** The fixture's record with a hand-built threads read laid over it. */
  const withThreads = (outcome: string, threads: unknown[] | string): SessionRecord => ({
    ...record,
    reviews: reviewsFrom({
      threads:
        outcome === 'read'
          ? { outcome: 'read', value: threads }
          : { outcome: outcome, value: threads },
      reviews: { outcome: 'read', value: [] },
    }),
  });

  const thread = (id: string, status: string, author: unknown, line: number): unknown => ({
    id,
    anchor: {
      path: 'src/a.rs',
      side: 'New',
      line,
      content_hash: '1',
      context: [],
      base_ref: 'main',
    },
    comments: [{ author, text: `${id} words`, at: '2026-01-01T00:00:00Z' }],
    status,
    created_at: '2026-01-01T00:00:00Z',
    updated_at: '2026-01-01T00:00:00Z',
  });

  /**
   * The fixture's record with the tree's own state laid over it - the branch
   * the seat is on and the git read behind the row - which is what the two
   * rows' visibility is decided on.
   */
  const tree = (
    work: Partial<SessionRecord['work']>,
    git: Partial<SessionRecord['git']> = {},
    over: Partial<SessionRecord> = {},
  ): SessionRecord => ({
    ...record,
    work: { ...record.work, ...work },
    git: {
      defaultBranch: 'main',
      worktree: null,
      ahead: null,
      base: null,
      baseError: null,
      ...git,
    },
    pr: null,
    closes: [],
    ...over,
  });

  it('shows wherever the git row shows: the two rows hide and show together', () => {
    // #2203, the maintainer's ruling: the review button is never hidden - it is visible
    // wherever the git is visible. The coupling is the pin: whatever the
    // tree's own condition decides, both rows must reach the same answer.
    const states: [string, SessionRecord][] = [
      ['a clean default branch', tree({ branch: 'main', changed: 0 })],
      [
        'a clone on main with a clean tree',
        tree({ branch: 'main', changed: 0 }, { defaultBranch: 'origin/main' }),
      ],
      [
        'a default branch holding a pull request',
        tree(
          { branch: 'main', changed: 0 },
          {},
          { pr: { number: 1203, url: 'https://example.test/pull/1203', draft: false } },
        ),
      ],
      [
        'a dirty default branch',
        tree(
          { branch: 'main', changed: 1 },
          {
            worktree: {
              files: [{ path: 'a.rs', added: 1, removed: 0, status: 'modified' }],
              totalFiles: 1,
              totalAdded: 1,
              totalRemoved: 0,
            },
          },
        ),
      ],
      ['a branch of its own', tree({ branch: 'feat/x', changed: 0 })],
      ['a tree that could not be read', tree({ branch: null, changed: null, gate: 'gone' })],
    ];
    for (const [what, held] of states) {
      expect(
        reviewRows(held) === null,
        `${what}: the review row must hide exactly when the git row does`,
      ).toBe(gitStrip(held, ORCHESTRATOR) === null);
    }
  });

  it('draws the door on a branch with nothing filed, with no thread lines', () => {
    // The half #2090 got wrong, reversed by #2203: zero threads is not a
    // reason to hide. What the row then says is the segment's own empty
    // shape - `review` on the toggle, no lines in the panel.
    expect(
      reviewRows(tree({ branch: 'feat/x', changed: 0 })),
      'a branch of its own with nothing filed drew no door',
    ).toEqual([]);
  });

  it('draws a threads read that did not land as itself, and leads with what waits', () => {
    // A failed or unnameable threads read draws one row naming the read -
    // never a hide, and never an empty panel claiming nothing is filed.
    expect(reviewRows(null), 'no record at all: nothing landed, nothing to draw').toBeNull();
    expect(
      reviewRows(withThreads('failed', 'boom')),
      'a failed read draws as itself, the reason on its own line',
    ).toEqual([
      {
        id: 'threads-read',
        state: 'failed',
        where: 'the threads read',
        words: 'boom',
        waiting: false,
        synthetic: true,
      },
    ]);
    expect(
      reviewRows(withThreads('reticulating', [])),
      "an outcome this build cannot name draws the read's own word",
    ).toEqual([
      {
        id: 'threads-read',
        state: 'unknown',
        where: 'the threads read',
        words: 'reticulating',
        waiting: false,
        synthetic: true,
      },
    ]);

    const rows = reviewRows(
      withThreads('read', [
        thread('open-one', 'Open', 'User', 4),
        thread('answered', 'Addressed', { Agent: { label: 'w1' } }, 7),
        thread('mine-again', 'Addressed', 'User', 9),
      ]),
    );
    expect(
      rows?.map((row) => row.id),
      'the waiting thread leads, the rest keep their order',
    ).toEqual(['answered', 'open-one', 'mine-again']);
    expect(rows?.[0]?.waiting).toBe(true);
    expect(rows?.[0]?.state, "the state reads in the strip's own spelling").toBe('addressed');
    expect(rows?.[0]?.where).toBe('a.rs · line 7');
    expect(rows?.[0]?.words, 'the row reads the turn a reader would be reading').toBe(
      'answered words',
    );
    expect(rows?.[1]?.waiting, 'a reviewer turn last is not waiting').toBe(false);
    expect(rows?.[0]?.synthetic, 'a thread row is not the read').toBe(false);
    expect(
      reviewRows(withThreads('read', [])),
      'a branch with neither threads nor failures',
    ).toEqual([]);
  });
});

describe('the MCP rows the strip draws', () => {
  it('states the state, and leaves the reason to the row line beneath', () => {
    expect(mcpState({ name: 'forge', status: 'failed', error: '  ' })).toBe('failed');
    expect(
      mcpState({ name: 'forge', status: 'failed', error: ' the CLI refused ' }),
      'the reason drew in the state cell as well as its own line',
    ).toBe('failed');
    expect(mcpState({ name: 'forge', status: 'connected', tools: [] })).toBe('no tools');
    expect(mcpState({ name: 'forge', status: 'connected', tools: [{}, {}] })).toBe('2 tools');
  });

  it('carries the status detail a server row draws: tools, command, reason', () => {
    const held = sessionFrom({
      ...(session as unknown as Record<string, unknown>),
      mcp: {
        error: null,
        servers: [
          {
            name: 'context7',
            status: 'connected',
            config: { type: 'stdio', command: 'npx', args: ['-y', '@upstash/context7-mcp'] },
            tools: [
              { name: 'query-docs', description: 'Ask the docs' },
              { name: 'resolve-library-id' },
            ],
          },
          {
            name: 'forge',
            status: 'failed',
            error: ' the CLI refused ',
            config: { type: 'http', url: 'https://mcp.example.test' },
          },
        ],
      },
    });

    const rows = mcpRows(held);

    expect(rows, 'one row per server').toHaveLength(2);
    expect(rows[0], 'a connected server names its tools and its backing command').toMatchObject({
      name: 'context7',
      k: 'context7 \u{b7} session',
      v: '2 tools',
      tools: ['query-docs', 'resolve-library-id'],
      command: 'npx -y @upstash/context7-mcp',
      reason: null,
      synthetic: false,
    });
    expect(rows[1], 'a failed server carries its reason and reaches its URL').toMatchObject({
      name: 'forge',
      k: 'forge \u{b7} session',
      v: 'failed',
      command: 'https://mcp.example.test',
      reason: 'the CLI refused',
    });
  });

  it('draws nothing for a session that reported nothing, and the failure for a read that failed', () => {
    const bare = sessionFrom({
      ...(session as unknown as Record<string, unknown>),
      mcp: { error: null, servers: [] },
    });
    expect(mcpRows(bare), 'no servers and no failure: no rows at all').toEqual([]);
    expect(mcpRows(null), 'a record that has not landed draws nothing').toEqual([]);

    const refused = sessionFrom({
      ...(session as unknown as Record<string, unknown>),
      mcp: { error: 'the CLI refused', servers: [] },
    });
    const rows = mcpRows(refused);
    expect(rows, 'an empty read that failed is a state of its own').toHaveLength(1);
    expect(rows[0], 'and it draws as itself, with the reason').toMatchObject({
      k: 'servers',
      v: 'failed',
      reason: 'the CLI refused',
      synthetic: true,
    });
  });

  /**
   * **A refresh that failed draws where the rows are.** The operation error
   * is a live frame - the mcp_status timeout - and a section that dropped it
   * went on drawing a list nothing had refreshed, silently (rule 25). It
   * leads the servers the last good read gave, because it is the news the
   * reader opened the panel for.
   */
  it('leads a failed refresh above the servers the last read gave', () => {
    const held = sessionFrom({
      ...(session as unknown as Record<string, unknown>),
      mcp: {
        error: null,
        servers: [{ name: 'forge', status: 'connected', tools: [] }],
      },
    });
    const next = applyUpdate(held, {
      mcp_operation_error: {
        key: ORCHESTRATOR,
        error: { server_name: null, operation: 'status', message: 'no response from the CLI' },
      },
    });

    const rows = mcpRows(next);
    expect(rows, 'the servers the read gave, and the failure above them').toHaveLength(2);
    expect(rows[0], 'the failure leads, plainly, and is no server').toMatchObject({
      k: 'servers',
      v: 'refresh failed',
      reason: 'no response from the CLI',
      synthetic: true,
    });
    expect(rows[1]?.name, 'the server the last good read gave still draws').toBe('forge');
  });

  /** A failed refresh with nothing else to draw is still a row: the section's own state. */
  it('draws a failed refresh even when no read ever landed', () => {
    const next = applyUpdate(record, {
      mcp_operation_error: {
        key: ORCHESTRATOR,
        error: { server_name: null, operation: 'status', message: 'no response from the CLI' },
      },
    });

    const rows = mcpRows(next);
    expect(rows, 'the failure is the whole section').toHaveLength(1);
    expect(rows[0]?.synthetic, 'and it is no server').toBe(true);
  });
});

describe("a seat's own connector rows", () => {
  const THREAD: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'builder' };

  /** A home whose connectors are up, so a row's value carries no state
   *  suffix unless a case takes the stream down. */
  const live = (change: Record<string, unknown> = {}): Partial<HomeWire> => ({
    connectors: {
      gotify: { connected: true },
      slack: { connected_workspaces: [['forge', true]] },
      ...change,
    },
  });

  const home = (change: Record<string, unknown> = {}) => ({
    home: withHome({ ...live(), ...change }),
    board: boardOf({
      connectors: {
        gotify: [
          { id: 'g-1', applications: ['client-alerts'], min_priority: 5, team_role: null },
          { id: 'g-2', applications: [], min_priority: null, team_role: 'builder' },
        ],
        slack: [
          { id: 's-1', workspace: 'forge', target: 'Mentions', team_role: null },
          {
            id: 's-2',
            workspace: 'forge',
            target: { Conversation: { name: 'field-notes', mode: 'All' } },
            team_role: 'builder',
          },
        ],
      },
    }),
  });

  it('reads the orchestrator the no-owner subscriptions and nothing else', () => {
    const { home: wire, board } = home();
    const rows = seatConnectorRows(wire, board, ORCHESTRATOR);

    expect(rows, 'the orchestrator owns one of each').toHaveLength(2);
    expect(rows[0], 'its gotify apps and floor, keyed by the subscription own id').toEqual({
      kind: 'gotify',
      id: 'g-1',
      key: 'client-alerts',
      value: '>=5',
    });
    expect(rows[1], 'and its slack target, the bare-string arm read by name').toEqual({
      kind: 'slack',
      id: 's-1',
      key: 'forge',
      value: 'mentions anywhere \u{b7} mentions only',
    });
  });

  it("reads a thread its own label and never the orchestrator's", () => {
    const { home: wire, board } = home();
    const rows = seatConnectorRows(wire, board, THREAD);

    expect(rows, 'the thread owns one of each').toHaveLength(2);
    expect(rows[0], 'its own gotify row: no app filter, any priority').toEqual({
      kind: 'gotify',
      id: 'g-2',
      key: 'any app',
      value: 'any priority',
    });
    expect(rows[1], 'and its own slack conversation, named and readable').toEqual({
      kind: 'slack',
      id: 's-2',
      key: 'forge',
      value: 'field-notes \u{b7} every message',
    });
  });

  it('keys by the subscription, so two subs sharing one workspace both draw', () => {
    // The live crash shape: a mentions watcher + the auto-subscribed
    // conversation in one workspace read the same drawn words, and a row
    // keyed by those words throws in dev and prod alike.
    const wire = withHome(live());
    const board = boardOf({
      connectors: {
        gotify: [],
        slack: [
          { id: 's-1', workspace: 'forge', target: 'Mentions', team_role: null },
          {
            id: 's-2',
            workspace: 'forge',
            target: { Conversation: { name: 'forge', mode: 'All' } },
            team_role: null,
          },
        ],
      },
    });

    const rows = seatConnectorRows(wire, board, ORCHESTRATOR);

    expect(rows, 'both subscriptions draw').toHaveLength(2);
    expect(new Set(rows.map((row) => row.id)).size, 'and their ids are distinct').toBe(2);
  });

  it('reads only the seat project, never another project on the home', () => {
    // The OTHER project comes FIRST on purpose: with the seat's project
    // first, a lookup that took `projects[0]` would pass this whole file.
    const wire = withHome(live());
    const board = boardWith([
      {
        ...boardProject(),
        project: { ...boardProject().project, name: 'other' },
        connectors: {
          gotify: [],
          slack: [{ id: 's-x', workspace: 'Acme', target: 'Mentions', team_role: null }],
        },
      },
      {
        ...boardProject(),
        connectors: {
          gotify: [],
          slack: [{ id: 's-1', workspace: 'forge', target: 'Mentions', team_role: null }],
        },
      },
    ]);

    const rows = seatConnectorRows(wire, board, ORCHESTRATOR);

    expect(rows, 'one row, from the seat project').toHaveLength(1);
    expect(rows[0]?.key, "another project's channel drew on this seat").toBe('forge');
  });

  it('names a slack read that failed, which is the only surface left saying so', () => {
    // `load_failed` is the boot that could not read the durable slack
    // subscriptions: the project row draws nothing, so without a row here the
    // failure would be invisible in the web client entirely.
    const failed = withHome({
      connectors: {
        gotify: { connected: true },
        slack: { connected_workspaces: [], load_failed: true },
      },
    });
    const board = boardOf({ connectors: { gotify: [], slack: [] } });

    const rows = seatConnectorRows(failed, board, ORCHESTRATOR);

    expect(rows, 'the failure draws as a row of its own').toHaveLength(1);
    expect(rows[0], 'naming what failed').toEqual({
      kind: 'slack',
      id: 'slack-load',
      key: 'slack',
      value: 'subscriptions failed to load',
    });
  });

  it('reads the direct-messages arm by name, mode and all', () => {
    const dm = withHome(live());
    const board = boardOf({
      connectors: {
        gotify: [],
        slack: [{ id: 's-1', workspace: 'forge', target: 'DirectMessages', team_role: null }],
      },
    });

    const rows = seatConnectorRows(dm, board, ORCHESTRATOR);

    expect(rows[0]?.value, 'a bare-string arm must not draw an empty key').toBe(
      'direct messages \u{b7} every message',
    );
  });

  it('says so on the row when the stream behind it is not up', () => {
    const down = withHome({
      connectors: {
        gotify: { connected: false },
        slack: { connected_workspaces: [] },
      },
    });
    const board = boardOf({
      connectors: {
        gotify: [{ id: 'g-1', applications: [], min_priority: null, team_role: null }],
        slack: [{ id: 's-1', workspace: 'forge', target: 'Mentions', team_role: null }],
      },
    });

    const rows = seatConnectorRows(down, board, ORCHESTRATOR);

    expect(rows[0]?.value, 'a disconnected gotify stream reads on its row').toBe(
      'any priority \u{b7} offline',
    );
    expect(rows[1]?.value, 'an unconnected workspace reads on its row').toBe(
      'mentions anywhere \u{b7} mentions only \u{b7} not connected',
    );
  });
});

describe("the project's schedule rows", () => {
  const NOW = 1_700_000_000_000;
  const cron = (over: Partial<CronEntry> = {}): CronEntry => ({
    id: 'c-1',
    kind: { Recurring: '0 9 * * *' },
    prompt: 'sweep the rules',
    description: 'rules sweep',
    // 27 days past NOW: the countdown in the assertions below.
    next_fire: { secs_since_epoch: 1_702_332_800, nanos_since_epoch: 0 },
    ...over,
  });

  it('names a schedule by its description and states its countdown and kind', () => {
    const board = boardOf({ crons: [cron()] });

    const rows = seatScheduleRows(board, ORCHESTRATOR, NOW);

    expect(rows, 'one schedule').toHaveLength(1);
    expect(rows[0], 'the description leads, the countdown and kind follow').toEqual({
      id: 'c-1',
      key: 'rules sweep',
      value: 'in 27d \u{b7} recurring',
    });
  });

  it("falls back to the prompt's first line, and reads a one-shot as one", () => {
    // No description at all, which is the legacy shape the fallback is for.
    const bare = cron({
      id: 'c-2',
      prompt: 'audit the plugins\nand then report',
      // `Once` carries the instant, so it crosses as an object rather than a
      // bare variant name.
      kind: { Once: { secs_since_epoch: 1_702_332_800, nanos_since_epoch: 0 } },
    });
    delete bare.description;
    const board = boardOf({ crons: [bare] });

    const rows = seatScheduleRows(board, ORCHESTRATOR, NOW);

    expect(rows[0]?.key, 'the first line of the prompt, not all of it').toBe('audit the plugins');
    expect(rows[0]?.value, 'a one-shot is a one-shot').toBe('in 27d \u{b7} one-shot');
  });

  /**
   * **A cron names the seat that created it** (`team_role`, absent for the
   * orchestrator), so the page keeps its own label's set - the same ownership
   * rule
   * the connector row applies.
   */
  it("keeps another seat's crons off this page, and this seat's own on it", () => {
    const board = boardOf({
      crons: [cron(), cron({ id: 'c-w1', description: 'the thread sweep', team_role: 'w1' })],
    });

    const orchestrator = seatScheduleRows(board, ORCHESTRATOR, NOW);
    expect(
      orchestrator.map((row) => row.key),
      "a thread's cron drew on the orchestrator's page",
    ).toEqual(['rules sweep']);

    const thread = seatScheduleRows(board, { ...ORCHESTRATOR, label: 'w1' }, NOW);
    expect(
      thread.map((row) => row.key),
      "the orchestrator's cron drew on a thread's page",
    ).toEqual(['the thread sweep']);
  });

  it('keeps two schedules reading the same words apart by their ids', () => {
    const board = boardOf({
      crons: [cron(), cron({ id: 'c-9' })],
    });

    const rows = seatScheduleRows(board, ORCHESTRATOR, NOW);

    expect(rows, 'both schedules draw').toHaveLength(2);
    expect(new Set(rows.map((row) => row.id)).size, 'with distinct ids to key by').toBe(2);
  });

  it('reads only the seat project, whatever the order on the home', () => {
    // The OTHER project comes first on purpose, so a lookup that took
    // `projects[0]` would read the wrong schedules.
    const board = boardWith([
      {
        ...boardProject(),
        project: { ...boardProject().project, name: 'other' },
        crons: [cron({ id: 'c-x', description: 'the other project' })],
      },
      { ...boardProject(), crons: [cron()] },
    ]);

    const rows = seatScheduleRows(board, ORCHESTRATOR, NOW);

    expect(rows, 'one row, from the seat project').toHaveLength(1);
    expect(rows[0]?.key, "another project's schedule drew on this seat").toBe('rules sweep');
  });
});

/**
 * **The sets the strip's panel draws** (the maintainer, 2026-10-15): the filed rounds,
 * oldest first, each with its threads' COMMENTED CODE - borrowed from the
 * branch diff while the diff still holds the spot, else the context captured
 * with the comment - and each thread's state.
 */
describe('the review sets the strip draws', () => {
  function anchored(line: number, context: string[]): Record<string, unknown> {
    return {
      path: 'src/a.rs',
      side: 'new',
      line,
      content_hash: '1',
      context,
      base_ref: 'main',
    };
  }

  function thread(
    id: string,
    reviewId: string | null,
    line: number,
    state: string,
    placed: { line: number; movedFrom: number | null } | null = null,
    commit: string | null = null,
  ): unknown {
    return {
      id,
      anchor: anchored(line, ['captured old a', 'captured old b']),
      comments: [
        { author: { kind: 'user' }, text: `the ${id} words`, at: '', review_id: reviewId },
        {
          author: { kind: 'agent', label: 'w1' },
          text: `the ${id} answer`,
          at: '',
          review_id: reviewId,
        },
      ],
      status: state,
      created_at: '2026-10-15T00:00:00Z',
      updated_at: '2026-10-15T00:00:00Z',
      commit,
      resolution:
        placed === null
          ? null
          : { state: 'placed', line: placed.line, moved_from: placed.movedFrom },
    };
  }

  function held(threads: unknown[], rounds: unknown[], files?: unknown[]): SessionRecord {
    return {
      ...record,
      reviews: {
        threads: { outcome: 'read', value: threads },
        reviews: { outcome: 'read', value: rounds },
      },
      diff: {
        ...record.diff,
        branchAhead: {
          state: 'populated',
          files: files ?? [
            {
              path: 'src/a.rs',
              oldPath: null,
              status: 'modified',
              binary: false,
              submodule: false,
              truncated: false,
              hunks: [
                {
                  oldStart: 1,
                  oldCount: 4,
                  newStart: 1,
                  newCount: 4,
                  lines: [
                    { kind: 'context', text: 'one', oldLine: 1, newLine: 1 },
                    { kind: 'context', text: 'two', oldLine: 2, newLine: 2 },
                    { kind: 'added', text: 'three', oldLine: null, newLine: 3 },
                    { kind: 'context', text: 'four', oldLine: 4, newLine: 4 },
                  ],
                },
              ],
            },
          ],
        },
      },
    } as unknown as SessionRecord;
  }

  it('reads the rounds oldest first, with their threads code and states', () => {
    const sets = reviewSets(
      held(
        [
          thread('t1', 'r1', 2, 'open', { line: 2, movedFrom: null }),
          thread('t2', 'r2', 99, 'resolved'),
        ],
        [
          { id: 'r2', number: 2, summary: 'the second round', created_at: '2026-10-15T01:00:00Z' },
          { id: 'r1', number: 1, summary: null, created_at: '2026-10-15T00:00:00Z' },
        ],
      ),
      Date.parse('2026-10-15T02:00:00Z'),
    );

    expect(
      sets?.map((set) => set.number),
      'oldest first, latest at the bottom',
    ).toEqual([1, 2]);
    expect(sets?.[1]?.summary, 'the round summary rides its set').toBe('the second round');
    expect(
      sets?.[0]?.chips,
      'and the tally chips are the review page own, only where work is',
    ).toEqual([{ state: 'open', count: 1 }]);

    const first = sets?.[0]?.threads[0];
    expect(first?.turns, 'a thread carries every turn, the answer included').toEqual([
      { author: 'you', text: 'the t1 words' },
      { author: 'w1', text: 'the t1 answer' },
    ]);
    expect(first?.code, 'the commented code is the branch diff around the resolved line').toEqual([
      'one',
      'two',
      'three',
      'four',
    ]);
    expect(first?.inDiff, 'and it is the current diff').toBe(true);

    const spanned = sets?.[1]?.threads[0];
    expect(
      spanned?.code,
      'a spot the diff no longer holds falls back to the captured context',
    ).toEqual(['captured old a', 'captured old b']);
    expect(spanned?.inDiff).toBe(false);
    expect(spanned?.state).toBe('resolved');
  });

  it('windows a moved thread where the resolution says its code sits now', () => {
    // Written at line 7, which this diff does not carry; the resolution
    // placed that content at line 4. The recorded number must not be
    // searched for in the diff - a line 7 that IS in the diff would be some
    // other code entirely, and the captured context is the fallback of a
    // thread the resolution could not place.
    const sets = reviewSets(
      held(
        [thread('t1', 'r1', 7, 'open', { line: 4, movedFrom: 7 })],
        [{ id: 'r1', number: 1, summary: null, created_at: '2026-10-15T00:00:00Z' }],
      ),
      Date.parse('2026-10-15T02:00:00Z'),
    );

    const moved = sets?.[0]?.threads[0];
    expect(moved?.code, "the excerpt is the diff at the resolution's own line").toEqual([
      'two',
      'three',
      'four',
    ]);
    expect(moved?.inDiff, 'still the current diff, found where it sits').toBe(true);
    expect(
      moved?.where,
      'and the row points where the code is, naming the move as the canvas does',
    ).toBe('a.rs \u{b7} line 4 \u{b7} moved from 7');
  });

  it('draws a commit-scoped thread from its capture, never the branch diff', () => {
    // A commit's numbering belongs to the commit's own diff: line 2 of the
    // branch diff is a different line 2.
    const sets = reviewSets(
      held(
        [thread('t1', 'r1', 2, 'open', { line: 2, movedFrom: null }, 'deadbeef')],
        [{ id: 'r1', number: 1, summary: null, created_at: '2026-10-15T00:00:00Z' }],
      ),
      Date.parse('2026-10-15T02:00:00Z'),
    );

    expect(sets?.[0]?.threads[0]?.code).toEqual(['captured old a', 'captured old b']);
    expect(sets?.[0]?.threads[0]?.inDiff).toBe(false);
  });

  it('reads the side the comment was written on, not the first number that matches', () => {
    // The removed line 4 sits above the new-side line 4; a new-side comment
    // windows the NEW line's neighbours, never the removed line sharing its
    // number.
    const files = [
      {
        path: 'src/a.rs',
        oldPath: null,
        status: 'modified',
        binary: false,
        submodule: false,
        truncated: false,
        hunks: [
          {
            oldStart: 1,
            oldCount: 5,
            newStart: 1,
            newCount: 4,
            lines: [
              { kind: 'removed', text: 'r1', oldLine: 1, newLine: null },
              { kind: 'removed', text: 'r2', oldLine: 2, newLine: null },
              { kind: 'added', text: 'a1', oldLine: null, newLine: 1 },
              { kind: 'context', text: 'c2', oldLine: 3, newLine: 2 },
              { kind: 'context', text: 'c3', oldLine: 4, newLine: 3 },
              { kind: 'context', text: 'c4', oldLine: 5, newLine: 4 },
            ],
          },
        ],
      },
    ];
    const sets = reviewSets(
      held(
        [thread('t1', 'r1', 4, 'open', { line: 4, movedFrom: null })],
        [{ id: 'r1', number: 1, summary: null, created_at: '2026-10-15T00:00:00Z' }],
        files,
      ),
      Date.parse('2026-10-15T02:00:00Z'),
    );

    expect(sets?.[0]?.threads[0]?.code, 'the new-side line 4, not the removed one').toEqual([
      'c2',
      'c3',
      'c4',
    ]);
  });

  it('draws a failed read as one set naming the failure, at rest', () => {
    const failed: SessionRecord = {
      ...held([], []),
      reviews: {
        threads: { outcome: 'failed', value: 'the read timed out' },
        reviews: { outcome: 'read', value: [] },
      },
    };

    const sets = reviewSets(failed, Date.parse('2026-10-15T02:00:00Z'));

    expect(sets, 'a failed read is a set of its own, never no sets').toHaveLength(1);
    expect(sets?.[0]?.number, 'the read itself, not a round').toBe(0);
    expect(sets?.[0]?.threads[0]?.turns, 'with the reason on its one turn').toEqual([
      { author: '', text: 'the read timed out' },
    ]);
  });
});

/**
 * The rail's engine words are labels of the stored values, not the values
 * themselves: `cli` draws `CLI`. A word this build does not know is drawn as
 * itself rather than dropped, the way the record's engine crosses.
 */
describe('the engine label', () => {
  it('names the stored engines and leaves an unknown word as itself', () => {
    expect(engineLabel('cli')).toBe('CLI');
    expect(engineLabel('forge')).toBe('Forge');
    expect(engineLabel('some-future-engine')).toBe('some-future-engine');
  });
});
