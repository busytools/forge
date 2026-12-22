// @vitest-environment jsdom
/**
 * Overlays push their own history entry over the current one, so they must
 * drop the file prompt's keys rather than carrying them forward. The rail
 * and the takeover surface have their own suites; this pins the picker, the
 * Board drawer, the Files sheet and the raised terminal.
 */

import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const fileListeners = vi.hoisted(() => ({ set: new Set<(read: unknown) => void>() }));

vi.mock('../session/live', () => ({
  watchSession: () => ({
    subscribe: (fn: (read: unknown) => void) => {
      fileListeners.set.add(fn);
      return () => {
        fileListeners.set.delete(fn);
      };
    },
  }),
}));

/** A microphone that opens without an audio stack; the page's sheet door is
 *  the subject here, not capture. */
const mic = vi.hoisted(() => ({
  open: (): Promise<unknown> =>
    Promise.resolve({
      onFrame: null as ((bytes: Uint8Array) => void) | null,
      resolved: undefined,
      flush: () => null,
      flushWorklet: () => undefined,
      stop: () => undefined,
    }),
}));

vi.mock('../composer/mic', () => ({
  Microphone: { open: mic.open },
  inputs: vi.fn((): Promise<unknown[]> => Promise.resolve([])),
  inputLine: (): string => 'the inputs could not be listed \u{b7} try again',
  micSilence: (): Promise<null> => Promise.resolve(null),
  silenceCause: (): null => null,
}));

/** The terminal's link, held so the mount draws without a socket. */
const link = vi.hoisted(() => ({
  attachable: true,
  show: () => Promise.resolve(1),
  hide: () => Promise.resolve(),
  input: () => {},
  resize: () => {},
  pause: () => {},
  control: () => {},
  onFrame: () => () => {},
  onView: () => () => {},
  onControl: () => () => {},
  onState: () => () => {},
}));

vi.mock('../terminal/link', () => ({
  clearTerminalLink: vi.fn(),
  installTerminal: vi.fn(),
  terminalLink: () => link,
}));

import Board from '../board/Board.svelte';
import Picker from '../components/Picker.svelte';
import { boardWire, homeWire } from '../dev/fixture.data';
import Files from '../files/Files.svelte';
import Terminal from '../terminal/Terminal.svelte';
import { handOff, surface } from '../terminal/surface.svelte';
import { terminalRecord } from '../terminal/record.svelte';
import type { Connection } from '../socket';
import type { BoardWire } from '../wire/board';
import type { BoardRow, HomeWire, Marks, Task, TaskStatus } from '../wire/home';
import type { SessionSlot } from '../wire/types';

const SEAT: SessionSlot = { org: 'Busytools', project: 'forge', label: 'orchestrator' };

let app: Record<string, unknown> | null = null;

function marks(): Marks {
  return {
    ready: false,
    in_review: false,
    overdue: false,
    stale: false,
    to_close: false,
  };
}

function task(id: string, subject: string, status: TaskStatus): Task {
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
  };
}

function row(entry: Task): BoardRow {
  return {
    task: entry,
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

function mountBoard(): void {
  const wires = wireWith([row(task('h1', 'the row to open', 'in_progress'))]);
  app = mount(Board, {
    target: document.body,
    props: {
      wire: wires.home,
      board: { wire: wires.board, refused: null },
      org: 'TestOrg',
      project: 'proj',
      initialMode: 'board' as const,
      onact: () => {},
    },
  });
  flushSync();
}

function fakeConnection(): Connection {
  return {
    settings: () => null,
    dispatch: () => null,
    status: () => 'open',
    onStatus: () => () => {},
    onMessage: () => () => {},
    frame: () => true,
  } as unknown as Connection;
}

function filesRecord(): unknown {
  return {
    state: { scan_cwd: '/Users/me/proj' },
    file_index: {
      entries: {
        'src/main.rs': { rel_path: 'src/main.rs', depth: 1 },
      },
    },
    tree_reviews: {
      threads: { outcome: 'read', value: [] },
      reviews: { outcome: 'read', value: [] },
    },
  };
}

function mountFiles(): void {
  app = mount(Files, {
    target: document.body,
    props: { connection: fakeConnection(), slot: SEAT, dictation: false },
  });
  flushSync();
  for (const fn of [...fileListeners.set]) fn({ wire: filesRecord(), refused: null });
  flushSync();
}

function mountTerminal(): void {
  surface.phase = 'live';
  surface.seat = SEAT;
  surface.id = 1;
  surface.viewer = null;
  surface.controller = null;
  surface.control_pending = null;
  surface.control_reason = null;
  terminalRecord.seat = SEAT;
  terminalRecord.terminal = {
    id: 1,
    shell: '/bin/zsh',
    cwd: '/tmp',
    alive: true,
    state: { running: false },
    held: false,
  };
  const target = document.createElement('div');
  document.body.appendChild(target);
  app = mount(Terminal, {
    target,
    props: { connection: fakeConnection(), seat: SEAT },
  });
  flushSync();
}

function mountPicker(): void {
  app = mount(Picker, {
    target: document.body,
    props: {
      label: 'to',
      options: [{ value: 'a', label: 'seat a' }],
      value: 'a',
      onchange: () => {},
    },
  });
  flushSync();
}

/** Every overlay's pushed entry drops the prompt keys and keeps what was
 *  beneath it beside its own marker. */
function expectStripped(marker: string): void {
  const state = history.state as Record<string, unknown>;
  expect(state['base'], 'the overlay lost the entry state beneath it').toBe(true);
  expect(state[marker], 'the overlay did not push its own entry').toBe(true);
  expect(state, 'the overlay carried forgeFilePrompt forward').not.toHaveProperty(
    'forgeFilePrompt',
  );
  expect(state, 'the overlay carried forgeFilePromptToken forward').not.toHaveProperty(
    'forgeFilePromptToken',
  );
}

beforeEach(() => {
  history.replaceState({ base: true, forgeFilePrompt: true, forgeFilePromptToken: 4 }, '', '/');
  vi.stubGlobal('matchMedia', () => ({
    matches: false,
    media: '',
    onchange: null,
    addListener: () => {},
    removeListener: () => {},
    addEventListener: () => {},
    removeEventListener: () => {},
    dispatchEvent: () => false,
  }));
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe(): void {}
      disconnect(): void {}
    },
  );
});

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
  fileListeners.set.clear();
  surface.phase = 'closed';
  surface.seat = null;
  surface.id = null;
  surface.viewer = null;
  surface.controller = null;
  surface.control_pending = null;
  surface.control_reason = null;
  terminalRecord.seat = null;
  terminalRecord.terminal = null;
  handOff.current = null;
  vi.unstubAllGlobals();
  history.replaceState(null, '', '/');
});

describe('an overlay entry over a file prompt entry', () => {
  it('strips the file prompt keys while keeping the base state', () => {
    mountPicker();
    const trigger = document.querySelector<HTMLButtonElement>('.pick');
    if (trigger === null) throw new Error('the picker drew no trigger');

    trigger.click();
    flushSync();

    const state = history.state as Record<string, unknown>;
    expect(state['base'], 'the overlay lost the entry state beneath it').toBe(true);
    expect(
      Object.keys(state).some((key) => key.startsWith('forgePicker')),
      'the overlay did not push its own entry',
    ).toBe(true);
    expect(state, 'the overlay carried forgeFilePrompt forward').not.toHaveProperty(
      'forgeFilePrompt',
    );
    expect(state, 'the overlay carried forgeFilePromptToken forward').not.toHaveProperty(
      'forgeFilePromptToken',
    );
  });

  it('strips the file prompt keys from the Board drawer entry', () => {
    mountBoard();
    const card = document.querySelector('.b-card[data-id="h1"]');
    if (card === null) throw new Error('the board drew no card to open');

    card.dispatchEvent(
      new MouseEvent('pointerdown', { bubbles: true, clientX: 10, clientY: 10, button: 0 }),
    );
    window.dispatchEvent(new MouseEvent('pointerup', { clientX: 10, clientY: 10 }));
    flushSync();

    expect(document.querySelector('.dr'), 'the press did not open the drawer').not.toBeNull();
    expectStripped('forgeBoardDrawer');
  });

  it('strips the file prompt keys from the Files sheet entry', () => {
    mountFiles();
    const door = document.querySelector<HTMLButtonElement>('.files-sheetbtn');
    if (door === null) throw new Error('the files page drew no sheet door');

    door.click();
    flushSync();

    expectStripped('forgeFilesSheet');
  });

  it('strips the file prompt keys from the terminal entry', async () => {
    mountTerminal();
    expect(document.querySelector('.tn .hf-bar'), 'the terminal did not draw').not.toBeNull();

    expectStripped('forgeTerminal');

    // Unmounting pops the entry it pushed; wait for the traversal so the
    // next case starts from the entry it replaced.
    if (app === null) throw new Error('the terminal did not mount');
    await unmount(app);
    app = null;
    await vi.waitFor(() => expect(history.state).not.toHaveProperty('forgeTerminal'));
  });
});
