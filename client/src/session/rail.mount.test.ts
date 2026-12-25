// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { writable } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { homeWire } from '../dev/fixture.data';
import type { Command } from '../protocol';
import type { Connection } from '../socket';
import type { AgentRow, AttentionRow, HomeWire, PendingKind } from '../wire/home';
import type { SessionSlot } from '../wire/types';
import Rail from './Rail.svelte';
import { boxed } from './testing/props.svelte';

/**
 * The rail's controls, pressed in a real DOM: what each press actually hands
 * the connection.
 *
 * The failed project row is the case here because it is the one a reader
 * closes to dismiss a spawn that never came up. Catches a chip hidden from a
 * failed row, or one wired to a command other than the close the row's seat
 * takes.
 */
const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
const THREAD: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'w1' };
const ELSEWHERE: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'other' };

/** The rail's clock, as the production page hands it down: the fixture's
 *  stamps are measured from epoch zero, so this stays there to keep the ages
 *  the assertions name. */
const NOW = writable(0);

let app: Record<string, unknown> | null = null;
let acted: Command[] = [];

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
});

beforeEach(() => {
  acted = [];
});

/** A connection that records what a press dispatches and refuses every read. */
function recording(): Connection {
  const refuse = (): never => {
    throw new Error('the press reached the connection beyond dispatch');
  };
  return {
    subscribe: refuse,
    unsubscribe: refuse,
    holds: refuse,
    refresh: refuse,
    showing: refuse,
    claimVaultEnrolment: refuse,
    relist: refuse,
    declare: refuse,
    release: refuse,
    dispatch: (command: Command) => {
      acted.push(command);
      return Promise.resolve(null);
    },
    more: refuse,
    dispatchPage: refuse,
    watchDispatch: refuse,
    commitDiff: refuse,
    fileContent: refuse,
    readDocument: refuse,
    seatRange: refuse,
    frame: refuse,
    sendChunk: refuse,
    watchCallOutput: refuse,
    browserInput: refuse,
    browserFileAnswer: refuse,
    onBrowserFrame: refuse,
    onMessage: refuse,
    onStatus: refuse,
    onAsk: refuse,
    store: refuse,
    settings: refuse,
    skew: refuse,
    serverProtocol: () => 0,
    status: refuse,
    lastHeard: () => null,
    onHeard: () => () => {},
    probe: refuse,
    close: refuse,
  };
}

/** The fixture's orchestrator as a spawn that never came up. */
function failedOrchestrator(): HomeWire {
  const template = homeWire.agents[0];
  if (template === undefined) throw new Error('the fixture holds no agent');
  const orchestrator: AgentRow = {
    ...template,
    slot: ORCHESTRATOR,
    lifecycle: 'Failed',
    reason: 'the account was rate limited',
    died: false,
    failed_turn: null,
    pending: null,
  };
  return { ...homeWire, agents: [orchestrator] };
}

describe('the rail on a failed project row', () => {
  it('sends the orchestrator close when its chip is pressed', () => {
    app = mount(Rail, {
      target: document.body,
      props: {
        home: failedOrchestrator(),
        current: ELSEWHERE,
        now: NOW,
        connection: recording(),
      },
    });
    flushSync();

    const chip = document.querySelector('button[aria-label="close proj"]');
    expect(chip, 'the failed row draws no close chip').not.toBeNull();
    chip?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    flushSync();

    expect(acted, 'the press sent something other than the orchestrator close').toEqual([
      { close_session: { session_key: ORCHESTRATOR } },
    ]);
  });
});

/**
 * The fixture's orchestrator and one thread, each on the engine given.
 *
 * `engine` is the value the seat's last launch resolved, which the server
 * carries on the agent row; `null` is a seat holding no launch record.
 */
function engines(orchestrator: AgentRow['engine'], thread: AgentRow['engine']): HomeWire {
  const template = homeWire.agents[0];
  if (template === undefined) throw new Error('the fixture holds no agent');
  const seat = (slot: SessionSlot, label: string, engine: AgentRow['engine']): AgentRow => ({
    ...template,
    slot,
    label,
    lifecycle: 'Idle',
    pending: null,
    died: false,
    failed_turn: null,
    engine,
  });
  return {
    ...homeWire,
    agents: [seat(ORCHESTRATOR, 'orchestrator', orchestrator), seat(THREAD, 'w1', thread)],
  };
}

/** The engine chips the rail drew, as their visible words. */
function chips(): { text: string; title: string | null }[] {
  return [...document.querySelectorAll<HTMLElement>('.rail .eng')].map((chip) => ({
    text: chip.textContent?.trim() ?? '',
    title: chip.getAttribute('title'),
  }));
}

describe('the rail on a seat running a named engine', () => {
  /**
   * The chip is drawn for any engine the server states, labelled by that
   * engine's own name, and skipped for an absent one. The table covers both
   * engines on both rows, and the absent engine on each.
   */
  const cases: { orchestrator: AgentRow['engine']; thread: AgentRow['engine']; drawn: string[] }[] =
    [
      { orchestrator: 'cli', thread: 'cli', drawn: ['CLI', 'CLI'] },
      { orchestrator: 'forge', thread: 'forge', drawn: ['Forge', 'Forge'] },
      { orchestrator: null, thread: null, drawn: [] },
      { orchestrator: 'cli', thread: 'forge', drawn: ['CLI', 'Forge'] },
      { orchestrator: 'forge', thread: 'cli', drawn: ['Forge', 'CLI'] },
      { orchestrator: null, thread: 'cli', drawn: ['CLI'] },
      { orchestrator: 'cli', thread: null, drawn: ['CLI'] },
      { orchestrator: 'forge', thread: null, drawn: ['Forge'] },
      { orchestrator: null, thread: 'forge', drawn: ['Forge'] },
    ];

  for (const { orchestrator, thread, drawn } of cases) {
    it(`marks an orchestrator on ${orchestrator} and a thread on ${thread} as ${drawn.join(' ') || 'nothing'}`, () => {
      app = mount(Rail, {
        target: document.body,
        props: {
          home: engines(orchestrator, thread),
          current: ELSEWHERE,
          now: NOW,
          connection: recording(),
        },
      });
      flushSync();

      expect(chips(), 'the chip does not carry the engine word itself').toEqual(
        drawn.map((text) => ({ text, title: `the ${text} engine` })),
      );
    });
  }
});

/** A wait at a second, as the wire carries it. */
const at = (secs: number) => ({ secs_since_epoch: secs, nanos_since_epoch: 0 });

/** The fixture's orchestrator and a thread, neither holding a prompt, over three waits. */
function waiting(waits: AttentionRow[]): HomeWire {
  const template = homeWire.agents[0];
  if (template === undefined) throw new Error('the fixture holds no agent');
  const seat = (slot: SessionSlot, label: string): AgentRow => ({
    ...template,
    slot,
    label,
    lifecycle: 'Idle',
    pending: null,
    died: false,
    failed_turn: null,
  });
  return {
    ...homeWire,
    agents: [seat(ORCHESTRATOR, 'orchestrator'), seat(THREAD, 'w1')],
    fleet: [
      {
        project: 'proj',
        live_threads: 2,
        slots: 2,
        queue: 0,
        waiting_on_user: waits.length,
        attention: waits,
        rows: waits.length,
        misses: [],
      },
    ],
  };
}

const WAITS: AttentionRow[] = [
  {
    task: 't1',
    owner: 'orchestrator',
    subject: 'the parser',
    words: 'sign this off',
    at: at(5),
  },
  {
    task: 't2',
    owner: 'orchestrator',
    subject: 'the schema',
    words: 'pick one',
    at: at(9),
  },
  {
    task: 't3',
    owner: 'w1',
    subject: 'the tests',
    words: 'look at these',
    at: at(3),
  },
];

/** The mark the rail draws on a row holding `count` decision waits. */
function mark(count: number): HTMLElement | null {
  const word = count === 1 ? '1 decision wait on you' : `${count} decision waits on you`;
  return document.querySelector<HTMLElement>(`button[aria-label="${word}"]`);
}

describe('the rail on a project holding decision waits', () => {
  it('marks the project and the seat that holds one, and lists the asks behind it', () => {
    app = mount(Rail, {
      target: document.body,
      props: { home: waiting(WAITS), current: ELSEWHERE, now: NOW, connection: recording() },
    });
    flushSync();

    const project = mark(3);
    expect(project, 'the project row carries all three waits').not.toBeNull();
    expect(mark(1), "and the thread's own row carries its one").not.toBeNull();
    // The wait is a mark, not a lift (the maintainer, 2026-11-03): two idle seats keep
    // the project in working, and the marks above are the whole of it.
    expect(
      document.querySelector('.state.needs'),
      'the wait lifted the project out of working',
    ).toBeNull();

    project?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    flushSync();
    const items = [...document.querySelectorAll<HTMLAnchorElement>('.attn-wait')].map((item) =>
      item.textContent?.replace(/\s+/g, ' ').trim(),
    );
    expect(items, 'the popover lists one item per wait, each with its seat, ask and age').toEqual([
      'orchestrator now the parser sign this off',
      'orchestrator now the schema pick one',
      'w1 now the tests look at these',
    ]);
    expect(
      [...document.querySelectorAll<HTMLAnchorElement>('.attn-wait')].map((item) =>
        item.getAttribute('href'),
      ),
      "and each item opens the project's board, where the row waits",
    ).toEqual(['/board/TestOrg/proj', '/board/TestOrg/proj', '/board/TestOrg/proj']);
  });

  /// **A wait behind the asleep fold opens it.** The rail's asleep half folds,
  /// and the mark on a row inside a closed fold is a signal the reader cannot
  /// see; the fold opens itself the way it already does for the seat the page
  /// is showing.
  it('opens the asleep fold that hides a decision wait', () => {
    const home = waiting(WAITS);
    const sleeping: HomeWire = {
      ...home,
      agents: home.agents.map((agent) => ({ ...agent, lifecycle: 'Sleeping' })),
    };
    // A page on another project, so nothing but the wait can open the fold:
    // the seat the page shows opens it by the rail's other rule.
    const elsewhere: SessionSlot = { org: 'Other', project: 'other', label: 'orchestrator' };
    app = mount(Rail, {
      target: document.body,
      props: { home: sleeping, current: elsewhere, now: NOW, connection: recording() },
    });
    flushSync();

    const fold = document.querySelector<HTMLDetailsElement>('details.gfold');
    expect(fold, 'the asleep section drew no fold').not.toBeNull();
    expect(fold?.open, 'the fold stayed shut over the only signal').toBe(true);
    expect(mark(3), 'the mark hides inside the closed fold').not.toBeNull();
  });

  /// **A wait ends when its row leaves waiting** (review focus 2): the mark
  /// is a read of the pushed rows, so the live row without the wait drops it -
  /// with the rail still mounted, nobody having opened the seat.
  it('drops the mark when the board answers the wait, with no remount', () => {
    const props = boxed({
      home: waiting(WAITS),
      current: ELSEWHERE,
      now: NOW,
      connection: recording(),
    });
    app = mount(Rail, { target: document.body, props });
    flushSync();
    expect(mark(3), 'the wait is marked').not.toBeNull();

    props.home = waiting([]);
    flushSync();
    expect(mark(3), 'the answered row drops the mark on the open rail').toBeNull();
  });
});

/**
 * The fixture's orchestrator and one thread, each holding the given ask.
 *
 * A project of its own (`attrib`), because the closing-set the rail reads is
 * module state and the failed-row test closes `proj/orchestrator` for the
 * rest of the file; a seat this file already closed would draw no line and
 * hide the very attribution this block tests.
 */
function holding(
  orchestrator: PendingKind | null,
  thread: PendingKind | null,
  threadFailedTurn = false,
): HomeWire {
  const template = homeWire.agents[0];
  const project = homeWire.projects[0];
  if (template === undefined || project === undefined) {
    throw new Error('the fixture holds no project or agent');
  }
  const slot = (label: string): SessionSlot => ({ org: 'TestOrg', project: 'attrib', label });
  const seat = (label: string, pending: PendingKind | null): AgentRow => ({
    ...template,
    slot: slot(label),
    label,
    lifecycle: 'Idle',
    pending,
    died: false,
    failed_turn: null,
  });
  return {
    ...homeWire,
    projects: [{ ...project, project: { ...project.project, name: 'attrib' } }],
    agents: [
      seat('orchestrator', orchestrator),
      {
        ...seat('w1', thread),
        failed_turn: threadFailedTurn ? at(1) : null,
      },
    ],
  };
}

/** Whether `el` is an ask/failure line, and not the tree's own `.why.where`. */
function isAskLine(el: Element | null | undefined): el is HTMLElement {
  return el?.classList.contains('why') === true && !el.classList.contains('where');
}

/** The words the rail draws under the project's own row, or `null`. */
function projectLine(): string | null {
  const pr = document.querySelector('.rail .pj > .pr');
  const next = pr?.nextElementSibling;
  return isAskLine(next) ? (next.textContent?.trim() ?? null) : null;
}

/** The words the rail draws under the thread row `label`, or `null`. */
function threadLine(label: string): string | null {
  const link = [...document.querySelectorAll<HTMLAnchorElement>('.rail .wk a.rail-go')].find(
    (anchor) => anchor.textContent?.trim() === label,
  );
  const next = link?.closest('.wk')?.nextElementSibling;
  return isAskLine(next) ? (next.textContent?.trim() ?? null) : null;
}

/**
 * **The ask is attributed to the seat that raised it.** A thread's question
 * draws under the thread's own row; only the orchestrator's own ask draws on
 * the project line. The screenshot that opened this cut had a thread's
 * question under the orchestrator, so a reader could not tell which seat to
 * open.
 */
describe('the rail on a held ask', () => {
  it("writes a thread's ask under the thread, never the orchestrator", () => {
    app = mount(Rail, {
      target: document.body,
      props: {
        home: holding(null, 'question'),
        current: ELSEWHERE,
        now: NOW,
        connection: recording(),
      },
    });
    flushSync();
    expect(projectLine(), "a thread's ask wrote on the orchestrator's line").toBeNull();
    expect(threadLine('w1'), 'the ask is drawn on the thread that raised it').toBe(
      'asked you a question',
    );
  });

  it("keeps the orchestrator's own ask on the project line", () => {
    app = mount(Rail, {
      target: document.body,
      props: {
        home: holding('question', null),
        current: ELSEWHERE,
        now: NOW,
        connection: recording(),
      },
    });
    flushSync();
    expect(projectLine(), "the orchestrator's own ask lost its line").toBe('asked you a question');
    expect(threadLine('w1'), 'a thread wrote on the project line').toBeNull();
  });

  /// **The ask and the failure are independent on a thread's own row.** A
  /// thread that holds a parked ask and has failed draws both - the ask first,
  /// the reason it failed after - so neither is hidden behind the other.
  it('draws both the ask and the failure when a thread holds both', () => {
    app = mount(Rail, {
      target: document.body,
      props: {
        home: holding(null, 'question', true),
        current: ELSEWHERE,
        now: NOW,
        connection: recording(),
      },
    });
    flushSync();
    expect(threadLine('w1'), 'the ask was hidden under a failing thread').toBe(
      'asked you a question',
    );
    const lines = [...document.querySelectorAll('.rail .pj > .why:not(.where)')].map((line) =>
      line.textContent?.trim(),
    );
    expect(lines, 'the failure was dropped when the thread also held an ask').toEqual([
      'asked you a question',
      'a turn failed',
    ]);
  });
});
