// @vitest-environment jsdom
import { flushSync, mount, tick, unmount } from 'svelte';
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

import Harness from '../composer/Harness.svelte';
import { encodeFrame } from '../composer/capture.svelte';
import { OPEN_DRAWN_MS } from '../composer/dictate.svelte';
import { record, SLOT, terminalHandOffAsk, wire, type Wire } from '../composer/testing';
import type { MicSource } from '../composer/take';
import { setPlatform } from '../platform';
import { fakePlatform } from '../platform/testing';
import { subjectKey, type Subject } from '../protocol';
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
 * The fake wire connection with the seat-read methods `watchSession` drives:
 * the deck subscribes through the real session layer over the fake wire
 * rather than a mock of the module.
 */
function watched(connection: Connection): Connection {
  const base = connection;
  const held = new Set<string>();
  const adapters = {
    holds: (what: Subject): boolean => held.has(subjectKey(what)),
    subscribe: (what: Subject, options?: Parameters<Connection['subscribe']>[1]) => {
      held.add(subjectKey(what));
      return base.subscribe(what, options);
    },
    unsubscribe: (what: Subject): void => {
      held.delete(subjectKey(what));
      base.unsubscribe(what);
    },
    release: (what: Subject): void => {
      held.delete(subjectKey(what));
    },
    relist: (what: Subject): void => {
      held.add(subjectKey(what));
    },
    declare: (): void => {},
    seatRange: (): boolean => false,
    dispatch: (
      command: Parameters<Connection['dispatch']>[0],
      at?: Parameters<Connection['dispatch']>[1],
    ) => base.dispatch(command, at),
    onMessage: (fn: Parameters<Connection['onMessage']>[0]) => base.onMessage(fn),
    onStatus: (fn: Parameters<Connection['onStatus']>[0]) => base.onStatus(fn),
    status: () => base.status(),
    store: (what: Subject) => base.store(what),
    refresh: (what: Subject, options?: Parameters<Connection['refresh']>[1]) =>
      base.refresh(what, options),
    frame: (bytes: Uint8Array) => base.frame(bytes),
    settings: () => base.settings(),
  };
  // The fake wire is a partial Connection the composer reads; this adds the
  // seat-read methods `watchSession` drives and hands the whole to the page.
  return adapters as unknown as Connection;
}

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
  dictation = false,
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
    props: { connection: watched(connection), seat: at, dictation },
  });
  flushSync();
}

/**
 * Mount the composer drawing a terminal hand-off and the raised terminal
 * beside it: the deck's answers go through the real responder and the
 * commands land on the wire.
 */
function openParked(dictation = false): Wire {
  const shared = wire();
  composer = mount(Harness, {
    target: document.body,
    props: {
      wire: shared,
      initial: { record: record({ pending_asks: [terminalHandOffAsk()] }), slot: SLOT },
      dictation,
    },
  });
  flushSync();
  open(true, SLOT, shared.connection as unknown as Connection, dictation);
  return shared;
}

/** Push the seat's whole record, as the server's snapshot would carry it. */
function pushSeat(shared: Wire, composerState: Record<string, unknown> = {}): void {
  shared.say({
    kind: 'snapshot',
    subject: { session: SLOT },
    push: 'session',
    data: {
      slot: SLOT,
      header: { session_id: 'occ-1', seq: 1 },
      state: { queue: [] },
      composer: {
        take: null,
        notice: null,
        machine: null,
        bind: 'right_cmd',
        mode: 'auto',
        ...composerState,
      },
      pending_asks: [terminalHandOffAsk()],
    },
  });
  flushSync();
}

/** Let the seat's own paint land, which the session store schedules on a frame. */
async function nextFrame(): Promise<void> {
  await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
  flushSync();
}

/** Wait for the deck's take card to replace its note field. */
async function opened(): Promise<void> {
  await vi.waitFor(() =>
    expect(
      document.querySelector('.tn .hf-ask .tc'),
      'the take card replaced the note field',
    ).not.toBeNull(),
  );
  flushSync();
}

/** A microphone a test holds: the take sets its frame handler, and the test
 *  emits the frames it reads. */
function testMic(): { source: MicSource; emit: (bytes: Uint8Array) => void } {
  let onFrame: ((bytes: Uint8Array) => void) | null = null;
  const source: MicSource = {
    get onFrame() {
      return onFrame;
    },
    set onFrame(fn) {
      onFrame = fn;
    },
    flush: () => null,
    flushWorklet: () => {},
    stop: () => {},
  };
  return {
    source,
    emit: (bytes) => {
      onFrame?.(bytes);
    },
  };
}

/** The core's take start on the seat, as the `dictate_started` frame carries it. */
function takeStarted(shared: Wire, generation = 1): void {
  shared.say({
    kind: 'update',
    update: { dictate_started: { key: SLOT, floor_db: -50, generation } },
  });
}

/** A coarse pointer, which is what draws the touch key bar. */
function coarsePointer(): void {
  vi.stubGlobal('matchMedia', (query: string) => ({
    matches: query.includes('coarse'),
    media: query,
    onchange: null,
    addListener: () => {},
    removeListener: () => {},
    addEventListener: () => {},
    removeEventListener: () => {},
    dispatchEvent: () => false,
  }));
}

/** The byte values an input call's second argument carries, or null when it is not a view. */
function sentInputBytes(call: unknown[]): number[] | null {
  const bytes: unknown = call[1];
  if (!ArrayBuffer.isView(bytes)) return null;
  return [...new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength)];
}

/** Whether the terminal link received the bare Escape byte. */
function sentEscape(): boolean {
  return link.input.mock.calls.some((call: unknown[]) => {
    const bytes = sentInputBytes(call);
    return bytes !== null && bytes.length === 1 && bytes[0] === 0x1b;
  });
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
  vi.useRealTimers();
  setPlatform(null);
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

  it('draws the shared bar around the parked ask', () => {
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
  });

  it('tones the bar state for failed, controlling and idle surfaces', () => {
    open();
    const state = (): Element | null => document.querySelector('.tn .hf-state');

    expect(state()?.textContent?.trim(), 'idle reads view only').toBe('view only');
    expect(state()?.classList.contains('muted'), 'idle is muted').toBe(true);

    surface.viewer = 5;
    surface.controller = 5;
    flushSync();
    expect(state()?.textContent?.trim(), 'control reads in words').toBe('you have control');
    expect(state()?.classList.contains('accent'), 'control is accented').toBe(true);

    surface.phase = 'failed';
    surface.reason = 'the shell is gone';
    flushSync();
    expect(state()?.textContent?.trim(), 'a failed surface names why').toBe('the shell is gone');
    expect(state()?.classList.contains('bad'), 'failure is bad').toBe(true);
  });

  /**
   * **The deck's take state is the seat's record.** A take the record shows
   * makes the deck's mic the stop for it, which is the observable proof the
   * surface reads the seat through the real session layer.
   */
  it('reads the seat over the connection, driving the deck from its record', async () => {
    const shared = openParked(true);
    pushSeat(shared);
    takeStarted(shared);
    await nextFrame();

    const mic = document.querySelector<HTMLElement>('.tn .mic');
    expect(mic, 'the deck drew its mic').not.toBeNull();
    expect(mic?.getAttribute('aria-label'), 'the seat take reads as running').toBe(
      'stop dictating',
    );
    mic?.click();
    flushSync();

    expect(shared.sent, 'the press stops the take the seat shows').toEqual([
      { command: { dictate_stop: { key: SLOT, submit: true } } },
    ]);
  });

  /**
   * **The deck's mic runs a take the seat reports.** The card follows the
   * phases, the words land in the notes field, and the action row stays out
   * of the way while the take runs and while an answer crosses.
   */
  it('runs a take from the deck mic through its phases and lands the words in the notes', async () => {
    const mic = testMic();
    setPlatform(fakePlatform({ openMic: () => Promise.resolve(mic.source) }));
    const shared = openParked(true);
    pushSeat(shared);

    const deckMic = document.querySelector<HTMLElement>('.tn .mic');
    expect(deckMic, 'the deck drew its mic').not.toBeNull();
    deckMic?.click();
    await opened();

    expect(buttonNamed('Done'), 'the action row is hidden while the take runs').toBeNull();
    expect(document.querySelector('.tn .hf-ask .tc .sr')?.textContent, 'the take opens ready').toBe(
      'the microphone is ready',
    );

    takeStarted(shared, 1);
    await nextFrame();
    mic.emit(encodeFrame([0.5]));
    flushSync();
    expect(
      document.querySelector('.tn .hf-ask .tc .sr')?.textContent,
      'a frame marks it recording',
    ).toBe('dictating');

    shared.say({
      kind: 'update',
      update: { dictate_transcribing: { key: SLOT, generation: 1 } },
    });
    await nextFrame();
    expect(
      document.querySelector('.tn .hf-ask .tc .sr')?.textContent,
      'the seat read moves it to transcribing',
    ).toBe('transcribing the take');
    expect(buttonNamed('Done'), 'the action row stays hidden while transcribing').toBeNull();

    shared.say({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SLOT,
          generation: 1,
          outcome: { landed: { text: 'the sudo prompt is waiting', truncated: false } },
          surface: 'terminal',
        },
      },
    });
    await nextFrame();

    const field = document.querySelector<HTMLTextAreaElement>('.tn .hf-ask textarea');
    expect(field, 'the deck field returns after the take').not.toBeNull();
    expect(field?.value, 'the landed words fill the notes').toBe('the sudo prompt is waiting');
    expect(buttonNamed('Done'), 'the action row returns').not.toBeNull();

    const original = shared.connection.dispatch;
    let holdEnding = true;
    let releaseEnding = (): void => {};
    let endingReached: () => void = () => {};
    const endingHeld = new Promise<void>((resolve) => {
      endingReached = resolve;
    });
    shared.connection.dispatch = (command, at) => {
      const kind = typeof command === 'object' && command !== null ? Object.keys(command)[0] : null;
      if (holdEnding && kind === 'respond_terminal_hand_off') {
        holdEnding = false;
        return new Promise((resolve) => {
          endingReached();
          releaseEnding = () => {
            void original(command, at).then(resolve);
          };
        });
      }
      return original(command, at);
    };
    field?.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
    );
    flushSync();
    expect(buttonNamed('Done'), 'the action row is hidden while the answer crosses').toBeNull();
    await endingHeld;
    releaseEnding();
    await vi.waitFor(() =>
      expect(
        shared.sent.map((entry) => Object.keys(entry.command)[0]),
        'Enter sends the note and the feedback ending',
      ).toEqual(['dictate_stream', 'prompt_under', 'respond_terminal_hand_off']),
    );
    const prompt = shared.sent.find((entry) => 'prompt_under' in entry.command);
    const ending = shared.sent.find((entry) => 'respond_terminal_hand_off' in entry.command);
    expect(prompt?.command['prompt_under']).toMatchObject({
      key: SLOT,
      text: 'the sudo prompt is waiting',
    });
    expect(ending?.command).toEqual({
      respond_terminal_hand_off: {
        key: SLOT,
        id: ASK_ID,
        answer: { ending: { type: 'feedback' }, source: 'feedback' },
      },
    });
  });

  /**
   * **The press is drawn as working once the open outlasts the delay.** The
   * microphone's open is slow on a permission prompt, and the deck draws the
   * wait in its line with the answers held back while it runs.
   */
  it('draws the microphone-opening state and holds the answers while it opens', () => {
    setPlatform(
      fakePlatform({
        openMic: () => new Promise<never>(() => {}),
      }),
    );
    openParked(true);
    vi.useFakeTimers();
    const mic = document.querySelector<HTMLElement>('.tn .mic');
    expect(mic, 'the deck drew its mic').not.toBeNull();
    mic?.click();
    flushSync();

    expect(
      document.querySelector('.tn .hf-ask .hf-line'),
      'nothing flashes before the delay',
    ).toBeNull();
    expect(buttonNamed('Done'), 'a quick open keeps the answers').not.toBeNull();

    vi.advanceTimersByTime(OPEN_DRAWN_MS + 1);
    flushSync();

    expect(
      document.querySelector('.tn .hf-ask .hf-line')?.textContent,
      'the deck says the microphone is opening',
    ).toContain('opening the microphone...');
    expect(buttonNamed('Done'), 'and holds the answers back while it opens').toBeNull();
  });

  /**
   * **An open and its failure belong to the ask that pressed.** Ask A's slow
   * open outlives A: with B parked the deck must not draw A's opening wait,
   * hold B's answers back, or show A's refusal when A's capture fails.
   */
  it("keeps an ask's slow open and refusal out of the next ask deck", async () => {
    let rejectOpen: (why: unknown) => void = () => {};
    const pending = new Promise<MicSource>((_, reject) => {
      rejectOpen = reject;
    });
    setPlatform(fakePlatform({ openMic: () => pending }));
    const shared = openParked(true);
    handOff.current = {
      id: 'ask-a',
      reason: REASON,
      terminal: 1,
      line: null,
      sending: false,
      respond: () => {},
    };
    flushSync();
    vi.useFakeTimers();
    const mic = document.querySelector<HTMLElement>('.tn .mic');
    expect(mic, 'the deck drew its mic').not.toBeNull();
    mic?.click();
    flushSync();
    vi.advanceTimersByTime(OPEN_DRAWN_MS + 1);
    flushSync();
    expect(
      document.querySelector('.tn .hf-ask .hf-line')?.textContent,
      'precondition: ask A draws its slow open',
    ).toContain('opening the microphone...');
    expect(buttonNamed('Done'), 'precondition: ask A holds its answers').toBeNull();

    handOff.current = {
      id: 'ask-b',
      reason: REASON,
      terminal: 1,
      line: null,
      sending: false,
      respond: () => {},
    };
    flushSync();

    expect(
      document.querySelector('.tn .hf-ask .hf-line'),
      "ask B does not draw ask A's opening line",
    ).toBeNull();
    expect(
      buttonNamed('Done'),
      "and ask B can answer while ask A's open is still settling",
    ).not.toBeNull();

    rejectOpen(new DOMException('refused', 'NotAllowedError'));
    await pending.catch(() => {});
    flushSync();

    expect(
      document.querySelector('.tn .hf-ask .hf-line'),
      "ask A's failed capture does not leave its refusal in ask B's deck",
    ).toBeNull();
    expect(buttonNamed('Done'), 'ask B still offers its answers').not.toBeNull();
    expect(shared.sent, 'nothing was sent by the stale refusal').toEqual([]);
  });

  /**
   * **A new take clears the deck's old refusal.** An answer's refusal line
   * must not outrank the take's own opening or failure line.
   */
  it('clears an answer refusal when the deck take starts', async () => {
    handOff.current = {
      id: 'h1',
      reason: REASON,
      terminal: 1,
      line: { tone: 'bad', text: 'Not sent - the connection is down.' },
      sending: false,
      respond: () => {},
    };
    let rejectOpen: (why: unknown) => void = () => {};
    const pending = new Promise<MicSource>((_, reject) => {
      rejectOpen = reject;
    });
    setPlatform(fakePlatform({ openMic: () => pending }));
    open(true, seat, standaloneConnection(), true);
    vi.useFakeTimers();
    const mic = document.querySelector<HTMLElement>('.tn .mic');
    expect(mic, 'the deck drew its mic').not.toBeNull();
    expect(
      document.querySelector('.tn .hf-ask .hf-line')?.textContent,
      'precondition: the stale refusal is drawn',
    ).toContain('Not sent - the connection is down.');
    mic?.click();
    flushSync();
    vi.advanceTimersByTime(OPEN_DRAWN_MS + 1);
    flushSync();
    const opening = document.querySelector('.tn .hf-ask .hf-line')?.textContent;
    expect(opening, 'the take opening replaces the stale refusal').toContain(
      'opening the microphone...',
    );
    expect(opening, 'and the stale refusal is gone').not.toContain(
      'Not sent - the connection is down.',
    );

    rejectOpen(new DOMException('refused', 'NotAllowedError'));
    await pending.catch(() => {});
    flushSync();
    expect(
      document.querySelector('.tn .hf-ask .hf-line')?.textContent,
      'and the take failure replaces it too',
    ).toContain('the microphone was refused');
  });

  /**
   * **The deck's note field is named, not only placeheld.** A screen reader
   * reads the placeholder as a hint, not the field's name.
   */
  it('names the deck note field for a screen reader', () => {
    openParked();
    const field = document.querySelector<HTMLTextAreaElement>('.tn .hf-ask textarea');
    expect(field, 'the deck drew no note field').not.toBeNull();
    expect(
      field?.getAttribute('aria-label'),
      'the note field carries a persistent accessible name',
    ).toBe('an optional note for the agent');
  });

  /**
   * **An open in flight holds Enter as well as the buttons.** The deck hides
   * the answers row while the microphone opens; Enter in the note field must
   * not send the feedback ending the hidden row cannot offer.
   */
  it('sends nothing on Enter while the microphone is opening', () => {
    setPlatform(
      fakePlatform({
        openMic: () => new Promise<never>(() => {}),
      }),
    );
    const shared = openParked(true);
    const field = type('the sudo prompt is waiting');
    vi.useFakeTimers();
    const mic = document.querySelector<HTMLElement>('.tn .mic');
    expect(mic, 'the deck drew its mic').not.toBeNull();
    mic?.click();
    flushSync();
    vi.advanceTimersByTime(OPEN_DRAWN_MS + 1);
    flushSync();
    expect(
      buttonNamed('Done'),
      'precondition: the answers are held back while it opens',
    ).toBeNull();

    field.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
    );
    flushSync();
    expect(shared.sent, 'the hidden answers send nothing on Enter').toEqual([]);
  });

  /**
   * **A new ask starts with a clean deck.** The failed take line and an open
   * dictation panel belong to the ask they were made on, not the next one.
   */
  it('clears the failed take line and open dictation panel between asks', async () => {
    setPlatform(
      fakePlatform({
        openMic: () => Promise.reject(new DOMException('refused', 'NotAllowedError')),
      }),
    );
    handOff.current = {
      id: 'ask-a',
      reason: REASON,
      terminal: 1,
      line: null,
      sending: false,
      respond: () => {},
    };
    open(true, seat, standaloneConnection(), true);

    const mic = document.querySelector<HTMLElement>('.tn .mic');
    expect(mic, 'the deck drew its mic').not.toBeNull();
    mic?.click();
    await vi.waitFor(() =>
      expect(
        document.querySelector('.tn .hf-ask .hf-line')?.textContent,
        'precondition: the failed take left its line',
      ).toContain('the microphone was refused'),
    );
    flushSync();
    vi.useFakeTimers();

    mic?.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0 }));
    vi.advanceTimersByTime(450);
    flushSync();
    expect(document.querySelector('.tn .pop'), 'precondition: the panel is open').not.toBeNull();

    handOff.current = {
      id: 'ask-b',
      reason: REASON,
      terminal: 1,
      line: null,
      sending: false,
      respond: () => {},
    };
    flushSync();

    expect(document.querySelector('.tn .hf-ask .hf-line'), 'the line cleared').toBeNull();
    expect(document.querySelector('.tn .pop'), 'the panel closed').toBeNull();
  });

  /**
   * **Escape closes the deck's dictation panel before the terminal sees it.**
   * One press closes the panel, returns focus to the note field and never
   * sends the escape byte to the PTY.
   */
  it('closes the deck dictation panel on Escape and returns focus to the note field', () => {
    openParked(true);
    surface.viewer = 5;
    surface.controller = 5;
    flushSync();
    link.input.mockClear();
    vi.useFakeTimers();
    const mic = document.querySelector<HTMLElement>('.tn .mic');
    expect(mic, 'the deck drew its mic').not.toBeNull();
    mic?.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0 }));
    vi.advanceTimersByTime(450);
    flushSync();
    expect(document.querySelector('.tn .pop'), 'precondition: the panel is open').not.toBeNull();

    const screen = document.querySelector<HTMLTextAreaElement>('.tn-screen textarea');
    expect(screen, 'xterm drew its helper textarea').not.toBeNull();
    screen?.focus();
    expect(document.activeElement, 'precondition: the xterm textarea holds focus').toBe(screen);
    // **xterm reads the legacy keyCode**, and jsdom does not derive it from
    // `key`, so the press carries the 27 a real Escape does.
    const escape = new KeyboardEvent('keydown', {
      key: 'Escape',
      keyCode: 27,
      bubbles: true,
      cancelable: true,
    });
    screen?.dispatchEvent(escape);
    flushSync();

    expect(escape.defaultPrevented, 'the panel listener claims the Escape press').toBe(true);
    expect(document.querySelector('.tn .pop'), 'the panel closed').toBeNull();
    const field = document.querySelector('.tn .hf-ask textarea');
    expect(field, 'the deck drew its note field').not.toBeNull();
    expect(document.activeElement, 'focus returns to the note field').toBe(field);
    expect(sentEscape(), 'the Escape byte did not reach the PTY').toBe(false);
  });

  /**
   * **The touch Esc key closes the panel too**, and stays enabled for a
   * viewer while the panel is open even though the viewer cannot type.
   */
  it('closes the deck dictation panel from the touch key bar Esc while open', () => {
    coarsePointer();
    openParked(true);
    link.input.mockClear();
    vi.useFakeTimers();
    const bar = document.querySelector<HTMLElement>('.tn .tn-keys[role="toolbar"]');
    expect(bar, 'the touch key bar drew its toolbar').not.toBeNull();
    expect(
      bar?.getAttribute('aria-disabled'),
      'precondition: the key bar reads disabled to a viewer',
    ).toBe('true');
    const mic = document.querySelector<HTMLElement>('.tn .mic');
    expect(mic, 'the deck drew its mic').not.toBeNull();
    mic?.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0 }));
    vi.advanceTimersByTime(450);
    flushSync();
    expect(document.querySelector('.tn .pop'), 'precondition: the panel is open').not.toBeNull();
    expect(
      bar?.getAttribute('aria-disabled'),
      'the key bar is not disabled while Esc can close the panel',
    ).toBe('false');

    const esc = buttonNamed('Esc');
    expect(esc, 'the touch key bar drew its Esc key').not.toBeNull();
    expect(esc?.disabled, 'the key is enabled while the panel is open').toBe(false);
    const ctrl = buttonNamed('Ctrl');
    expect(ctrl, 'the touch key bar drew its Ctrl key').not.toBeNull();
    expect(ctrl?.disabled, 'precondition: a viewer cannot type through the other keys').toBe(true);
    esc?.click();
    flushSync();

    expect(document.querySelector('.tn .pop'), 'the panel closed').toBeNull();
    expect(sentEscape(), 'the Esc press did not reach the PTY').toBe(false);
    expect(
      bar?.getAttribute('aria-disabled'),
      'the key bar reads disabled again once the panel closed',
    ).toBe('true');
  });

  /**
   * **Closing the panel during a take does not drop the keyboard to the
   * page.** The take card has replaced the note field, so there is no field
   * to return to; the take's cancel door or the deck root keeps focus.
   */
  it('keeps focus in the deck when Escape closes the dictation panel during a take', async () => {
    const mic = testMic();
    setPlatform(fakePlatform({ openMic: () => Promise.resolve(mic.source) }));
    openParked(true);
    const deckMic = document.querySelector<HTMLElement>('.tn .mic');
    expect(deckMic, 'the deck drew its mic').not.toBeNull();
    deckMic?.click();
    await opened();
    expect(
      document.querySelector('.tn .hf-ask .tc'),
      'precondition: the take card replaced the field',
    ).not.toBeNull();

    const takeMic = document.querySelector<HTMLElement>('.tn .mic');
    expect(takeMic, 'the mic is the stop while the take runs').not.toBeNull();
    takeMic?.focus();
    takeMic?.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(document.querySelector('.tn .pop'), 'precondition: the panel is open').not.toBeNull();

    const close = document.querySelector<HTMLButtonElement>(
      '.tn .pop [aria-label="close dictation settings"]',
    );
    expect(close, 'the panel drew its close control').not.toBeNull();
    close?.focus();
    expect(document.activeElement, 'precondition: a panel control holds focus').toBe(close);
    close?.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
    );
    flushSync();
    await tick();

    expect(document.querySelector('.tn .pop'), 'the panel closed').toBeNull();
    const active = document.activeElement;
    expect(active, 'focus does not fall to the body').not.toBe(document.body);
    const deck = document.querySelector<HTMLElement>('.tn .hf-ask');
    const cancel = document.querySelector<HTMLButtonElement>(
      '.tn .hf-ask [aria-label="abandon the take"]',
    );
    expect(cancel, 'the take card drew its cancel door').not.toBeNull();
    expect(
      active === cancel || active === deck,
      'the take card keeps the keyboard in the deck',
    ).toBe(true);
  });

  /**
   * **A closed panel leaves Esc to the shell.** The same touch key sends the
   * escape byte to the PTY when there is no panel to close.
   */
  it('sends Escape to the PTY when the dictation panel is closed', () => {
    coarsePointer();
    openParked(true);
    surface.viewer = 5;
    surface.controller = 5;
    flushSync();
    link.input.mockClear();

    const esc = buttonNamed('Esc');
    expect(esc, 'the touch key bar drew its Esc key').not.toBeNull();
    expect(esc?.disabled, 'the key is enabled while this client may type').toBe(false);
    esc?.click();
    flushSync();

    expect(link.input.mock.calls.length, 'one press sends one write').toBe(1);
    const call: unknown[] = link.input.mock.calls[0] ?? [];
    expect(call[0], 'the Esc byte targets the terminal').toBe(1);
    expect(sentInputBytes(call), 'the Esc key sends the Escape byte').toEqual([0x1b]);
  });

  /**
   * **A closed panel leaves a hardware Escape to the shell too.** The key
   * arrives at xterm's own textarea and reaches the PTY through its onData
   * path, unclaimed by the panel listener.
   */
  it('sends Escape to the PTY from the xterm textarea when the panel is closed', () => {
    openParked(true);
    surface.viewer = 5;
    surface.controller = 5;
    flushSync();
    link.input.mockClear();

    const screen = document.querySelector<HTMLTextAreaElement>('.tn-screen textarea');
    expect(screen, 'xterm drew its helper textarea').not.toBeNull();
    screen?.focus();
    const escape = new KeyboardEvent('keydown', {
      key: 'Escape',
      keyCode: 27,
      bubbles: true,
      cancelable: true,
    });
    screen?.dispatchEvent(escape);
    flushSync();

    expect(link.input.mock.calls.length, 'one press sends one write').toBe(1);
    const call: unknown[] = link.input.mock.calls[0] ?? [];
    expect(call[0], 'the Escape byte targets the terminal').toBe(1);
    expect(sentInputBytes(call), 'the Escape byte crossed through xterm onData').toEqual([0x1b]);
  });

  /**
   * **A take the deck began goes with its ask.** The per-ask reset returns
   * the deck to a plain field; a capture left running would have no stop
   * control on the deck and stream until the server's cap.
   */
  it('cancels an unsubmitted deck take when the ask changes', async () => {
    const mic = testMic();
    setPlatform(fakePlatform({ openMic: () => Promise.resolve(mic.source) }));
    const shared = openParked(true);
    const deckMic = document.querySelector<HTMLElement>('.tn .mic');
    expect(deckMic, 'the deck drew its mic').not.toBeNull();
    deckMic?.click();
    await opened();
    expect(
      document.querySelector('.tn .hf-ask .tc'),
      'precondition: the take card replaced the field',
    ).not.toBeNull();

    handOff.current = {
      id: 'ask-b',
      reason: REASON,
      terminal: 1,
      line: null,
      sending: false,
      respond: () => {},
    };
    flushSync();

    expect(shared.sent, 'the unsubmitted deck take is abandoned').toContainEqual({
      command: { dictate_stop: { key: SLOT, submit: false } },
    });
    expect(
      document.querySelector('.tn .hf-ask .tc'),
      'the new ask draws its field, not the old take card',
    ).toBeNull();
  });

  /**
   * **The deck unmounting abandons its take too**, so an ask leaving the
   * record does not leave the microphone capturing behind a closed deck.
   */
  it('cancels an unsubmitted deck take when the ask leaves', async () => {
    const mic = testMic();
    setPlatform(fakePlatform({ openMic: () => Promise.resolve(mic.source) }));
    const shared = openParked(true);
    const deckMic = document.querySelector<HTMLElement>('.tn .mic');
    expect(deckMic, 'the deck drew its mic').not.toBeNull();
    deckMic?.click();
    await opened();
    expect(
      document.querySelector('.tn .hf-ask .tc'),
      'precondition: the take card replaced the field',
    ).not.toBeNull();

    handOff.current = null;
    flushSync();

    expect(shared.sent, 'the deck take is abandoned when the deck unmounts').toContainEqual({
      command: { dictate_stop: { key: SLOT, submit: false } },
    });
    expect(document.querySelector('.tn .hf-ask'), 'the deck unmounted').toBeNull();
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

  it('sends the note once when an answer is retried', async () => {
    const shared = openParked();
    const field = type('the sudo prompt is waiting');
    const original = shared.connection.dispatch;
    let refuseEnding = true;
    shared.connection.dispatch = (command, at) => {
      const kind = typeof command === 'object' && command !== null ? Object.keys(command)[0] : null;
      if (refuseEnding && kind === 'respond_terminal_hand_off') {
        refuseEnding = false;
        return Promise.reject(new Error('the connection is down'));
      }
      return original(command, at);
    };
    buttonNamed('send feedback')?.click();

    await vi.waitFor(() =>
      expect(handOff.current?.line?.text, 'the ending refusal is drawn').toBe(
        'Not sent - the connection is down.',
      ),
    );
    flushSync();
    expect(
      shared.sent.map((entry) => Object.keys(entry.command)[0]),
      'the prompt crossed before the ending failed',
    ).toEqual(['prompt_under']);
    expect(field.value, 'the words stay in the deck field').toBe('the sudo prompt is waiting');

    buttonNamed('send feedback')?.click();
    await vi.waitFor(() => expect(shared.sent).toHaveLength(2));
    expect(
      shared.sent.map((entry) => Object.keys(entry.command)[0]),
      'the retry sends only the ending',
    ).toEqual(['prompt_under', 'respond_terminal_hand_off']);
  });

  /**
   * **A closing answer row does not drop the keyboard to the page.** The
   * terminal's deck hides the answers while an answer crosses; focus that
   * was on the pressed door returns to the note field rather than to body.
   */
  it('keeps focus in the deck when the answer row closes on a press', async () => {
    const shared = openParked();
    shared.deferred = true;
    const done = buttonNamed('Done');
    expect(done, 'the deck offers Done').not.toBeNull();
    done?.focus();
    expect(document.activeElement, 'precondition: the answer door holds focus').toBe(done);
    done?.click();
    flushSync();

    expect(buttonNamed('Done'), 'precondition: the answer row unmounted').toBeNull();
    expect(document.activeElement, 'focus does not fall to the body').not.toBe(document.body);
    const field = document.querySelector<HTMLTextAreaElement>('.tn .hf-ask textarea');
    expect(field, 'the deck still draws its note field').not.toBeNull();
    expect(document.activeElement, 'the note field takes the focus').toBe(field);

    shared.releaseDispatches();
    await vi.waitFor(() =>
      expect(link.hide, 'the surface comes down once the answer lands').toHaveBeenCalled(),
    );
  });

  it('draws a sending line in the deck while the answer crosses', async () => {
    const shared = openParked();
    shared.deferred = true;
    const done = buttonNamed('Done');
    expect(done, 'the deck offers Done').not.toBeNull();
    done?.click();
    flushSync();

    const line = document.querySelector('.tn .hf-ask .hf-line');
    expect(line?.textContent, 'the press shows it is working').toContain('sending...');
    expect(line?.classList.contains('muted'), 'in the working tone').toBe(true);
    expect(buttonNamed('Done'), 'and the action row waits while it crosses').toBeNull();

    shared.releaseDispatches();
    await vi.waitFor(() =>
      expect(link.hide, 'the surface comes down once the answer lands').toHaveBeenCalled(),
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
