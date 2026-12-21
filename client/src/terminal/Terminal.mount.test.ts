// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

/**
 * The link the surface's store reaches, held here so the mount draws without
 * a socket: nothing in this file is about the wire.
 */
const link = vi.hoisted(() => ({
  attachable: true,
  show: vi.fn(() => Promise.resolve(1)),
  hide: vi.fn(() => Promise.resolve()),
  input: vi.fn(),
  resize: vi.fn(),
  pause: vi.fn(),
  control: vi.fn(),
  onFrame: () => () => {},
  onView: () => () => {},
  onControl: () => () => {},
  onState: () => () => {},
}));

vi.mock('./link', () => ({
  clearTerminalLink: vi.fn(),
  installTerminal: vi.fn(),
  terminalLink: () => link,
}));

/** The seat's read, as the surface subscribes it for the deck's take. */
const watch = vi.hoisted(() => ({
  calls: [] as { connection: unknown; seat: unknown; answering: unknown }[],
  listeners: new Set<(read: unknown) => void>(),
}));

vi.mock('../session/live', () => ({
  watchSession: (connection: unknown, seat: unknown, answering: unknown) => {
    watch.calls.push({ connection, seat, answering });
    return {
      subscribe: (fn: (read: unknown) => void) => {
        watch.listeners.add(fn);
        return () => {
          watch.listeners.delete(fn);
        };
      },
    };
  },
}));

import Harness from '../composer/Harness.svelte';
import { record, SLOT, terminalHandOffAsk, wire, type Wire } from '../composer/testing';
import type { Connection } from '../socket';
import type { SessionSlot } from '../wire/types';
import Terminal from './Terminal.svelte';
import { handOff, surface } from './surface.svelte';
import { terminalRecord } from './record.svelte';

const seat: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
const ASK_ID = '0192e1c0-0000-7000-8000-0000000000ee';
const REASON = 'sudo needs the account password before the reinstall can run.';

let shown: ReturnType<typeof mount> | null = null;
let composer: ReturnType<typeof mount> | null = null;

/**
 * The button a reader finds by its name, which is how the deck's doors are
 * chosen: the client carries no testing-library, so the query is the DOM's own
 * buttons read by their text rather than a class of the day. Scoped to the
 * raised terminal so the composer's dock card beside it is not mistaken for
 * the deck.
 */
function buttonNamed(name: string): HTMLButtonElement | null {
  const root = document.querySelector('.tn') ?? document.body;
  const found = [...root.querySelectorAll('button')].find(
    (each) => (each.textContent ?? '').trim() === name,
  );
  return found instanceof HTMLButtonElement ? found : null;
}

/** The fake wire's connection carries the greeting settings the surface
 *  reads; the terminal link itself is mocked above. */
function standaloneConnection(): Connection {
  return wire().connection as unknown as Connection;
}

/** Mount the raised surface with the store already live. */
function open(
  parked = false,
  at: SessionSlot = seat,
  connection: Connection = standaloneConnection(),
): void {
  surface.phase = 'live';
  surface.seat = at;
  surface.id = 1;
  surface.viewer = null;
  surface.controller = null;
  surface.control_pending = null;
  surface.control_reason = null;
  // **A park names an existing terminal**, so the record carries a live one:
  // a null here would draw "the terminal closed" over a live surface, which
  // production cannot produce.
  terminalRecord.seat = at;
  terminalRecord.terminal = {
    id: 1,
    shell: '/bin/zsh',
    cwd: '/tmp',
    alive: true,
    state: { running: false },
    held: parked,
  };
  const target = document.createElement('div');
  document.body.appendChild(target);
  shown = mount(Terminal, {
    target,
    props: { connection, seat: at },
  });
  flushSync();
}

/**
 * Mount the composer drawing a terminal hand-off and the raised terminal
 * beside it: the deck's answers go through the real responder and the
 * commands land on the wire.
 */
function openParked(): Wire {
  const shared = wire();
  composer = mount(Harness, {
    target: document.body,
    props: {
      wire: shared,
      initial: { record: record({ pending_asks: [terminalHandOffAsk()] }), slot: SLOT },
      dictation: false,
    },
  });
  flushSync();
  open(true, SLOT, shared.connection as unknown as Connection);
  return shared;
}

/** Type into the deck's note field, as the reader's keystrokes do. */
function type(text: string): HTMLTextAreaElement {
  const field = document.querySelector<HTMLTextAreaElement>('.tn .hf-ask textarea');
  if (!(field instanceof HTMLTextAreaElement)) throw new Error('the deck drew no note field');
  field.value = text;
  field.dispatchEvent(new Event('input', { bubbles: true }));
  flushSync();
  return field;
}

beforeEach(() => {
  // xterm's DPR service registers through the legacy listener pair, so a
  // matchMedia stub needs both spellings.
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
  link.show.mockClear();
  link.hide.mockClear();
  watch.calls.length = 0;
  watch.listeners.clear();
});

afterEach(() => {
  // **The store outlives a mount**, so the case's own surface is put back
  // before the next one mounts it.
  if (shown !== null) void unmount(shown);
  shown = null;
  if (composer !== null) void unmount(composer);
  composer = null;
  surface.phase = 'closed';
  surface.seat = null;
  surface.id = null;
  surface.viewer = null;
  surface.controller = null;
  surface.control_reason = null;
  terminalRecord.seat = null;
  terminalRecord.terminal = null;
  handOff.current = null;
  document.body.innerHTML = '';
  vi.unstubAllGlobals();
});

describe('the raised terminal bar and deck', () => {
  /** **A parked hand-off does not close the take-control door.** The ask
   *  raises the surface as a viewer rather than handing out the keyboard, so
   *  this press is how the person types; the book's bar row says the door is
   *  drawn whenever the surface is live, a parked hand-off included. */
  it('draws take control while a terminal hand-off is parked', () => {
    handOff.current = {
      id: 'h1',
      reason: REASON,
      terminal: 1,
      line: null,
      sending: false,
      respond: () => {},
    };
    open(true);

    expect(buttonNamed('take control'), 'the bar drew no take-control door').not.toBeNull();
    // The parked ask is on the deck at the same time, so the door is drawn
    // beside a real hand-off rather than on a bar with no ask at all.
    expect(buttonNamed('Done'), 'the ask has no answer door').not.toBeNull();
    expect(
      document.querySelector('.tn .hf-ask .hf-reason')?.textContent,
      'the ask is not the one drawn',
    ).toContain(REASON);
  });

  /** **The door is the surface's, not the ask's.** A live surface with
   *  nothing parked draws it too, and it reads release control while this
   *  client holds the role. */
  it('draws the door with no hand-off parked, as take and as release', () => {
    open();

    expect(buttonNamed('take control'), 'the door is missing with no ask').not.toBeNull();
    expect(document.querySelector('.tn .hf-ask'), 'no ask draws no deck').toBeNull();
    expect(
      document.querySelector('.tn .hf-title')?.textContent,
      'the title names the terminal, the shell and its cwd',
    ).toBe('terminal 1 · zsh · /tmp');
    surface.viewer = 5;
    surface.controller = 5;
    flushSync();

    expect(buttonNamed('release control'), 'the holder does not read release').not.toBeNull();
  });

  it('draws the shared bar and subscribes to the seat as an observer', () => {
    handOff.current = {
      id: 'h1',
      reason: REASON,
      terminal: 1,
      line: null,
      sending: false,
      respond: () => {},
    };
    const connection = standaloneConnection();
    open(true, seat, connection);

    const bar = document.querySelector('.tn .hf-bar');
    expect(bar, 'the shared handoff bar is drawn').not.toBeNull();
    expect(buttonNamed('back to chat'), 'with back to chat').not.toBeNull();
    expect(bar?.querySelector('.hf-title')?.textContent, 'the title names the ask').toBe(
      'terminal hand-off · terminal 1',
    );
    expect(bar?.querySelector('.hf-sub')?.textContent, 'the shell and cwd sit beneath').toBe(
      'zsh · /tmp',
    );
    expect(bar?.querySelector('.hf-state')?.textContent?.trim(), 'the state is in words').toBe(
      'waiting for you',
    );
    expect(
      bar?.querySelector('.hf-state')?.classList.contains('warn'),
      'and in the parked ask tone',
    ).toBe(true);
    expect(
      watch.calls.some(
        (call) => call.connection === connection && call.seat === seat && call.answering === false,
      ),
      'the deck reads the seat as an observer',
    ).toBe(true);
  });

  it('answers Done through the responder and closes the surface', async () => {
    const shared = openParked();
    const done = buttonNamed('Done');
    expect(done, 'the deck offers Done').not.toBeNull();
    done?.click();

    await vi.waitFor(() => expect(shared.sent).toHaveLength(1));
    expect(shared.sent[0]?.command).toEqual({
      respond_terminal_hand_off: {
        key: SLOT,
        id: ASK_ID,
        answer: { ending: { type: 'done' }, source: 'takeover' },
      },
    });
    await vi.waitFor(() =>
      expect(link.hide, 'the surface comes down with the answer').toHaveBeenCalled(),
    );
    expect(surface.phase, 'and the store closes').toBe('closed');
  });

  it('sends the note as a prompt before the feedback ending and closes the surface', async () => {
    const shared = openParked();
    type('  the sudo prompt is waiting  ');
    const feedback = buttonNamed('send feedback');
    expect(feedback, 'the words bring the feedback door').not.toBeNull();
    feedback?.click();

    await vi.waitFor(() => expect(shared.sent).toHaveLength(2));
    const [prompt, answer] = shared.sent;
    expect(prompt?.command['prompt_under']).toMatchObject({
      key: SLOT,
      text: 'the sudo prompt is waiting',
      attachments: [],
      source: 'you',
    });
    expect(answer?.command).toEqual({
      respond_terminal_hand_off: {
        key: SLOT,
        id: ASK_ID,
        answer: { ending: { type: 'feedback' }, source: 'feedback' },
      },
    });
    await vi.waitFor(() =>
      expect(link.hide, 'the surface comes down with the answer').toHaveBeenCalled(),
    );
  });

  it('draws the refusal line and keeps the surface and its words when the dispatch fails', async () => {
    const shared = openParked();
    const field = type('the sudo prompt is waiting');
    shared.down = true;
    buttonNamed('send feedback')?.click();

    await vi.waitFor(() =>
      expect(document.querySelector('.tn .hf-ask .hf-line')?.textContent).toContain(
        'Not sent - the connection is down.',
      ),
    );
    flushSync();

    expect(
      document.querySelector('.tn .hf-ask .hf-line')?.classList.contains('bad'),
      'the refusal carries its tone',
    ).toBe(true);
    expect(shared.sent, 'nothing reached the wire').toEqual([]);
    expect(link.hide, 'the surface stays up').not.toHaveBeenCalled();
    expect(surface.phase, 'and stays live').toBe('live');
    expect(document.querySelector('.tn .hf-ask'), 'the deck stays').not.toBeNull();
    expect(buttonNamed('Done'), 'the answers stay').not.toBeNull();
    expect(
      document.querySelector<HTMLTextAreaElement>('.tn .hf-ask textarea')?.value,
      'the words stay where they were typed',
    ).toBe('the sudo prompt is waiting');
    expect(field.value, 'the field is the same one').toBe('the sudo prompt is waiting');
  });
});
