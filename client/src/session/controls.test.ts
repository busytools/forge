// @vitest-environment jsdom
import { createRawSnippet, flushSync, mount, unmount } from 'svelte';
import { writable } from 'svelte/store';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { AgentRow, HomeWire } from '../wire/home';
import { homeWire } from '../dev/fixture.data';
import { PROTOCOL_VERSION } from '../protocol';
import type { Connection } from '../socket';
import type { SessionSlot } from '../wire/types';
import GroupFold from '../components/GroupFold.svelte';
import Rail from './Rail.svelte';
import SessionId from './SessionId.svelte';
import SleeperFold from './SleeperFold.svelte';
import { boxed } from './testing/props.svelte';
import { railGroups } from './view';

/**
 * The two controls whose behaviour lives in a HANDLER or an EFFECT, which the
 * server renderer cannot reach: it runs neither, so a suite built on it alone
 * stays green with the click path deleted.
 */

let app: Record<string, unknown> | null = null;

/** The rail's clock, as the production page hands it down: the fixture's
 *  stamps are measured from epoch zero, so this stays there to keep the ages
 *  the assertions name. */
const NOW = writable(0);

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
  vi.unstubAllGlobals();
});

/** The clipboard jsdom does not carry, where the test wants one. */
function clipboard(write: (text: string) => Promise<void>): void {
  vi.stubGlobal('navigator', { clipboard: { writeText: write } });
}

/** What the control is owed before it can say anything: a settled write. */
async function settle(): Promise<void> {
  await Promise.resolve();
  flushSync();
}

/** The cell's control, as the reader meets it. */
function control(): HTMLButtonElement {
  const button = document.querySelector<HTMLButtonElement>('.cp');
  if (button === null) throw new Error('the page drew no copy control');
  return button;
}

/** The mark the control draws, which is what says what the click did. */
function mark(): string | null {
  return control().querySelector('use')?.getAttribute('href') ?? null;
}

describe('the copy control', () => {
  it('says what the click did, and forgets it when the occupant changes', async () => {
    const written: string[] = [];
    clipboard((text: string) => {
      written.push(text);
      return Promise.resolve();
    });
    const props = boxed<{ id: string }>({ id: 'd4f70669-1f2a' });
    app = mount(SessionId, { target: document.body, props });

    control().click();
    await settle();
    expect(mark(), 'a write that resolved did not say so').toBe('#i-check');
    expect(written, 'the whole id is not what was copied').toEqual(['d4f70669-1f2a']);

    // The occupant swap: the same cell, a new id underneath it.
    props.id = 'aaaa1111-2222';
    flushSync();
    expect(document.body.textContent, 'the new occupant is not drawn').toContain('aaaa1111');
    expect(mark(), 'the control vouched for an id the row no longer shows').toBe('#i-copy');
  });

  /**
   * A write is issued for the id the row was showing, and it can settle after
   * an occupant swap has already put a new one there. A resolve or refusal
   * that does not match the id on the row must change nothing, or the control
   * vouches for a string the clipboard holds and the row no longer shows.
   */
  it('ignores a write that settles after the occupant changed', async () => {
    const cases: {
      name: string;
      message: string;
      settle: (gate: { land: ((error?: Error) => void) | null }) => void;
    }[] = [
      {
        name: 'ignores a write that settles after the occupant changed',
        message: 'a write issued for the previous id vouched for the new one',
        settle: (gate) => gate.land?.(),
      },
      {
        name: 'ignores a refused write that settles after the occupant changed',
        message: 'a refusal issued for the previous id spoke for the new one',
        settle: (gate) => gate.land?.(new Error('refused')),
      },
    ];
    for (const c of cases) {
      // In a box, because the assignment happens inside the promise's own
      // executor and a plain `let` reads as `null` to the type checker here.
      const gate: { land: ((error?: Error) => void) | null } = { land: null };
      clipboard(
        () =>
          new Promise<void>((resolve, reject) => {
            gate.land = (error) => {
              if (error === undefined) resolve();
              else reject(error);
            };
          }),
      );
      const props = boxed<{ id: string }>({ id: 'd4f70669-1f2a' });
      app = mount(SessionId, { target: document.body, props });

      control().click();

      // The swap lands first, and the reset has already run.
      props.id = 'aaaa1111-2222';
      flushSync();
      expect(mark(), `${c.name}: the reset did not run on the swap`).toBe('#i-copy');

      // Now the write the FIRST occupant's row issued comes back.
      c.settle(gate);
      await settle();
      expect(mark(), `${c.name}: ${c.message}`).toBe('#i-copy');

      if (app !== null) await unmount(app);
      app = null;
      document.body.innerHTML = '';
    }
  });

  it('says the write was refused rather than passing as a click that worked', async () => {
    clipboard(() => Promise.reject(new Error('refused')));
    app = mount(SessionId, { target: document.body, props: { id: 'd4f70669' } });

    control().click();
    await settle();
    expect(mark(), 'a refused write drew the same mark as a done one').toBe('#i-x');
    expect(control().getAttribute('aria-label')).toContain('refused');
  });

  it('names the missing clipboard when the page has none', () => {
    vi.stubGlobal('navigator', {});
    app = mount(SessionId, { target: document.body, props: { id: 'd4f70669' } });

    control().click();
    flushSync();
    expect(mark(), 'a page with no clipboard drew the same mark as a done write').toBe('#i-x');
    expect(
      control().getAttribute('aria-label'),
      'the name says nothing about the reason',
    ).toContain('no clipboard');
  });
});

/** A row for the fixture's orchestrator, in the state named. */
function row(label: string, lifecycle: AgentRow['lifecycle']): AgentRow {
  const first = homeWire.agents[0];
  if (first === undefined) throw new Error('the fixture holds no agent');
  return { ...first, slot: { ...first.slot, label }, label, lifecycle, pending: null };
}

const sleepingRows = () => {
  const home: HomeWire = {
    ...homeWire,
    agents: [
      row('orchestrator', 'Running'),
      row('slept-1', 'Sleeping'),
      row('slept-2', 'Sleeping'),
    ],
  };
  const project = railGroups(home, null, {
    org: 'TestOrg',
    project: 'proj',
    label: 'orchestrator',
  }).flatMap((group) => group.projects)[0];
  return project?.sleeping ?? [];
};

/** Whether the fold drawn under the sheet is open. */
function foldOpen(): boolean {
  const fold = document.querySelector<HTMLDetailsElement>('details');
  if (fold === null) throw new Error('the test drew no fold');
  return fold.open;
}

describe('a fold that holds the seat being shown', () => {
  /**
   * An occupant swap and a deep link both reach a fold that is already on
   * screen, so a fold that read its prop once would stay shut over the row a
   * reader arrived on. It opens when the seat moves in, and nothing but the
   * reader's own toggle closes it.
   */
  it("opens when the shown seat moves into a project's sleeping seats", () => {
    const props = boxed<{
      sleeping: ReturnType<typeof sleepingRows>;
      shown: string | null;
      closing: () => boolean;
    }>({
      sleeping: sleepingRows(),
      shown: null,
      closing: () => false,
    });
    app = mount(SleeperFold, { target: document.body, props });
    expect(foldOpen(), 'the fold opened over a seat it does not hold').toBe(false);

    props.shown = 'slept-2';
    flushSync();
    expect(foldOpen(), 'the fold stayed shut over the seat being shown').toBe(true);
  });

  it('opens when the shown seat moves into a folded group', () => {
    const props = boxed<{
      heading: string;
      count: number;
      holds: boolean;
      children: ReturnType<typeof createRawSnippet>;
    }>({
      heading: 'asleep',
      count: 3,
      holds: false,
      // The rows the group holds are the rail's; this test is about the fold.
      children: createRawSnippet(() => ({ render: () => '<span></span>' })),
    });
    app = mount(GroupFold, { target: document.body, props });
    expect(foldOpen()).toBe(false);

    props.holds = true;
    flushSync();
    expect(foldOpen(), 'the group fold stayed shut over the seat being shown').toBe(true);
  });
});

/** A connection that records what a control asked it to send. */
function recording(commands: unknown[]): Connection {
  return {
    dispatch: (command: unknown) => {
      commands.push(command);
      return null;
    },
    // The rail's footer reads the protocol pair as it renders, so a render
    // that reaches this stub asks for it rather than sends.
    serverProtocol: () => PROTOCOL_VERSION,
  } as unknown as Connection;
}

describe("a rail row's close chip", () => {
  const THREAD: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'w1' };
  const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

  /** The fixture's home with the thread mounted under its orchestrator. */
  const withWorker: HomeWire = {
    ...homeWire,
    agents: [row('orchestrator', 'Running'), row('w1', 'Running')],
  };

  /** The chip in the row drawn by `selector`. */
  function chip(selector: string): HTMLButtonElement {
    const button = document.querySelector<HTMLButtonElement>(`${selector} .x`);
    if (button === null) throw new Error(`the ${selector} row drew no close chip`);
    return button;
  }

  /**
   * The two commands, and why they are not interchangeable: the orchestrator's
   * command on a thread's slot only releases the session, so the row would
   * keep reading Running with nothing behind it.
   */
  it('closes a thread through close_thread and lands the reader on its orchestrator', () => {
    history.replaceState(null, '', '/session/TestOrg/proj/w1');
    const commands: unknown[] = [];
    app = mount(Rail, {
      target: document.body,
      props: {
        home: withWorker,
        current: THREAD,
        now: NOW,
        connection: recording(commands),
        onclose: () => undefined,
      },
    });

    // Read before the click: the close lands this row asleep at once, so its
    // chip folds away with the row (#1712).
    const workerChip = chip('.wk');
    expect(
      workerChip.getAttribute('aria-label'),
      "the thread's chip names its project rather than the thread",
    ).toBe('close w1');
    workerChip.click();
    flushSync();

    expect(commands, 'a thread row must close through close_thread').toEqual([
      { close_thread: { project_key: '<fixture>-proj', label: 'w1' } },
    ]);
    expect(location.pathname, 'the reader was left on the seat that closed').toBe(
      '/session/TestOrg/proj/orchestrator',
    );
    // The row folds away ON the click, with no home read behind it: the mark
    // is reactive, which is what carries the whole close for a row the reader
    // was not standing on (#1712).
    expect(
      document.body.textContent,
      'the closed row did not fold away without a home read',
    ).toContain('1 asleep');
  });

  it("closes a project's row through close_session, on the orchestrator's own slot", () => {
    history.replaceState(null, '', '/session/TestOrg/proj/orchestrator');
    const commands: unknown[] = [];
    app = mount(Rail, {
      target: document.body,
      props: {
        home: homeWire,
        current: ORCHESTRATOR,
        now: NOW,
        connection: recording(commands),
        onclose: () => undefined,
      },
    });

    chip('.pr').click();
    flushSync();

    expect(commands).toEqual([{ close_session: { session_key: ORCHESTRATOR } }]);
  });

  /**
   * A sleeping seat is information, not a way in: it has no session to close
   * and nothing behind it to open, so the row carries neither a chip nor a
   * link. The view this client replaced drew these rows as labels for the
   * same reason - its launchpad listed them with no hit target at all.
   */
  it('draws a sleeping seat as information: no chip, no link', () => {
    const home: HomeWire = {
      ...homeWire,
      agents: [row('orchestrator', 'Running'), row('slept', 'Sleeping')],
    };
    app = mount(Rail, {
      target: document.body,
      props: {
        home,
        current: ORCHESTRATOR,
        now: NOW,
        connection: recording([]),
        onclose: () => undefined,
      },
    });

    expect(document.querySelector('details .x'), 'a sleeping row drew a close chip').toBeNull();
    expect(
      document.querySelector('details .wk a'),
      'a sleeping row was drawn as a way in',
    ).toBeNull();
    expect(document.body.textContent, 'the row stopped naming the seat').toContain('slept');
  });
});
