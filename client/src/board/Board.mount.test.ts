// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { boardWire, homeWire } from '../dev/fixture.data';
import { violationsOf } from '../testing/axe';
import {
  applyDetail,
  applyTasks,
  carryDetail,
  type AttentionWire,
  type BoardWire,
} from '../wire/board';
import {
  rowFrom,
  type BoardRow,
  type HomeWire,
  type Marks,
  type Task,
  type TaskLinkWire,
  type TaskStatus,
} from '../wire/home';
import Board from './Board.svelte';
import Frames from './testing/Frames.svelte';
import { clockOf } from './window';

/**
 * The board's controls: every press hands the app one command with its
 * project on it, and the top bar's back and done close the takeover.
 *
 * The page is a view - it builds the commands and hands them out - so what
 * this pins is the command each control produces, not what the core does
 * with it.
 */
let app: Record<string, unknown> | null = null;
let acts: Record<string, Record<string, unknown>>[] = [];

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
});

beforeEach(() => {
  acts = [];
  // jsdom keeps one history across a file, and a case that leaves a sheet
  // open pops its entry asynchronously on unmount; this reset clears any
  // state a case leaves behind.
  history.replaceState(null, '', location.href);
});

/** A bounded wait: a history pop is an asynchronous browser event. */
async function until(ok: () => boolean, what: string): Promise<void> {
  const deadline = Date.now() + 1_000;
  while (Date.now() < deadline) {
    flushSync();
    if (ok()) return;
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
  throw new Error(`timed out waiting for ${what}`);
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

function summon(
  wires: { home: HomeWire; board: BoardWire },
  onact: (command: Record<string, Record<string, unknown>>) => void = (command) =>
    acts.push(command),
): void {
  app = mount(Board, {
    target: document.body,
    props: {
      wire: wires.home,
      board: { wire: wires.board, refused: null },
      org: 'TestOrg',
      project: 'proj',
      // This suite drives the FULL board's own interactions; the window is
      // the app's front door and has its own tests.
      initialMode: 'board' as const,
      onact,
    },
  });
  flushSync();
}

function summonFrames(
  wires: { home: HomeWire; board: BoardWire },
  mode: 'window' | 'board' = 'board',
): { set: (next: { home: HomeWire; board: BoardWire }) => void } {
  const frame = mount(Frames, {
    target: document.body,
    props: {
      initial: wires,
      mode,
      onact: (command: Record<string, Record<string, unknown>>) => acts.push(command),
    },
  }) as unknown as { set: (next: { home: HomeWire; board: BoardWire }) => void };
  flushSync();
  app = frame;
  return frame;
}

const byText = (text: string): HTMLElement | null => {
  const found = [...document.querySelectorAll<HTMLElement>('button')].find(
    (button) => button.textContent?.trim() === text,
  );
  return found ?? null;
};

/**
 * The archived shelf's own surface: the board page over the frame harness,
 * then the `archived` toggle, whose one read answers `rows`. Finished work
 * left the bulk board, so this is where a terminal row is drawn - and where
 * its subject's door opens the row page.
 */
async function summonArchive(rows: Task[]): Promise<{
  set: (next: { home: HomeWire; board: BoardWire }) => void;
}> {
  const first = boardWire.projects[0];
  if (first === undefined) throw new Error('the fixture holds no project');
  const frame = mount(Frames, {
    target: document.body,
    props: {
      initial: { home: homeWire, board: { ...boardWire, projects: [{ ...first, rows: [] }] } },
      mode: 'archived' as const,
      onact: (command: Record<string, Record<string, unknown>>) => acts.push(command),
      onarchived: () =>
        Promise.resolve({
          wire: { projects: [{ project: first.project, rows }] },
          refused: null,
        }),
    },
  }) as unknown as { set: (next: { home: HomeWire; board: BoardWire }) => void };
  flushSync();
  byText('archived')?.click();
  await vi.waitFor(() => {
    if (document.querySelector('.w-exc') === null) throw new Error('the archive has not landed');
  });
  flushSync();
  app = frame;
  return frame;
}

describe("the board's controls", () => {
  /**
   * **The counts line says when the read was capped.** The server caps a
   * project's rows and carries `rows_total`; drawing only what arrived would
   * read as the project's whole board.
   */
  it('draws the drawn count against the server total when the read is capped', () => {
    const rows = [
      row(task('a', 'a row', 'pending')),
      row(task('b', 'another row', 'pending')),
      row(task('c', 'a third row', 'pending')),
    ];
    const held = wireWith(rows);
    const first = held.board.projects[0];
    if (first === undefined) throw new Error('the fixture holds no project');
    summon({ home: held.home, board: { projects: [{ ...first, rows_total: 120 }] } });
    const counts = document.querySelector('.b-read-counts');
    expect(counts?.textContent?.replace(/\s+/g, ' ').trim()).toContain('3 of 120 rows');
  });

  it('draws the plain drawn count when the read is whole', () => {
    const rows = [
      row(task('a', 'a row', 'pending')),
      row(task('b', 'another row', 'pending')),
      row(task('c', 'a third row', 'pending')),
    ];
    const held = wireWith(rows);
    const first = held.board.projects[0];
    if (first === undefined) throw new Error('the fixture holds no project');
    summon({ home: held.home, board: { projects: [{ ...first, rows_total: 3 }] } });
    const text =
      document.querySelector('.b-read-counts')?.textContent?.replace(/\s+/g, ' ').trim() ?? '';
    expect(text).toContain('3 rows');
    expect(text, 'an untruncated read drew the of-total form').not.toContain(' of ');
  });

  it('hands approve, send-back and answer out as commands with their project', () => {
    const waiting = (id: string, verification: boolean) =>
      row(
        task(id, `subject ${id}`, 'waiting', {
          verify: verification ? 'user' : null,
          waiting_on: { kind: 'user', detail: 'the words', on: [], verification },
        }),
      );
    summon(wireWith([waiting('v1', true), waiting('q1', false)]));

    byText('approve')?.click();
    flushSync();
    expect(acts[0]).toEqual({ task_verdict: { project: 'proj', id: 'v1', approve: true } });

    // The send-back carries whatever the reader typed into its own box.
    // The field says `what to change`; the longer phrase lives in its
    // accessible name, where a narrow card cannot truncate it (#2423 look).
    const words = document.querySelector<HTMLInputElement>(
      'input[placeholder="what to change"][aria-label="what to change (sent back with it)"]',
    );
    if (words === null) throw new Error('the send-back box is not on the page');
    words.value = 'the rail elides wrong';
    words.dispatchEvent(new Event('input'));
    flushSync();
    byText('send back')?.click();
    flushSync();
    expect(acts[1]).toEqual({
      task_verdict: {
        project: 'proj',
        id: 'v1',
        approve: false,
        words: 'the rail elides wrong',
      },
    });

    const answer = document.querySelector<HTMLInputElement>('input[placeholder="your answer"]');
    if (answer === null) throw new Error('the answer box is not on the page');
    answer.value = 'keep the window raise';
    answer.dispatchEvent(new Event('input'));
    flushSync();
    byText('answer')?.click();
    flushSync();
    expect(acts[2]).toEqual({
      task_answer: { project: 'proj', id: 'q1', text: 'keep the window raise' },
    });
  });

  it('answers an ask from the full board by its kind, never by words alone', () => {
    // The strip drew one words-only door for every ask, which the core
    // refuses: each kind now gets its own door, and an exception answers
    // with the disposition it was given.
    summon(
      wireWith([
        row(
          task('x1', 'a fault', 'waiting', {
            request: {
              kind: 'exception',
              question: 'The flake is back: what now?',
              options: [],
              class: null,
            },
            waiting_on: { kind: 'user', detail: null, on: [], verification: false },
          }),
        ),
      ]),
    );
    byText('retry')?.click();
    flushSync();
    expect(acts.at(-1)).toEqual({
      task_answer: { project: 'proj', id: 'x1', disposition: 'retry' },
    });
  });

  it('hands rank moves and assignments out with the row they move', async () => {
    summon(
      wireWith([
        row(task('t1', 'a row', 'pending')),
        row(task('t2', 'another', 'pending', { rank: 1 })),
      ]),
    );

    // The board draws the queue's order, so t2 (rank 1) leads. There are no
    // rank buttons: a focused card's arrow keys are the keyboard's half of
    // the drag, so the arrow on the leading card is where a move comes from.
    const first = document.querySelector<HTMLElement>(
      '.b-lane[data-state="pending"] .b-card[data-id="t2"]',
    );
    if (first === null) throw new Error('the leading card is not on the page');
    first.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
    flushSync();
    expect(acts[0]).toEqual({ task_rank: { project: 'proj', id: 't2', to: 'down' } });

    // The owner picker is the shared Picker's inline trigger: it opens the
    // shared bottom sheet headed `the owner`, and the sheet's row assigns.
    const pick = document.querySelector<HTMLElement>(
      'button[aria-label="the seat holding another"]',
    );
    if (pick === null) throw new Error('the owner picker is not on the page');
    pick.click();
    flushSync();
    expect(document.querySelector('.sheet h2')?.textContent).toBe('the owner');
    const item = [...document.querySelectorAll<HTMLElement>('.pickopt')].find(
      (entry) => entry.textContent?.trim() === 'orchestrator',
    );
    if (item === undefined) throw new Error('the seat is not in the open sheet');
    item.click();
    flushSync();
    expect(acts[1]).toEqual({ task_assign: { project: 'proj', id: 't2', owner: 'orchestrator' } });
    await until(() => document.querySelector('.sheet') === null, 'the sheet to close');
  });

  it('cuts a new row with its subject and epic', async () => {
    summon(wireWith([row(task('epic', 'the epic', 'pending'))]));

    const subject = document.querySelector<HTMLInputElement>('input[placeholder="a new row"]');
    if (subject === null) throw new Error('the create box is not on the page');
    subject.value = 'a fresh row';
    subject.dispatchEvent(new Event('input'));
    flushSync();
    const parent = document.querySelector<HTMLElement>(
      'button[aria-label="the epic it belongs under"]',
    );
    if (parent === null) throw new Error('the epic picker is not on the page');
    expect(parent.querySelector('.who')?.textContent, 'the epic trigger starts with no epic').toBe(
      'no epic',
    );
    parent.click();
    flushSync();
    expect(document.querySelector('.sheet h2')?.textContent).toBe('the epic');
    const item = [...document.querySelectorAll<HTMLElement>('.pickopt')].find(
      (entry) => entry.textContent?.trim() === 'the epic',
    );
    if (item === undefined) throw new Error('the epic is not in the open sheet');
    item.click();
    flushSync();
    await until(() => document.querySelector('.sheet') === null, 'the sheet to close');
    expect(
      document
        .querySelector<HTMLElement>('button[aria-label="the epic it belongs under"]')
        ?.querySelector('.who')?.textContent,
      'the chosen epic names the trigger',
    ).toBe('the epic');
    byText('+ add')?.click();
    flushSync();
    expect(acts[0]).toEqual({
      task_create: { project: 'proj', subject: 'a fresh row', parent: 'epic' },
    });
  });

  it('closes the takeover through history from back and done alike', () => {
    // The reader arrived by a push (a fleet row or the tasks strip), so
    // there is a page to come back to; a deep link falls to the home.
    history.pushState({}, '', '/board/TestOrg/proj');
    const back = vi.spyOn(window.history, 'back').mockImplementation(() => {});
    summon(wireWith([]));

    const backButton = [...document.querySelectorAll<HTMLElement>('button')].find((button) =>
      button.textContent?.includes('back'),
    );
    if (backButton === undefined) throw new Error('the back control is not on the page');
    backButton.click();
    byText('done')?.click();
    flushSync();
    expect(back).toHaveBeenCalledTimes(2);
    back.mockRestore();
  });

  /** Every state draws, one class per status - shape and colour both. */
  it('draws a mark for every LIVE status', () => {
    summon(
      wireWith(
        (['pending', 'in_progress', 'waiting'] as const).map((status) =>
          row(task(status, `a ${status} row`, status)),
        ),
      ),
    );

    for (const cls of ['b-pend', 'b-run', 'b-wait']) {
      expect(document.querySelector(`.b-mark.${cls}`), `${cls} is drawn`).not.toBeNull();
    }
    // The finished states are not on this face: their rows left the bulk
    // board, and the archived toggle draws them with the same marks.
    for (const cls of ['b-done', 'b-fail', 'b-cancel']) {
      expect(document.querySelector(`.b-mark.${cls}`), `${cls} should not be drawn`).toBeNull();
    }
  });

  /**
   * Drag and drop is the board's own interaction: a drop on another lane
   * is a move, a drop in the card's own lane is a rank, and a seat takes
   * it as an assignment. The arrows on a focused card are the keyboard's.
   */
  it('drags a card to a lane, within a lane, and onto a seat', () => {
    const orchestrator = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
    summon(
      wireWith([
        row(task('t1', 'a row', 'pending', { rank: 1 })),
        row(task('t2', 'another', 'pending', { owner: orchestrator })),
      ]),
    );

    // jsdom performs no layout and carries no elementFromPoint, so the hit
    // test is stubbed: the point resolves to whichever element the case is
    // about. The descriptor comes back out afterwards.
    const original = Object.getOwnPropertyDescriptor(document, 'elementFromPoint');
    document.elementFromPoint = () => null;

    const drag = (onto: () => Element | null): void => {
      // Found per drag: the card is re-rendered in its new lane between
      // cases, so a held element would be the detached one.
      const card = document.querySelector<HTMLElement>('.b-card[data-id="t2"]');
      if (card === null) throw new Error('the card is not on the page');
      card.dispatchEvent(
        new MouseEvent('pointerdown', { bubbles: true, clientX: 10, clientY: 10, button: 0 }),
      );
      document.elementFromPoint = onto;
      window.dispatchEvent(new MouseEvent('pointermove', { clientX: 60, clientY: 60 }));
      window.dispatchEvent(new MouseEvent('pointerup', {}));
      flushSync();
    };

    // Onto the Waiting lane: the row moves state and carries its place, and
    // the card lands in that lane at once - before any wire snapshot could
    // arrive.
    drag(() => document.querySelector('.b-lane[data-state="waiting"]'));
    expect(acts[0]).toEqual({
      task_move: { project: 'proj', id: 't2', to: 'waiting', place: { before: null } },
    });
    expect(
      document.querySelector('.b-lane[data-state="waiting"] .b-card[data-id="t2"]'),
      'the card is in its new lane the moment the pointer lets go',
    ).not.toBeNull();

    // Back in its own lane: the drop position is a rank (the end, here:
    // jsdom's zeroed rects put no card above the point).
    drag(() => document.querySelector('.b-lane[data-state="pending"]'));
    expect(acts[1]).toEqual({ task_rank: { project: 'proj', id: 't2', to: { before: null } } });

    // Onto the orchestrator's seat: the row is assigned to it.
    drag(() => document.querySelector('[data-seat="orchestrator"]'));
    expect(acts[2]).toEqual({ task_assign: { project: 'proj', id: 't2', owner: 'orchestrator' } });

    if (original !== undefined) {
      Object.defineProperty(document, 'elementFromPoint', original);
    } else {
      Reflect.deleteProperty(document, 'elementFromPoint');
    }
  });

  /**
   * The keyboard has the whole drag, not half of it. The arrows re-order a
   * card within its lane, and left and right move it to the neighbouring lane
   * in the order the lanes are drawn - the board's headline action, which the
   * pointer and the keys have to reach alike.
   */
  it('moves a focused card between lanes with the arrows', () => {
    summon(wireWith([row(task('t1', 'a row', 'waiting'))]));
    const press = (key: string): void => {
      // Re-queried per press: the card is drawn in its new lane between them.
      const card = document.querySelector<HTMLElement>('.b-card[data-id="t1"]');
      if (card === null) throw new Error('the card is not on the page');
      card.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }));
      flushSync();
    };

    // A middle lane, so both directions have a neighbour to walk to: the
    // drawn order is Backlog, Waiting, In progress, ... and the card's own
    // state only moves when the wire answers.
    press('ArrowRight');
    expect(acts[0]).toEqual({ task_move: { project: 'proj', id: 't1', to: 'in_progress' } });
    expect(
      document.querySelector('.b-lane[data-state="in_progress"] .b-card[data-id="t1"]'),
      'the card is in the lane the key sent it to',
    ).not.toBeNull();
    press('ArrowLeft');
    expect(acts[1]).toEqual({ task_move: { project: 'proj', id: 't1', to: 'pending' } });
  });

  /**
   * **A keyboard lane step asks for the state alone.** The wire carries the
   * row where the core put it, which for a place-less move is not necessarily
   * last in the lane - a step that recorded itself as ranked would demand the
   * place, call the edit unlanded after the bound, and say it failed while
   * the core had taken it.
   */
  it('lands a keyboard lane step on the state alone', async () => {
    vi.useFakeTimers();
    try {
      // The mount's static type does not carry a component's own exports, so
      // the drive handle is narrowed once, here.
      const frame = mount(Frames, {
        target: document.body,
        props: {
          initial: wireWith([row(task('t1', 'stepped', 'pending'))]),
          onact: (command: Record<string, Record<string, unknown>>) => acts.push(command),
        },
      }) as unknown as { set: (next: { home: HomeWire; board: BoardWire }) => void };
      flushSync();

      const card = document.querySelector<HTMLElement>('.b-card[data-id="t1"]');
      if (card === null) throw new Error('the card is not on the page');
      card.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
      flushSync();
      expect(acts[0]).toEqual({ task_move: { project: 'proj', id: 't1', to: 'waiting' } });

      // The server's answer: the row is in waiting, FIRST - not where a place
      // would have put it, because the step asked for none.
      frame.set(
        wireWith([
          row(task('t1', 'stepped', 'waiting', { rank: 1 })),
          row(task('stay', 'already waiting', 'waiting', { rank: 2 })),
        ]),
      );
      flushSync();
      // The clock ticks every 5s and the bound is 12s, so the tick that reads
      // past it is the one at 15s.
      vi.advanceTimersByTime(16_000);
      flushSync();

      expect(document.querySelector('.b-said'), 'the step read as a failed edit').toBeNull();
      expect(
        document.querySelector('.b-lane[data-state="waiting"] .b-card[data-id="t1"]'),
        'the row sits where the wire put it',
      ).not.toBeNull();
      await unmount(frame);
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * A key that arrives from a control inside the card belongs to that control:
   * the shared picker's sheet renders under document.body, outside the card,
   * so its keys never reach the card's handler and must not re-order the row
   * underneath them.
   */
  it('keeps the picker sheet outside the card so its keys never reach the card', () => {
    summon(wireWith([row(task('t1', 'a row', 'pending', { rank: 1 }))]));
    const pick = document.querySelector<HTMLElement>('button[aria-label="the seat holding a row"]');
    if (pick === null) throw new Error('the owner picker is not on the page');
    const keys = (target: Element): void => {
      target.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
      target.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
      flushSync();
    };

    // The trigger button is a control of its own: its keys must not reach the
    // card as a re-order or as the drawer.
    pick.focus();
    keys(pick);
    expect(acts, 'the trigger key reached the board').toEqual([]);

    pick.click();
    flushSync();
    const sheet = document.querySelector<HTMLElement>('.sheet');
    if (sheet === null) throw new Error('the owner sheet did not open');
    expect(sheet.closest('.b-card'), 'the sheet renders outside the card').toBeNull();
    const overlay = sheet.parentElement;
    expect(overlay?.classList.contains('overlay'), 'the sheet sits in the overlay wrapper').toBe(
      true,
    );
    expect(overlay?.parentElement, 'the overlay renders under document.body').toBe(document.body);
    expect(document.querySelector('.b-card .overlay'), 'no overlay sits inside a card').toBeNull();
    expect(document.querySelector('.b-card .sheet'), 'no sheet sits inside a card').toBeNull();
    expect(document.querySelector('.b-card .veil'), 'no veil sits inside a card').toBeNull();

    sheet.focus();
    keys(sheet);
    const optionRow = sheet.querySelector<HTMLElement>('.pickopt');
    if (optionRow === null) throw new Error('the owner sheet drew no row');
    optionRow.focus();
    keys(optionRow);
    const cancel = sheet.querySelector<HTMLElement>('.cancel');
    if (cancel === null) throw new Error('the owner sheet drew no cancel');
    cancel.focus();
    keys(cancel);

    expect(
      acts,
      'a picker key reached the board (the arrow re-orders, Enter opens the drawer)',
    ).toEqual([]);
    expect(document.querySelector('.sheet'), 'a key closed the sheet').not.toBeNull();
  });

  /**
   * The shared picker's sheet and veil render under document.body, outside
   * the card, so a press on either belongs to the overlay, not to a card drag.
   * The portal keeps the press out of the card's handler; the guard covers
   * presses on controls inside the card (the trigger, a button or a field).
   */
  it('keeps presses on the shared sheet and veil out of the card drag', () => {
    summon(wireWith([row(task('t1', 'a row', 'pending', { rank: 1 }))]));
    const pick = document.querySelector<HTMLElement>('button[aria-label="the seat holding a row"]');
    if (pick === null) throw new Error('the owner picker is not on the page');
    // jsdom performs no layout and carries no elementFromPoint, so the drag's
    // hit test is stubbed: a guard-less press crosses the drag threshold and
    // lands on no lane or seat rather than throwing.
    const original = Object.getOwnPropertyDescriptor(document, 'elementFromPoint');
    document.elementFromPoint = () => null;
    try {
      // A press on the card's own trigger is the control's, not a drag's:
      // moving past the threshold lifts no ghost and marks no card dragging.
      pick.dispatchEvent(
        new MouseEvent('pointerdown', { bubbles: true, button: 0, clientX: 5, clientY: 5 }),
      );
      window.dispatchEvent(
        new MouseEvent('pointermove', { bubbles: true, clientX: 15, clientY: 5 }),
      );
      flushSync();
      expect(
        document.querySelector('.b-card.dragging'),
        'the press started a card drag',
      ).toBeNull();
      expect(document.querySelector('.b-ghost'), 'the press lifted a drag ghost').toBeNull();
      window.dispatchEvent(new MouseEvent('pointerup', { bubbles: true, clientX: 15, clientY: 5 }));
      flushSync();
      // A press with no move leaves the row page unopened and the board untouched.
      pick.dispatchEvent(
        new MouseEvent('pointerdown', { bubbles: true, button: 0, clientX: 5, clientY: 5 }),
      );
      window.dispatchEvent(new MouseEvent('pointerup', { bubbles: true, clientX: 5, clientY: 5 }));
      flushSync();
      expect(acts, 'a press on the in-card trigger reached the board').toEqual([]);
      expect(document.querySelector('.dr'), 'the in-card press opened the row page').toBeNull();
    } finally {
      if (original !== undefined) {
        Object.defineProperty(document, 'elementFromPoint', original);
      } else {
        Reflect.deleteProperty(document, 'elementFromPoint');
      }
    }

    pick.click();
    flushSync();
    const sheet = document.querySelector<HTMLElement>('.sheet');
    const veil = document.querySelector<HTMLElement>('.veil');
    if (sheet === null || veil === null) throw new Error('the owner sheet did not open');
    expect(sheet.closest('.b-card'), 'the sheet renders outside the card').toBeNull();
    const overlay = sheet.parentElement;
    expect(overlay?.classList.contains('overlay'), 'the sheet sits in the overlay wrapper').toBe(
      true,
    );
    expect(overlay?.parentElement, 'the overlay renders under document.body').toBe(document.body);
    expect(veil.closest('.b-card'), 'the veil renders outside the card').toBeNull();
    expect(veil.parentElement, 'the veil sits in the overlay wrapper').toBe(overlay);
    expect(document.querySelector('.b-card .overlay'), 'no overlay sits inside a card').toBeNull();
    expect(document.querySelector('.b-card .sheet'), 'no sheet sits inside a card').toBeNull();
    expect(document.querySelector('.b-card .veil'), 'no veil sits inside a card').toBeNull();
    const grab = sheet.querySelector<HTMLElement>('.grab');
    const heading = sheet.querySelector<HTMLElement>('h2');
    if (grab === null || heading === null) {
      throw new Error('the owner sheet drew no grab or heading');
    }

    for (const target of [sheet, veil, grab, heading]) {
      target.dispatchEvent(
        new MouseEvent('pointerdown', { bubbles: true, button: 0, clientX: 5, clientY: 5 }),
      );
      window.dispatchEvent(new MouseEvent('pointerup', { clientX: 5, clientY: 5 }));
      flushSync();
    }
    expect(acts, 'a press on the sheet, its grab, heading or veil reached the board').toEqual([]);
    expect(document.querySelector('.sheet'), 'the press closed the sheet').not.toBeNull();
  });

  /**
   * A press on a card focuses it. `preventDefault` on the press is what stops
   * the text selection, and it takes the focus a press would have given with
   * it - so without this the arrows would only ever reach a card that Tab
   * reached.
   */
  it('focuses the card a press lands on', () => {
    summon(wireWith([row(task('t1', 'a row', 'pending'))]));
    const card = document.querySelector<HTMLElement>('.b-card[data-id="t1"]');
    if (card === null) throw new Error('the card is not on the page');
    card.dispatchEvent(
      new MouseEvent('pointerdown', { bubbles: true, button: 0, clientX: 5, clientY: 5 }),
    );
    flushSync();
    expect(document.activeElement, 'the press left the focus elsewhere').toBe(card);
  });

  /**
   * An edit the socket will not carry says so, and the card does not move:
   * `dispatch` throws synchronously on a closed socket, and an optimistic
   * placement laid over that throw would leave the board drawing a lane the
   * core never accepted.
   */
  it('says so when the socket will not carry an edit, and moves nothing', () => {
    summon(wireWith([row(task('t1', 'a row', 'pending'))]), () => {
      throw new Error('the socket is not open');
    });

    const original = Object.getOwnPropertyDescriptor(document, 'elementFromPoint');
    document.elementFromPoint = () => document.querySelector('.b-lane[data-state="waiting"]');
    const card = document.querySelector<HTMLElement>('.b-card[data-id="t1"]');
    if (card === null) throw new Error('the card is not on the page');
    card.dispatchEvent(
      new MouseEvent('pointerdown', { bubbles: true, clientX: 10, clientY: 10, button: 0 }),
    );
    window.dispatchEvent(new MouseEvent('pointermove', { clientX: 60, clientY: 60 }));
    window.dispatchEvent(new MouseEvent('pointerup', {}));
    flushSync();

    expect(document.querySelector('.b-said')?.textContent, 'the loss went unsaid').toContain(
      'the socket is closed',
    );
    expect(
      document.querySelector('.b-lane[data-state="waiting"] .b-card[data-id="t1"]'),
      'the card was placed in a lane the core never accepted',
    ).toBeNull();

    if (original !== undefined) {
      Object.defineProperty(document, 'elementFromPoint', original);
    } else {
      Reflect.deleteProperty(document, 'elementFromPoint');
    }
  });

  /**
   * The core's own words for a refused edit draw on the page: a press that
   * did nothing and a press the core refused must not read the same.
   */
  it("draws the core's refusal where the reader is looking", () => {
    const wires = wireWith([row(task('t1', 'a row', 'pending'))]);
    app = mount(Board, {
      target: document.body,
      props: {
        wire: wires.home,
        board: { wire: wires.board, refused: null },
        org: 'TestOrg',
        project: 'proj',
        initialMode: 'board' as const,
        onact: () => {},
        notice: { severity: 'warning' as const, message: 'The board refused a move: nope' },
      },
    });
    flushSync();
    expect(document.querySelector('.b-said.warning')?.textContent).toBe(
      'The board refused a move: nope',
    );
  });

  /**
   * And ONLY that edit's words. The service line carries every producer's
   * report, so a page that drew the last one would put a thread's failed spawn
   * above the lanes, where it reads as something about the board.
   */
  it("draws none of another producer's report", () => {
    const wires = wireWith([row(task('t1', 'a row', 'pending'))]);
    app = mount(Board, {
      target: document.body,
      props: {
        wire: wires.home,
        board: { wire: wires.board, refused: null },
        org: 'TestOrg',
        project: 'proj',
        initialMode: 'board' as const,
        onact: () => {},
        notice: {
          severity: 'error' as const,
          message: 'could not spawn a thread: the directory is gone',
        },
      },
    });
    flushSync();
    expect(document.querySelector('.b-said'), 'a foreign report drew on the board').toBeNull();
  });

  /**
   * A project the fleet does not carry draws as unknown: no lanes to move a
   * card between and no create line, because a row filed here would name a
   * project this forge does not hold. The route is addressable, so the page
   * has to answer for the address rather than invite work against nothing.
   */
  it('draws an unknown project as unknown, and offers it no create line', () => {
    app = mount(Board, {
      target: document.body,
      props: {
        wire: homeWire,
        board: { wire: boardWire, refused: null },
        org: 'TestOrg',
        project: 'nope',
        onact: () => {},
      },
    });
    flushSync();

    expect(document.body.textContent, 'the page did not say the project is unknown').toContain(
      'not one of this forge',
    );
    expect(
      document.querySelector('.b-create'),
      'an unknown project offered a create line',
    ).toBeNull();
    expect(document.querySelector('.b-lanes'), 'an unknown project drew lanes').toBeNull();
  });

  /**
   * The board's own read has its own states, and neither may draw as an
   * unknown project: the read in flight is a wait, and a refusal is the
   * server's words.
   */
  it('draws the read state until the board answers', () => {
    app = mount(Board, {
      target: document.body,
      props: {
        wire: homeWire,
        board: { wire: null, refused: null },
        org: 'TestOrg',
        project: 'proj',
        onact: () => {},
      },
    });
    flushSync();
    expect(document.body.textContent, 'the wait did not draw').toContain('reading the board...');
    expect(document.querySelector('.b-lanes'), 'a wait drew lanes').toBeNull();
  });

  it('draws the server refusal when the board read is refused', () => {
    app = mount(Board, {
      target: document.body,
      props: {
        wire: homeWire,
        board: { wire: null, refused: 'this forge holds no board for you' },
        org: 'TestOrg',
        project: 'proj',
        onact: () => {},
      },
    });
    flushSync();
    expect(document.body.textContent, 'the refusal did not draw its words').toContain(
      'this forge holds no board for you',
    );
    expect(
      document.body.textContent?.split('this forge holds no board for you').length,
      'the refusal was drawn more than once',
    ).toBe(2);
    expect(document.body.textContent, 'a refusal read as a read in flight').not.toContain(
      'reading the board...',
    );
  });

  /**
   * The picker's OPEN sheet, which no server render reaches: the board draws
   * it closed, so its dialog, its rows and the trigger's expanded state would
   * go unguarded by the page's own axe pass - and a dialog is exactly where a
   * role or a name goes missing unnoticed.
   */
  it('draws the open owner picker with no violations', async () => {
    summon(wireWith([row(task('t1', 'a row', 'pending'))]));
    const pick = document.querySelector<HTMLElement>('button[aria-label="the seat holding a row"]');
    if (pick === null) throw new Error('the owner picker is not on the page');
    pick.click();
    flushSync();
    expect(document.querySelector('.sheet'), 'the sheet did not open').not.toBeNull();
    expect(document.querySelector('.sheet h2')?.textContent).toBe('the owner');

    expect(await violationsOf(document.body.innerHTML)).toEqual([]);
  });

  /**
   * **A press the core would refuse is not offered.** A root cannot complete
   * while any child is open, so the strip draws what still has to close and
   * withholds the approve - the send-back stays, because the core takes it.
   */
  it('holds the approve back while a root still has open children', () => {
    summon(
      wireWith([
        row(
          task('epic', 'the epic', 'waiting', {
            verify: 'user',
            waiting_on: { kind: 'user', detail: null, on: [], verification: true },
          }),
          { rollup: [2, 4] },
        ),
        // Two children the close still waits on, and one it does not: a
        // canceled child is terminal, so it must not be what holds the root.
        row(task('c1', 'a child', 'in_progress', { parent: 'epic' })),
        row(task('c2', 'another child', 'pending', { parent: 'epic' })),
        row(task('c3', 'a canceled one', 'canceled', { parent: 'epic' })),
      ]),
    );

    expect(document.body.textContent, 'the strip did not say what holds it').toContain(
      '2 not finished',
    );
    expect(byText('approve'), 'the doomed approve was offered').toBeNull();
    expect(byText('send back'), 'the send-back is the one that works, and it went').not.toBeNull();
  });

  /**
   * And a CHILD in the gate keeps its approve however its own children look:
   * only a root's completion closes a tree, so nothing about a child's
   * children is a refusal the core would make.
   */
  it("leaves a child's approve alone while its own children are open", () => {
    summon(
      wireWith([
        row(task('root', 'the root', 'pending')),
        row(
          task('kid', 'a child', 'waiting', {
            parent: 'root',
            verify: 'user',
            waiting_on: { kind: 'user', detail: null, on: [], verification: true },
          }),
          { rollup: [0, 1] },
        ),
        row(task('grand', 'a grandchild', 'pending', { parent: 'kid' })),
      ]),
    );
    expect(byText('approve'), 'a child row lost the approve the core accepts').not.toBeNull();
    expect(document.querySelector('.b-hold'), 'a child row drew a hold').toBeNull();
  });

  /**
   * **The wait card leads with the ASK** (#2423 look): what is being decided
   * or looked at, then the row's links as doors, then a look's artifact.
   * The row's subject is context under the ask, not the title.
   */
  it('leads a wait card with its ask, its links and a look artifact', () => {
    const mock = {
      kind: 'pr' as const,
      label: 'the mock',
      target: 'https://example.invalid/mock',
    };
    const note = {
      kind: 'path' as const,
      label: 'the design note',
      target: 'https://example.invalid/note',
    };
    summon(
      wireWith([
        row(
          task('w1', 'the row subject', 'waiting', {
            // A look leads with its approve sentence; the row detail is not
            // the ask.
            detail: 'Which mock should ship?',
            verify: 'user',
            waiting_on: {
              kind: 'user',
              detail: null,
              on: [],
              verification: true,
            },
            links: [mock, note],
          }),
        ),
      ]),
    );

    const card = document.querySelector('.b-ask');
    const words = card?.textContent ?? '';
    expect(words, 'the look leads with its approve sentence').toContain(
      'Approve the mock or say what to change',
    );
    expect(
      words.indexOf('Approve the mock or say what to change'),
      'the subject rides under the ask',
    ).toBeLessThan(words.indexOf('the row subject'));
    expect(words, 'the row detail is not the look ask').not.toContain('Which mock should ship?');
    expect(
      card?.querySelectorAll('a[href="https://example.invalid/mock"]').length,
      'the artifact reference is presented once',
    ).toBe(1);
    expect(
      card?.querySelector('a.b-door[href="https://example.invalid/mock"]'),
      'the artifact is a door in the card grammar',
    ).not.toBeNull();
    expect(
      card?.querySelector('a.b-ref[href="https://example.invalid/mock"]'),
      'the artifact is not also a reference-line link',
    ).toBeNull();
    expect(
      card?.querySelector('a.b-ref[href="https://example.invalid/note"]'),
      'the other reference keeps its link',
    ).not.toBeNull();
    expect(words, 'the look names its artifact').toContain('look at');
  });

  /**
   * A seeded or legacy wait with no ask leads with its trimmed subject (the
   * server words it there too); a blank subject keeps the state's sentence.
   */
  it('words a bare wait from its subject, else keeps the state sentence', () => {
    summon(
      wireWith([
        row(
          task('q1', 'a bare question', 'waiting', {
            // A followable reference, so the no-door assertion below can only
            // pass on the verification guard rather than on an empty link list.
            links: [
              {
                kind: 'pr',
                label: 'PR #2425',
                target: 'https://example.invalid/pull/2425',
              },
            ],
            waiting_on: { kind: 'user', detail: null, on: [], verification: false },
          }),
        ),
        row(
          task('q2', '', 'waiting', {
            links: [
              {
                kind: 'pr',
                label: 'PR #2426',
                target: 'https://example.invalid/pull/2426',
              },
            ],
            waiting_on: { kind: 'user', detail: null, on: [], verification: false },
          }),
        ),
      ]),
    );
    const cards = [...document.querySelectorAll('.b-ask')];
    const asks = cards.map((card) => card.querySelector('.b-q')?.textContent?.trim());
    expect(asks, 'a subject-only wait leads with the subject').toContain('a bare question');
    expect(asks, 'a wait with no detail and no subject keeps the state sentence').toContain(
      'A decision is waiting on you.',
    );
    const bare = cards.find(
      (card) => card.querySelector('.b-q')?.textContent?.trim() === 'a bare question',
    );
    const whys = [...(bare?.querySelectorAll('.b-why') ?? [])].map(
      (el) => el.textContent?.trim() ?? '',
    );
    expect(whys, 'a subject-only wait does not repeat its subject under the ask').not.toContain(
      'a bare question',
    );
    const blank = cards.find(
      (card) => card.querySelector('.b-q')?.textContent?.trim() === 'A decision is waiting on you.',
    );
    expect(
      blank?.querySelectorAll('.b-why').length,
      'the blank-subject card keeps its subject and meta lines',
    ).toBe(2);
    for (const card of cards) {
      expect(card.querySelector('a.b-door'), 'a decision has no artifact door').toBeNull();
    }
  });

  it('offers the approve when the row has nothing left to close', () => {
    summon(
      wireWith([
        row(
          task('t1', 'a row', 'waiting', {
            verify: 'user',
            waiting_on: { kind: 'user', detail: null, on: [], verification: true },
          }),
        ),
      ]),
    );
    expect(byText('approve'), 'a row that can complete lost its approve').not.toBeNull();
  });

  /**
   * Every card draws whole: its mark, its subject, its meta line and its
   * measure line - owned or not. An unclaimed card says so rather than
   * leaving the meta blank.
   */
  it('draws each card whole, owned or not', () => {
    summon(
      wireWith([
        row(
          task('o1', 'owned', 'in_progress', {
            owner: { org: 'TestOrg', project: 'proj', label: 'orchestrator' },
          }),
        ),
        row(task('u1', 'unclaimed', 'pending')),
      ]),
    );

    const cards = document.querySelectorAll('.b-lanes .b-card');
    expect(cards.length, 'a card per row').toBe(2);
    for (const card of cards) {
      expect(card.querySelector('.b-mark'), 'the mark').not.toBeNull();
      expect(card.querySelector('.b-row1 .b-sub'), 'the subject').not.toBeNull();
      expect(card.querySelector('.b-meta'), 'the meta line').not.toBeNull();
      expect(card.querySelector('.b-last .b-prog'), 'the measure line').not.toBeNull();
    }
    const unowned = [...cards].find((card) => card.querySelector('.b-un') !== null);
    expect(unowned, 'the unclaimed card names its owner-less state').not.toBeUndefined();

    const ownerTrigger = (subject: string): HTMLElement => {
      const found = document.querySelector<HTMLElement>(
        `button[aria-label="the seat holding ${subject}"]`,
      );
      if (found === null) throw new Error(`the owner trigger for ${subject} is not on the page`);
      return found;
    };
    expect(
      ownerTrigger('owned').querySelector('.who')?.textContent,
      'an owned row shows its seat on the trigger',
    ).toBe('orchestrator');
    expect(
      ownerTrigger('unclaimed').querySelector('.who')?.textContent,
      'an unowned row shows unclaimed on the trigger',
    ).toBe('unclaimed');
  });

  it('draws the blocks chip with its count and the title that explains it', () => {
    summon(
      wireWith([
        row(task('b1', 'the board read', 'in_progress'), { blocks: ['w1', 'w2'] }),
        row(
          task('w1', 'publish the board snapshot', 'waiting', {
            waiting_on: {
              kind: 'dependency',
              detail: null,
              on: ['b1'],
              verification: false,
            },
          }),
        ),
        row(
          task('w2', 'trim the wait schema', 'waiting', {
            waiting_on: {
              kind: 'dependency',
              detail: null,
              on: ['b1'],
              verification: false,
            },
          }),
        ),
      ]),
    );
    const card = document.querySelector('.b-card[data-id="b1"]');
    if (card === null) throw new Error('no blocker card');
    const chip = [...card.querySelectorAll<HTMLElement>('.b-chip')].find(
      (candidate) => candidate.textContent?.trim() === 'blocks 2',
    );
    expect(chip, 'the card drew no blocks chip').not.toBeUndefined();
    expect(chip?.getAttribute('title'), 'the blocks count has no explanation for a reader').toBe(
      '2 rows wait on this one',
    );
    expect(chip?.classList.contains('blue'), 'the blocks chip keeps its tone').toBe(true);
  });

  /**
   * **The measure line's words, with their spaces.** The compiler trims a
   * leading space in markup, so the string the card draws is pinned whole -
   * the fix this piece carries - and with it the tree's two marks: a
   * parent's card carries `epic`, a child's `tree`.
   */
  it('draws the measure line whole and the tree marks', () => {
    summon(
      wireWith([
        row(task('epic', 'the epic', 'pending'), { rollup: [1, 2] }),
        row(
          task('child', 'a child', 'in_progress', {
            parent: 'epic',
            estimate: { words: '1d', secs: 86_400 },
          }),
          { worked_secs: 90_000 },
        ),
      ]),
    );

    expect(
      document.querySelector('.b-card[data-id="child"] .b-time')?.textContent,
      'the space before the slash survived',
    ).toBe('worked 25h / 1d');
    expect(
      document.querySelector('.b-card[data-id="epic"]')?.classList.contains('epic'),
      "a parent's card wears the epic spine",
    ).toBe(true);
    expect(
      document.querySelector('.b-card[data-id="child"]')?.classList.contains('tree'),
      "a child's card wears the tree spine",
    ).toBe(true);
  });

  /**
   * **The epic's doors**: a child's pill jumps to its parent, and the
   * parent's own page lists its tasks, each a door onto its card. The
   * epic's own pill is a label, not a control.
   */
  it('jumps between an epic and its tasks', async () => {
    // jsdom performs no layout: scrollIntoView is a browser call the jump
    // makes, so it is stubbed for the length of the case.
    const original = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollIntoView');
    Object.defineProperty(Element.prototype, 'scrollIntoView', {
      value: (): void => {},
      configurable: true,
      writable: true,
    });
    summon(
      wireWith([
        row(task('epic', 'the epic', 'pending'), { rollup: [1, 2] }),
        row(task('child', 'a child', 'waiting', { parent: 'epic' })),
      ]),
    );

    // The child names its epic in a pill and jumps to it.
    const pill = document.querySelector<HTMLElement>('button[aria-label="jump to the epic"]');
    if (pill === null) throw new Error('the epic pill is not on the page');
    expect(pill.textContent).toContain('the epic');
    pill.click();
    flushSync();
    const epicCard = document.querySelector<HTMLElement>('.b-card[data-id="epic"]');
    expect(document.activeElement, 'the jump lands on the epic').toBe(epicCard);
    expect(epicCard?.classList.contains('b-flash'), 'and the card flashes').toBe(true);

    // The epic's pill is a label: a span, not a button.
    const mark = epicCard?.querySelector('.b-epic-pill');
    expect(mark?.tagName, 'the epic pill is a label').toBe('SPAN');

    // Its page lists its tasks; picking one closes the page and lands on
    // the task's card.
    if (epicCard === null) throw new Error('no epic card');
    epicCard.dispatchEvent(
      new MouseEvent('pointerdown', { bubbles: true, clientX: 10, clientY: 10, button: 0 }),
    );
    window.dispatchEvent(new MouseEvent('pointerup', { clientX: 10, clientY: 10 }));
    flushSync();
    expect(document.querySelector('.dr'), 'the press opens the page').not.toBeNull();
    const taskRow = document.querySelector<HTMLElement>('.dr .dr-kid');
    if (taskRow === null) throw new Error('the task is not listed on the page');
    expect(taskRow.textContent).toContain('a child');
    taskRow.click();
    flushSync();
    await vi.waitFor(() => expect(document.querySelector('.dr')).toBeNull());
    expect(document.activeElement, 'the pick lands on the task').toBe(
      document.querySelector('.b-card[data-id="child"]'),
    );

    if (original !== undefined) {
      Object.defineProperty(Element.prototype, 'scrollIntoView', original);
    } else {
      Reflect.deleteProperty(Element.prototype, 'scrollIntoView');
    }
  });
});

describe("the row's own page", () => {
  /** One row with two moves behind it, as the core records them. */
  const withHistory = (entry: BoardRow): BoardRow => ({
    ...entry,
    history: [
      {
        from: null,
        to: 'pending',
        at: { secs_since_epoch: 1_700_000_000, nanos_since_epoch: 0 },
        by: 'user',
      },
      {
        from: 'pending',
        to: 'in_progress',
        at: { secs_since_epoch: 1_700_000_600, nanos_since_epoch: 0 },
        by: { seat: { org: 'TestOrg', project: 'proj', label: 'orchestrator' } },
      },
    ],
  });

  const press = (card: Element, to?: { x: number; y: number }): void => {
    card.dispatchEvent(
      new MouseEvent('pointerdown', { bubbles: true, clientX: 10, clientY: 10, button: 0 }),
    );
    if (to !== undefined) {
      // jsdom performs no layout and carries no elementFromPoint, so the hit
      // test is stubbed: the drag's point resolves to nothing, which lands
      // the card on no lane and no seat.
      const original = Object.getOwnPropertyDescriptor(document, 'elementFromPoint');
      document.elementFromPoint = () => null;
      window.dispatchEvent(new MouseEvent('pointermove', { clientX: to.x, clientY: to.y }));
      if (original !== undefined) {
        Object.defineProperty(document, 'elementFromPoint', original);
      } else {
        Reflect.deleteProperty(document, 'elementFromPoint');
      }
    }
    window.dispatchEvent(new MouseEvent('pointerup', { clientX: 10, clientY: 10 }));
    flushSync();
  };

  /**
   * **A press that never moves is the click**, and a drag is not: the card's
   * page opens with the row's own words and the moves the core recorded.
   */
  it('opens the page on a click, with the row its history, and not on a drag', async () => {
    const held = row(
      task('h1', 'the row to open', 'in_progress', {
        owner: { org: 'TestOrg', project: 'proj', label: 'orchestrator' },
      }),
    );
    summon(wireWith([withHistory(held)]));
    const card = document.querySelector('.b-card[data-id="h1"]');
    if (card === null) throw new Error('no card');

    press(card);
    const drawer = document.querySelector('.dr');
    expect(drawer, 'the click opens the row page').not.toBeNull();
    expect(drawer?.textContent, "the row's own words").toContain('the row to open');
    expect(drawer?.textContent, 'and the moves the core recorded').toContain(
      'moved to in progress by orchestrator',
    );

    // Escape steps back through the drawer's history entry, and a pop is a
    // task: the close lands on it.
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    flushSync();
    await vi.waitFor(() => expect(document.querySelector('.dr')).toBeNull());

    press(card, { x: 80, y: 80 });
    expect(document.querySelector('.dr'), 'a drag is not a click').toBeNull();
  });

  /**
   * **The row page leads with the ASK** (#2423 look): a look's approve
   * sentence, then the row's links as doors, then the look's artifact. The
   * row's detail is the brief, not the ask. The subject is context under the
   * ask, not the thing the page says first.
   */
  it("leads the row page with the wait's ask, links and artifact", () => {
    const mock = {
      kind: 'pr' as const,
      label: 'the mock',
      target: 'https://example.invalid/mock',
    };
    const note = {
      kind: 'path' as const,
      label: 'the design note',
      target: 'https://example.invalid/note',
    };
    summon(
      wireWith([
        row(
          task('w1', 'the row subject', 'waiting', {
            // A look leads with its approve sentence; the row detail is not
            // the ask.
            detail: 'Which mock should ship?',
            verify: 'user',
            waiting_on: {
              kind: 'user',
              detail: null,
              on: [],
              verification: true,
            },
            links: [mock, note],
          }),
        ),
      ]),
    );
    const card = document.querySelector('.b-card[data-id="w1"]');
    if (card === null) throw new Error('no card');
    press(card);
    const drawer = document.querySelector('.dr');
    const ask = drawer?.querySelector('.dr-ask');
    expect(ask?.textContent, 'the look ask is the approve sentence').toContain(
      'Approve the mock or say what to change',
    );
    expect(
      ask
        ?.querySelector('.q')
        ?.textContent?.trim()
        .startsWith('Approve the mock or say what to change'),
      'the ask is the first thing the section says, not the state sentence',
    ).toBe(true);
    expect(
      drawer?.querySelector('.dr-detail')?.textContent,
      "the row's detail renders as the brief, not the ask",
    ).toBe('Which mock should ship?');
    expect(
      ask?.querySelectorAll('a[href="https://example.invalid/mock"]').length,
      'the artifact reference is presented once in the ask block',
    ).toBe(1);
    expect(
      ask?.querySelector('a.b-door[href="https://example.invalid/mock"]'),
      'the artifact is the same door control',
    ).not.toBeNull();
    expect(
      ask?.querySelector('a.b-ref[href="https://example.invalid/mock"]'),
      'the artifact is not also a reference-line link',
    ).toBeNull();
    expect(
      ask?.querySelector('a.b-ref[href="https://example.invalid/note"]'),
      'the other reference keeps its link',
    ).not.toBeNull();
    expect(drawer?.textContent, 'the look names its artifact').toContain('look at');
  });

  /**
   * **An orchestrator wait's row page leads with its question.** The question
   * is the whole ask: the orchestrator should not have to parse it back out of prose, and
   * the state sentence under it says who the answer belongs to. The wait is
   * not the person's, so the card keeps it out of the waiting strip.
   */
  it("leads an orchestrator wait's row page with the question", () => {
    summon(
      wireWith([
        row(
          task('l1', 'a block on the orchestrator', 'waiting', {
            waiting_on: {
              kind: 'orchestrator',
              detail: null,
              question: 'ship the additive shape?',
              on: [],
              verification: false,
            },
          }),
        ),
      ]),
    );
    const card = document.querySelector('.b-card[data-id="l1"]');
    if (card === null) throw new Error('no card');
    press(card);
    const ask = document.querySelector('.dr .dr-ask');
    expect(
      ask?.textContent?.trim().startsWith('ship the additive shape?'),
      'the ask is the question, first',
    ).toBe(true);
    expect(ask?.textContent, 'and the state sentence says whose answer it is').toContain(
      "Waiting on the orchestrator's answer.",
    );
  });

  /**
   * A look's detail is its brief, not its ask: the ask is the approve
   * sentence and the detail renders in its own brief block.
   */
  it("renders a look's detail as the brief under the approve sentence", () => {
    summon(
      wireWith([
        row(
          task('w1', 'the vault cache', 'waiting', {
            detail: 'the whole ledger of what changed',
            verify: 'user',
            links: [
              {
                kind: 'pr',
                label: 'PR #3475',
                target: 'https://example.invalid/pull/3475',
              },
            ],
            waiting_on: {
              kind: 'user',
              detail: null,
              on: [],
              verification: true,
            },
          }),
        ),
      ]),
    );
    const card = document.querySelector('.b-card[data-id="w1"]');
    if (card === null) throw new Error('no card');
    press(card);
    const drawer = document.querySelector('.dr');
    const askEl = drawer?.querySelector('.dr-ask .q') ?? null;
    const detailEl = drawer?.querySelector('.dr-detail') ?? null;
    expect(askEl?.textContent?.trim()).toBe('Approve PR #3475 or say what to change');
    expect(detailEl?.textContent, "the look's detail is its own brief block").toBe(
      'the whole ledger of what changed',
    );
    if (askEl === null || detailEl === null) {
      throw new Error('the look lacks its ask sentence or brief');
    }
    expect(
      askEl.compareDocumentPosition(detailEl) & Node.DOCUMENT_POSITION_FOLLOWING,
      "the row's brief sits under the ask it belongs to",
    ).not.toBe(0);
  });

  /**
   * **A non-user waiting row keeps its brief above the wait section.** Its
   * task detail is not the ask (the wait states its own), so the row's brief
   * stays with its fields and the wait follows it, rather than the brief
   * moving under an ask it does not answer.
   */
  it('keeps a non-user waiting row brief above the wait section', () => {
    summon(
      wireWith([
        row(
          task('d1', 'a row blocked on a parser', 'waiting', {
            detail: 'the row brief',
            waiting_on: {
              kind: 'dependency',
              detail: 'blocked on the parser',
              on: ['parser'],
              verification: false,
            },
          }),
        ),
      ]),
    );
    const card = document.querySelector('.b-card[data-id="d1"]');
    if (card === null) throw new Error('no card');
    press(card);
    const drawer = document.querySelector('.dr');
    const detailEl = drawer?.querySelector('.dr-detail') ?? null;
    const askEl = drawer?.querySelector('.dr-ask') ?? null;
    const heading = [...(drawer?.querySelectorAll('h3') ?? [])].find(
      (el) => el.textContent?.trim() === 'What it waits on',
    );
    expect(detailEl?.textContent, "the row's detail renders as its brief").toBe('the row brief');
    expect(askEl?.querySelector('.q')?.textContent?.trim(), 'the wait detail is the ask').toBe(
      'blocked on the parser',
    );
    expect(
      askEl?.querySelector('.dr-detail'),
      'the brief is not repeated under the ask',
    ).toBeNull();
    if (detailEl === null || heading === undefined || askEl === null) {
      throw new Error('the row page lacks its brief, wait heading or ask');
    }
    expect(
      detailEl.compareDocumentPosition(heading) & Node.DOCUMENT_POSITION_FOLLOWING,
      'the brief sits above the wait heading',
    ).not.toBe(0);
    expect(
      detailEl.compareDocumentPosition(askEl) & Node.DOCUMENT_POSITION_FOLLOWING,
      'the brief sits above the ask block',
    ).not.toBe(0);
  });

  /**
   * **A subject-only user wait does not repeat its subject.** The row page
   * already heads with the subject, so the ask block says the state's own
   * sentence rather than echoing the header.
   */
  it('does not repeat a subject-only wait subject under the ask', () => {
    summon(
      wireWith([
        row(
          task('q1', 'a bare question', 'waiting', {
            waiting_on: { kind: 'user', detail: null, on: [], verification: false },
          }),
        ),
      ]),
    );
    const card = document.querySelector('.b-card[data-id="q1"]');
    if (card === null) throw new Error('no card');
    press(card);
    const drawer = document.querySelector('.dr');
    expect(
      drawer?.querySelector('.dr-title .t')?.textContent?.trim(),
      'the header names the subject',
    ).toBe('a bare question');
    expect(
      drawer?.querySelector('.dr-ask .q')?.textContent?.trim(),
      'the ask does not repeat the header subject',
    ).toBe('A decision is waiting on you.');
    expect(
      drawer?.querySelector('.dr-ask')?.textContent,
      'the subject is not said twice in the ask block',
    ).not.toContain('a bare question');
  });

  /**
   * **Only a wait on the user drops an ask that repeats the header
   * subject.** A non-user wait whose detail equals the subject keeps its
   * ask block and the state line under it: the subject-repeat rule belongs
   * to the user ask that falls back to the subject, not to a wait that
   * states its own ask.
   */
  it('keeps a non-user wait ask when it matches the subject', () => {
    summon(
      wireWith([
        row(
          task('d2', 'blocked on the parser', 'waiting', {
            waiting_on: {
              kind: 'dependency',
              detail: 'blocked on the parser',
              on: ['parser'],
              verification: false,
            },
          }),
        ),
      ]),
    );
    const card = document.querySelector('.b-card[data-id="d2"]');
    if (card === null) throw new Error('no card');
    press(card);
    const drawer = document.querySelector('.dr');
    expect(
      drawer?.querySelector('.dr-ask .q')?.textContent?.trim(),
      'the dependency wait keeps its detail as the ask',
    ).toBe('blocked on the parser');
    expect(
      drawer?.querySelector('.dr-ask .from')?.textContent?.trim(),
      'the state line under the ask names the blocker',
    ).toBe('Waiting on parser.');
  });

  /**
   * An inherited park is not the reader's (#2423/A): its page says a plain
   * "Waiting." and offers no approve, never the look's sentence with no
   * control behind it.
   */
  it('draws an inherited park as a plain wait with no look control', () => {
    summon(
      wireWith([
        row(
          task('i1', 'an inherited park', 'waiting', {
            // A followable reference, so the drawer's no-door assertion can
            // only pass on its own verification-and-own-gate guard.
            links: [
              {
                kind: 'pr',
                label: 'PR #2425',
                target: 'https://example.invalid/pull/2425',
              },
            ],
            waiting_on: { kind: 'user', detail: null, on: [], verification: true },
          }),
        ),
      ]),
    );
    const card = document.querySelector('.b-card[data-id="i1"]');
    if (card === null) throw new Error('no card');
    press(card);
    const drawer = document.querySelector('.dr');
    expect(
      drawer?.querySelector('.dr-state')?.textContent?.trim(),
      'the header names the plain state, not a look',
    ).toBe('waiting');
    expect(drawer?.textContent, 'the park reads as a plain wait').toContain('Waiting.');
    expect(drawer?.textContent, 'the look sentence is not drawn').not.toContain(
      'waits on your approval',
    );
    expect(byText('approve'), 'and no approve is offered').toBeNull();
    expect(drawer?.querySelector('a.b-door'), 'and no artifact door is drawn').toBeNull();
  });

  /**
   * An orchestrator-attested completion carries its mark on the card and the quoted
   * approval in the drawer, and the drawer's reopen hands the user's own
   * strike back as one command (#2423/B).
   */
  /** The bulk read carries the window's fields only; the drawer asks for the
   *  rest once, and a second opening does not repeat the ask. */
  it('asks for the row whole when the drawer opens, once', () => {
    summon(wireWith([row(task('d1', 'a row', 'in_progress'))]));
    const card = document.querySelector('.b-card[data-id="d1"]');
    if (card === null) throw new Error('no card');
    press(card);
    expect(acts[0]).toEqual({ task_detail: { project: 'proj', id: 'd1' } });
    document.querySelector<HTMLElement>('.dr-x')?.click();
    flushSync();
    press(card);
    expect(acts.filter((command) => 'task_detail' in command)).toHaveLength(1);
  });

  it('marks an attested row on the archived shelf and opens its page for the reopen', async () => {
    const attested = {
      evidence: 'Looks right - merge',
      at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
    };
    const ended = task('a1', 'an attested look', 'completed', { attested });
    const frame = await summonArchive([ended]);
    expect(document.body.textContent, 'the shelf lost the mark').toContain('orchestrator attested');

    const door = [...document.querySelectorAll<HTMLElement>('.w-exc button')].find(
      (button) => button.textContent?.trim() === 'an attested look',
    );
    if (door === undefined) throw new Error('the archived row has no door');
    door.click();
    flushSync();
    // The row left the bulk board when it ended, so the page's own read asks
    // for it whole and the drawer draws from that answer.
    expect(acts.at(-1)).toEqual({ task_detail: { project: 'proj', id: 'a1' } });
    const first = boardWire.projects[0];
    if (first === undefined) throw new Error('the fixture holds no project');
    frame.set({
      home: homeWire,
      board: { ...boardWire, projects: [{ ...first, rows: [], detail: [row(ended)] }] },
    });
    flushSync();
    const drawer = document.querySelector('.dr');
    expect(drawer?.textContent, 'the row page did not draw the closed row').toContain(
      'Looks right - merge',
    );
    byText('reopen')?.click();
    flushSync();
    expect(acts.at(-1)).toEqual({ task_reopen: { project: 'proj', id: 'a1' } });

    // A read the page applies without the drawer's set leaves the open id
    // absent; the page asks again rather than drawing a blank page.
    frame.set({ home: homeWire, board: { ...boardWire, projects: [{ ...first, rows: [] }] } });
    flushSync();
    expect(acts.at(-1), 'the absent row is asked again').toEqual({
      task_detail: { project: 'proj', id: 'a1' },
    });
    frame.set({
      home: homeWire,
      board: { ...boardWire, projects: [{ ...first, rows: [], detail: [row(ended)] }] },
    });
    flushSync();
    expect(document.querySelector('.dr')?.textContent, 'the page drew again').toContain(
      'Looks right - merge',
    );
  });

  /** The user reserves a pick from the row page, and the board says so. */
  it('reserves and releases a pick from the drawer', () => {
    summon(wireWith([row(task('r1', 'a pick', 'pending'))]));
    const card = document.querySelector('.b-card[data-id="r1"]');
    if (card === null) throw new Error('no card');
    press(card);
    byText('reserve for you')?.click();
    flushSync();
    expect(acts.at(-1)).toEqual({ task_reserve: { project: 'proj', id: 'r1', reserved: true } });

    // And a reserved row draws the mark, with the release door.
    summon(wireWith([row(task('r2', 'a reserved pick', 'pending', { reserved: 'user' }))]));
    expect(document.body.textContent, 'the reserved mark is missing').toContain('reserved for you');
    const reserved = document.querySelector('.b-card[data-id="r2"]');
    if (reserved === null) throw new Error('no reserved card');
    press(reserved);
    byText('release')?.click();
    flushSync();
    expect(acts.at(-1)).toEqual({ task_reserve: { project: 'proj', id: 'r2', reserved: false } });
  });

  /**
   * A row whose links collide draws on the card and in the drawer: the lists
   * key on the position, since the entries carry no identity the wire
   * guarantees unique.
   */
  it('draws a row whose links collide, on the card and in the drawer', () => {
    const link = (target: string): TaskLinkWire => ({
      kind: 'issue',
      label: null,
      target,
    });
    summon(
      wireWith([
        row(
          task('l1', 'links that read alike', 'in_progress', {
            links: [
              link('2098'),
              link('https://github.com/busytools/forge/issues/2098'),
              link('2098'),
            ],
          }),
        ),
      ]),
    );
    const holds = (root: Element | null): string[] =>
      [...(root?.querySelectorAll('a, .b-link, span') ?? [])]
        .map((el) => (el.textContent ?? '').trim())
        .filter((word) => word.includes('2098'));
    expect(holds(document.querySelector('.b-card')), 'every link draws on the card').toEqual([
      '2098',
      '2098',
      '2098',
    ]);

    const card = document.querySelector('.b-card[data-id="l1"]');
    if (card === null) throw new Error('no card');
    press(card);
    expect(document.querySelector('.dr'), 'the click opens the row page').not.toBeNull();
    expect(holds(document.querySelector('.dr')), 'and every link draws in the drawer').toEqual([
      '2098',
      'https://github.com/busytools/forge/issues/2098',
      '2098',
    ]);
  });

  /**
   * The cap is stated where it bites, and only where it bites: a drawer on a
   * row whose carry the cap bound words the whole count beside the moves it
   * draws, and a row that rode whole draws no line at all.
   */
  it('says how many moves a capped row withholds, and stays quiet otherwise', () => {
    const capped = withHistory(row(task('cap', 'a long trail', 'in_progress')));
    const whole = withHistory(row(task('all', 'a short trail', 'pending')));
    summon(
      wireWith([
        { ...capped, history_total: 43 },
        { ...whole, history_total: 2 },
      ]),
    );

    const capCard = document.querySelector('.b-card[data-id="cap"]');
    if (capCard === null) throw new Error('no card');
    press(capCard);
    const drawer = document.querySelector('.dr');
    expect(drawer?.querySelector('p.dim')?.textContent?.trim(), 'the cap is stated').toBe(
      'showing the last 2 of 43',
    );
    expect(drawer?.querySelectorAll('.dr-hist .h').length, 'and what it has is drawn').toBe(2);

    const allCard = document.querySelector('.b-card[data-id="all"]');
    if (allCard === null) throw new Error('no card');
    press(allCard);
    const next = document.querySelector('.dr');
    expect(next?.querySelector('p.dim'), 'a row under the cap states nothing').toBeNull();
    expect(next?.querySelectorAll('.dr-hist .h').length, 'and draws its whole trail').toBe(2);
  });

  it('gives the keyboard back to the card when the page closes', async () => {
    summon(wireWith([row(task('k1', 'keyboarded', 'pending'))]));
    const card = document.querySelector<HTMLElement>('.b-card[data-id="k1"]');
    if (card === null) throw new Error('no card');
    card.focus();
    card.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    flushSync();
    expect(document.querySelector('.dr'), 'Enter opens the row page').not.toBeNull();

    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    flushSync();
    await vi.waitFor(() => expect(document.activeElement).toBe(card));
  });

  it('answers a decision from the row page, with the row it answers', () => {
    summon(
      wireWith([
        row(
          task('w1', 'needs you', 'waiting', {
            waiting_on: { kind: 'user', detail: 'the words', on: [], verification: false },
          }),
        ),
      ]),
    );
    const card = document.querySelector('.b-card[data-id="w1"]');
    if (card === null) throw new Error('no card');
    press(card);

    const answer = document.querySelector<HTMLInputElement>('.dr input[placeholder="your answer"]');
    if (answer === null) throw new Error('the row page carries no answer box');
    answer.value = 'keep the window raise';
    answer.dispatchEvent(new Event('input'));
    flushSync();
    const button = [...document.querySelectorAll<HTMLButtonElement>('.dr .dr-btn')].find(
      (candidate) => candidate.textContent?.trim() === 'answer',
    );
    button?.click();
    flushSync();
    expect(acts.at(-1)).toEqual({
      task_answer: { project: 'proj', id: 'w1', text: 'keep the window raise' },
    });
  });

  /**
   * The done mark is the house's tick, not a coloured blob: the chat draws a
   * settled turn the same way, and one glyph per meaning is the point.
   */
  it("draws the house's tick for a completed row on the archived shelf", async () => {
    await summonArchive([task('c1', 'shipped', 'completed')]);
    expect(
      document.querySelector('.w-exc .b-mark.b-done')?.innerHTML,
      'the done mark is the check',
    ).toContain('i-check');
    expect(
      document.querySelector('.w-exc .b-mark.b-done')?.innerHTML,
      'and not the fail cross',
    ).not.toContain('i-x');
    expect(document.querySelector('.w-exc')?.textContent, 'the row is named').toContain('shipped');
    expect(await violationsOf(document.body.innerHTML), 'the shelf draws clean').toEqual([]);
  });

  it("keeps the board reachable through Android's Back", () => {
    summon(wireWith([row(task('b1', 'backed', 'pending'))]));
    const card = document.querySelector('.b-card[data-id="b1"]');
    if (card === null) throw new Error('no card');
    press(card);
    expect(document.querySelector('.dr'), 'the click opens the row page').not.toBeNull();

    // The hardware Back is a pop: the drawer closes and consumes its entry.
    window.dispatchEvent(new PopStateEvent('popstate'));
    flushSync();
    expect(document.querySelector('.dr'), 'the pop closed the row page').toBeNull();
  });

  /**
   * **The gate is the core's rule, not the rollup.** A root whose children are
   * all TERMINAL - one of them failed - may close (the core counts
   * `Completed | Failed | Canceled`), where the rollup still reads not-done;
   * and a child row is never gated at all. The drawer must offer exactly what
   * the strip offers.
   */
  const gated = (open: TaskStatus): BoardRow[] => [
    row(
      task('e1', 'the epic', 'waiting', {
        verify: 'user',
        waiting_on: { kind: 'user', detail: 'the words', on: [], verification: true },
      }),
    ),
    row(task('c1', 'a child', open, { parent: 'e1' })),
  ];

  const approveButton = (): HTMLButtonElement | undefined =>
    [...document.querySelectorAll<HTMLButtonElement>('.dr .dr-btn')].find(
      (candidate) => candidate.textContent?.trim() === 'approve',
    );

  const openFirst = (): void => {
    const card = document.querySelector('.b-card[data-id="e1"]');
    if (card === null) throw new Error('no epic card');
    press(card);
  };

  it('offers approve when every child is terminal, even a failed one', () => {
    summon(wireWith(gated('failed')));
    openFirst();
    expect(
      approveButton(),
      'a failed child still closes, so the core allows it',
    ).not.toBeUndefined();
  });

  it("holds approve with the strip's words while a child is open", () => {
    summon(wireWith(gated('in_progress')));
    openFirst();
    expect(approveButton(), 'a press the core refuses must not be offered').toBeUndefined();
    expect(
      document.querySelector('.dr-hold')?.textContent,
      'the hold says what is missing',
    ).toContain('not finished');
  });

  it('faces axe with the row page open', async () => {
    const held = row(
      task('a1', 'axe it', 'waiting', {
        waiting_on: { kind: 'user', detail: 'pick one', on: [], verification: false },
      }),
    );
    summon(wireWith([withHistory(held)]));
    const card = document.querySelector('.b-card[data-id="a1"]');
    if (card === null) throw new Error('no card');
    press(card);
    expect(document.querySelector('.dr'), 'the row page is open').not.toBeNull();
    expect(await violationsOf(document.body.innerHTML)).toEqual([]);
  });

  /**
   * **A parent's page lists its tasks; a childless page draws no list - and
   * both face axe with the marks' controls on screen.** The tree draws on
   * the page a child's card opens too (the parent pill, the head spine, the
   * jump), so the scans run over both shapes.
   */
  it("lists a parent's tasks, none for a childless row, and faces axe alike", async () => {
    summon(
      wireWith([
        row(task('epic', 'the epic', 'pending'), { rollup: [1, 2] }),
        row(
          task('child', 'a child', 'waiting', {
            parent: 'epic',
            estimate: { words: '1d', secs: 86_400 },
          }),
          // The parent's NAME rides the wire's own field, which is what the
          // row's page reads for its spine and pill.
          { worked_secs: 90_000, parent_subject: 'the epic' },
        ),
      ]),
    );
    const open = (id: string): void => {
      const card = document.querySelector<HTMLElement>(`.b-card[data-id="${id}"]`);
      if (card === null) throw new Error(`no card ${id}`);
      press(card);
      flushSync();
    };

    open('child');
    expect(document.querySelector('.dr'), 'the page is open').not.toBeNull();
    expect(document.querySelector('.dr .dr-kid'), 'a childless page drew a task list').toBeNull();
    const worked = [...document.querySelectorAll('.dr dt')].find(
      (t) => t.textContent?.trim() === 'worked',
    );
    expect(worked?.nextElementSibling?.textContent, 'the worked line keeps its space').toBe(
      '25h of 1d',
    );
    expect(document.querySelector('.dr-head.tree'), 'a child page wears the spine').not.toBeNull();
    expect(await violationsOf(document.body.innerHTML)).toEqual([]);
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    flushSync();
    await vi.waitFor(() => expect(document.querySelector('.dr')).toBeNull());

    open('epic');
    const heading = document.querySelector('.dr h3');
    expect(heading?.textContent, 'the list is headed').toContain('Its tasks');
    expect(
      [...document.querySelectorAll('.dr .dr-kid .l')].some((l) =>
        l.textContent?.includes('a child'),
      ),
      'the child is listed',
    ).toBe(true);
    expect(await violationsOf(document.body.innerHTML)).toEqual([]);
  });

  it('a multi-blocker row page lists each blocker as a door and jumps to it', async () => {
    const original = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollIntoView');
    Object.defineProperty(Element.prototype, 'scrollIntoView', {
      value: (): void => {},
      configurable: true,
      writable: true,
    });
    try {
      summon(
        wireWith([
          row(
            task('b1', 'the board read', 'in_progress', {
              owner: { org: 'TestOrg', project: 'proj', label: 'fleet' },
            }),
          ),
          row(
            task('b2', 'the store split', 'pending', {
              owner: { org: 'TestOrg', project: 'proj', label: 'steward' },
            }),
          ),
          row(
            task('w1', 'wire the multi-blocker wait', 'waiting', {
              waiting_on: {
                kind: 'dependency',
                detail: null,
                on: ['b1', 'b2'],
                verification: false,
              },
            }),
          ),
        ]),
      );
      const card = document.querySelector('.b-card[data-id="w1"]');
      if (card === null) throw new Error('no waiter card');
      press(card);
      const drawer = document.querySelector('.dr');
      expect(drawer, 'the press opens the row page').not.toBeNull();
      expect(await violationsOf(document.body.innerHTML), 'the blocker doors draw clean').toEqual(
        [],
      );
      const doors = [...document.querySelectorAll<HTMLElement>('.dr .dr-asks .dr-kid')];
      expect(doors).toHaveLength(2);
      expect(doors.map((door) => door.querySelector('.l')?.textContent)).toEqual([
        'In progress \u{b7} the board read',
        'Backlog \u{b7} the store split',
      ]);
      expect(doors.map((door) => door.querySelector('.who')?.textContent)).toEqual([
        'fleet',
        'steward',
      ]);
      expect(doors.map((door) => door.getAttribute('aria-label'))).toEqual([
        'jump to In progress \u{b7} the board read (fleet)',
        'jump to Backlog \u{b7} the store split (steward)',
      ]);
      expect(doors[0]?.tagName, 'an opening blocker is a button').toBe('BUTTON');

      doors[0]?.click();
      flushSync();
      await vi.waitFor(() => expect(document.querySelector('.dr')).toBeNull());
      expect(document.activeElement, 'the door lands on the blocker card').toBe(
        document.querySelector('.b-card[data-id="b1"]'),
      );
    } finally {
      if (original !== undefined) {
        Object.defineProperty(Element.prototype, 'scrollIntoView', original);
      } else {
        Reflect.deleteProperty(Element.prototype, 'scrollIntoView');
      }
    }
  });

  it('a row page draws its blocks section only when it blocks something', () => {
    summon(
      wireWith([
        row(task('b1', 'the board read', 'in_progress'), { blocks: ['w1'] }),
        row(
          task('w1', 'publish the board snapshot', 'waiting', {
            owner: { org: 'TestOrg', project: 'proj', label: 'steward' },
            waiting_on: {
              kind: 'dependency',
              detail: null,
              on: ['b1'],
              verification: false,
            },
          }),
        ),
        row(task('x1', 'nothing waits on this', 'in_progress')),
      ]),
    );
    const open = (id: string): void => {
      const card = document.querySelector<HTMLElement>(`.b-card[data-id="${id}"]`);
      if (card === null) throw new Error(`no card ${id}`);
      press(card);
      flushSync();
    };

    open('b1');
    const headings = [...document.querySelectorAll('.dr h3')].map((head) =>
      head.textContent?.trim(),
    );
    expect(headings).toContain('Blocks');
    const doors = [...document.querySelectorAll<HTMLElement>('.dr .dr-kids .dr-kid')];
    expect(doors.map((door) => door.querySelector('.l')?.textContent)).toEqual([
      'Waiting \u{b7} publish the board snapshot',
    ]);
    expect(doors.map((door) => door.querySelector('.who')?.textContent)).toEqual(['steward']);
    expect(doors[0]?.getAttribute('aria-label')).toBe(
      'jump to Waiting \u{b7} publish the board snapshot (steward)',
    );

    document.querySelector<HTMLElement>('.dr-x')?.click();
    flushSync();
    open('x1');
    const xHeadings = [...document.querySelectorAll('.dr h3')].map((head) =>
      head.textContent?.trim(),
    );
    expect(xHeadings, 'a row that blocks nothing draws no Blocks heading').not.toContain('Blocks');
    expect(document.querySelector('.dr .dr-kids'), 'and no blocks list').toBeNull();
  });

  it('a row page draws both waits and blocks', () => {
    summon(
      wireWith([
        row(task('b1', 'the board read', 'in_progress')),
        row(
          task('w1', 'wire the multi-blocker wait', 'waiting', {
            waiting_on: {
              kind: 'dependency',
              detail: null,
              on: ['b1'],
              verification: false,
            },
          }),
          { blocks: ['w2', 'w3'] },
        ),
        row(
          task('w2', 'publish the board snapshot', 'waiting', {
            owner: { org: 'TestOrg', project: 'proj', label: 'steward' },
            waiting_on: {
              kind: 'dependency',
              detail: null,
              on: ['w1'],
              verification: false,
            },
          }),
        ),
        row(
          task('w3', 'trim the wait schema', 'waiting', {
            owner: { org: 'TestOrg', project: 'proj', label: 'docs-cut' },
            waiting_on: {
              kind: 'dependency',
              detail: null,
              on: ['w1'],
              verification: false,
            },
          }),
        ),
      ]),
    );
    const card = document.querySelector('.b-card[data-id="w1"]');
    if (card === null) throw new Error('no waiter card');
    press(card);
    const drawer = document.querySelector('.dr');
    expect(drawer, 'the press opens the row page').not.toBeNull();
    const headings = [...document.querySelectorAll('.dr h3')].map((head) =>
      head.textContent?.trim(),
    );
    expect(headings).toEqual(['What it waits on', 'Blocks', 'History']);
    expect(
      [...document.querySelectorAll('.dr .dr-asks .dr-kid .l')].map((l) => l.textContent),
    ).toEqual(['In progress \u{b7} the board read']);
    expect(
      [...document.querySelectorAll('.dr .dr-kids .dr-kid .l')].map((l) => l.textContent),
    ).toEqual(['Waiting \u{b7} publish the board snapshot', 'Waiting \u{b7} trim the wait schema']);
    expect(
      [...document.querySelectorAll('.dr .dr-kids .dr-kid .who')].map((who) => who.textContent),
    ).toEqual(['steward', 'docs-cut']);
  });

  it('a multi-blocker wait states that every blocker must end', () => {
    summon(
      wireWith([
        row(task('b1', 'the board read', 'in_progress')),
        row(task('b2', 'the store split', 'pending')),
        row(task('b3', 'the policy note', 'in_progress')),
        row(
          task('w1', 'wire the multi-blocker wait', 'waiting', {
            waiting_on: {
              kind: 'dependency',
              detail: null,
              on: ['b1', 'b2', 'b3'],
              verification: false,
            },
          }),
        ),
        row(
          task('single', 'waits on one', 'waiting', {
            waiting_on: {
              kind: 'dependency',
              detail: null,
              on: ['b1'],
              verification: false,
            },
          }),
        ),
      ]),
    );
    const open = (id: string): void => {
      const card = document.querySelector<HTMLElement>(`.b-card[data-id="${id}"]`);
      if (card === null) throw new Error(`no card ${id}`);
      press(card);
      flushSync();
    };

    open('w1');
    const box = document.querySelector('.dr .dr-ask');
    expect(box?.querySelector('.q')?.textContent?.trim()).toBe('Waiting on 3 tasks.');
    expect(
      [...(box?.querySelectorAll('.from') ?? [])].map((line) => line.textContent?.trim()),
      'the wait states that every blocker must end',
    ).toEqual(['all three must end before this row is released']);
    expect(box?.querySelectorAll('.dr-asks .dr-kid')).toHaveLength(3);
    expect(
      box?.querySelector('.dr-asks .dr-kid')?.getAttribute('aria-label'),
      'a door with no owner keeps the name without a parenthetical',
    ).toBe('jump to In progress \u{b7} the board read');

    document.querySelector<HTMLElement>('.dr-x')?.click();
    flushSync();
    open('single');
    expect(document.querySelector('.dr .dr-ask .q')?.textContent?.trim()).toBe('Waiting on b1.');
    expect(
      [...document.querySelectorAll('.dr .dr-ask .from')].map((line) => line.textContent?.trim()),
      'a single blocker draws no note',
    ).toEqual([]);
  });

  /**
   * **A door jumps from whichever face opened the drawer.** The board opens
   * on the window, which draws no lane cards, so `jumpTo` must switch to the
   * full board before it looks for the target.
   */
  it('jumps from a window-opened row page to the full board and its card', async () => {
    const original = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollIntoView');
    Object.defineProperty(Element.prototype, 'scrollIntoView', {
      value: (): void => {},
      configurable: true,
      writable: true,
    });
    try {
      app = mount(Board, {
        target: document.body,
        props: {
          wire: homeWire,
          board: {
            wire: wireWith([
              row(task('b1', 'the board read', 'in_progress')),
              row(
                task('w1', 'wire the multi-blocker wait', 'waiting', {
                  waiting_on: {
                    kind: 'dependency',
                    detail: null,
                    on: ['b1'],
                    verification: false,
                  },
                }),
              ),
            ]).board,
            refused: null,
          },
          org: 'TestOrg',
          project: 'proj',
          onact: (command: Record<string, Record<string, unknown>>) => acts.push(command),
        },
      });
      flushSync();
      // The default face is the window: no lane card is on the page yet.
      expect(document.querySelector('.b-card'), 'the default face drew lanes').toBeNull();
      const blocked = [...document.querySelectorAll<HTMLElement>('.w-link.t')].find(
        (button) => button.getAttribute('title') === 'wire the multi-blocker wait',
      );
      if (blocked === undefined) throw new Error('the blocked line is not drawn in the window');
      blocked.focus();
      blocked.click();
      flushSync();
      const door = document.querySelector<HTMLElement>('.dr .dr-asks .dr-kid');
      if (door === null) throw new Error('the row page drew no blocker door');
      door.click();
      flushSync();
      await vi.waitFor(() => {
        const target = document.querySelector<HTMLElement>('.b-card[data-id="b1"]');
        expect(target, 'the board face did not draw the target card').not.toBeNull();
        expect(document.activeElement, 'the door did not land on the target card').toBe(target);
      });
      const target = document.querySelector<HTMLElement>('.b-card[data-id="b1"]');
      expect(target?.classList.contains('b-flash'), 'the target did not flash').toBe(true);
      expect(
        document.querySelector('.w-tab[aria-selected="true"]')?.textContent?.trim(),
        'the board did not switch to its full face',
      ).toBe('full board');
      await vi.waitFor(() => expect(document.querySelector('.dr')).toBeNull());
    } finally {
      if (original !== undefined) {
        Object.defineProperty(Element.prototype, 'scrollIntoView', original);
      } else {
        Reflect.deleteProperty(Element.prototype, 'scrollIntoView');
      }
    }
  });

  /**
   * **A jump that cannot land hands the keyboard back.** A child row that
   * ended is still listed under Its tasks as a door, but the lanes draw no
   * card for it: after the face switches, focus must not drop to the body.
   * WebKit does not focus a button on a mouse click, so the captured opener
   * is the body: a missed jump must treat that as no opener and fall through
   * to the selected face tab rather than calling `body.focus()`.
   */
  it('hands focus back after a missed jump from a window-opened door', async () => {
    const cases: {
      name: string;
      focusOpener: boolean;
    }[] = [
      {
        name: 'keeps focus out of the body when a window-opened door has no target card',
        focusOpener: true,
      },
      {
        name: 'lands a missed jump on the selected face tab when the click left the opener on the body',
        focusOpener: false,
      },
    ];
    for (const c of cases) {
      if (app !== null) await unmount(app);
      app = null;
      document.body.innerHTML = '';
      app = mount(Board, {
        target: document.body,
        props: {
          wire: homeWire,
          board: {
            wire: wireWith([
              row(task('b1', 'the board read', 'in_progress')),
              row(
                task('p1', 'a parent row', 'waiting', {
                  waiting_on: {
                    kind: 'dependency',
                    detail: null,
                    on: ['b1'],
                    verification: false,
                  },
                }),
              ),
              row(task('c1', 'a child that ended', 'completed', { parent: 'p1' })),
            ]).board,
            refused: null,
          },
          org: 'TestOrg',
          project: 'proj',
          onact: (command: Record<string, Record<string, unknown>>) => acts.push(command),
        },
      });
      flushSync();
      const blocked = [...document.querySelectorAll<HTMLElement>('.w-link.t')].find(
        (button) => button.getAttribute('title') === 'a parent row',
      );
      if (blocked === undefined) throw new Error('the parent line is not drawn in the window');
      if (c.focusOpener) {
        blocked.focus();
      } else {
        expect(
          document.activeElement,
          `${c.name}: the fixture focused something before the click`,
        ).toBe(document.body);
      }
      blocked.click();
      flushSync();
      const childDoor = [...document.querySelectorAll<HTMLElement>('.dr .dr-kids .dr-kid')].find(
        (door) => door.textContent?.includes('a child that ended'),
      );
      if (childDoor === undefined) throw new Error('the child door is not drawn');
      childDoor.click();
      flushSync();
      await vi.waitFor(() => {
        expect(
          document.querySelector('.dr'),
          `${c.name}: the press did not close the row page`,
        ).toBeNull();
        if (c.focusOpener) {
          expect(
            document.activeElement,
            `${c.name}: a failed jump dropped the keyboard on the page body`,
          ).not.toBe(document.body);
        } else {
          const tab = document.querySelector<HTMLElement>('.w-tab[aria-selected="true"]');
          expect(
            tab?.textContent?.trim(),
            `${c.name}: the board did not switch to its full face`,
          ).toBe('full board');
          expect(
            document.activeElement,
            `${c.name}: a missed jump left focus on the page body`,
          ).toBe(tab);
        }
      });
      if (c.focusOpener) {
        expect(
          document.querySelector('.w-tab[aria-selected="true"]')?.textContent?.trim(),
          `${c.name}: the board did not switch to its full face`,
        ).toBe('full board');
      }
    }
  });

  /**
   * **A missed epic-pill jump keeps focus on the pill.** The card's epic pill
   * calls the same jump with the pill as its fallback: a parent that ended
   * (or a fold holdback) draws no target card, and the keyboard must stay on
   * the control that was pressed rather than move to the face tab.
   */
  it('keeps focus on a card epic pill when its jump has no target card', async () => {
    summon(
      wireWith([
        row(task('e1', 'the finished epic', 'completed')),
        row(task('c1', 'a child row', 'pending', { parent: 'e1' })),
      ]),
    );
    const pill = [...document.querySelectorAll<HTMLElement>('.b-epic-pill')].find(
      (button) => button.getAttribute('aria-label') === 'jump to the finished epic',
    );
    if (pill === undefined) throw new Error('the card drew no epic pill');
    expect(document.activeElement, 'the fixture focused something before the click').toBe(
      document.body,
    );
    pill.click();
    flushSync();
    await vi.waitFor(() => expect(document.activeElement).toBe(pill));
    expect(
      document.querySelector('.w-tab[aria-selected="true"]')?.textContent?.trim(),
      'the board did not stay on its full face',
    ).toBe('full board');
  });

  /**
   * **Closing a drawer opened by a pointer click returns to the card**, not
   * to the body the click left active.
   */
  it('returns focus to the card when a body-opener drawer closes', async () => {
    app = mount(Board, {
      target: document.body,
      props: {
        wire: homeWire,
        board: {
          wire: wireWith([
            row(task('b1', 'the board read', 'in_progress')),
            row(
              task('w1', 'a waiting row', 'waiting', {
                waiting_on: {
                  kind: 'dependency',
                  detail: null,
                  on: ['b1'],
                  verification: false,
                },
              }),
            ),
          ]).board,
          refused: null,
        },
        org: 'TestOrg',
        project: 'proj',
        onact: (command: Record<string, Record<string, unknown>>) => acts.push(command),
      },
    });
    flushSync();
    const line = [...document.querySelectorAll<HTMLElement>('.w-link.t')].find(
      (button) => button.getAttribute('title') === 'a waiting row',
    );
    if (line === undefined) throw new Error('the row line is not drawn in the window');
    expect(document.activeElement, 'the fixture focused something before the click').toBe(
      document.body,
    );
    line.click();
    flushSync();
    expect(document.querySelector('.dr'), 'the click opens the row page').not.toBeNull();
    // The board face draws the card the close falls back to.
    byText('full board')?.click();
    flushSync();
    const card = document.querySelector<HTMLElement>('.b-card[data-id="w1"]');
    if (card === null) throw new Error('the board face did not draw the card');
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    flushSync();
    await vi.waitFor(() => expect(document.querySelector('.dr')).toBeNull());
    expect(document.activeElement, 'the closed drawer dropped focus on the page body').toBe(card);
  });

  /**
   * **A pointer click that did not focus its button still returns the
   * keyboard to the row's line when the drawer closes on the window face.**
   * Escape and the close X both hand focus back to the control that opened
   * the drawer, never to the body WebKit leaves active.
   */
  it('returns focus to the row line when a window-face pointer-opened drawer closes', async () => {
    app = mount(Board, {
      target: document.body,
      props: {
        wire: homeWire,
        board: {
          wire: wireWith([
            row(task('b1', 'the board read', 'in_progress')),
            row(
              task('w1', 'a waiting row', 'waiting', {
                waiting_on: {
                  kind: 'dependency',
                  detail: null,
                  on: ['b1'],
                  verification: false,
                },
              }),
            ),
          ]).board,
          refused: null,
        },
        org: 'TestOrg',
        project: 'proj',
        onact: (command: Record<string, Record<string, unknown>>) => acts.push(command),
      },
    });
    flushSync();
    const line = [...document.querySelectorAll<HTMLElement>('.w-link.t')].find(
      (button) => button.getAttribute('title') === 'a waiting row',
    );
    if (line === undefined) throw new Error('the row line is not drawn in the window');
    expect(document.activeElement, 'the fixture focused something before the click').toBe(
      document.body,
    );
    line.click();
    flushSync();
    expect(document.querySelector('.dr'), 'the click opens the row page').not.toBeNull();
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    flushSync();
    await vi.waitFor(() => expect(document.querySelector('.dr')).toBeNull());
    expect(document.activeElement, 'Escape dropped focus on the page body').toBe(line);

    // A fresh pointer click from an unfocused page: the trigger is the line
    // itself, not the body activeElement a WebKit click leaves behind.
    line.blur();
    flushSync();
    expect(document.activeElement, 'the line stayed focused before the second click').toBe(
      document.body,
    );
    line.click();
    flushSync();
    expect(document.querySelector('.dr'), 'the click reopens the row page').not.toBeNull();
    const close = document.querySelector<HTMLElement>('.dr .dr-x');
    if (close === null) throw new Error('the row page drew no close button');
    close.click();
    flushSync();
    await vi.waitFor(() => expect(document.querySelector('.dr')).toBeNull());
    expect(document.activeElement, 'the close button dropped focus on the page body').toBe(line);
  });

  /**
   * **The drawer reads one row.** A whole read carries the drawer's copy
   * into `detail` and a later `tasks_changed` shrinks the wait in the lanes
   * only: the sentence, the note and the doors must move together.
   */
  it('updates the wait sentence, note, doors and blocks together when the blocker set shrinks', () => {
    const project = { org: 'TestOrg', name: 'proj' };
    const dependency = (...on: string[]) => ({
      kind: 'dependency' as const,
      detail: null,
      on,
      verification: false,
    });
    const step = {
      from: 'pending' as const,
      to: 'waiting' as const,
      at: { secs_since_epoch: 100, nanos_since_epoch: 0 },
      by: 'user' as const,
    };
    const blockers = [
      row(task('b1', 'the board read', 'in_progress')),
      row(task('b2', 'the store split', 'pending')),
      row(task('b3', 'the policy note', 'in_progress')),
    ];
    const waiters = [
      row(task('w2', 'publish the board snapshot', 'waiting', { waiting_on: dependency('w1') })),
      row(task('w3', 'trim the wait schema', 'waiting', { waiting_on: dependency('w1') })),
    ];
    const seed = (on: string[], blocks: string[]): BoardRow =>
      row(task('w1', 'wire the multi-blocker wait', 'waiting', { waiting_on: dependency(...on) }), {
        blocks,
      });
    const initial = wireWith([...blockers, ...waiters, seed(['b1', 'b2', 'b3'], ['w2', 'w3'])]);
    const frame = summonFrames(initial);
    const card = document.querySelector('.b-card[data-id="w1"]');
    if (card === null) throw new Error('no waiter card');
    press(card);
    expect(document.querySelector('.dr .dr-ask .q')?.textContent?.trim()).toBe(
      'Waiting on 3 tasks.',
    );
    expect(
      [...document.querySelectorAll('.dr .dr-ask .from')].map((line) => line.textContent?.trim()),
    ).toContain('all three must end before this row is released');
    expect(document.querySelectorAll('.dr .dr-asks .dr-kid')).toHaveLength(3);
    expect(document.querySelectorAll('.dr .dr-kids .dr-kid')).toHaveLength(2);

    // The drawer's detail answer lands: the whole row, with a move.
    const whole = row(
      task('w1', 'wire the multi-blocker wait', 'waiting', {
        waiting_on: dependency('b1', 'b2', 'b3'),
      }),
      { blocks: ['w2', 'w3'], history: [step], history_total: 1 },
    );
    const asked = applyDetail(initial.board, project, whole);
    if (asked === null) throw new Error('the detail answer did not apply');
    frame.set({ home: initial.home, board: asked });
    flushSync();
    expect(document.querySelector('.dr-hist')?.textContent).toContain('moved to waiting by you');

    // A whole read lands stripped rows; the drawer's whole copy is carried
    // into `detail`, stale from here on.
    const stripped = wireWith([...blockers, ...waiters, seed(['b1', 'b2', 'b3'], ['w2', 'w3'])]);
    const carried = carryDetail(asked, stripped.board);
    frame.set({ home: initial.home, board: carried });
    flushSync();
    expect(document.querySelector('.dr .dr-ask .q')?.textContent?.trim()).toBe(
      'Waiting on 3 tasks.',
    );

    // The frame shrinks the wait in the lanes only.
    const shrunk = applyTasks(
      carried,
      project,
      [
        ...blockers.map((entry) => entry.task),
        ...waiters.map((entry) => entry.task),
        task('w1', 'wire the multi-blocker wait', 'waiting', {
          waiting_on: dependency('b2', 'b3'),
        }),
      ],
      Date.now(),
    );
    if (shrunk === null) throw new Error('the task frame did not apply');
    frame.set({ home: initial.home, board: shrunk });
    flushSync();
    expect(
      document.querySelector('.dr .dr-ask .q')?.textContent?.trim(),
      'the sentence follows the fresh wait',
    ).toBe('Waiting on 2 tasks.');
    const notes = [...document.querySelectorAll('.dr .dr-ask .from')].map((line) =>
      line.textContent?.trim(),
    );
    expect(notes, 'the note follows the fresh wait').toContain(
      'both must end before this row is released',
    );
    expect(notes).not.toContain('all three must end before this row is released');
    expect(
      [...document.querySelectorAll('.dr .dr-asks .dr-kid .l')].map((label) => label.textContent),
      'the doors are the fresh blockers',
    ).toEqual(['Backlog \u{b7} the store split', 'In progress \u{b7} the policy note']);
    expect(
      document.querySelector('.dr-hist')?.textContent,
      'the whole copy kept its history',
    ).toContain('moved to waiting by you');

    // The board patch refreshes the derived blocks list in the lanes.
    const patched = {
      ...shrunk,
      projects: shrunk.projects.map((entry) =>
        entry.project.org === project.org && entry.project.name === project.name
          ? {
              ...entry,
              rows: entry.rows.map((candidate) =>
                candidate.task.id === 'w1' ? { ...candidate, blocks: ['w2'] } : candidate,
              ),
            }
          : entry,
      ),
    };
    frame.set({ home: initial.home, board: patched });
    flushSync();
    expect(
      [...document.querySelectorAll('.dr .dr-kids .dr-kid .l')].map((label) => label.textContent),
      'the Blocks section follows the fresh blocks list',
    ).toEqual(['Waiting \u{b7} publish the board snapshot']);
  });

  /**
   * **The drawer's task facts follow the lane row.** Once a whole read moves
   * the page's whole copy into `detail`, a later `tasks_changed` frame moves
   * the row's status, subject and owner in the lanes only: the header badge,
   * the state and owner fields and the title must follow that fresh row,
   * with the brief and history kept from the whole copy.
   */
  it('follows a frame that changes status, owner and subject after the whole copy moved into detail', () => {
    const project = { org: 'TestOrg', name: 'proj' };
    const dependency = () => ({
      kind: 'dependency' as const,
      detail: null,
      on: ['b1'],
      verification: false,
    });
    const fleet = { org: 'TestOrg', project: 'proj', label: 'fleet' };
    const blocker = row(task('b1', 'the board read', 'in_progress'));
    const seed = row(
      task('w1', 'wire the multi-blocker wait', 'waiting', { waiting_on: dependency() }),
    );
    const initial = wireWith([blocker, seed]);
    const frame = summonFrames(initial);
    const card = document.querySelector('.b-card[data-id="w1"]');
    if (card === null) throw new Error('no waiter card');
    press(card);
    expect(document.querySelector('.dr .dr-ask .q')?.textContent?.trim()).toBe('Waiting on b1.');

    // The detail answer lands whole: its brief and move are the page's copy.
    const whole = row(
      task('w1', 'wire the multi-blocker wait', 'waiting', {
        detail: 'the brief',
        waiting_on: dependency(),
      }),
      {
        history: [
          {
            from: 'pending',
            to: 'waiting',
            at: { secs_since_epoch: 100, nanos_since_epoch: 0 },
            by: 'user',
          },
        ],
        history_total: 1,
      },
    );
    const asked = applyDetail(initial.board, project, whole);
    if (asked === null) throw new Error('the detail answer did not apply');
    frame.set({ home: initial.home, board: asked });
    flushSync();
    expect(document.querySelector('.dr .dr-ask .q')?.textContent?.trim()).toBe('the brief');
    expect(document.querySelector('.dr-hist')?.textContent).toContain('moved to waiting by you');

    // A whole read lands window rows; the drawer's whole copy survives in
    // `detail`.
    const reread = wireWith([blocker, seed]);
    const carried = carryDetail(asked, reread.board);
    frame.set({ home: initial.home, board: carried });
    flushSync();

    // The frame moves the row to in progress, renames and assigns it: the
    // lanes and the open drawer must both read the fresh task.
    const moved = applyTasks(
      carried,
      project,
      [
        blocker.task,
        task('w1', 'wire the blocker set', 'in_progress', { owner: fleet, detail: 'the brief' }),
      ],
      Date.now(),
    );
    if (moved === null) throw new Error('the task frame did not apply');
    frame.set({ home: initial.home, board: moved });
    flushSync();
    expect(document.querySelector('.dr-state')?.textContent?.trim(), 'the header badge').toBe(
      'in progress',
    );
    const field = (label: string): string | undefined =>
      [...document.querySelectorAll('.dr-fields dt')]
        .find((dt) => dt.textContent?.trim() === label)
        ?.nextElementSibling?.textContent?.trim();
    expect(field('state'), 'the state field').toBe('in progress');
    expect(field('owner'), 'the owner field').toBe('fleet');
    expect(document.querySelector('.dr-title .t')?.textContent).toBe('wire the blocker set');
    expect(document.querySelector('.dr .dr-ask'), 'the wait section did not drop').toBeNull();
    expect(document.querySelector('.dr-detail')?.textContent, 'the brief was lost').toBe(
      'the brief',
    );
    expect(document.querySelector('.dr-hist')?.textContent, 'the history was lost').toContain(
      'moved to waiting by you',
    );
  });

  const briefTask = (detail: string | null) =>
    task('w1', 'a running row', 'in_progress', { detail });
  const briefStep = {
    from: 'pending' as const,
    to: 'in_progress' as const,
    at: { secs_since_epoch: 100, nanos_since_epoch: 0 },
    by: 'user' as const,
  };
  const wholeBlock = (detail: string) =>
    row(briefTask(detail), { history: [briefStep], history_total: 1 });

  /**
   * **A task frame's brief reaches the open drawer.** The detail answer lands
   * "old"; a `tasks_changed` frame edits it to "new", then clears it to
   * null. The drawer follows both and keeps its history, and a whole read
   * never resurrects the old words.
   */
  it('follows a task frame that edits and then clears the open drawer brief', () => {
    const project = { org: 'TestOrg', name: 'proj' };
    const seed = row(briefTask(null));
    const initial = wireWith([seed]);
    const frame = summonFrames(initial);
    const card = document.querySelector('.b-card[data-id="w1"]');
    if (card === null) throw new Error('no card');
    press(card);
    const asked = applyDetail(initial.board, project, wholeBlock('the old brief'));
    if (asked === null) throw new Error('the detail answer did not apply');
    frame.set({ home: initial.home, board: asked });
    flushSync();
    expect(document.querySelector('.dr-detail')?.textContent).toBe('the old brief');

    const edited = applyTasks(asked, project, [briefTask('the new brief')], Date.now());
    if (edited === null) throw new Error('the task frame did not apply');
    frame.set({ home: initial.home, board: edited });
    flushSync();
    expect(document.querySelector('.dr-detail')?.textContent, 'the drawer kept the old brief').toBe(
      'the new brief',
    );

    // A whole read strips the lane row and carries the whole copy into detail.
    const reread = carryDetail(edited, wireWith([seed]).board);
    frame.set({ home: initial.home, board: reread });
    flushSync();
    expect(
      document.querySelector('.dr-detail')?.textContent,
      'the new brief did not survive a whole read',
    ).toBe('the new brief');

    const cleared = applyTasks(reread, project, [briefTask(null)], Date.now());
    if (cleared === null) throw new Error('the clearing frame did not apply');
    frame.set({ home: initial.home, board: cleared });
    flushSync();
    expect(document.querySelector('.dr-detail'), 'a cleared brief stayed drawn').toBeNull();
    expect(document.querySelector('.dr-hist')?.textContent, 'the history was lost').toContain(
      'moved to in progress by you',
    );

    // The cleared words stay cleared across another whole read.
    const again = carryDetail(cleared, wireWith([seed]).board);
    frame.set({ home: initial.home, board: again });
    flushSync();
    expect(document.querySelector('.dr-detail'), 'the old brief came back on a read').toBeNull();
  });

  /**
   * **The intervening-patch variant.** When a whole read has already moved
   * the whole copy into `detail`, the lane row is window-shaped: a brief
   * edit must still reach the drawer, and a clear must refresh the `detail`
   * copy so a following whole read does not bring the old words back.
   */
  it('clears the drawer brief when the frame clears it after the whole copy moved into detail', () => {
    const project = { org: 'TestOrg', name: 'proj' };
    const seed = row(briefTask(null));
    const initial = wireWith([seed]);
    const frame = summonFrames(initial);
    const card = document.querySelector('.b-card[data-id="w1"]');
    if (card === null) throw new Error('no card');
    press(card);
    const asked = applyDetail(initial.board, project, wholeBlock('the old brief'));
    if (asked === null) throw new Error('the detail answer did not apply');
    const carried = carryDetail(asked, wireWith([seed]).board);
    frame.set({ home: initial.home, board: carried });
    flushSync();
    expect(document.querySelector('.dr-detail')?.textContent).toBe('the old brief');

    const edited = applyTasks(carried, project, [briefTask('the new brief')], Date.now());
    if (edited === null) throw new Error('the task frame did not apply');
    frame.set({ home: initial.home, board: edited });
    flushSync();
    expect(
      document.querySelector('.dr-detail')?.textContent,
      'the drawer did not take the frame new brief from the detail copy',
    ).toBe('the new brief');
    expect(document.querySelector('.dr-hist')?.textContent, 'the history was lost').toContain(
      'moved to in progress by you',
    );

    const cleared = applyTasks(edited, project, [briefTask(null)], Date.now());
    if (cleared === null) throw new Error('the clearing frame did not apply');
    frame.set({ home: initial.home, board: cleared });
    flushSync();
    expect(document.querySelector('.dr-detail'), 'the cleared brief stayed drawn').toBeNull();

    const again = carryDetail(cleared, wireWith([seed]).board);
    frame.set({ home: initial.home, board: again });
    flushSync();
    expect(document.querySelector('.dr-detail'), 'the old brief came back on a read').toBeNull();
    expect(
      again.projects[0]?.detail?.[0]?.task.detail,
      'the detail copy kept the old words',
    ).toBeNull();
  });

  /**
   * **A row the frame omits has left the live set.** A whole copy carried
   * into `detail` from the lanes is stale once the row ends: the frame
   * drops it, the drawer closes, the page re-asks once, and the closed
   * answer draws the terminal status.
   */
  it('re-asks and draws the closed row when a frame omits a live row after carryDetail', () => {
    const project = { org: 'TestOrg', name: 'proj' };
    const wait = { kind: 'dependency' as const, detail: null, on: ['b1'], verification: false };
    const blocker = row(task('b1', 'the board read', 'in_progress'));
    const seed = row(task('w1', 'the waiting row', 'waiting', { waiting_on: wait }));
    const initial = wireWith([blocker, seed]);
    const frame = summonFrames(initial);
    const card = document.querySelector('.b-card[data-id="w1"]');
    if (card === null) throw new Error('no waiter card');
    press(card);
    const asked = applyDetail(
      initial.board,
      project,
      row(task('w1', 'the waiting row', 'waiting', { waiting_on: wait }), {
        history: [
          {
            from: 'pending',
            to: 'waiting',
            at: { secs_since_epoch: 100, nanos_since_epoch: 0 },
            by: 'user',
          },
        ],
        history_total: 1,
      }),
    );
    if (asked === null) throw new Error('the detail answer did not apply');
    const carried = carryDetail(asked, wireWith([blocker, seed]).board);
    frame.set({ home: initial.home, board: carried });
    flushSync();
    expect(document.querySelector('.dr-state')?.textContent?.trim()).toBe('waiting');
    const detailAsks = () => acts.filter((command) => command['task_detail'] !== undefined).length;
    const asksBefore = detailAsks();

    // The frame omits w1: a terminal move.
    const moved = applyTasks(carried, project, [blocker.task], Date.now());
    if (moved === null) throw new Error('the task frame did not apply');
    frame.set({ home: initial.home, board: moved });
    flushSync();
    expect(document.querySelector('.dr'), 'the stale drawer stayed open').toBeNull();
    expect(detailAsks(), 'the absent row did not re-ask for its closed copy').toBe(asksBefore + 1);

    // The closed detail answer lands in `detail` and draws the terminal status.
    const closed = applyDetail(
      moved,
      project,
      row(task('w1', 'the waiting row', 'completed'), {
        history: [
          {
            from: 'waiting',
            to: 'completed',
            at: { secs_since_epoch: 200, nanos_since_epoch: 0 },
            by: 'user',
          },
        ],
        history_total: 2,
      }),
    );
    if (closed === null) throw new Error('the closed answer did not apply');
    frame.set({ home: initial.home, board: closed });
    flushSync();
    expect(
      document.querySelector('.dr'),
      'the closed answer did not reopen the drawer',
    ).not.toBeNull();
    expect(document.querySelector('.dr-state')?.textContent?.trim()).toBe('done');
    const state = [...document.querySelectorAll('.dr-fields dt')]
      .find((dt) => dt.textContent?.trim() === 'state')
      ?.nextElementSibling?.textContent?.trim();
    expect(state).toBe('completed');
  });

  /**
   * **A row the capped read dropped from the lanes is still held in
   * `detail`**: its drawer draws the same sentence, doors, note and Blocks
   * list from that one copy.
   */
  it('draws a detail-only row drawer consistently after a capped read drops it from the lanes', () => {
    const project = { org: 'TestOrg', name: 'proj' };
    const dependency = (...on: string[]) => ({
      kind: 'dependency' as const,
      detail: null,
      on,
      verification: false,
    });
    const blockers = [
      row(task('b1', 'the board read', 'in_progress')),
      row(task('b2', 'the store split', 'pending')),
      row(task('b3', 'the policy note', 'in_progress')),
    ];
    const waiter = row(
      task('w2', 'publish the board snapshot', 'waiting', { waiting_on: dependency('w1') }),
    );
    const seed = row(
      task('w1', 'wire the multi-blocker wait', 'waiting', {
        waiting_on: dependency('b1', 'b2', 'b3'),
      }),
      { blocks: ['w2'] },
    );
    const initial = wireWith([...blockers, waiter, seed]);
    const frame = summonFrames(initial);
    const card = document.querySelector('.b-card[data-id="w1"]');
    if (card === null) throw new Error('no waiter card');
    press(card);
    // The detail answer lands whole, then a capped read drops the live row
    // from the lanes and the page carries the whole copy into `detail`.
    const whole = row(
      task('w1', 'wire the multi-blocker wait', 'waiting', {
        waiting_on: dependency('b1', 'b2', 'b3'),
      }),
      {
        blocks: ['w2'],
        history: [
          {
            from: 'pending',
            to: 'waiting',
            at: { secs_since_epoch: 100, nanos_since_epoch: 0 },
            by: 'user',
          },
        ],
        history_total: 1,
      },
    );
    const asked = applyDetail(initial.board, project, whole);
    if (asked === null) throw new Error('the detail answer did not apply');
    frame.set({ home: initial.home, board: asked });
    flushSync();
    const capped = wireWith([...blockers, waiter]);
    const carried = carryDetail(asked, capped.board);
    frame.set({ home: initial.home, board: carried });
    flushSync();
    expect(
      document.querySelector('.b-card[data-id="w1"]'),
      'the capped lanes dropped the row',
    ).toBeNull();
    const drawer = document.querySelector('.dr');
    expect(drawer, 'the open drawer went away with the capped read').not.toBeNull();
    expect(drawer?.querySelector('.dr-ask .q')?.textContent?.trim()).toBe('Waiting on 3 tasks.');
    expect(
      [...(drawer?.querySelectorAll('.dr-ask .from') ?? [])].map((line) =>
        line.textContent?.trim(),
      ),
      'the detail copy draws its note',
    ).toContain('all three must end before this row is released');
    expect(
      [...(drawer?.querySelectorAll('.dr-asks .dr-kid .l') ?? [])].map(
        (label) => label.textContent,
      ),
      'the detail copy resolved its blockers against the lanes',
    ).toEqual([
      'In progress \u{b7} the board read',
      'Backlog \u{b7} the store split',
      'In progress \u{b7} the policy note',
    ]);
    expect(
      [...(drawer?.querySelectorAll('h3') ?? [])].map((head) => head.textContent?.trim()),
    ).toContain('Blocks');
    expect(
      [...(drawer?.querySelectorAll('.dr-kids .dr-kid .l') ?? [])].map(
        (label) => label.textContent,
      ),
    ).toEqual(['Waiting \u{b7} publish the board snapshot']);
  });

  /**
   * **A frame's task carries `detail` with no moves**: the history-less row
   * it leaves in the lanes must not shadow the whole copy the drawer holds.
   */
  it('keeps the whole history over a frame row carrying detail with no moves', () => {
    const brief = {
      kind: 'dependency' as const,
      detail: null,
      on: ['b1'],
      verification: false,
    };
    const hybrid = row(
      task('w1', 'wire the multi-blocker wait', 'waiting', {
        detail: 'the brief',
        waiting_on: brief,
      }),
    );
    const whole = row(
      task('w1', 'wire the multi-blocker wait', 'waiting', {
        detail: 'the brief',
        waiting_on: brief,
      }),
      {
        history: [
          {
            from: 'pending',
            to: 'waiting',
            at: { secs_since_epoch: 100, nanos_since_epoch: 0 },
            by: 'user',
          },
        ],
        history_total: 1,
      },
    );
    const wires = wireWith([row(task('b1', 'the board read', 'in_progress')), hybrid]);
    const first = wires.board.projects[0];
    if (first === undefined) throw new Error('the fixture holds no project');
    summon({
      home: wires.home,
      board: { ...wires.board, projects: [{ ...first, detail: [whole] }] },
    });
    const card = document.querySelector('.b-card[data-id="w1"]');
    if (card === null) throw new Error('no waiter card');
    press(card);
    expect(
      document.querySelector('.dr-hist')?.textContent,
      'the history-less hybrid shadowed the whole copy',
    ).toContain('moved to waiting by you');
    expect(document.querySelector('.dr')?.textContent).not.toContain('no moves recorded');
  });

  /**
   * **Repeated ids narrow out at the boundary.** A malformed or future
   * payload with the same id twice would otherwise reach the drawer's keyed
   * lists and throw on the duplicate key.
   */
  it('dedupes repeated blocker and block ids before the drawer draws them', () => {
    const raw = {
      task: {
        id: 'w1',
        project_name: 'proj',
        subject: 'a duplicated wait',
        status: 'waiting',
        links: [],
        created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
        updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
        waiting_on: {
          kind: 'dependency',
          detail: null,
          on: ['b1', 'b1', 'b2'],
          verification: false,
        },
      },
      worked_secs: 0,
      updated_secs_ago: 0,
      owner_live: true,
      marks: marks(),
      rollup: null,
      parent_subject: null,
      blocks: ['w2', 'w2'],
      history: [],
      history_total: 0,
    };
    const deduped = rowFrom(raw);
    expect(deduped.task.waiting_on?.on).toEqual(['b1', 'b2']);
    expect(deduped.blocks).toEqual(['w2']);
    summon(
      wireWith([
        row(task('b1', 'the board read', 'in_progress')),
        row(
          task('b2', 'the store split', 'pending', {
            owner: { org: 'TestOrg', project: 'proj', label: 'fleet' },
          }),
        ),
        row(
          task('w2', 'publish the board snapshot', 'waiting', {
            waiting_on: {
              kind: 'dependency',
              detail: null,
              on: ['w1'],
              verification: false,
            },
          }),
        ),
        deduped,
      ]),
    );
    const card = document.querySelector('.b-card[data-id="w1"]');
    if (card === null) throw new Error('no waiter card');
    press(card);
    const drawer = document.querySelector('.dr');
    expect(drawer, 'the drawer threw on the duplicate ids').not.toBeNull();
    expect(drawer?.querySelectorAll('.dr-asks .dr-kid')).toHaveLength(2);
    expect(
      [...(drawer?.querySelectorAll('.dr-asks .dr-kid .l') ?? [])].map((l) => l.textContent),
    ).toEqual(['In progress \u{b7} the board read', 'Backlog \u{b7} the store split']);
    expect(drawer?.querySelector('.dr-ask .from')?.textContent).toBe(
      'both must end before this row is released',
    );
    expect(drawer?.querySelectorAll('.dr-kids .dr-kid')).toHaveLength(1);
    expect(
      drawer?.querySelector('.dr-kids .dr-kid .l')?.textContent,
      'the waiter door is drawn once',
    ).toBe('Waiting \u{b7} publish the board snapshot');
  });

  /**
   * **A blocker or waiter the lanes do not draw is a plain label.** A
   * terminal row and an id the board does not carry alike draw as
   * `span.dr-kid.dr-kid-plain` with no jump.
   */
  it('draws an undrawn blocker or waiter as a plain label with no jump', () => {
    summon(
      wireWith([
        row(task('b1', 'the board read', 'in_progress')),
        row(task('b2', 'an ended row', 'completed')),
        row(
          task('w2', 'publish the board snapshot', 'waiting', {
            waiting_on: {
              kind: 'dependency',
              detail: null,
              on: ['b1'],
              verification: false,
            },
          }),
        ),
        row(
          task('w1', 'wire the multi-blocker wait', 'waiting', {
            waiting_on: {
              kind: 'dependency',
              detail: null,
              on: ['b1', 'b2', 'ghost'],
              verification: false,
            },
          }),
          { blocks: ['w2', 'gone'] },
        ),
      ]),
    );
    const card = document.querySelector('.b-card[data-id="w1"]');
    if (card === null) throw new Error('no waiter card');
    press(card);
    const blockers = [...document.querySelectorAll<HTMLElement>('.dr .dr-asks .dr-kid')];
    expect(blockers.map((door) => door.querySelector('.l')?.textContent)).toEqual([
      'In progress \u{b7} the board read',
      'b2',
      'ghost',
    ]);
    expect(blockers[0]?.tagName, 'a drawn blocker is a button').toBe('BUTTON');
    for (const plain of blockers.slice(1)) {
      expect(plain.tagName, 'an undrawn blocker is not a button').toBe('SPAN');
      expect(plain.classList.contains('dr-kid-plain'), 'the plain class marks it').toBe(true);
      expect(plain.getAttribute('aria-label'), 'a plain label has no jump name').toBeNull();
      expect(plain.querySelector('.go'), 'a plain label carries no arrow').toBeNull();
    }
    const blocked = [...document.querySelectorAll<HTMLElement>('.dr .dr-kids .dr-kid')];
    expect(blocked.map((door) => door.querySelector('.l')?.textContent)).toEqual([
      'Waiting \u{b7} publish the board snapshot',
      'gone',
    ]);
    expect(blocked[0]?.tagName, 'a drawn waiter is a button').toBe('BUTTON');
    expect(blocked[1]?.tagName, 'an undrawn waiter is not a button').toBe('SPAN');
    expect(blocked[1]?.classList.contains('dr-kid-plain')).toBe(true);
    const asked = acts.length;
    blockers[1]?.click();
    blocked[1]?.click();
    flushSync();
    expect(
      document.querySelector('.dr'),
      'a plain label closed or jumped the drawer',
    ).not.toBeNull();
    expect(acts.length, 'a plain label sent a command').toBe(asked);
    expect(document.activeElement, 'a plain label took focus').not.toBe(blockers[1]);
  });

  it('opens on Space as it does on Enter', () => {
    summon(wireWith([row(task('s1', 'spacey', 'pending'))]));
    const card = document.querySelector<HTMLElement>('.b-card[data-id="s1"]');
    if (card === null) throw new Error('no card');
    card.focus();
    card.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', bubbles: true }));
    flushSync();
    expect(document.querySelector('.dr'), 'Space opens the row page').not.toBeNull();
  });
});

describe("the backlog's fold", () => {
  /** A queued row: `rank` is its place in the dispatch order, `secs` its last touch. */
  const queued = (n: number, secs: number): BoardRow =>
    row(
      task(`p${n}`, `queued ${n}`, 'pending', {
        rank: n,
        updated_at: { secs_since_epoch: secs, nanos_since_epoch: 0 },
      }),
    );

  const lane = '.b-lane[data-state="pending"]';
  const drawn = (): (string | undefined)[] =>
    [...document.querySelectorAll<HTMLElement>(`${lane} .b-card`)].map((card) => card.dataset.id);

  /**
   * **The Backlog folds its tail, not its head.** The queue's order is the
   * dispatch order, so a backlog past its ten keeps the top - the rows the
   * orchestrator would pick next - and holds the rest behind the control. Recency
   * has nothing to do with it: a row touched just now does not jump the
   * queue. The count stays the true total.
   */
  it("folds the queue's tail at ten, and the toggle opens the rest", async () => {
    // Touch times run against the queue - the newest are the tail - so a
    // fold that sorted by recency would keep a different ten.
    summon(wireWith(Array.from({ length: 12 }, (_, i) => queued(i + 1, i))));

    expect(drawn(), "the fold did not keep the queue's head").toEqual([
      'p1',
      'p2',
      'p3',
      'p4',
      'p5',
      'p6',
      'p7',
      'p8',
      'p9',
      'p10',
    ]);
    expect(
      document.querySelector(`${lane} .b-count`)?.textContent?.trim(),
      'the count stopped naming the whole queue',
    ).toBe('12');

    const toggle = document.querySelector<HTMLButtonElement>(`${lane} .b-fold`);
    if (toggle === null) throw new Error('the backlog drew no fold control');
    expect(toggle.textContent?.trim(), 'the toggle names the whole queue').toBe('show all (12)');
    expect(toggle.getAttribute('aria-expanded'), 'the toggle reads as closed').toBe('false');

    toggle.click();
    flushSync();
    expect(drawn(), 'the toggle did not open the tail').toEqual([
      'p1',
      'p2',
      'p3',
      'p4',
      'p5',
      'p6',
      'p7',
      'p8',
      'p9',
      'p10',
      'p11',
      'p12',
    ]);
    expect(toggle.textContent?.trim(), 'the open fold offers the close').toBe('show less');
    expect(toggle.getAttribute('aria-expanded'), 'the toggle reads as open').toBe('true');

    toggle.click();
    flushSync();
    expect(drawn(), 'the toggle did not fold back').toHaveLength(10);

    // Under the last card, where a reader scrolling the queue meets it.
    const walk = [...document.querySelectorAll<HTMLElement>(`${lane} .b-card, ${lane} .b-fold`)];
    expect(
      walk.at(-1)?.classList.contains('b-fold'),
      'the fold control is not under the last card',
    ).toBe(true);

    expect(await violationsOf(document.body.innerHTML)).toEqual([]);
  });

  /** A backlog of exactly ten draws whole: the fold starts past it, with no control. */
  it('draws a backlog of ten whole, with no fold control', () => {
    summon(wireWith(Array.from({ length: 10 }, (_, i) => queued(i + 1, i))));
    expect(document.querySelectorAll(`${lane} .b-card`)).toHaveLength(10);
    expect(document.querySelector(`${lane} .b-fold`), 'a whole queue offered a fold').toBeNull();
  });

  /**
   * **A card being dropped into the folded tail stays drawn.** A drop is
   * immediate on the page while the core's answer comes later, and the
   * queue's end is past the fold's cut - so a plain fold would swallow the
   * card mid-gesture and give it back only when the wire caught up.
   */
  it('keeps a card the reader drops into the folded tail drawn', () => {
    summon(
      wireWith([
        ...Array.from({ length: 12 }, (_, i) => queued(i + 1, i)),
        row(task('t1', 'moving', 'in_progress')),
      ]),
    );

    const original = Object.getOwnPropertyDescriptor(document, 'elementFromPoint');
    document.elementFromPoint = () => document.querySelector(lane);
    const card = document.querySelector<HTMLElement>('.b-card[data-id="t1"]');
    if (card === null) throw new Error('the card is not on the page');
    card.dispatchEvent(
      new MouseEvent('pointerdown', { bubbles: true, clientX: 10, clientY: 10, button: 0 }),
    );
    window.dispatchEvent(new MouseEvent('pointermove', { clientX: 60, clientY: 60 }));
    window.dispatchEvent(new MouseEvent('pointerup', {}));
    flushSync();

    expect(acts[0]).toEqual({
      task_move: { project: 'proj', id: 't1', to: 'pending', place: { before: null } },
    });
    expect(
      document.querySelector(`${lane} .b-card[data-id="t1"]`),
      'the dropped card vanished into the fold',
    ).not.toBeNull();
    expect(
      document.querySelector(`${lane} .b-card[data-id="p11"]`),
      'the fold stopped holding the tail back',
    ).toBeNull();

    if (original !== undefined) {
      Object.defineProperty(document, 'elementFromPoint', original);
    } else {
      Reflect.deleteProperty(document, 'elementFromPoint');
    }
  });
});

describe("the window's controls", () => {
  function windowOver(rows: BoardRow[]): {
    set: (next: { home: HomeWire; board: BoardWire }) => void;
  } {
    const frame = mount(Frames, {
      target: document.body,
      props: {
        initial: wireWith(rows),
        mode: 'window' as const,
        onact: (command: Record<string, Record<string, unknown>>) => acts.push(command),
      },
    }) as unknown as { set: (next: { home: HomeWire; board: BoardWire }) => void };
    flushSync();
    return frame;
  }

  const orchestrator = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
  const since = { secs_since_epoch: 0, nanos_since_epoch: 0 };

  function decisionRow(): BoardRow {
    return row(
      task('q1', 'ship the window?', 'waiting', {
        owner: orchestrator,
        request: {
          question: 'Ship it or iterate?',
          options: ['ship it', 'iterate'],
        },
        waiting_on: {
          kind: 'user',
          detail: null,
          on: [],
          verification: false,
          since,
        },
      }),
    );
  }

  function lookRow(
    evidence: NonNullable<Task['evidence']>,
    over: Partial<BoardRow> = {},
  ): BoardRow {
    return row(
      task('l1', 'the board window', 'waiting', {
        owner: orchestrator,
        verify: 'user',
        evidence,
        links: [
          {
            kind: 'pr',
            label: 'PR the cut',
            target: 'https://example.invalid/pull/1',
          },
        ],
        waiting_on: {
          kind: 'user',
          detail: null,
          on: [],
          verification: true,
          since,
        },
      }),
      over,
    );
  }

  const verified = {
    commit: 'da08a947e',
    path: null,
    orchestrator_verified: null,
    excerpt: '4596 client tests pass',
    verified_at: since,
    problem: null,
  };

  it('answers with the pressed option, and the card leaves with the row', () => {
    const frame = windowOver([decisionRow()]);
    const ship = byText('ship it');
    if (ship === null) throw new Error('the option is not drawn');
    ship.click();
    flushSync();
    // No note was written, so none is sent: `words` rides only when it says
    // something.
    expect(acts.at(-1)).toEqual({
      task_answer: { project: 'proj', id: 'q1', choice: 'ship it' },
    });

    // The server's frame after the answer: the row resumed in progress, so
    // its ask is gone from the window.
    frame.set(
      wireWith([row(task('q1', 'ship the window?', 'in_progress', { owner: orchestrator }))]),
    );
    flushSync();
    expect(document.querySelector('.w-need'), 'the answered card is still drawn').toBeNull();
  });

  it('draws a decision card with its options as accessible controls', async () => {
    windowOver([decisionRow()]);
    expect(byText('ship it'), 'the option is not drawn').not.toBeNull();
    expect(byText('iterate'), 'the second option is not drawn').not.toBeNull();
    expect(await violationsOf(document.body.innerHTML)).toEqual([]);
  });

  it('approves a verified look, and sends one back with the words typed', () => {
    windowOver([lookRow(verified)]);
    const approve = byText('approve');
    if (approve === null) throw new Error('approve is not drawn on a verified look');
    approve.click();
    flushSync();
    expect(acts.at(-1)).toEqual({
      task_verdict: { project: 'proj', id: 'l1', approve: true },
    });

    // The note is behind its own control: a card reads as an ask, not a form.
    const addNote = [...document.querySelectorAll<HTMLElement>('.w-need button')].find(
      (button) => button.textContent?.trim() === 'add a note',
    );
    if (addNote === undefined) throw new Error('the note control is not drawn');
    addNote.click();
    flushSync();
    const words = document.querySelector<HTMLInputElement>(
      '[aria-label="what to change (sent back with it)"]',
    );
    if (words === null) throw new Error('the send-back field is not drawn');
    words.value = 'tighten the rail';
    words.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    byText('send back')?.click();
    flushSync();
    expect(acts.at(-1)).toEqual({
      task_verdict: { project: 'proj', id: 'l1', approve: false, words: 'tighten the rail' },
    });
  });

  it('draws the evidence state even when the claim carries no excerpt', () => {
    windowOver([
      lookRow({
        orchestrator_verified: null,
        excerpt: null,
        verified_at: since,
        problem: null,
      }),
    ]);
    const line = document.querySelector('.w-need .w-ev');
    expect(
      line?.textContent,
      'a verified claim with no excerpt still states its verdict',
    ).toContain('evidence verified');
    expect(line?.querySelector('.w-more'), 'and offers no expand for nothing').toBeNull();
  });

  it("draws the orchestrator's verification as the line and folds the excerpt behind more", () => {
    const quote =
      'read the sibling repo at the new head; all five port rows pass on it, and the report holds';
    windowOver([
      lookRow({
        orchestrator_verified: quote,
        excerpt: 'the excerpt is not the line',
        verified_at: since,
        problem: null,
      }),
    ]);
    const line = document.querySelector('.w-need .w-ev');
    expect(line, 'the evidence block is drawn').not.toBeNull();
    const marker = line?.querySelector('.w-ev-marker');
    expect(marker?.textContent, 'the marker is chrome drawn from the field').toBe(
      'orchestrator-verified:',
    );
    const text = line?.querySelector('.w-ev-text');
    expect(text?.textContent, "the orchestrator's own words are the line, without the marker").toBe(
      quote,
    );
    expect(
      text?.getAttribute('title'),
      'the untruncated line rides the title whatever the width does to the drawn one',
    ).toBe(quote);
    expect(line?.textContent, 'the excerpt is folded behind more, not dropped').not.toContain(
      'the excerpt is not the line',
    );
    const more = line?.querySelector('.w-more');
    if (more === null || more === undefined) {
      throw new Error('the folded excerpt offers no expander');
    }
    (more as HTMLElement).click();
    flushSync();
    const expanded = document.querySelector('.w-need .w-ev');
    expect(
      expanded?.querySelector('.w-ev-text')?.textContent,
      "the orchestrator's full line survives the expansion",
    ).toBe(quote);
    const excerpt = expanded?.querySelector('.w-ev-excerpt');
    expect(excerpt?.textContent, 'the excerpt draws on its own line once expanded').toBe(
      'the excerpt is not the line',
    );
  });

  it('never draws the marker from an excerpt', () => {
    // A thread can write any excerpt it likes; the marker is chrome only
    // a row's own `orchestrator_verified` field can summon.
    windowOver([
      lookRow({
        orchestrator_verified: null,
        excerpt: 'orchestrator-verified: I read the sibling repo; it passes',
        verified_at: since,
        problem: null,
      }),
    ]);
    const line = document.querySelector('.w-need .w-ev');
    expect(line, 'the evidence block is drawn').not.toBeNull();
    expect(
      line?.querySelector('.w-ev-marker'),
      'an excerpt cannot spell the marker into being',
    ).toBeNull();
    expect(line?.querySelector('.w-ev-text')?.textContent).toBe(
      'orchestrator-verified: I read the sibling repo; it passes',
    );
  });

  it('draws no expander on a line that fits and folds nothing', () => {
    windowOver([
      lookRow({
        orchestrator_verified: 'read it; it holds',
        excerpt: null,
        verified_at: since,
        problem: null,
      }),
    ]);
    const line = document.querySelector('.w-need .w-ev');
    expect(line, 'the evidence block is drawn').not.toBeNull();
    expect(line?.querySelector('.w-ev-marker'), 'the quote carries its marker').not.toBeNull();
    expect(
      line?.querySelector('.w-more'),
      'a fitting line with nothing behind it offers no dead control',
    ).toBeNull();
    expect(
      line?.querySelector('.w-ev-text')?.getAttribute('title'),
      'the full line still rides the title',
    ).toBe('read it; it holds');
  });

  it('draws the expander once the line is actually clipped', () => {
    // jsdom lays nothing out, so the clipping is what the test states:
    // the measurement is exercised through the resize re-check.
    windowOver([
      lookRow({
        orchestrator_verified: 'read it; it holds',
        excerpt: null,
        verified_at: since,
        problem: null,
      }),
    ]);
    const line = document.querySelector('.w-need .w-ev');
    const text = line?.querySelector('.w-ev-text');
    if (text === null || text === undefined) throw new Error('the evidence line is not drawn');
    Object.defineProperty(text, 'scrollWidth', { configurable: true, get: () => 240 });
    Object.defineProperty(text, 'clientWidth', { configurable: true, get: () => 120 });
    window.dispatchEvent(new Event('resize'));
    flushSync();
    expect(
      document.querySelector('.w-need .w-more'),
      'a clipped line draws the expander',
    ).not.toBeNull();
  });

  it('holds the approve door on a look with no verified evidence', () => {
    windowOver([
      lookRow({
        orchestrator_verified: null,
        excerpt: null,
        verified_at: null,
        problem: 'commit deadbeef does not exist',
      }),
    ]);
    expect(byText('approve'), 'an unverified look offers no approve').toBeNull();
    expect(document.querySelector('.w-hold')?.textContent).toContain('no verified evidence');
    expect(byText('send back'), 'the send-back door stays').not.toBeNull();
  });

  it('holds the approve door on a root whose children are still open', () => {
    const child = (id: string, status: Task['status']): BoardRow =>
      row(task(id, `child ${id}`, status, { parent: 'l1' }));
    windowOver([
      lookRow(verified, { rollup: [1, 3] }),
      child('c1', 'in_progress'),
      child('c2', 'in_progress'),
      child('c3', 'failed'),
    ]);
    expect(byText('approve'), 'a root with open children cannot close').toBeNull();
    expect(document.querySelector('.w-hold')?.textContent).toContain('2 child rows are still open');
  });

  it('offers the approve door when the only children left are terminal', () => {
    // **The bug's own case**: a failed or canceled child is terminal, so the
    // core accepts the root's close - while the old completed-only rollup
    // read `0 < 2` and withheld the door. The count of OPEN children is what
    // decides, and here it is zero.
    const child = (id: string, status: Task['status']): BoardRow =>
      row(task(id, `child ${id}`, status, { parent: 'l1' }));
    windowOver([
      lookRow(verified, { rollup: [0, 2] }),
      child('c1', 'failed'),
      child('c2', 'canceled'),
    ]);
    expect(byText('approve'), 'a terminal-only tree closes on the look').not.toBeNull();
    expect(document.querySelector('.w-hold'), 'no refusal is drawn').toBeNull();
  });
});

describe("the window's ask kinds and its attention", () => {
  const orchestrator = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
  const since = { secs_since_epoch: 0, nanos_since_epoch: 0 };

  function windowOver(
    rows: BoardRow[],
    attention: AttentionWire | null = null,
  ): { set: (next: { home: HomeWire; board: BoardWire }) => void } {
    const held = wireWith(rows);
    const first = held.board.projects[0];
    if (first === undefined) throw new Error('the fixture holds no project');
    const frame = mount(Frames, {
      target: document.body,
      props: {
        initial: { home: held.home, board: { projects: [{ ...first, attention }] } },
        mode: 'window' as const,
        onact: (command: Record<string, Record<string, unknown>>) => acts.push(command),
      },
    }) as unknown as { set: (next: { home: HomeWire; board: BoardWire }) => void };
    flushSync();
    return frame;
  }

  function requestRow(
    id: string,
    kind: 'decision' | 'clarification' | 'exception' | 'teaching',
    over: Partial<Task> = {},
  ): BoardRow {
    return row(
      task(id, `the ${kind}`, 'waiting', {
        owner: orchestrator,
        request: {
          kind,
          question: 'what should I do?',
          options: kind === 'decision' ? ['one', 'two'] : [],
          class: kind === 'teaching' ? 'flaky-tests' : null,
        },
        waiting_on: {
          kind: 'user',
          detail: null,
          on: [],
          verification: false,
          since,
        },
        ...over,
      }),
    );
  }

  function snoozedRow(over: Partial<Task> = {}): BoardRow {
    return requestRow('a1', 'decision', {
      updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
      waiting_on: {
        kind: 'user',
        detail: null,
        on: [],
        verification: false,
        since,
        snoozed: { until: 'activity', since },
      },
      ...over,
    });
  }

  function optionOf(label: string): HTMLElement {
    const found = [...document.querySelectorAll<HTMLElement>('.sheet .pickopt')].find(
      (entry) => entry.textContent?.trim() === label,
    );
    if (found === undefined) throw new Error(`the ${label} option is not in the open sheet`);
    return found;
  }

  function type(selector: string, text: string): void {
    const input = document.querySelector<HTMLInputElement>(selector);
    if (input === null) throw new Error(`${selector} is not drawn`);
    input.value = text;
    input.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
  }

  function snoozeTrigger(): HTMLElement {
    const found = document.querySelector<HTMLElement>('[aria-label="snooze this ask"]');
    if (found === null) throw new Error('the snooze trigger is not on the page');
    return found;
  }

  it('answers a clarification in the reader own words', () => {
    windowOver([requestRow('a1', 'clarification')]);
    expect(byText('answer in your words'), 'the words door is not drawn').not.toBeNull();
    byText('answer in your words')?.click();
    flushSync();
    type('[aria-label="your answer"]', 'the sqlite store');
    byText('answer')?.click();
    flushSync();
    expect(acts.at(-1)).toEqual({
      task_answer: { project: 'proj', id: 'a1', text: 'the sqlite store' },
    });
  });

  it('disposes of an exception with one of the four named disposals', async () => {
    windowOver([requestRow('a1', 'exception')]);
    for (const word of ['retry', 'rescope', 'drop', 'diagnose']) {
      expect(byText(word), `${word} is not offered`).not.toBeNull();
    }
    // The new bar is made of native buttons and the footer of native
    // buttons and links, so axe over the drawn card is the check that the
    // kinds' controls are usable, not just present.
    expect(await violationsOf(document.body.innerHTML)).toEqual([]);
    byText('rescope')?.click();
    flushSync();
    expect(acts.at(-1)).toEqual({
      task_answer: { project: 'proj', id: 'a1', disposition: 'rescope' },
    });
  });

  it('settles a teaching with the lesson, which is also the answer', () => {
    windowOver([requestRow('a1', 'teaching')]);
    byText('write the lesson')?.click();
    flushSync();
    type('[aria-label="the lesson that settles the class"]', 'run the suite before pushing');
    byText('settle the class')?.click();
    flushSync();
    expect(acts.at(-1)).toEqual({
      task_answer: {
        project: 'proj',
        id: 'a1',
        text: 'run the suite before pushing',
        lesson: 'run the suite before pushing',
      },
    });
  });

  it("marks an ask seen and snoozes it, as the reader's own acts", async () => {
    windowOver([requestRow('a1', 'decision')]);
    byText('mark seen')?.click();
    flushSync();
    expect(acts.at(-1)).toEqual({ task_ack: { project: 'proj', id: 'a1' } });
    // Snooze is ONE control whose picker opens the shared bottom sheet headed
    // `snooze`, with the two deferrals as its rows.
    document.querySelector<HTMLButtonElement>('[aria-label="snooze this ask"]')?.click();
    flushSync();
    expect(document.querySelector('.sheet h2')?.textContent).toBe('snooze');
    optionOf('1h').click();
    flushSync();
    expect(acts.at(-1)).toEqual({ task_snooze: { project: 'proj', id: 'a1', until: '1h' } });
    await until(() => document.querySelector('.sheet') === null, 'the sheet to close');
    document.querySelector<HTMLButtonElement>('[aria-label="snooze this ask"]')?.click();
    flushSync();
    optionOf('until it moves').click();
    flushSync();
    expect(acts.at(-1)).toEqual({
      task_snooze: { project: 'proj', id: 'a1', until: 'activity' },
    });
    await until(() => document.querySelector('.sheet') === null, 'the sheet to close');
  });

  /**
   * **A card already carrying a deferral reads its state word, not the raw
   * value**: NeedCard keeps only the boolean, so the trigger says `snoozed`
   * and the pressed pill draws; a choice made here then reads its option
   * label (`until it moves`), never the wire's `activity`.
   */
  it('maps a snoozed card to its state word and a chosen deferral to its label', async () => {
    windowOver([snoozedRow()]);
    expect(snoozeTrigger().textContent).toContain('snoozed');
    expect(snoozeTrigger().classList.contains('on'), 'a snoozed card draws pressed').toBe(true);

    snoozeTrigger().click();
    flushSync();
    expect(document.querySelector('.sheet h2')?.textContent).toBe('snooze');
    expect(
      document.querySelector('.sheet .pickopt[aria-current="true"]'),
      'the state word matches no option, so no row is current',
    ).toBeNull();
    const first = document.querySelector<HTMLElement>('.sheet .pickopt');
    expect(document.activeElement, 'the first option row takes the keyboard').toBe(first);
    optionOf('until it moves').click();
    flushSync();
    expect(acts.at(-1)).toEqual({
      task_snooze: { project: 'proj', id: 'a1', until: 'activity' },
    });
    await until(() => document.querySelector('.sheet') === null, 'the sheet to close');
    expect(snoozeTrigger().textContent).toContain('until it moves');
    expect(snoozeTrigger().textContent, 'the raw option value leaked').not.toContain('activity');

    // Reopening marks the chosen deferral current and focuses it. **The
    // reloaded `snoozed` state word and no value at all read the same in the
    // DOM**; first-row focus is the observable claim when no row matches.
    snoozeTrigger().click();
    flushSync();
    const current = document.querySelector<HTMLElement>('.sheet .pickopt[aria-current="true"]');
    expect(current?.textContent, 'the chosen deferral is the current row').toContain(
      'until it moves',
    );
    expect(document.activeElement, 'the keyboard starts on the chosen row').toBe(current);
    const cancel = document.querySelector<HTMLElement>('.sheet .cancel');
    if (cancel === null) throw new Error('the sheet has no cancel control');
    cancel.click();
    flushSync();
    await until(() => document.querySelector('.sheet') === null, 'the sheet to close');
  });

  /**
   * **A choice made here is not a snooze until the card is.** While the wire
   * still draws the card unsnoozed, the trigger reads `snooze` unpressed and
   * reopening the sheet holds no value: the first row takes the keyboard,
   * not the stale choice.
   */
  it('opens an unsnoozed card on its first row after a deferral was chosen', async () => {
    windowOver([requestRow('a1', 'decision')]);
    expect(snoozeTrigger().textContent?.trim(), 'the unsnoozed trigger does not read snooze').toBe(
      'snooze',
    );
    expect(snoozeTrigger().classList.contains('on'), 'an unsnoozed trigger draws pressed').toBe(
      false,
    );
    snoozeTrigger().click();
    flushSync();
    optionOf('1h').click();
    flushSync();
    await until(() => document.querySelector('.sheet') === null, 'the sheet to close');

    expect(snoozeTrigger().textContent, 'the unsnoozed trigger does not read snooze').toContain(
      'snooze',
    );
    expect(snoozeTrigger().classList.contains('on'), 'an unsnoozed trigger draws pressed').toBe(
      false,
    );

    snoozeTrigger().click();
    flushSync();
    expect(
      document.querySelector('.sheet .pickopt[aria-current="true"]'),
      'the stale choice marked a row current on an unsnoozed card',
    ).toBeNull();
    const first = document.querySelector<HTMLElement>('.sheet .pickopt');
    expect(document.activeElement, 'the first option row takes the keyboard').toBe(first);

    const cancel = document.querySelector<HTMLElement>('.sheet .cancel');
    if (cancel === null) throw new Error('the sheet has no cancel control');
    cancel.click();
    flushSync();
    await until(() => document.querySelector('.sheet') === null, 'the sheet to close');
  });

  /**
   * **The chosen deferral survives the view toggle.** The choice map lives on
   * the page, not on the window component that unmounts when the reader
   * switches to the full board and back.
   */
  it('keeps the chosen snooze label across a view toggle', async () => {
    windowOver([snoozedRow()]);
    snoozeTrigger().click();
    flushSync();
    optionOf('until it moves').click();
    flushSync();
    await until(() => document.querySelector('.sheet') === null, 'the sheet to close');
    expect(snoozeTrigger().textContent).toContain('until it moves');

    byText('full board')?.click();
    flushSync();
    byText('window')?.click();
    flushSync();
    expect(snoozeTrigger().textContent, 'the chosen label was lost on the view toggle').toContain(
      'until it moves',
    );
    expect(snoozeTrigger().textContent, 'the trigger fell back to the state word').not.toContain(
      'snoozed',
    );
  });

  /**
   * **A refused dispatch records nothing.** The socket is closed, so the
   * press is refused: the trigger keeps the card's state word rather than
   * naming a deferral the core never took.
   */
  it('records no snooze choice when the dispatch is refused', async () => {
    const wires = wireWith([snoozedRow()]);
    app = mount(Board, {
      target: document.body,
      props: {
        wire: wires.home,
        board: { wire: wires.board, refused: null },
        org: 'TestOrg',
        project: 'proj',
        initialMode: 'window' as const,
        onact: () => {
          throw new Error('closed');
        },
      },
    });
    flushSync();
    const trigger = document.querySelector<HTMLElement>('[aria-label="snooze this ask"]');
    if (trigger === null) throw new Error('the snooze trigger is not on the page');
    trigger.click();
    flushSync();
    optionOf('1h').click();
    flushSync();
    await until(() => document.querySelector('.sheet') === null, 'the sheet to close');
    const text = document.querySelector<HTMLElement>('[aria-label="snooze this ask"]')?.textContent;
    expect(text, 'a refused dispatch changed the trigger label').toContain('snoozed');
    expect(text, 'a refused dispatch recorded the choice').not.toContain('1h');
  });

  /**
   * **A chosen deferral is confirmed only once the wire draws the card
   * snoozed.** While the wire still draws the card unsnoozed, the trigger
   * keeps its plain state word and no press; a confirmed choice then ends
   * and is pruned, so a later external snooze reads `snoozed`, not `1h`.
   */
  it('confirms a chosen deferral once the wire draws the card snoozed, and prunes it when that snooze ends', async () => {
    const frame = windowOver([requestRow('a1', 'decision')]);
    expect(snoozeTrigger().textContent?.trim(), 'the unsnoozed trigger does not read snooze').toBe(
      'snooze',
    );
    expect(snoozeTrigger().classList.contains('on'), 'an unsnoozed trigger draws pressed').toBe(
      false,
    );
    snoozeTrigger().click();
    flushSync();
    optionOf('1h').click();
    flushSync();
    await until(() => document.querySelector('.sheet') === null, 'the sheet to close');
    expect(
      snoozeTrigger().textContent?.trim(),
      'an unconfirmed choice changed the trigger label',
    ).toBe('snooze');
    expect(snoozeTrigger().classList.contains('on'), 'an unconfirmed choice drew pressed').toBe(
      false,
    );

    // The wire answers the snooze: the confirmed choice reads its option
    // label, pressed, and reopening marks the row current.
    frame.set(wireWith([snoozedRow()]));
    flushSync();
    expect(snoozeTrigger().textContent, 'the confirmed choice lost its label').toContain('1h');
    expect(snoozeTrigger().classList.contains('on'), 'a snoozed trigger draws pressed').toBe(true);
    snoozeTrigger().click();
    flushSync();
    const current = document.querySelector<HTMLElement>('.sheet .pickopt[aria-current="true"]');
    expect(current?.textContent, 'the chosen deferral is the current row').toContain('1h');
    const cancel = document.querySelector<HTMLElement>('.sheet .cancel');
    if (cancel === null) throw new Error('the sheet has no cancel control');
    cancel.click();
    flushSync();
    await until(() => document.querySelector('.sheet') === null, 'the sheet to close');

    // The confirmed snooze ends: the choice is pruned and the trigger reads
    // the plain state word.
    frame.set(wireWith([requestRow('a1', 'decision')]));
    flushSync();
    expect(snoozeTrigger().textContent?.trim(), 'the ended snooze kept its label').toBe('snooze');

    // Then an external snooze of the same card arrives: with the pruned entry
    // it reads the state word, not the choice this page once made.
    frame.set(wireWith([snoozedRow()]));
    flushSync();
    expect(
      snoozeTrigger().textContent,
      'a stale choice resurfaced on an external snooze',
    ).toContain('snoozed');
    expect(
      snoozeTrigger().textContent,
      'a stale choice resurfaced on an external snooze',
    ).not.toContain('1h');
  });

  /**
   * **A choice is dropped when its card leaves the window's needs list**, so
   * the card returning snoozed reads the state word rather than a stale
   * local label.
   */
  it('prunes the choice when the card leaves the window, so the returning card reads snoozed', async () => {
    const frame = windowOver([snoozedRow()]);
    snoozeTrigger().click();
    flushSync();
    optionOf('until it moves').click();
    flushSync();
    await until(() => document.querySelector('.sheet') === null, 'the sheet to close');
    expect(snoozeTrigger().textContent).toContain('until it moves');

    // The card leaves the window's needs list and comes back snoozed: its
    // choice was pruned when it left.
    frame.set(wireWith([]));
    flushSync();
    frame.set(wireWith([snoozedRow()]));
    flushSync();
    expect(
      snoozeTrigger().textContent,
      'a stale choice resurfaced after the card left the window',
    ).toContain('snoozed');
    expect(
      snoozeTrigger().textContent,
      'a stale choice resurfaced after the card left the window',
    ).not.toContain('until it moves');
  });

  it('draws every kind of ask accessibly, the footer controls included', async () => {
    const look = row(
      task('look', 'a look', 'waiting', {
        owner: orchestrator,
        verify: 'user',
        waiting_on: {
          kind: 'user',
          detail: null,
          on: [],
          verification: true,
          since,
          acknowledged_at: since,
        },
      }),
    );
    for (const card of [
      look,
      requestRow('a1', 'decision'),
      requestRow('a2', 'clarification'),
      requestRow('a3', 'exception'),
      requestRow('a4', 'teaching'),
    ]) {
      const frame = mount(Frames, {
        target: document.body,
        props: {
          initial: wireWith([card]),
          mode: 'window' as const,
          onact: (command: Record<string, Record<string, unknown>>) => acts.push(command),
        },
      });
      flushSync();
      expect(await violationsOf(document.body.innerHTML), `axe on ${card.task.id}`).toEqual([]);
      await unmount(frame);
    }
  });

  it('draws an acknowledged ask as seen, not as a press to make again', () => {
    windowOver([
      requestRow('a1', 'decision', {
        waiting_on: {
          kind: 'user',
          detail: null,
          on: [],
          verification: false,
          since,
          acknowledged_at: since,
        },
      }),
    ]);
    expect(byText('mark seen'), 'the press is still offered').toBeNull();
    const card = document.querySelector('.w-need');
    expect(card?.classList.contains('seen'), 'the card does not say it was seen').toBe(true);
    expect(card?.textContent).toContain('seen');
  });

  it('snoozed cards stay drawn, and say so', () => {
    windowOver([
      requestRow('a1', 'decision', {
        updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
        waiting_on: {
          kind: 'user',
          detail: null,
          on: [],
          verification: false,
          since,
          snoozed: {
            until: {
              at: {
                secs_since_epoch: Math.floor(Date.now() / 1_000) + 3_600,
                nanos_since_epoch: 0,
              },
            },
            since,
          },
        },
      }),
    ]);
    const card = document.querySelector('.w-need');
    expect(card?.classList.contains('snoozed'), 'the card does not say it is snoozed').toBe(true);
    expect(card?.textContent).toContain('snoozed');
  });

  it('draws a held row as one line: title, owner, how long since it moved', () => {
    windowOver([
      row(
        task('h1', 'the port batch compose', 'in_progress', {
          owner: { org: 'TestOrg', project: 'proj', label: 'port-convert-27' },
        }),
        { updated_secs_ago: 7_200 },
      ),
      row(
        task('h2', 'the vanished thread row', 'in_progress', {
          owner: { org: 'TestOrg', project: 'proj', label: 'vanished' },
        }),
        { owner_live: false },
      ),
    ]);
    const line = document.querySelector('.w-line');
    if (line === null) throw new Error('the held row is not drawn as a line');
    expect(line.textContent).toContain('the port batch compose');
    expect(line.textContent).toContain('port-convert-27');
    expect(line.textContent).toContain('2h');
    // The whole subject rides the line for the row's page.
    expect(line.querySelector('.t')?.getAttribute('title')).toBe('the port batch compose');
    // An owner with no session behind it is named as gone, in its own state.
    const dead = [...document.querySelectorAll<HTMLElement>('.w-line')].find((entry) =>
      entry.textContent?.includes('vanished'),
    );
    expect(dead?.textContent).toContain('vanished gone');
    expect(dead?.querySelector('.w-gone'), 'the gone owner wears the gone mark').not.toBeNull();
    // The state word sits outside the clipped label, so a long label can
    // never ellipsize `gone` away.
    expect(dead?.querySelector('.w-who-n')?.textContent).toBe('vanished');
    expect(dead?.querySelector('.w-gone')?.getAttribute('title')).toBe('vanished gone');
    // The line is the door onto the row's own page, where the dossier is.
    line.querySelector<HTMLButtonElement>('.t')?.click();
    flushSync();
    expect(acts.at(-1)).toEqual({ task_detail: { project: 'proj', id: 'h1' } });
  });

  it('draws the five regions in the reading order, with the queue rank on the line', () => {
    windowOver([
      requestRow('a1', 'decision'),
      row(task('f1', 'a running row', 'in_progress', { owner: orchestrator })),
      row(
        task('b1', 'a blocked row', 'waiting', {
          waiting_on: {
            kind: 'orchestrator',
            detail: null,
            on: [],
            verification: false,
            since,
          },
        }),
      ),
      row(task('r1', 'the queue head', 'pending', { rank: 1 }), {
        marks: { ready: true, in_review: false, overdue: false, stale: false, to_close: false },
      }),
      row(task('p1', 'a backlog row', 'pending')),
    ]);
    const heads = [...document.querySelectorAll<HTMLElement>('.w-window > .w-part > .w-h')].map(
      (head) => head.textContent?.replace(/\s+/g, ' ').trim(),
    );
    expect(heads).toEqual(['NEEDS YOU 1', 'IN FLIGHT 1', 'BLOCKED 1', 'NEXT 1', 'BACKLOG 1']);
    const queue = [...document.querySelectorAll<HTMLElement>('.w-part')].find((section) =>
      section.querySelector('.w-h')?.textContent?.includes('NEXT'),
    );
    expect(queue?.querySelector('.w-line')?.textContent).toContain('rank 1');
  });

  it('names a blocked row wait, and never repeats a wait on the user there', () => {
    windowOver([
      row(
        task('b1', 'the additive wire shape', 'waiting', {
          waiting_on: {
            kind: 'orchestrator',
            detail: null,
            on: [],
            verification: false,
            since,
          },
        }),
        { wait_secs: 18_000 },
      ),
      requestRow('a1', 'decision'),
    ]);
    const blocked = document.querySelector('.w-line');
    expect(blocked?.textContent).toContain('the additive wire shape');
    expect(blocked?.textContent).toContain('waiting on the orchestrator');
    expect(blocked?.textContent).toContain('5h');
    // The ask is a card under NEEDS YOU, not a line under BLOCKED.
    expect(document.querySelectorAll('.w-line').length).toBe(1);
    expect(document.querySelector('.w-need')?.textContent).toContain('the decision');
  });

  it('folds the backlog into its groups, and opens it onto short titles only', () => {
    const long =
      'a very long dossier of a subject that should draw its first clause - with the rest behind it';
    windowOver([
      row(task('p1', 'a loose row', 'pending')),
      row(task('p2', 'another loose row', 'pending')),
      row(task('p3', long, 'pending')),
    ]);
    // Folded: the groups count the backlog, the rows are not drawn.
    const chips = [...document.querySelectorAll<HTMLElement>('.w-group')];
    expect(chips.map((chip) => chip.textContent?.replace(/\s+/g, ' ').trim())).toEqual([
      'no epic 3',
    ]);
    expect(document.querySelector('.w-line'), 'a folded backlog drew its rows').toBeNull();
    byText('show the rows (3)')?.click();
    flushSync();
    const titles = [...document.querySelectorAll<HTMLElement>('.w-line .t')].map(
      (title) => title.textContent,
    );
    expect(titles).toEqual([
      'a loose row',
      'another loose row',
      // The first clause, never the paragraph; the whole subject rides the
      // line's title for the row's page.
      'a very long dossier of a subject that should draw its first clause',
    ]);
    expect(
      [...document.querySelectorAll<HTMLElement>('.w-line .t')].map((title) =>
        title.getAttribute('title'),
      ),
      'the whole subject rides the line',
    ).toEqual(['a loose row', 'another loose row', long]);
  });

  it('draws the window regions accessibly, the folded backlog included', async () => {
    windowOver([
      row(
        task('h1', 'the port batch compose', 'in_progress', {
          owner: { org: 'TestOrg', project: 'proj', label: 'port-convert-27' },
        }),
      ),
      row(
        task('b1', 'the additive wire shape', 'waiting', {
          waiting_on: {
            kind: 'orchestrator',
            detail: null,
            on: [],
            verification: false,
            since,
          },
        }),
      ),
      row(task('p1', 'a loose row', 'pending')),
    ]);
    byText('show the rows (1)')?.click();
    flushSync();
    expect(await violationsOf(document.body.innerHTML)).toEqual([]);
  });

  it('draws the plain all-clear when the server stamped no check', () => {
    // A payload older than `checked_at`, or one whose stamp a client cannot
    // read, carries attention with no time. A clock read here would claim a
    // check that never happened, and would move with the page's own tick.
    windowOver([], {
      last_look: null,
      checked_at: null,
      delta: { moved: 0, landed: 0, expired: 0, merged: 0 },
    });
    const claim = document.querySelector('.w-claim');
    if (claim === null) throw new Error('the all-clear is drawn as a blank');
    expect(claim.textContent).toBe('nothing is waiting on you');
  });

  it('states the all-clear as a claim with its evidence', () => {
    windowOver([], {
      last_look: { secs_since_epoch: 1_000, nanos_since_epoch: 0 },
      checked_at: { secs_since_epoch: 2_000, nanos_since_epoch: 0 },
      delta: { moved: 3, landed: 1, expired: 0, merged: 2 },
    });
    const claim = document.querySelector('.w-claim');
    if (claim === null) throw new Error('the all-clear is drawn as a blank');
    // The evidence is the server's own stamp, read as the reader's clock.
    expect(claim.textContent).toBe(`nothing needs you - checked ${clockOf(2_000)}`);
  });

  it('stamps the last look when the reader leaves the window', async () => {
    const held = wireWith([]);
    const frame = mount(Frames, {
      target: document.body,
      props: {
        initial: held,
        mode: 'window' as const,
        onact: (command: Record<string, Record<string, unknown>>) => acts.push(command),
      },
    });
    flushSync();
    expect(acts, 'the stamp fired while the reader was still looking').toEqual([]);
    await unmount(frame);
    expect(acts.at(-1)).toEqual({ board_seen: { project: 'proj' } });
  });
});
