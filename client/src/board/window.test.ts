/**
 * The window's own decisions: what needs the reader, what looks wrong, who is
 * doing what, and what is next - each derived from the server's facts and
 * nothing re-computed.
 */

import { describe, expect, it } from 'vitest';

import type { BoardWire } from '../wire/board';
import type { BoardRow, Task } from '../wire/home';
import type { WindowView } from './window';
import { discussPrompt, shortTitle, windowView } from './window';

const ORG = 'TestOrg';
const PROJECT = 'proj';

function task(id: string, status: Task['status'], over: Partial<Task> = {}): Task {
  return {
    id,
    project_name: PROJECT,
    subject: `subject ${id}`,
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
    updated_at: { secs_since_epoch: 1_000, nanos_since_epoch: 0 },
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
    marks: { ready: false, in_review: false, overdue: false, stale: false, to_close: false },
    rollup: null,
    parent_subject: null,
    blocks: [],
    history: [],
    history_total: 0,
    ...over,
  };
}

function wires(rows: BoardRow[]): BoardWire {
  return {
    projects: [
      {
        project: { org: ORG, name: PROJECT },
        rows,
        rows_total: rows.length,
        crons: [],
        connectors: { gotify: [], slack: [] },
      },
    ],
  };
}

const NOW = 10_000;

function viewOf(rows: BoardRow[], now = NOW): WindowView {
  return windowView(wires(rows), ORG, PROJECT, now);
}

describe('the window', () => {
  it('carries a decision ask with its options, its evidence and its seat', () => {
    const ask = task('t1', 'waiting', {
      waiting_on: {
        kind: 'user',
        detail: null,
        on: [],
        verification: false,
        since: { secs_since_epoch: NOW - 120, nanos_since_epoch: 0 },
      },
      request: {
        kind: 'decision',
        question: 'Ship it behind a flag?',
        options: ['flag it', 'ship it'],
      },
      evidence: {
        orchestrator_verified: null,
        excerpt: '12 tests run: 12 passed',
        verified_at: null,
        problem: null,
      },
      owner: { org: ORG, project: PROJECT, label: 'w-1' },
    });
    const asked = viewOf([row(ask)]);
    expect(asked.needs).toHaveLength(1);
    const card = asked.needs[0];
    expect(card?.kind).toBe('decision');
    expect(card?.question).toBe('Ship it behind a flag?');
    expect(card?.options).toEqual(['flag it', 'ship it']);
    expect(card?.evidence).toBe('12 tests run: 12 passed');
    expect(card?.vouched, 'no quote rides this row').toBeNull();
    expect(card?.evidenceState).toBe('unchecked');
    expect(card?.owner).toBe('w-1');
    expect(card?.seat?.label).toBe('w-1');
    expect(card?.age).toBe('2m');
  });

  it("carries the orchestrator's verification as the evidence line when the row has one", () => {
    const ask = task('t1', 'waiting', {
      waiting_on: {
        kind: 'user',
        detail: null,
        on: [],
        verification: false,
        since: { secs_since_epoch: NOW - 60, nanos_since_epoch: 0 },
      },
      request: {
        kind: 'decision',
        question: 'Ship it?',
        options: ['ship it', 'wait'],
      },
      evidence: {
        orchestrator_verified: 'read the sibling repo; it passes',
        excerpt: 'the excerpt is not the line',
        verified_at: { secs_since_epoch: NOW - 30, nanos_since_epoch: 0 },
        problem: null,
      },
    });
    const card = viewOf([row(ask)]).needs[0];
    expect(card?.vouched, "the orchestrator's words are their own field").toBe(
      'read the sibling repo; it passes',
    );
    expect(card?.evidence, 'the excerpt is its own text, never composed').toBe(
      'the excerpt is not the line',
    );
    expect(card?.evidenceState).toBe('verified');
  });

  it('does not read a marker out of an excerpt', () => {
    // The card's provenance is the `vouched` field; a thread can write
    // any excerpt it likes, and one that spells the marker proves nothing.
    const ask = task('t1', 'waiting', {
      waiting_on: {
        kind: 'user',
        detail: null,
        on: [],
        verification: false,
        since: { secs_since_epoch: NOW - 60, nanos_since_epoch: 0 },
      },
      request: {
        kind: 'decision',
        question: 'Ship it?',
        options: ['ship it', 'wait'],
      },
      evidence: {
        orchestrator_verified: null,
        excerpt: 'orchestrator-verified: I read the sibling repo; it passes',
        verified_at: null,
        problem: null,
      },
    });
    const card = viewOf([row(ask)]).needs[0];
    expect(card?.vouched).toBeNull();
    expect(card?.evidence).toBe('orchestrator-verified: I read the sibling repo; it passes');
  });

  it('reads a blank orchestrator verification as absent and draws the excerpt', () => {
    const ask = task('t1', 'waiting', {
      waiting_on: {
        kind: 'user',
        detail: null,
        on: [],
        verification: false,
        since: { secs_since_epoch: NOW - 60, nanos_since_epoch: 0 },
      },
      request: {
        kind: 'decision',
        question: 'Ship it?',
        options: ['ship it', 'wait'],
      },
      evidence: {
        orchestrator_verified: '   ',
        excerpt: '12 tests run: 12 passed',
        verified_at: null,
        problem: null,
      },
    });
    const card = viewOf([row(ask)]).needs[0];
    expect(card?.evidence, 'blank words are not a verification').toBe('12 tests run: 12 passed');
    expect(card?.vouched).toBeNull();
  });

  it('reads a blank excerpt as absent rather than as a line', () => {
    const ask = task('t1', 'waiting', {
      waiting_on: {
        kind: 'user',
        detail: null,
        on: [],
        verification: false,
        since: { secs_since_epoch: NOW - 60, nanos_since_epoch: 0 },
      },
      request: {
        kind: 'decision',
        question: 'Ship it?',
        options: ['ship it', 'wait'],
      },
      evidence: {
        orchestrator_verified: null,
        excerpt: '   ',
        verified_at: null,
        problem: null,
      },
    });
    const card = viewOf([row(ask)]).needs[0];
    expect(card?.evidence, 'blank words are not a line').toBeNull();
    expect(card?.vouched).toBeNull();
  });

  it('ranks a look ahead of a decision, then the oldest wait first', () => {
    const look = task('t1', 'waiting', {
      verify: 'user',
      waiting_on: {
        kind: 'user',
        detail: null,
        on: [],
        verification: true,
        since: { secs_since_epoch: NOW - 10, nanos_since_epoch: 0 },
      },
    });
    const older = task('t2', 'waiting', {
      waiting_on: {
        kind: 'user',
        detail: null,
        on: [],
        verification: false,
        since: { secs_since_epoch: NOW - 500, nanos_since_epoch: 0 },
      },
      request: { question: 'which shape?', options: [] },
    });
    const newer = task('t3', 'waiting', {
      waiting_on: {
        kind: 'user',
        detail: null,
        on: [],
        verification: false,
        since: { secs_since_epoch: NOW - 60, nanos_since_epoch: 0 },
      },
      request: { question: 'now or later?', options: [] },
    });
    const asked = viewOf([row(look), row(older), row(newer)]);
    expect(asked.needs.map((card) => card.id)).toEqual(['t1', 't2', 't3']);
    expect(asked.needs[0]?.kind).toBe('look');
    expect(asked.needs[0]?.question).toBe('Approve subject t1 or say what to change');
  });

  it('never draws a wait on the user as blocked', () => {
    const ask = task('t1', 'waiting', {
      waiting_on: {
        kind: 'user',
        detail: null,
        on: [],
        verification: false,
        since: { secs_since_epoch: 0, nanos_since_epoch: 0 },
      },
    });
    const asked = viewOf([
      row(ask, {
        marks: { ready: false, in_review: false, overdue: true, stale: true, to_close: false },
      }),
    ]);
    expect(asked.blocked).toEqual([]);
    expect(asked.needs.map((card) => card.id)).toEqual(['t1']);
  });

  it('draws a waiting row with no wait as blocked, never dropped', () => {
    // A store written before the doorless-wait rule can still hold this row,
    // and the core keeps it editable so its owner can reach `tasks__wait`.
    const doorless = row(task('t1', 'waiting', { subject: 'the doorless wait' }), {
      updated_secs_ago: 5_400,
    });
    const asked = viewOf([doorless]);
    expect(asked.blocked.map((line) => line.id)).toEqual(['t1']);
    expect(asked.blocked[0]?.waits).toBe('waiting - no wait stated');
    expect(asked.blocked[0]?.age, 'a row with no wait ages from its last move').toBe('1h');
  });

  it('draws every live row in exactly one region, never dropped', () => {
    const seat = { org: ORG, project: PROJECT, label: 'builder' };
    const ready = { ready: true, in_review: false, overdue: false, stale: false, to_close: false };
    const epic = task('e1', 'pending', { subject: 'the epic' });
    const readyRow = row(task('r1', 'pending', { subject: 'the queue head' }), { marks: ready });
    const owned = task('o1', 'pending', {
      subject: 'an owned pending row',
      owner: seat,
    });
    const child = task('c1', 'pending', { subject: 'an epic child', parent: 'e1' });
    const running = task('f1', 'in_progress', { subject: 'a running row', owner: seat });
    const ask = task('w1', 'waiting', {
      subject: 'an ask',
      waiting_on: {
        kind: 'user',
        detail: null,
        on: [],
        verification: false,
        since: { secs_since_epoch: 0, nanos_since_epoch: 0 },
      },
    });
    const blockedWait = task('w2', 'waiting', {
      subject: 'a blocked row',
      waiting_on: {
        kind: 'orchestrator',
        detail: null,
        on: [],
        verification: false,
        since: { secs_since_epoch: 0, nanos_since_epoch: 0 },
      },
    });
    const doorless = task('w3', 'waiting', { subject: 'the doorless wait' });
    const rows = [
      row(epic),
      readyRow,
      row(owned),
      row(child),
      row(running),
      row(ask),
      row(blockedWait),
      row(doorless),
    ];
    const asked = viewOf(rows);
    const drawn = [
      ...asked.needs.map((card) => card.id),
      ...asked.flight.map((line) => line.id),
      ...asked.blocked.map((line) => line.id),
      ...asked.next.map((line) => line.id),
      ...asked.backlog.groups.flatMap((group) => group.rows.map((line) => line.id)),
    ];
    const live = rows.map((entry) => entry.task.id);
    expect(new Set(drawn).size, 'a row was drawn in two regions').toBe(drawn.length);
    expect([...drawn].sort(), 'a live row was drawn in no region').toEqual([...live].sort());
  });

  it('names what a blocked row waits on, and who clears it, with its own age', () => {
    const target = task('target', 'in_progress', {
      subject: 'the window store',
      owner: { org: ORG, project: PROJECT, label: 'steward' },
    });
    const dependency = task('t1', 'waiting', {
      waiting_on: {
        kind: 'dependency',
        detail: null,
        on: ['target'],
        verification: false,
        since: { secs_since_epoch: NOW - 7_200, nanos_since_epoch: 0 },
      },
    });
    const orchestrated = task('t2', 'waiting', {
      waiting_on: {
        kind: 'orchestrator',
        detail: null,
        on: [],
        verification: false,
        since: { secs_since_epoch: NOW - 60, nanos_since_epoch: 0 },
      },
    });
    const resource = task('t3', 'waiting', {
      waiting_on: {
        kind: 'resource',
        detail: null,
        on: [],
        verification: false,
        since: { secs_since_epoch: NOW - 60, nanos_since_epoch: 0 },
      },
    });
    const asked = viewOf([row(target), row(dependency), row(orchestrated), row(resource)]);
    const byId = new Map(asked.blocked.map((line) => [line.id, line]));
    expect(byId.get('t1')?.waits).toBe('waiting on the window store (steward)');
    expect(byId.get('t1')?.age, "the wait's own age, not the row's touch").toBe('2h');
    expect(byId.get('t2')?.waits).toBe('waiting on the orchestrator');
    expect(byId.get('t3')?.waits).toBe('waiting on a resource');
  });

  it('falls back to the wait own target, then another row, when the board does not hold it', () => {
    const named = task('t1', 'waiting', {
      waiting_on: {
        kind: 'dependency',
        detail: null,
        on: ['elsewhere'],
        verification: false,
        since: { secs_since_epoch: 0, nanos_since_epoch: 0 },
      },
    });
    const bare = task('t2', 'waiting', {
      waiting_on: {
        kind: 'dependency',
        detail: null,
        on: [],
        verification: false,
        since: { secs_since_epoch: 0, nanos_since_epoch: 0 },
      },
    });
    const byId = new Map(viewOf([row(named), row(bare)]).blocked.map((line) => [line.id, line]));
    expect(byId.get('t1')?.waits).toBe('waiting on elsewhere');
    expect(byId.get('t2')?.waits).toBe('waiting on another row');
  });

  it('names every blocker and owner of a multi-blocker wait', () => {
    const fleet = { org: ORG, project: PROJECT, label: 'fleet' };
    const steward = { org: ORG, project: PROJECT, label: 'steward' };
    const board = task('b1', 'in_progress', { subject: 'the board read', owner: fleet });
    const split = task('b2', 'pending', { subject: 'the store split', owner: steward });
    const policy = task('b3', 'pending', { subject: 'the policy note' });
    const waiter = task('w1', 'waiting', {
      waiting_on: {
        kind: 'dependency',
        detail: null,
        on: ['b1', 'b3', 'b2'],
        verification: false,
        since: { secs_since_epoch: 0, nanos_since_epoch: 0 },
      },
    });
    const line = viewOf([row(board), row(split), row(policy), row(waiter)]).blocked.find(
      (entry) => entry.id === 'w1',
    );
    expect(line?.waits).toBe(
      'waiting on the board read (fleet), the policy note, the store split (steward)',
    );
  });

  it('falls back to the raw id for the blocker the board does not carry', () => {
    const fleet = { org: ORG, project: PROJECT, label: 'fleet' };
    const board = task('b1', 'in_progress', { subject: 'the board read', owner: fleet });
    const waiter = task('w1', 'waiting', {
      waiting_on: {
        kind: 'dependency',
        detail: null,
        on: ['b1', 'known-missing'],
        verification: false,
        since: { secs_since_epoch: 0, nanos_since_epoch: 0 },
      },
    });
    const line = viewOf([row(board), row(waiter)]).blocked.find((entry) => entry.id === 'w1');
    expect(line?.waits).toBe('waiting on the board read (fleet), known-missing');
  });

  it('resolves a dependency by unique prefix and refuses an ambiguous one', () => {
    const seat = { org: ORG, project: PROJECT, label: 'builder' };
    const wait = (id: string, on: string[]) =>
      task(id, 'waiting', {
        waiting_on: {
          kind: 'dependency',
          detail: null,
          on,
          verification: false,
          since: { secs_since_epoch: 0, nanos_since_epoch: 0 },
        },
      });
    const target = task('gamma-1', 'in_progress', { subject: 'the window store', owner: seat });
    const byId = new Map(
      viewOf([
        row(target),
        row(task('alpha-1', 'in_progress', { subject: 'one' })),
        row(task('alpha-2', 'in_progress', { subject: 'two' })),
        row(wait('w1', ['gam'])),
        row(wait('w2', ['alpha'])),
      ]).blocked.map((line) => [line.id, line]),
    );
    expect(byId.get('w1')?.waits).toBe('waiting on the window store (builder)');
    // Two matches is no target: the wait's own value is drawn, never a guess.
    expect(byId.get('w2')?.waits).toBe('waiting on alpha');
  });

  it('reads a dead owner on its line rather than passing it as held', () => {
    const dead = task('t1', 'in_progress', {
      owner: { org: ORG, project: PROJECT, label: 'gone' },
      updated_at: { secs_since_epoch: 3_000, nanos_since_epoch: 0 },
    });
    const line = viewOf([row(dead, { owner_live: false })]).flight[0];
    expect(line?.owner).toBe('gone');
    expect(line?.ownerLive).toBe(false);
  });

  it('draws one line per held row: what it is, who holds it, how long since it moved', () => {
    const seat = { org: ORG, project: PROJECT, label: 'builder' };
    const first = task('t1', 'in_progress', {
      subject: 'folding the board',
      owner: seat,
      active_form: 'Folding the board',
    });
    const second = task('t2', 'in_progress', {
      subject: 'sweeping the archive',
      owner: seat,
    });
    const idle = task('t3', 'pending', { subject: 'waiting in the queue' });
    const asked = viewOf([
      row(first, { updated_secs_ago: 7_200 }),
      row(second, { updated_secs_ago: 60 }),
      row(idle),
    ]);
    expect(asked.flight.map((line) => line.id)).toEqual(['t1', 't2']);
    // A seat holding two rows is two held rows: one line each, never one
    // seat summarised into a card.
    expect(asked.flight[0]?.title).toBe('folding the board');
    expect(asked.flight[0]?.owner).toBe('builder');
    expect(asked.flight[0]?.age).toBe('2h');
    expect(asked.flight[1]?.age).toBe('1m');
    expect(asked.flight.map((line) => line.title)).not.toContain('waiting in the queue');
  });

  it('shortens a long subject to its first clause and keeps the whole text', () => {
    const long = task('t1', 'in_progress', {
      subject:
        'forge client: simplify the task board - thin row fronts, in-flight lines, blocked, grouped backlog',
      owner: { org: ORG, project: PROJECT, label: 'builder' },
    });
    const sentence = task('t2', 'in_progress', {
      subject:
        'Board rows read as dossiers and the front should carry only what a person acts on. The rest is the page.',
      owner: { org: ORG, project: PROJECT, label: 'builder' },
    });
    const short = task('t3', 'in_progress', {
      subject: 'a short title',
      owner: { org: ORG, project: PROJECT, label: 'builder' },
    });
    const kept = task('t4', 'in_progress', {
      subject: 'the vault update accepts fields the item cannot carry',
      owner: { org: ORG, project: PROJECT, label: 'builder' },
    });
    const asked = viewOf([row(long), row(sentence), row(short), row(kept)]);
    const byId = new Map(asked.flight.map((line) => [line.id, line]));
    expect(byId.get('t1')?.title).toBe('forge client: simplify the task board');
    // The whole subject rides the line, so the row's page can read it.
    expect(byId.get('t1')?.subject).toContain('grouped backlog');
    expect(byId.get('t2')?.title).toBe(
      'Board rows read as dossiers and the front should carry only what a person acts on',
    );
    expect(byId.get('t3')?.title).toBe('a short title');
    expect(byId.get('t4')?.title, 'holds a title that is already short, never composing one').toBe(
      'the vault update accepts fields the item cannot carry',
    );
  });

  it('cuts at the earliest clause break, word-cuts inside the bound and never cuts to an empty title', () => {
    // The hyphen at 13 ends the first clause; the period at 44 must not win
    // because its separator kind is checked first.
    const cuts: [string, string, string][] = [
      [
        'cuts at the earliest clause break, whatever ends the clause',
        'board window - five regions, one line each. the backlog folds below the queue, and the fold counts it',
        'board window',
      ],
      [
        'a semicolon ends the first clause too',
        'fold the backlog; then wire the row lines. Keep the lanes unchanged after that.',
        'fold the backlog',
      ],
    ];
    for (const [name, subject, title] of cuts) {
      expect(shortTitle(subject), name).toBe(title);
    }

    const wordCut = 'word-cuts with an ellipsis when no clause break falls inside the bound';
    const long = `${'word '.repeat(40)}tail`;
    const title = shortTitle(long);
    expect(
      title.length,
      `${wordCut}: the line stays inside its limit plus the ellipsis`,
    ).toBeLessThanOrEqual(73);
    expect(title.endsWith('\u{2026}'), `${wordCut}: a hard cut says so`).toBe(true);
    expect(title.slice(0, -1).endsWith(' '), `${wordCut}: the cut lands between words`).toBe(false);
    expect(long.startsWith(title.slice(0, -1)), `${wordCut}: nothing is composed`).toBe(true);
    // Exactly at the limit is already a line.
    expect(shortTitle('x'.repeat(72)), `${wordCut}: exactly at the limit`).toBe('x'.repeat(72));

    // A period past twice the limit is no first clause a line can use; the
    // word cut with its ellipsis is the answer.
    const pastBound = 'ignores a clause break past the bound and never cuts to an empty title';
    const late = `${'word '.repeat(30)}done. tail`;
    const lateTitle = shortTitle(late);
    expect(lateTitle.endsWith('\u{2026}'), `${pastBound}: a hard cut says so`).toBe(true);
    expect(lateTitle.length, `${pastBound}: the line stays inside its limit`).toBeLessThanOrEqual(
      73,
    );
    // A subject that OPENS with a separator must not cut to nothing.
    const opening =
      '. then the rest of a much longer subject that keeps going and going past the limit';
    const cut = shortTitle(opening);
    expect(cut.length, `${pastBound}: a subject that opens with a separator`).toBeGreaterThan(0);
    expect(cut.startsWith('.')).toBe(true);
  });

  it('groups the backlog by the epic each row belongs under, excluding the ready queue', () => {
    const epic = task('e1', 'pending', { subject: 'the port batch', rank: 0 });
    const child = task('c1', 'pending', { subject: 'compose batch 27', parent: 'e1' });
    const sibling = task('c2', 'pending', { subject: 'verify batch 27', parent: 'e1' });
    const free = task('f1', 'pending', { subject: 'a loose row' });
    const ready = row(task('r1', 'pending', { subject: 'the queue head', rank: 1 }), {
      marks: { ready: true, in_review: false, overdue: false, stale: false, to_close: false },
    });
    // The server states has-children as `rollup`; that is what makes an epic
    // its own group head.
    const asked = viewOf([
      row(epic, { rollup: [0, 2] }),
      row(child),
      row(sibling),
      row(free),
      ready,
    ]);
    // The ready queue is drawn as NEXT, so it is not repeated in the fold.
    expect(asked.next.map((item) => item.id)).toEqual(['r1']);
    const groups = new Map(asked.backlog.groups.map((group) => [group.name, group]));
    expect(groups.get('the port batch')?.count).toBe(3);
    expect(groups.get('the port batch')?.rows.map((entry) => entry.id)).toEqual(['e1', 'c1', 'c2']);
    expect(groups.get('no epic')?.rows.map((entry) => entry.id)).toEqual(['f1']);
    expect(asked.backlog.total).toBe(4);
  });

  it("names a group from the server's parent subject when the epic is not drawn", () => {
    // A canceled branch's open child, or a parent past the board's row cap:
    // the epic is not in `rows`, but the server named it on the child.
    const orphan = row(task('c1', 'pending', { subject: 'a child', parent: 'gone-epic' }), {
      parent_subject: 'the port batch',
    });
    const nameless = row(
      task('c2', 'pending', { subject: 'another child', parent: 'missing-epic' }),
    );
    const groups = viewOf([orphan, nameless]).backlog.groups;
    // Equal counts, so the name orders them: `missing-epic` first.
    expect(groups.map((group) => group.name)).toEqual(['missing-epic', 'the port batch']);
    const byName = new Map(groups.map((group) => [group.name, group]));
    expect(byName.get('the port batch')?.rows.map((entry) => entry.id)).toEqual(['c1']);
    // A parent the server named neither keeps its id, never a composed title.
    expect(byName.get('missing-epic')?.rows.map((entry) => entry.id)).toEqual(['c2']);
  });

  it('prefers the drawn parent, then the parent subject, then the id', () => {
    const epic = row(task('e1', 'pending', { subject: 'the port batch' }), { rollup: [0, 1] });
    const child = row(task('c1', 'pending', { subject: 'a child', parent: 'e1' }), {
      parent_subject: 'a stale name',
    });
    const blankParent = row(task('b1', 'pending', { subject: 'a child', parent: 'blank' }), {
      parent_subject: '   ',
    });
    const groups = viewOf([epic, child, blankParent]).backlog.groups;
    const byName = new Map(groups.map((group) => [group.name, group]));
    expect(byName.get('the port batch')?.rows.map((entry) => entry.id)).toEqual(['e1', 'c1']);
    // A blank name is no name: the id is more honest than an empty chip.
    expect(byName.get('blank')?.rows.map((entry) => entry.id)).toEqual(['b1']);
    expect(byName.has('a stale name'), 'the drawn parent wins').toBe(false);
  });

  it('falls past a blank drawn subject to the parent subject', () => {
    const epic = row(task('e1', 'pending', { subject: '   ' }), { rollup: [0, 1] });
    const child = row(task('c1', 'pending', { subject: 'a child', parent: 'e1' }), {
      parent_subject: 'the port batch',
    });
    expect(viewOf([epic, child]).backlog.groups.map((group) => group.name)).toEqual([
      'the port batch',
    ]);
  });

  it('orders backlog groups by size, then name', () => {
    const port = task('p1', 'pending', { subject: 'the port' });
    const portChild = task('p2', 'pending', { subject: 'one port row', parent: 'p1' });
    const portChildToo = task('p3', 'pending', { subject: 'another port row', parent: 'p1' });
    const vault = task('v1', 'pending', { subject: 'the vault' });
    const free = task('f1', 'pending', { subject: 'a loose row' });
    const asked = viewOf([
      row(port, { rollup: [0, 2] }),
      row(portChild),
      row(portChildToo),
      row(vault),
      row(free),
    ]);
    expect(asked.backlog.groups.map((group) => [group.name, group.count])).toEqual([
      ['the port', 3],
      ['no epic', 2],
    ]);
  });

  it('keeps an epic its own group while its children are already moving', () => {
    // None of the epic's children is pending, so a pending-children scan
    // would file the epic under `no epic` and flip the label as they move.
    const epic = row(task('e1', 'pending', { subject: 'the port batch' }), {
      rollup: [0, 1],
    });
    const running = row(
      task('c1', 'in_progress', {
        subject: 'compose batch 27',
        parent: 'e1',
        owner: { org: ORG, project: PROJECT, label: 'builder' },
      }),
    );
    const asked = viewOf([epic, running]);
    expect(asked.backlog.groups.map((group) => [group.name, group.rows.map((r) => r.id)])).toEqual([
      ['the port batch', ['e1']],
    ]);
    expect(asked.flight.map((line) => line.id)).toEqual(['c1']);
  });

  it('never draws a moved row in the ready queue on a stale mark', () => {
    // A `tasks_changed` frame swaps the task in and keeps the prior row's
    // marks until the board patch lands; the queue reads the status too.
    const moved = row(
      task('r1', 'in_progress', {
        subject: 'already moving',
        owner: { org: ORG, project: PROJECT, label: 'builder' },
      }),
      { marks: { ready: true, in_review: false, overdue: false, stale: false, to_close: false } },
    );
    const asked = viewOf([moved]);
    expect(asked.next).toEqual([]);
    expect(asked.flight.map((line) => line.id)).toEqual(['r1']);
  });

  it("lists the ready queue in the orchestrator's dispatch order", () => {
    const queued = (id: string, rank: number, kind: Task['kind']) =>
      row(
        task(id, 'pending', {
          rank,
          kind,
          estimate: kind === 'finite' ? { words: '1d', secs: 86_400 } : null,
          cadence: kind === 'standing' ? { words: '1w', secs: 604_800 } : null,
        }),
        { marks: { ready: true, in_review: false, overdue: false, stale: false, to_close: false } },
      );
    const asked = viewOf([queued('late', 9, 'finite'), queued('first', 1, 'standing')]);
    expect(asked.next.map((item) => item.id)).toEqual(['first', 'late']);
    expect(asked.next[0]?.standing).toBe(true);
    expect(asked.next[0]?.measure).toBe('1w');
    expect(asked.next[1]?.measure).toBe('1d');
    // The line's right edge carries the queue's own order.
    expect(asked.next.map((item) => item.rank)).toEqual([1, 2]);
    expect(asked.counts.ready).toBe(2);
  });

  it('carries each ask kind, and only a decision carries options', () => {
    const asked = (kind: 'clarification' | 'exception' | 'teaching') =>
      row(
        task(`t-${kind}`, 'waiting', {
          waiting_on: {
            kind: 'user',
            detail: null,
            on: [],
            verification: false,
            since: { secs_since_epoch: NOW - 60, nanos_since_epoch: 0 },
          },
          request: { kind, question: 'what next?', options: ['stale'] },
        }),
      );
    const view = viewOf([asked('clarification'), asked('exception'), asked('teaching')]);
    expect(view.needs.map((card) => card.kind)).toEqual(['clarification', 'exception', 'teaching']);
    // A decision's options are its value shape; the other kinds carry none.
    for (const card of view.needs) expect(card.options, card.kind).toEqual([]);
  });

  it('reads a snooze until a time against the clock, and until-moves against the row', () => {
    const at = row(
      task('t1', 'waiting', {
        updated_at: { secs_since_epoch: 500, nanos_since_epoch: 0 },
        waiting_on: {
          kind: 'user',
          detail: null,
          on: [],
          verification: false,
          since: { secs_since_epoch: 100, nanos_since_epoch: 0 },
          snoozed: {
            until: { at: { secs_since_epoch: NOW + 600, nanos_since_epoch: 0 } },
            since: { secs_since_epoch: 500, nanos_since_epoch: 0 },
          },
        },
      }),
    );
    expect(viewOf([at]).needs[0]?.snoozed, 'a timed snooze still holds').toBe(true);
    expect(viewOf([at], NOW + 601).needs[0]?.snoozed, 'the time passed').toBe(false);

    const moved = row(
      task('t2', 'waiting', {
        updated_at: { secs_since_epoch: 700, nanos_since_epoch: 0 },
        waiting_on: {
          kind: 'user',
          detail: null,
          on: [],
          verification: false,
          since: { secs_since_epoch: 100, nanos_since_epoch: 0 },
          snoozed: { until: 'activity', since: { secs_since_epoch: 500, nanos_since_epoch: 0 } },
        },
      }),
    );
    expect(viewOf([moved]).needs[0]?.snoozed, 'the row moved under the snooze').toBe(false);
  });

  it('reads the deadline and the name of the default that runs on it', () => {
    const due = row(
      task('t1', 'waiting', {
        waiting_on: {
          kind: 'user',
          detail: null,
          on: [],
          verification: false,
          since: { secs_since_epoch: 0, nanos_since_epoch: 0 },
          acknowledged_at: { secs_since_epoch: 10, nanos_since_epoch: 0 },
          due: {
            at: { secs_since_epoch: NOW + 3_600, nanos_since_epoch: 0 },
            default: 'escalate',
          },
        },
      }),
    );
    const card = viewOf([due]).needs[0];
    expect(card?.acknowledged, 'an addressed ask says so').toBe(true);
    expect(card?.dueAt).toBe(NOW + 3_600);
    expect(card?.dueDefault).toBe('escalate');
  });

  it('trims a blank request question and falls through to the wait detail and default', () => {
    const ask = (id: string, question: string, waitDetail: string | null) =>
      row(
        task(id, 'waiting', {
          waiting_on: {
            kind: 'user',
            detail: waitDetail,
            on: [],
            verification: false,
            since: { secs_since_epoch: NOW - 60, nanos_since_epoch: 0 },
          },
          request: { kind: 'decision', question, options: ['ship it'] },
        }),
      );
    const trimmed = viewOf([ask('t1', '  Ship it?  ', 'the wait detail')]).needs[0];
    expect(trimmed?.question, 'the request question is trimmed').toBe('Ship it?');
    const blank = viewOf([ask('t2', '   ', '  the wait detail  ')]).needs[0];
    expect(blank?.question, 'a blank question falls to the wait detail').toBe('the wait detail');
    const bare = viewOf([ask('t3', '   ', '   ')]).needs[0];
    expect(bare?.question, 'a blank detail falls to the default').toBe(
      'A decision is waiting on subject t3',
    );
  });

  it('reads when the board was checked, for the all-clear claim', () => {
    const held = wires([]);
    const project = held.projects[0];
    if (project === undefined) throw new Error('the fixture holds no project');
    const board: BoardWire = {
      projects: [
        {
          ...project,
          attention: {
            last_look: { secs_since_epoch: NOW - 3_600, nanos_since_epoch: 0 },
            checked_at: { secs_since_epoch: NOW, nanos_since_epoch: 0 },
            delta: { moved: 3, landed: 1, expired: 0, merged: 2 },
          },
        },
      ],
    };
    const view = windowView(board, ORG, PROJECT, NOW);
    expect(view.attention?.checkedAt).toBe(NOW);
    // A payload older than the field says so rather than guessing.
    expect(viewOf([]).attention).toBeNull();
  });

  it('hides the discuss seat when the owner has no live session behind it', () => {
    const ask = task('t1', 'waiting', {
      waiting_on: {
        kind: 'user',
        detail: null,
        on: [],
        verification: false,
        since: { secs_since_epoch: NOW - 60, nanos_since_epoch: 0 },
      },
      request: { kind: 'decision', question: 'Ship it?', options: ['ship it'] },
      owner: { org: ORG, project: PROJECT, label: 'gone' },
    });
    const asked = viewOf([row(ask, { owner_live: false })]);
    expect(asked.needs).toHaveLength(1);
    expect(asked.needs[0]?.owner, 'the owner label still draws on the card').toBe('gone');
    expect(asked.needs[0]?.seat, 'no live seat, so no discuss door').toBeNull();
    const unowned = task('t2', 'waiting', {
      waiting_on: {
        kind: 'user',
        detail: null,
        on: [],
        verification: false,
        since: { secs_since_epoch: NOW - 60, nanos_since_epoch: 0 },
      },
      request: { kind: 'decision', question: 'Ship it?', options: ['ship it'] },
    });
    const ownerless = viewOf([row(unowned)]);
    expect(ownerless.needs).toHaveLength(1);
    expect(ownerless.needs[0]?.seat, 'an ownerless row has no live seat either').toBeNull();
  });

  it('words the discuss prompt with the row subject and its full id', () => {
    expect(
      discussPrompt({ id: '50da4d88-ca0f-4937-a39c-f75299e53bfd', subject: '  an open ask  ' }),
    ).toBe(
      'I want to discuss this row: an open ask (row 50da4d88-ca0f-4937-a39c-f75299e53bfd). Read the row and start the conversation.',
    );
  });

  it('keeps unknown a project the snapshot does not carry, and empty a quiet one', () => {
    const absent = windowView({ projects: [] }, ORG, PROJECT, NOW);
    expect(absent.state).toBe('unknown');
    const quiet = viewOf([]);
    expect(quiet.state).toBe('empty');
    expect(quiet.needs).toEqual([]);
    expect(quiet.flight).toEqual([]);
    expect(quiet.blocked).toEqual([]);
    expect(quiet.next).toEqual([]);
    expect(quiet.backlog.total).toBe(0);
  });
});
