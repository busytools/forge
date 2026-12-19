import { describe, expect, it } from 'vitest';

import { boardWire, homeWire } from '../dev/fixture.data';
import type { BoardWire } from '../wire/board';
import type { BoardRow, HomeWire, Marks, Task, TaskStatus, TaskLinkWire } from '../wire/home';
import { agedRow } from './clock';
import {
  applyMoves,
  boardView,
  blockerNote,
  fmtSecs,
  landed,
  lookAsk,
  rowDoors,
  waitAsk,
  waitAskWords,
  waitSentence,
} from './view';
import { windowView } from './window';

function task(id: string, subject: string, status: TaskStatus, over: Partial<Task> = {}): Task {
  return {
    id,
    project_name: 'proj',
    subject,
    active_form: null,
    detail: null,
    status,
    kind: 'finite',
    owner: null,
    parent: null,
    waiting_on: null,
    request: null,
    estimate: null,
    cadence: null,
    rank: null,
    verify: null,
    links: [],
    evidence: null,
    version: 0,
    archived_at: null,
    created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
    updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
    ...over,
  };
}

function marks(over: Partial<Marks> = {}): Marks {
  return {
    ready: false,
    in_review: false,
    overdue: false,
    stale: false,
    to_close: false,
    ...over,
  };
}

function row(task: Task, over: Partial<BoardRow> = {}): BoardRow {
  return {
    task,
    worked_secs: 0,
    updated_secs_ago: 0,
    owner_live: true,
    wait_secs: null,
    marks: marks(),
    rollup: null,
    parent_subject: null,
    blocks: [],
    history: [],
    history_total: 0,
    ...over,
  };
}

function wireWith(rows: BoardRow[]): { home: HomeWire; board: BoardWire } {
  const first = boardWire.projects[0];
  if (first === undefined) throw new Error('the fixture holds no project');
  return {
    home: homeWire,
    board: { ...boardWire, projects: [{ ...first, rows, rows_total: rows.length }] },
  };
}

describe("one project's board", () => {
  /**
   * Cards file into lanes, one lane per state, in the queue's own order
   * inside each: rank first, then creation, so an unranked row sorts after
   * the ranked ones - the order an orchestrator dispatches from is the order a lane
   * shows. A child carries its epic's subject, and a row waiting on the
   * reader sits in the waiting lane like any other waiting row.
   */
  it('files cards into lanes, rank order inside each', () => {
    const wire = wireWith([
      row(task('late', 'late epic', 'pending', { rank: 5 })),
      row(task('early', 'early epic', 'pending', { rank: 1 })),
      row(task('child', 'a child', 'in_progress', { parent: 'early' })),
      row(
        task('dep', 'a dependency', 'waiting', {
          waiting_on: { kind: 'dependency', detail: null, on: ['other'], verification: false },
        }),
      ),
      row(
        task('ask', 'a question', 'waiting', {
          waiting_on: { kind: 'user', detail: null, on: [], verification: false },
        }),
      ),
    ]);

    const view = boardView(wire.home, wire.board, 'TestOrg', 'proj');
    const lane = (key: string) => view.lanes.find((entry) => entry.key === key);
    // Every LIVE state has its lane, in the order the board draws them: the
    // pool leads, then the lane that wants the reader, then the work. A
    // terminal row leaves the bulk board at once - the archived toggle
    // reads finished work.
    expect(view.lanes.map((entry) => entry.name)).toEqual(['Backlog', 'Waiting', 'In progress']);
    expect(lane('in_progress')?.cards.map((card) => card.id)).toEqual(['child']);
    expect(lane('in_progress')?.cards[0]?.epic).toBe('early epic');
    expect(lane('pending')?.cards.map((card) => card.id)).toEqual(['early', 'late']);
    // A decision wait is a waiting row like any other in the lane; the
    // strip is where the reader acts on it.
    expect(lane('waiting')?.cards.map((card) => card.id)).toEqual(['dep', 'ask']);
    expect(view.waiting.map((entry) => entry.id)).toEqual(['ask']);
  });

  /**
   * **The header's `running` is the In progress lane.** The read took the
   * first lane's count, which is Backlog's: the header said "24 running"
   * while ten rows ran. The state the word names is the one it counts.
   */
  /**
   * **The header carries the server's live count beside the drawn one.** A
   * capped read sends fewer rows than the project holds, and `rows_total` is
   * the only fact that says so; a payload without it (an older server) reads
   * as the rows it sent.
   */
  it('carries the server row total, falling back to the drawn count', () => {
    const held = wireWith([row(task('a', 'a row', 'pending'))]);
    expect(boardView(held.home, held.board, 'TestOrg', 'proj').read.rowsTotal).toBe(1);

    const first = held.board.projects[0];
    if (first === undefined) throw new Error('the fixture holds no project');
    const capped = { ...held.board, projects: [{ ...first, rows_total: 120 }] };
    const view = boardView(held.home, capped, 'TestOrg', 'proj');
    expect(view.read.rows, 'the drawn count is the rows it read').toBe(1);
    expect(view.read.rowsTotal, 'the header lost the server total').toBe(120);
  });

  it("counts the header's running from the in-progress lane", () => {
    const wire = wireWith([
      row(task('p1', 'queued', 'pending')),
      row(task('p2', 'queued too', 'pending')),
      row(task('r1', 'running', 'in_progress')),
      row(task('r2', 'also running', 'in_progress')),
      row(task('r3', 'and this one', 'in_progress')),
    ]);

    const view = boardView(wire.home, wire.board, 'TestOrg', 'proj');
    expect(view.read.rows).toBe(5);
    expect(view.read.running, 'the header counted the backlog as running').toBe(3);
  });

  /**
   * **A parent's own tasks, for the row's page**: the children in the
   * queue's order, each labelled with its lane's word, and a child carries
   * its parent's id so the jump has somewhere to land.
   */
  it("lists a parent's own tasks in the queue's order", () => {
    const wire = wireWith([
      row(task('epic', 'the epic', 'pending')),
      row(task('late', 'b child', 'in_progress', { parent: 'epic', rank: 2 })),
      row(task('early', 'a child', 'waiting', { parent: 'epic', rank: 1 })),
      row(task('loose', 'no parent', 'pending')),
    ]);
    const view = boardView(wire.home, wire.board, 'TestOrg', 'proj');
    const cards = view.lanes.flatMap((lane) => lane.cards);
    const epic = cards.find((card) => card.id === 'epic');
    expect(epic?.children.map((child) => child.id)).toEqual(['early', 'late']);
    expect(epic?.children[0]?.label).toBe('Waiting \u{b7} a child');
    const child = cards.find((card) => card.id === 'early');
    expect(child?.epicId).toBe('epic');
    expect(child?.epic).toBe('the epic');
    expect(cards.find((card) => card.id === 'loose')?.epicId).toBeNull();
  });

  /**
   * The waiting section carries the rows that wait on the READER - a
   * verification and a question alike - with the facts the action needs.
   */
  it('gathers the rows waiting on the reader', () => {
    const wire = wireWith([
      row(
        task('verify', 'a look', 'waiting', {
          verify: 'user',
          waiting_on: { kind: 'user', detail: 'the mock', on: [], verification: true },
        }),
        // An epic with two of its four children still open: the strip has to
        // carry that, because the core refuses the approve over it.
        { updated_secs_ago: 2_400, wait_secs: 2_400, rollup: [2, 4] },
      ),
      row(
        task('ask', 'a question', 'waiting', {
          waiting_on: { kind: 'user', detail: 'which shape', on: [], verification: false },
        }),
      ),
      row(
        task('dep', 'a dependency', 'waiting', {
          waiting_on: { kind: 'dependency', detail: null, on: ['other'], verification: false },
        }),
      ),
      row(task('run', 'running', 'in_progress')),
      // The epic's four children: two the close still waits on, two it does
      // not. The hold is counted from these rows, not from the rollup.
      row(task('c1', 'first child', 'in_progress', { parent: 'verify' })),
      row(task('c2', 'second child', 'pending', { parent: 'verify' })),
      row(task('c3', 'third child', 'completed', { parent: 'verify' })),
      row(task('c4', 'fourth child', 'canceled', { parent: 'verify' })),
    ]);

    const view = boardView(wire.home, wire.board, 'TestOrg', 'proj');
    expect(view.waiting.map((entry) => entry.id)).toEqual(['verify', 'ask']);
    expect(view.waiting[0]?.verification).toBe(true);
    expect(view.waiting[0]?.age).toBe('40m');
    expect(view.waiting[1]?.verification).toBe(false);
    // The children a root still waits on ride the strip's own row: an approve
    // offered over them is a press the core refuses.
    expect(view.waiting[0]?.open, 'the open children did not reach the strip').toBe(2);
    expect(view.waiting[0]?.rollup).toBe('2/4');
    // A row with no children at all can complete, so nothing is held.
    expect(view.waiting[1]?.open).toBe(0);
    expect(view.waiting[1]?.rollup).toBeNull();
  });

  /**
   * **One ask, one age.** The strip, the NEEDS YOU card and the chip read
   * the server's anchored wait figure, advanced from the row's own landing.
   * A page whose clock is days from the server's draws the same age in both
   * places; comparing the page's clock with the wait's absolute instant
   * would split one ask into two ages on one page.
   */
  it('draws one wait age on the strip and the card under a skewed clock', () => {
    const serverNow = 1_700_000_000;
    const waitSince = serverNow - 600;
    const skewedNow = serverNow + 3 * 86_400;
    const waited = row(
      task('ask', 'a question', 'waiting', {
        waiting_on: {
          kind: 'user',
          detail: 'which shape',
          on: [],
          verification: false,
          since: { secs_since_epoch: waitSince, nanos_since_epoch: 0 },
        },
      }),
      { wait_secs: 600 },
    );
    // The row landed a minute ago on the page's own clock, which is three
    // days ahead of the server's; its wait is ten minutes old.
    const aged = agedRow(waited, skewedNow + 60, skewedNow * 1_000);
    const wire = wireWith([aged]);
    const strip = boardView(wire.home, wire.board, 'TestOrg', 'proj').waiting[0];
    const card = windowView(wire.board, 'TestOrg', 'proj', skewedNow + 60).needs[0];
    expect(strip?.age).toBe('11m');
    expect(card?.age, 'the strip and the card split one ask into two ages').toBe('11m');

    // A server older than the field leaves `wait_secs` null; the fallback is
    // the page's clock against the wait's own start on every surface, so the
    // two still agree, even though that path is not skew-proof. The page's
    // clock sits within the wait band here, so view.ts's hour figure and
    // window.ts's day figure do not split.
    const oldWire = wireWith([agedRow({ ...waited, wait_secs: null }, serverNow + 60, 0)]);
    const oldStrip = boardView(oldWire.home, oldWire.board, 'TestOrg', 'proj', serverNow + 60)
      .waiting[0];
    const oldCard = windowView(oldWire.board, 'TestOrg', 'proj', serverNow + 60).needs[0];
    expect(oldStrip?.age, 'the degraded fallback differs between the strip and the card').toBe(
      oldCard?.age,
    );
  });

  /**
   * A verification wait belongs to the row's OWN gate (#2423): the strip
   * and the chip show a look only where the row carries `verify: 'user'`,
   * so a park left behind by an inherited epic gate reads as a plain wait
   * rather than claiming the reader owes a look.
   */
  it('keeps a verification park without an own gate out of the reader strip', () => {
    const wire = wireWith([
      row(
        task('own', 'a minted look', 'waiting', {
          verify: 'user',
          waiting_on: { kind: 'user', detail: null, on: [], verification: true },
        }),
      ),
      row(
        task('inherited', 'an inherited park', 'waiting', {
          waiting_on: { kind: 'user', detail: null, on: [], verification: true },
        }),
      ),
    ]);

    const view = boardView(wire.home, wire.board, 'TestOrg', 'proj');
    expect(view.waiting.map((entry) => entry.id)).toEqual(['own']);
    const cards = view.lanes.flatMap((lane) => lane.cards);
    const chips = (id: string) => cards.find((card) => card.id === id)?.chips ?? [];
    expect(chips('own').map((chip) => chip.label)).toContain('waiting on you');
    expect(
      chips('inherited').map((chip) => chip.label),
      'an inherited park claimed the reader',
    ).not.toContain('waiting on you');
    expect(
      chips('inherited').map((chip) => chip.label),
      'and it reads as the plain wait it is, not as no wait at all',
    ).toEqual(['waiting']);
  });

  /**
   * **What the hold counts, and over what.** The core refuses a root's close
   * only while a child is NOT TERMINAL (`Completed | Failed | Canceled`), and
   * only a root's completion closes a tree at all - so the held set is the
   * root's non-terminal children, not "everything the rollup has not counted
   * as done".
   */
  it('holds a root for the children the core would still refuse over', () => {
    const child = (id: string, status: TaskStatus, parent: string | null) =>
      row(task(id, id, status, { parent }));
    const wire = wireWith([
      row(task('epic', 'the epic', 'pending')),
      child('done', 'completed', 'epic'),
      // A canceled child is terminal: the core accepts the epic's close, and
      // the strip must not draw a hold the core would contradict.
      child('gone', 'canceled', 'epic'),
      // A child with children of its own is still nobody the close counts.
      child('mid', 'waiting', 'epic'),
    ]);

    const view = boardView(wire.home, wire.board, 'TestOrg', 'proj');
    // Two live children draw; the terminal ones are off the bulk board.
    expect(view.lanes.flatMap((lane) => lane.cards).length).toBe(2);
    // Nothing is in the strip here; the hold's numbers are what this pins, so
    // they are read off a root put in the gate.
    const gated = wireWith([
      row(
        task('epic2', 'the epic', 'waiting', {
          verify: 'user',
          waiting_on: { kind: 'user', detail: null, on: [], verification: true },
        }),
        { rollup: [1, 3] },
      ),
      child('done2', 'completed', 'epic2'),
      child('gone2', 'failed', 'epic2'),
      child('open2', 'in_progress', 'epic2'),
    ]);
    const held = boardView(gated.home, gated.board, 'TestOrg', 'proj').waiting[0];
    expect(held?.open, 'a failed child was counted as one the close waits on').toBe(1);
    expect(held?.rollup).toBe('1/3');
    expect(held?.root).toBe(true);

    // And a CHILD in the gate is never held: its approval closes no tree.
    const asChild = wireWith([
      row(task('root3', 'the root', 'pending')),
      row(
        task('kid', 'a child', 'waiting', {
          parent: 'root3',
          verify: 'user',
          waiting_on: { kind: 'user', detail: null, on: [], verification: true },
        }),
        { rollup: [0, 1] },
      ),
      child('grand', 'pending', 'kid'),
    ]);
    const childRow = boardView(asChild.home, asChild.board, 'TestOrg', 'proj').waiting[0];
    expect(childRow?.root, 'a child row read as a root').toBe(false);
    expect(childRow?.open, 'a child counted children the close never waits on').toBe(1);
  });

  /**
   * The orchestrator's attested completion and the user's own reserved pick are
   * named in words on the card (#2423/B, /C).
   */
  it('marks a reserved pick in words', () => {
    const wire = wireWith([row(task('r', 'a reserved pick', 'pending', { reserved: 'user' }))]);
    const cards = boardView(wire.home, wire.board, 'TestOrg', 'proj').lanes.flatMap(
      (lane) => lane.cards,
    );
    expect(cards.find((card) => card.id === 'r')?.chips.map((chip) => chip.label)).toContain(
      'reserved for you',
    );
  });

  /** The marks become words, and the wait's kind decides the chip. */
  it('words the marks and the wait', () => {
    const wire = wireWith([
      row(
        task('t1', 'over', 'in_progress', {
          estimate: { words: '1d', secs: 86_400 },
        }),
        { worked_secs: 90_000, updated_secs_ago: 7_200, marks: marks({ overdue: true }) },
      ),
      row(
        task('t2', 'waits', 'waiting', {
          waiting_on: { kind: 'resource', detail: null, on: [], verification: false },
        }),
        { updated_secs_ago: 18_000, wait_secs: 18_000, marks: marks({ overdue: true }) },
      ),
      row(
        task('t3', 'very over', 'in_progress', {
          estimate: { words: '1h', secs: 3_600 },
        }),
        { worked_secs: 9_000 },
      ),
    ]);

    const view = boardView(wire.home, wire.board, 'TestOrg', 'proj');
    const cards = view.lanes.flatMap((lane) => lane.cards);
    const card = (id: string) => cards.find((entry) => entry.id === id);
    const over = card('t1');
    expect(over?.time, 'the measure line keeps the space before the slash').toBe('worked 25h / 1d');
    expect(over?.estimate).toBe('1d');
    expect(over?.chips.map((chip) => chip.label)).toEqual(['overdue']);
    // Past the estimate the measure takes a tone; past 1.5x it is the loud one.
    expect(over?.ratio).toBe(1);
    expect(over?.tone).toBe('over');
    expect(card('t3')?.tone).toBe('bad');
    expect(card('t3')?.ratio).toBe(1);
    const waits = card('t2');
    expect(waits?.chips.map((chip) => chip.label)).toEqual(
      expect.arrayContaining(['waiting on a resource', 'waiting 5h']),
    );
  });

  it('chips a multi-blocker wait as a count and leaves a single blocker as on row', () => {
    const wire = wireWith([
      row(
        task('multi', 'waits on three', 'waiting', {
          waiting_on: {
            kind: 'dependency',
            detail: null,
            on: ['a', 'b', 'c'],
            verification: false,
          },
        }),
      ),
      row(
        task('single', 'waits on one', 'waiting', {
          waiting_on: { kind: 'dependency', detail: null, on: ['a'], verification: false },
        }),
      ),
    ]);
    const cards = boardView(wire.home, wire.board, 'TestOrg', 'proj').lanes.flatMap(
      (lane) => lane.cards,
    );
    const chips = (id: string) => cards.find((card) => card.id === id)?.chips ?? [];
    expect(chips('multi')).toEqual([{ label: 'on 3 rows', tone: 'warn' }]);
    expect(chips('single')).toEqual([{ label: 'on a', tone: 'warn' }]);
  });

  it('adds a blue blocks chip only when the row blocks something', () => {
    const wire = wireWith([
      row(
        task('many', 'blocks two', 'waiting', {
          waiting_on: { kind: 'dependency', detail: null, on: ['a', 'b'], verification: false },
        }),
        {
          wait_secs: 7_200,
          marks: marks({ overdue: true, in_review: true }),
          blocks: ['w1', 'w2'],
        },
      ),
      row(task('one', 'blocks one', 'in_progress'), { blocks: ['w3'] }),
      row(task('none', 'blocks none', 'in_progress')),
    ]);
    const cards = boardView(wire.home, wire.board, 'TestOrg', 'proj').lanes.flatMap(
      (lane) => lane.cards,
    );
    const chips = (id: string) => cards.find((card) => card.id === id)?.chips ?? [];
    expect(chips('many')).toEqual([
      { label: 'on 2 rows', tone: 'warn' },
      { label: 'waiting 2h', tone: 'bad' },
      { label: 'blocks 2', tone: 'blue', title: '2 rows wait on this one' },
      { label: 'in review', tone: 'blue' },
    ]);
    expect(chips('one')).toEqual([
      { label: 'blocks 1', tone: 'blue', title: '1 row waits on this one' },
    ]);
    expect(chips('none')).toEqual([]);
  });

  it('words a dependency wait sentence by its blocker count', () => {
    const wait = (on: string[]) =>
      task('w', 'a wait', 'waiting', {
        waiting_on: { kind: 'dependency', detail: null, on, verification: false },
      });
    expect(waitSentence(wait(['a', 'b', 'c']))).toBe('Waiting on 3 tasks.');
    expect(waitSentence(wait(['a']))).toBe('Waiting on a.');
    expect(waitSentence(wait([]))).toBe('Waiting on another row.');
  });

  it('words how many blockers must end before a row is released', () => {
    expect(blockerNote(2)).toBe('both must end before this row is released');
    expect(blockerNote(3)).toBe('all three must end before this row is released');
    expect(blockerNote(4)).toBe('all 4 must end before this row is released');
  });

  it('resolves doors only against the drawn cards and falls back to the raw id', () => {
    const fleet = { org: 'TestOrg', project: 'proj', label: 'fleet' };
    const wire = wireWith([
      row(task('b1', 'the board read', 'in_progress', { owner: fleet }), {
        blocks: ['w1', 'gone'],
      }),
      row(task('b2', 'the store split', 'pending')),
      row(task('b3', 'an ended row', 'completed')),
      row(
        task('w1', 'wire the multi-blocker wait', 'waiting', {
          waiting_on: {
            kind: 'dependency',
            detail: null,
            on: ['b1', 'b3', 'ghost'],
            verification: false,
          },
        }),
      ),
    ]);
    const cards = boardView(wire.home, wire.board, 'TestOrg', 'proj').lanes.flatMap(
      (lane) => lane.cards,
    );
    const card = (id: string) => cards.find((entry) => entry.id === id);
    expect(card('w1')?.blockers).toEqual([
      { id: 'b1', label: 'In progress \u{b7} the board read', who: 'fleet', opens: true },
      { id: 'b3', label: 'b3', who: null, opens: false },
      { id: 'ghost', label: 'ghost', who: null, opens: false },
    ]);
    expect(card('b1')?.blocks).toEqual([
      { id: 'w1', label: 'Waiting \u{b7} wire the multi-blocker wait', who: null, opens: true },
      { id: 'gone', label: 'gone', who: null, opens: false },
    ]);
    expect(card('b2')?.blocks).toEqual([]);
  });

  it('resolves row doors only by exact id against the drawn lanes', () => {
    const fleet = { org: 'TestOrg', project: 'proj', label: 'fleet' };
    const rows = [
      row(task('b1', 'the board read', 'in_progress', { owner: fleet })),
      row(task('b10', 'a longer id', 'pending')),
      row(task('c1', 'an ended row', 'completed')),
      row(task('w1', 'wire the multi-blocker wait', 'waiting')),
    ];
    expect(rowDoors(['b1', 'b', 'b10', 'c1', 'ghost'], rows)).toEqual([
      { id: 'b1', label: 'In progress \u{b7} the board read', who: 'fleet', opens: true },
      { id: 'b', label: 'b', who: null, opens: false },
      { id: 'b10', label: 'Backlog \u{b7} a longer id', who: null, opens: true },
      { id: 'c1', label: 'c1', who: null, opens: false },
      { id: 'ghost', label: 'ghost', who: null, opens: false },
    ]);
    expect(rowDoors([], rows)).toEqual([]);
    expect(rowDoors(['b1'], [])).toEqual([{ id: 'b1', label: 'b1', who: null, opens: false }]);
  });

  /** **The lanes and the doors name a lane from the same table**: a lane
   *  rename moves the heading and every door together. */
  it("labels every drawn lane's doors with the lane's own name", () => {
    const rows = [
      row(task('p1', 'a queued row', 'pending')),
      row(task('w1', 'a waiting row', 'waiting')),
      row(task('r1', 'a running row', 'in_progress')),
    ];
    const wire = wireWith(rows);
    const view = boardView(wire.home, wire.board, 'TestOrg', 'proj');
    for (const lane of view.lanes) {
      const card = lane.cards[0];
      expect(card, `no card in ${lane.key}`).toBeDefined();
      const door = rowDoors([card?.id ?? ''], rows)[0];
      expect(door?.label, `the door label drifts from the ${lane.key} lane name`).toBe(
        `${lane.name} \u{b7} ${card?.subject}`,
      );
    }
  });

  /**
   * **An orchestrator wait names the orchestrator, and its question is the
   * ask.** It is not the reader's to answer, so it stays out of the waiting
   * strip; the row page leads with the question rather than making the
   * orchestrator parse it out of prose. A questionless one is the hand-over
   * shape, custody of the cut held to its merge or close, and the state
   * sentence says so rather than claiming an answer is owed.
   */
  it('words an orchestrator wait', () => {
    const orchestrator = task('orchestrator', 'blocked', 'waiting', {
      waiting_on: {
        kind: 'orchestrator',
        detail: null,
        question: 'ship the additive shape?',
        on: [],
        verification: false,
      },
    });
    const wire = wireWith([
      row(orchestrator, {
        updated_secs_ago: 18_000,
        wait_secs: 18_000,
        marks: marks({ overdue: true }),
      }),
    ]);
    const view = boardView(wire.home, wire.board, 'TestOrg', 'proj');
    const card = view.lanes
      .flatMap((lane) => lane.cards)
      .find((entry) => entry.id === 'orchestrator');
    expect(card?.chips.map((chip) => chip.label)).toEqual(
      expect.arrayContaining(['waiting on the orchestrator', 'waiting 5h']),
    );
    expect(view.waiting.map((entry) => entry.id)).not.toContain('orchestrator');
    expect(waitSentence(orchestrator)).toBe("Waiting on the orchestrator's answer.");
    expect(waitAsk(orchestrator)).toBe('ship the additive shape?');
    // With no question the existing detail path still leads.
    const detailOnly = task('lead2', 'blocked too', 'waiting', {
      waiting_on: {
        kind: 'orchestrator',
        detail: 'the why it is blocked',
        question: null,
        on: [],
        verification: false,
      },
    });
    expect(waitAsk(detailOnly)).toBe('the why it is blocked');
    expect(
      waitSentence(detailOnly),
      'a questionless orchestrator wait is a hand-over, not an answer owed',
    ).toBe('Handed over to the orchestrator, waiting on the cut to land.');
  });

  /**
   * **A look leads with its approve sentence**, naming the artifact it points
   * at - never the row's detail, which on a finished cut can be a ledger.
   */
  it('leads a look with the approve sentence and its artifact', () => {
    const look = task('look', 'the row subject', 'waiting', {
      detail: 'the whole ledger',
      verify: 'user',
      links: [
        {
          kind: 'pr',
          label: 'PR #3475',
          target: 'https://github.com/busytools/forge/pull/3475',
        },
      ],
      waiting_on: {
        kind: 'user',
        detail: null,
        on: [],
        verification: true,
      },
    });
    expect(lookAsk(look)).toBe('Approve PR #3475 or say what to change');
    expect(waitAskWords(look), 'the look never words with the row detail').toBe(
      'Approve PR #3475 or say what to change',
    );
    expect(waitAsk(look)).toBe('Approve PR #3475 or say what to change');
  });

  /**
   * **A user ask leads with its request question**, trimmed, before the
   * wait's detail and the row's detail.
   */
  it('leads a user ask with the request question', () => {
    const ask = task('ask', 'the row subject', 'waiting', {
      detail: 'row detail',
      waiting_on: {
        kind: 'user',
        detail: 'why it needs you',
        on: [],
        verification: false,
      },
      request: {
        kind: 'decision',
        question: '  Open them?  ',
        options: ['Open them', 'Not now'],
      },
    });
    expect(waitAsk(ask)).toBe('Open them?');
  });

  /**
   * **An answered question is not the ask of a newer wait.** A decision ask
   * whose row was answered still carries its old `request`; once the row
   * waits on a dependency or a questionless orchestrator hand-over, the
   * stale question must not lead its words.
   */
  it('never shows a stale answered question on a non-user wait', () => {
    const answered: NonNullable<Task['request']> = {
      kind: 'decision',
      question: 'Ship the mock?',
      options: [],
    };
    const dependency = task('dep', 'the row subject', 'waiting', {
      detail: null,
      request: answered,
      waiting_on: {
        kind: 'dependency',
        detail: '  blocked on the parser  ',
        on: ['parser'],
        verification: false,
      },
    });
    expect(waitAsk(dependency), 'a dependency wait led with the answered question').toBe(
      'blocked on the parser',
    );

    const handover = task('handover', 'the row subject', 'waiting', {
      detail: '  the row brief  ',
      request: answered,
      waiting_on: {
        kind: 'orchestrator',
        detail: null,
        question: null,
        on: [],
        verification: false,
      },
    });
    expect(waitAsk(handover), 'a hand-over wait led with the answered question').toBe(
      'the row brief',
    );

    const bare = task('bare', 'the row subject', 'waiting', {
      detail: null,
      request: answered,
      waiting_on: {
        kind: 'dependency',
        detail: null,
        on: ['parser'],
        verification: false,
      },
    });
    expect(
      waitAsk(bare),
      'a wait with no detail led with the answered question instead of the state sentence',
    ).toBe('Waiting on parser.');
    const bareHandover = task('bare-handover', 'the row subject', 'waiting', {
      detail: null,
      request: answered,
      waiting_on: {
        kind: 'orchestrator',
        detail: null,
        question: null,
        on: [],
        verification: false,
      },
    });
    expect(waitAsk(bareHandover), 'a bare hand-over led with the answered question').toBe(
      'Handed over to the orchestrator, waiting on the cut to land.',
    );

    const orchestratorQuestion = task('orchestrator-question', 'the row subject', 'waiting', {
      detail: null,
      request: answered,
      waiting_on: {
        kind: 'orchestrator',
        detail: null,
        question: 'ship the additive shape?',
        on: [],
        verification: false,
      },
    });
    expect(
      waitAsk(orchestratorQuestion),
      'a question-bearing orchestrator wait led with the retained request instead of its own question',
    ).toBe('ship the additive shape?');

    for (const stale of [dependency, handover, bare, bareHandover, orchestratorQuestion]) {
      expect(waitAskWords(stale), 'the old question survived the wait change').not.toContain(
        'Ship the mock?',
      );
    }
  });

  /**
   * **The ask words fall through in order**: a blank request question to the
   * wait's detail, a blank wait detail to the row's detail, then the trimmed
   * subject for a wait on the user, and nothing at all to the state's
   * sentence.
   */
  it('falls through request question, wait detail, task detail, subject, then the state sentence', () => {
    const wait = (detail: string | null) => ({
      kind: 'user' as const,
      detail,
      on: [],
      verification: false,
    });
    const blankQuestion = task('q1', 'subject', 'waiting', {
      detail: 'row detail',
      waiting_on: wait('  wait detail  '),
      request: { kind: 'decision', question: '   ', options: [] },
    });
    expect(waitAsk(blankQuestion), 'a blank request question falls to the wait detail').toBe(
      'wait detail',
    );
    const blankWaitDetail = task('q2', 'subject', 'waiting', {
      detail: '  row detail  ',
      waiting_on: wait('   '),
    });
    expect(waitAsk(blankWaitDetail)).toBe('row detail');
    const subjectOnly = task('q3', '  the parser  ', 'waiting', {
      detail: '   ',
      waiting_on: wait('   '),
    });
    expect(waitAsk(subjectOnly), 'a subject-only user wait falls to the subject').toBe(
      'the parser',
    );
    const blankAll = task('q4', '   ', 'waiting', {
      detail: '   ',
      waiting_on: wait(null),
    });
    expect(waitAsk(blankAll), 'nothing stated falls to the state sentence').toBe(
      'A decision is waiting on you.',
    );
  });

  /**
   * **The shared fixture table**: the client's ask words match the server's
   * `attention_words` example rows verbatim, so the ask mark and the board
   * strip cannot drift.
   */
  it("the ask words follow the server's example table", () => {
    const look = (
      id: string,
      subject: string,
      detail: string | null,
      links: TaskLinkWire[],
      request: NonNullable<Task['request']> | null = null,
    ): Task =>
      task(id, subject, 'waiting', {
        detail,
        verify: 'user',
        links,
        waiting_on: {
          kind: 'user',
          detail: null,
          on: [],
          verification: true,
        },
        request,
      });
    const ask = (
      id: string,
      subject: string,
      detail: string | null,
      waitingDetail: string | null,
      request: NonNullable<Task['request']> | null,
    ): Task =>
      task(id, subject, 'waiting', {
        detail,
        waiting_on: {
          kind: 'user',
          detail: waitingDetail,
          on: [],
          verification: false,
        },
        request,
      });
    const cases: [string, Task, string][] = [
      [
        'look-pr',
        look('look-pr', 'task board waits', 'the whole ledger', [
          {
            kind: 'pr',
            label: 'PR #3475',
            target: 'https://github.com/busytools/forge/pull/3475',
          },
        ]),
        'Approve PR #3475 or say what to change',
      ],
      [
        'look-url',
        look('look-url', 'board mock', null, [
          {
            kind: 'path',
            label: null,
            target: 'https://example.test/mocks/board.html',
          },
        ]),
        'Approve board.html or say what to change',
      ],
      [
        'look-unfollowable',
        look('look-unfollowable', 'board mock', null, [
          {
            kind: 'path',
            label: 'mock',
            target: 'file:///tmp/mock.html',
          },
        ]),
        'Approve board mock or say what to change',
      ],
      [
        'look-feff-target',
        look('look-feff-target', 'board mock', 'ledger', [
          {
            kind: 'path',
            label: null,
            target: 'https://example.test/a\u{feff}.md',
          },
        ]),
        'Approve board mock or say what to change',
      ],
      [
        'look-nel-target',
        look('look-nel-target', 'board mock', 'ledger', [
          {
            kind: 'path',
            label: null,
            target: 'https://example.test/a\u0085.md',
          },
        ]),
        'Approve a\u0085.md or say what to change',
      ],
      [
        'look-padded-subject',
        look('look-padded-subject', '  board mock  ', 'ledger', []),
        'Approve board mock or say what to change',
      ],
      [
        'look-blank-subject',
        look('look-blank-subject', '', 'ledger', []),
        'Approve this row or say what to change',
      ],
      [
        'look-https-upper',
        look('look-https-upper', 'board mock', null, [
          {
            kind: 'path',
            label: null,
            target: 'HTTPS://example.test/mocks/case.html',
          },
        ]),
        'Approve case.html or say what to change',
      ],
      [
        'look-first-wins',
        look('look-first-wins', 'board mock', null, [
          {
            kind: 'pr',
            label: 'first',
            target: 'https://a.test/one.html',
          },
          {
            kind: 'path',
            label: 'second',
            target: 'https://b.test/two.html',
          },
        ]),
        'Approve first or say what to change',
      ],
      [
        'look-no-links',
        look('look-no-links', 'vault cache', 'the whole ledger', []),
        'Approve vault cache or say what to change',
      ],
      [
        'ask-question',
        ask('ask-question', 'the row subject', 'row detail', 'why it needs you', {
          kind: 'decision',
          question: 'Open them?',
          options: ['Open them', 'Not now'],
        }),
        'Open them?',
      ],
      [
        'legacy-detail',
        ask('legacy-detail', 'the row subject', null, 'sign this off', null),
        'sign this off',
      ],
      [
        'legacy-row-detail',
        ask('legacy-row-detail', 'the row subject', 'row detail', null, null),
        'row detail',
      ],
      [
        'blank-subject',
        ask('blank-subject', '', null, null, null),
        'A decision is waiting on you.',
      ],
      ['subject-only', ask('subject-only', 'the parser', null, null, null), 'the parser'],
      [
        'look-feff-subject',
        look('look-feff-subject', '\u{feff}board mock\u{feff}', 'ledger', []),
        'Approve board mock or say what to change',
      ],
      [
        'look-nel-subject',
        look('look-nel-subject', '\u0085board mock\u0085', 'ledger', []),
        'Approve \u0085board mock\u0085 or say what to change',
      ],
      [
        'ask-feff-question',
        ask('ask-feff-question', 'the row subject', 'row detail', 'why it needs you', {
          kind: 'decision',
          question: '\u{feff}Open them?\u{feff}',
          options: [],
        }),
        'Open them?',
      ],
      [
        'ask-nel-question',
        ask('ask-nel-question', 'the row subject', 'row detail', 'why it needs you', {
          kind: 'decision',
          question: '\u0085Open them?\u0085',
          options: [],
        }),
        '\u0085Open them?\u0085',
      ],
      [
        'legacy-detail-feff',
        ask('legacy-detail-feff', 'the row subject', null, '\u{feff}sign this off\u{feff}', null),
        'sign this off',
      ],
      [
        'legacy-detail-nel',
        ask('legacy-detail-nel', 'the row subject', null, '\u0085sign this off\u0085', null),
        '\u0085sign this off\u0085',
      ],
      [
        'legacy-row-detail-feff',
        ask('legacy-row-detail-feff', 'the row subject', '\u{feff}row detail\u{feff}', null, null),
        'row detail',
      ],
      [
        'legacy-row-detail-nel',
        ask('legacy-row-detail-nel', 'the row subject', '\u0085row detail\u0085', null, null),
        '\u0085row detail\u0085',
      ],
      [
        'look-retained-request',
        look(
          'look-retained-request',
          'board mock',
          'ledger',
          [
            {
              kind: 'pr',
              label: 'PR #3475',
              target: 'https://github.com/busytools/forge/pull/3475',
            },
          ],
          {
            kind: 'decision',
            question: 'Ship the mock?',
            options: [],
          },
        ),
        'Approve PR #3475 or say what to change',
      ],
      [
        'ask-padded-question',
        ask('ask-padded-question', 'the row subject', 'row detail', 'why it needs you', {
          kind: 'decision',
          question: '  Open them?  ',
          options: [],
        }),
        'Open them?',
      ],
      [
        'ask-blank-question',
        ask('ask-blank-question', 'the row subject', null, 'sign this off', {
          kind: 'decision',
          question: '   ',
          options: [],
        }),
        'sign this off',
      ],
      [
        'look-trailing',
        look('look-trailing', 'board mock', null, [
          {
            kind: 'path',
            label: null,
            target: 'https://example.test/mocks/board.html/',
          },
        ]),
        'Approve board.html or say what to change',
      ],
      [
        'subject-only-feff',
        ask('subject-only-feff', '\u{feff}the parser\u{feff}', null, null, null),
        'the parser',
      ],
      [
        'subject-only-nel',
        ask('subject-only-nel', '\u0085the parser\u0085', null, null, null),
        '\u0085the parser\u0085',
      ],
    ];
    for (const [name, row, expected] of cases) {
      expect(waitAsk(row), name).toBe(expected);
    }
  });

  /** A link's label, its href when followable, its tail otherwise. */
  it('shows links with a href only when the target is a URL', () => {
    const links: TaskLinkWire[] = [
      {
        kind: 'pr',
        label: '#1889',
        target: 'https://example.test/pull/1889',
      },
      {
        kind: 'path',
        label: null,
        target: 'docs/plan.md',
      },
    ];
    const wire = wireWith([row(task('t1', 'linked', 'pending', { links }))]);

    const view = boardView(wire.home, wire.board, 'TestOrg', 'proj');
    const card = view.lanes.flatMap((lane) => lane.cards).find((entry) => entry.id === 't1');
    expect(card?.links).toEqual([
      { label: '#1889', href: 'https://example.test/pull/1889' },
      { label: 'plan.md', href: null },
    ]);
  });

  /**
   * A project the snapshot does not carry is UNKNOWN, not empty: the two read
   * the same on a lane count, and only one of them may offer the create line -
   * an unknown project has nothing to file a row against. The name still
   * draws, because the page is a route and the reader addressed it.
   */
  it('reads a project the snapshot does not carry as unknown, not empty', () => {
    const view = boardView(homeWire, boardWire, 'TestOrg', 'nope');
    expect(view.known, 'an absent project read as one this forge carries').toBe(false);
    expect(view.empty, 'an absent project read as an empty one').toBe(false);
    expect(view.name).toBe('nope');
    expect(view.lanes.every((lane) => lane.cards.length === 0)).toBe(true);
    expect(view.read).toEqual({ onYou: 0, rows: 0, rowsTotal: 0, running: 0 });

    // The control: a project the snapshot DOES carry reads as known, so the
    // assertion above is reading the flag rather than a constant.
    expect(boardView(homeWire, boardWire, 'TestOrg', 'proj').known).toBe(true);
  });

  /**
   * A drag shows at once: applyMoves puts a moved card in its target lane
   * and re-orders inside a lane, without touching the wire.
   */
  it('applies a drag to the lanes before the wire catches up', () => {
    const wire = wireWith([
      row(task('a', 'first', 'pending', { rank: 1 })),
      row(task('b', 'second', 'pending', { rank: 2 })),
    ]);
    const view = boardView(wire.home, wire.board, 'TestOrg', 'proj');
    const ids = (lanes: typeof view.lanes, key: string) =>
      lanes.find((lane) => lane.key === key)?.cards.map((card) => card.id);

    // A move to another lane lands at once.
    const movedUp = applyMoves(view.lanes, {
      b: { to: 'in_progress', before: null, ranked: false, at: 1 },
    });
    expect(ids(movedUp, 'in_progress')).toEqual(['b']);
    expect(ids(movedUp, 'pending')).toEqual(['a']);

    // A drop above the first card places it there.
    const ranked = applyMoves(view.lanes, {
      b: { to: 'pending', before: 'a', ranked: true, at: 1 },
    });
    expect(ids(ranked, 'pending')).toEqual(['b', 'a']);
  });

  /**
   * What the wire has to say before a drag's own placement is dropped: the
   * row's PLACE, not only its state. A re-order inside a lane keeps the
   * status, so a status-only test read every re-order as landed on the next
   * tick and the card snapped back to the order the server still held.
   */
  it('confirms a move by the place the wire put the row in', () => {
    const rows = [
      row(task('a', 'first', 'pending', { rank: 1 })),
      row(task('b', 'second', 'pending', { rank: 2 })),
    ];
    const pending = { to: 'pending' as const, before: 'a', ranked: true, at: 0 };

    // The row is still where it was: the drop is not landed.
    expect(landed(rows, 'b', pending), 'the old order read as landed').toBe(false);
    // A row the wire does not carry at all is not landed either.
    expect(landed(rows, 'gone', pending), 'a row that is not there read as landed').toBe(false);

    // The re-order the wire holds: b sits directly above a, and its status
    // never moved - this is the case a status test cannot see.
    const swapped = [
      row(task('b', 'second', 'pending', { rank: 1 })),
      row(task('a', 'first', 'pending', { rank: 2 })),
    ];
    expect(landed(swapped, 'b', pending), 'the re-order the wire holds').toBe(true);
    // And the end-of-lane drop answers the other way: last is not above a.
    expect(
      landed(swapped, 'b', { to: 'pending', before: null, ranked: true, at: 0 }),
      'a drop at the end read as landed while the row leads the lane',
    ).toBe(false);

    // A drag across a lane carries its place too: the move is landed only
    // once the wire holds the row where it was dropped.
    const moved = [...rows, row(task('b', 'second', 'in_progress', { rank: 9 }))];
    expect(
      landed(moved, 'b', { to: 'in_progress', before: 'a', ranked: true, at: 0 }),
      'a move whose place the wire does not hold yet read as landed',
    ).toBe(false);
    const placed = [
      ...rows,
      row(task('b', 'second', 'in_progress', { rank: 1 })),
      row(task('c', 'third', 'in_progress', { rank: 2 })),
    ];
    expect(
      landed(placed, 'b', { to: 'in_progress', before: 'c', ranked: true, at: 0 }),
      'the place the drop asked for',
    ).toBe(true);

    // A keyboard lane step asks for the state alone: it carries no place, so
    // the place must not be demanded - demanding it would read a step that
    // landed as a failure the core never made.
    expect(
      landed(moved, 'b', { to: 'in_progress', before: 'a', ranked: false, at: 0 }),
      'a lane step the wire landed read as a failure because its rank moved',
    ).toBe(true);
    // A row the wire carries in some OTHER status is not landed, even when
    // the drop asked for the state alone.
    expect(
      landed(rows, 'b', { to: 'in_progress', before: null, ranked: false, at: 0 }),
      'a row still in its old status read as landed',
    ).toBe(false);
  });

  it('words durations the way the board does', () => {
    expect(fmtSecs(45)).toBe('45s');
    expect(fmtSecs(90)).toBe('1m');
    expect(fmtSecs(7_200)).toBe('2h');
  });
});
