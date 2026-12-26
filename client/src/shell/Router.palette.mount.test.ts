// @vitest-environment jsdom
/**
 * The command palette's dictation, mounted through the real Router and a real
 * seat store.
 *
 * **One microphone on the page**: the palette's mic drives the composer's
 * `Dictation` (no second one is constructed), its take draws the shared card
 * in the palette's pin rather than in the composer row behind the dialog, its
 * words land in the palette's own search input, and closing or escaping the
 * dialog follows the composer's own Close rule (a live take goes, a submitted
 * one lands) while the composer behind keeps none of the palette's keys.
 */

import { flushSync, mount, unmount } from 'svelte';
import { writable, type Writable } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { installResizeObserver } from '../chat/testing/viewport';
import { encodeFrame } from '../composer/capture.svelte';
import { SILENT_NOTICE_MS } from '../composer/dictate.svelte';
import {
  documentHandOffAsk,
  permissionAsk,
  questionAsk,
  slackDraftAsk,
  vaultAsk,
} from '../composer/testing';
import { TRUNCATED } from '../composer/view';
import { homeWire } from '../dev/fixture.data';
import { addDraft, clearDrafts, docScope } from '../doc/comments';
import { setPlatform } from '../platform';
import { fakePlatform } from '../platform/testing';
import type { ServerMessage, SessionUpdate } from '../protocol';
import type { ConnectionStatus } from '../socket';
import { currentRoute, type Route } from '../routes';
import Routes from '../session/testing/Routes.svelte';
import type { Lifecycle } from '../wire/home';
import { DEFAULT_SETTINGS, type SessionSlot } from '../wire/types';
import { offeredHome } from './testing/router-mount';
import { live, type LiveWire } from './testing/router-live';

installResizeObserver();

/**
 * A microphone that opens without an audio stack: these cases are about the
 * wire, the states and the focus, not the capture.
 */
const mic = vi.hoisted(() => {
  const held: {
    onFrame: ((bytes: Uint8Array) => void) | null;
    stops: number;
    asked: number;
    gated: boolean;
    refuse: boolean;
    release: (() => void) | null;
    resolved: { id: string; label: string } | null;
  } = {
    onFrame: null,
    stops: 0,
    asked: 0,
    gated: false,
    refuse: false,
    release: null,
    resolved: null,
  };
  const source = {
    get onFrame(): ((bytes: Uint8Array) => void) | null {
      return held.onFrame;
    },
    set onFrame(fn: ((bytes: Uint8Array) => void) | null) {
      held.onFrame = fn;
    },
    get resolved(): { id: string; label: string } | undefined {
      return held.resolved ?? undefined;
    },
    flush: (): Uint8Array | null => null,
    flushWorklet: (): void => {
      held.asked += 1;
    },
    stop: (): void => {
      held.stops += 1;
    },
  };
  return {
    held,
    open: (): Promise<unknown> => {
      if (held.refuse) return Promise.reject(new DOMException('refused', 'NotAllowedError'));
      return held.gated
        ? new Promise((resolve) => {
            held.release = () => resolve(source);
          })
        : Promise.resolve(source);
    },
  };
});

vi.mock('../composer/mic', () => ({
  Microphone: { open: mic.open },
  inputs: vi.fn((): Promise<unknown[]> => Promise.resolve([])),
  inputLine: (): string => 'the inputs could not be listed \u{b7} try again',
  micSilence: (): Promise<null> => Promise.resolve(null),
  silenceCause: (): null => null,
}));

const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
const OTHER: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'other' };
const BLOCKED: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'blocked' };

let app: Record<string, unknown> | null = null;
const write = vi.fn();

beforeEach(() => {
  write.mockReset();
  write.mockImplementation(() => Promise.resolve());
  Object.defineProperty(navigator, 'clipboard', {
    value: { writeText: write },
    configurable: true,
  });
});

afterEach(() => {
  if (app !== null) void unmount(app);
  app = null;
  document.body.innerHTML = '';
  history.replaceState(null, '', '/');
  currentRoute.set({ name: 'home' });
  delete (navigator as { clipboard?: unknown }).clipboard;
  vi.useRealTimers();
  mic.held.gated = false;
  mic.held.refuse = false;
  mic.held.release = null;
  setPlatform(null);
  delete (globalThis as { matchMedia?: unknown }).matchMedia;
  globalThis.localStorage.removeItem('forge.biometric.device');
});

/** The offered home with one more seat in it, and the lifecycle a case wants it to have. */
function withSeat(slot: SessionSlot, lifecycle: Lifecycle = 'Idle'): typeof homeWire {
  const base = offeredHome();
  const first = base.agents[0];
  if (first === undefined) throw new Error('the fixture holds no agent');
  return {
    ...base,
    agents: [
      ...base.agents,
      {
        ...first,
        slot,
        label: slot.label,
        lifecycle,
        pending: null,
        pending_depth: 0,
        pending_seq: 0,
        reason: lifecycle === 'Failed' ? 'the CLI exited with status 1' : null,
      },
    ],
  };
}

/** The props a mounted shell needs, for the tests that go through the Router. */
function routerProps(wire: LiveWire, home: typeof homeWire) {
  return {
    settings: DEFAULT_SETTINGS,
    address: '127.0.0.1:8790',
    home: { wire: home, refused: null, failed: null, report: null },
    failure: null,
    connected: true,
    connection: wire.connection,
    notice: null,
    onconnect: () => {},
  };
}

/** A seat whose first read has landed, in its own subject's store. */
function seedStore(wire: LiveWire, slot: SessionSlot, data: Record<string, unknown> = {}): void {
  wire.stores.open({ session: slot }).set({
    slot,
    state: { scan_cwd: '/tmp' },
    conversation: { turns: [{ key: 't-1', messages: [] }] },
    ...data,
  });
}

/** Land a message and let the seat's publish reach the page. */
function land(say: (message: ServerMessage) => void, message: ServerMessage): void {
  vi.useFakeTimers();
  try {
    say(message);
    vi.advanceTimersByTime(20);
  } finally {
    vi.useRealTimers();
  }
  flushSync();
}

/** Let a take's open settle: the capture is a promise. */
async function opened(): Promise<void> {
  for (let turn = 0; turn < 4; turn += 1) await Promise.resolve();
  flushSync();
}

/**
 * Mount the session page on the seat, over a route a test can move.
 *
 * The route is `currentRoute` when a case drives the palette's own seat rows
 * (`goTo`), and a fresh writable otherwise so one case cannot leak into the
 * next.
 */
function mountSession(
  wire: LiveWire,
  home: typeof homeWire,
  options: { slot?: SessionSlot; route?: Writable<Route>; data?: Record<string, unknown> } = {},
): Writable<Route> {
  const at = options.slot ?? ORCHESTRATOR;
  const route = options.route ?? writable<Route>({ name: 'session', slot: at });
  route.set({ name: 'session', slot: at });
  seedStore(wire, at, options.data);
  app = mount(Routes, {
    target: document.body,
    props: { route, props: routerProps(wire, home) },
  });
  flushSync();
  wire.say({
    kind: 'snapshot',
    subject: { session: at },
    ask: 1,
    data: {
      slot: at,
      state: { scan_cwd: '/tmp' },
      conversation: { turns: [{ key: 't-1', messages: [] }] },
      ...options.data,
    },
  });
  flushSync();
  // The composer's hand-up of the voice reaches the page's Palette.
  flushSync();
  return route;
}

/** Open the palette through the header's own door. */
function openPalette(): void {
  const door = document.querySelector<HTMLButtonElement>('.pal-btn');
  if (door === null) throw new Error('the header drew no palette door');
  door.click();
  flushSync();
  flushSync();
}

const palette = () => document.querySelector<HTMLElement>('.pal');
const pin = () => document.querySelector<HTMLElement>('.pal .pin');
const paletteInput = () => document.querySelector<HTMLInputElement>('.pal .pin input');
const paletteMic = () => document.querySelector<HTMLButtonElement>('.pal .pin .mic');
const composerField = () => document.querySelector<HTMLTextAreaElement>('[data-editor="composer"]');

/** A button whose text starts with `prefix`, wherever the page draws it. */
function buttonStarting(prefix: string): HTMLButtonElement {
  const found = [...document.querySelectorAll<HTMLButtonElement>('button')].find((button) =>
    (button.textContent?.trim() ?? '').startsWith(prefix),
  );
  if (found === undefined) throw new Error(`no button starts with ${prefix}`);
  return found;
}

/** An ask's request payload, as a pending frame carries it. */
function requestOf(ask: unknown): unknown {
  return (ask as { request: unknown }).request;
}

/**
 * Land several updates in one publish, as frames that arrive before the page
 * repaints do.
 */
function sayTogether(wire: LiveWire, ...updates: SessionUpdate[]): void {
  vi.useFakeTimers();
  try {
    for (const update of updates) wire.say({ kind: 'update', update });
    vi.advanceTimersByTime(20);
  } finally {
    vi.useRealTimers();
  }
  flushSync();
}

function press(key: string, shift = false): void {
  window.dispatchEvent(
    new KeyboardEvent('keydown', { key, shiftKey: shift, bubbles: true, cancelable: true }),
  );
  flushSync();
}

/** Press a key on a particular element, which is where Tab lands when focus is set. */
function keyOn(target: EventTarget, key: string, init: KeyboardEventInit = {}): void {
  target.dispatchEvent(
    new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init }),
  );
  flushSync();
}

/** Type into the palette's search box, as the browser delivers it. */
function typePalette(text: string): void {
  const field = paletteInput();
  if (field === null) throw new Error('the palette drew no input');
  field.value = text;
  field.dispatchEvent(new Event('input', { bubbles: true }));
  flushSync();
}

function holdKey(kind: 'keydown' | 'keyup'): void {
  window.dispatchEvent(
    new KeyboardEvent(kind, { code: 'ControlRight', bubbles: true, cancelable: true }),
  );
  flushSync();
}

/** A take frame for the seat, as the server sends one. */
function sayTake(wire: LiveWire, update: SessionUpdate): void {
  land(wire.say, { kind: 'update', update });
}

const STARTED: SessionUpdate = {
  dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 1 },
};

function ended(text: string, truncated = false, generation = 1): SessionUpdate {
  return {
    dictate_ended: {
      key: ORCHESTRATOR,
      outcome: { landed: { text, truncated } },
      generation,
      surface: 'composer',
    },
  };
}

/** A take the core ended with nothing to insert, as the reducer's line reads. */
const ENDED_EMPTY: SessionUpdate = {
  dictate_ended: {
    key: ORCHESTRATOR,
    outcome: 'empty',
    generation: 1,
    surface: 'composer',
  },
};

/** A take the core refuses with a line of its own, as the reducer words it. */
function endedRefused(message: string): SessionUpdate {
  return {
    dictate_ended: {
      key: ORCHESTRATOR,
      outcome: { refused: { message } },
      // The server stamps a refusal generation 0, a start that never ran.
      generation: 0,
      surface: 'composer',
    },
  };
}

/** A take the core dropped, which removes the card with no words. */
const ENDED_CANCELLED: SessionUpdate = {
  dictate_ended: {
    key: ORCHESTRATOR,
    outcome: 'cancelled',
    generation: 1,
    surface: 'composer',
  },
};

function stops(sent: Record<string, unknown>[]): Record<string, unknown>[] {
  return sent
    .map((command) => command['dictate_stop'])
    .filter((stop): stop is Record<string, unknown> => stop !== undefined);
}

/** Release a gated microphone open, on the microtask the capture promised. */
function releaseOpen(): void {
  const release = mic.held.release;
  if (release === null) throw new Error('the gated microphone open never parked a release');
  mic.held.release = null;
  release();
}

/**
 * A live wire whose socket status a case can move, as a drop does.
 *
 * The plain test connection always answers `open`; this wraps its status
 * channel so a take can be dropped mid-recording without a second transport.
 */
function droppable(source: LiveWire): {
  wire: LiveWire;
  move: (status: ConnectionStatus) => void;
} {
  let state: ConnectionStatus = 'open';
  const listeners = new Set<(status: ConnectionStatus) => void>();
  const connection: LiveWire['connection'] = {
    ...source.connection,
    status: () => state,
    onStatus: (fn) => {
      listeners.add(fn);
      fn(state);
      return () => {
        listeners.delete(fn);
      };
    },
  };
  return {
    wire: { ...source, connection },
    move: (next) => {
      state = next;
      for (const listener of listeners) listener(next);
    },
  };
}

/** Move the socket status and let the page's next paint land. */
function moveStatus(move: (status: ConnectionStatus) => void, status: ConnectionStatus): void {
  vi.useFakeTimers();
  try {
    move(status);
    vi.advanceTimersByTime(20);
  } finally {
    vi.useRealTimers();
  }
  flushSync();
}

/** Answer every media query with `matches`, as a narrow window would. */
function narrowWindow(): void {
  (globalThis as { matchMedia?: unknown }).matchMedia = () => ({
    matches: true,
    addEventListener: () => {},
    removeEventListener: () => {},
  });
}

/**
 * A window whose narrow/wide answer a case can flip after mount, so the rail
 * can fold to the column or back while it stands.
 */
function resizableWindow(initiallyNarrow: boolean): {
  set: (narrow: boolean) => void;
  restore: () => void;
} {
  let matches = initiallyNarrow;
  const listeners = new Set<() => void>();
  (globalThis as { matchMedia?: unknown }).matchMedia = () => ({
    get matches() {
      return matches;
    },
    addEventListener: (_: string, fn: () => void) => {
      listeners.add(fn);
    },
    removeEventListener: (_: string, fn: () => void) => {
      listeners.delete(fn);
    },
  });
  return {
    set: (narrow: boolean) => {
      matches = narrow;
      for (const fn of listeners) fn();
      flushSync();
    },
    restore: () => {
      delete (globalThis as { matchMedia?: unknown }).matchMedia;
    },
  };
}

describe('the palette microphone', () => {
  /** The open palette draws the shared mic when the install offers dictation. */
  it('draws the mic beside the search input when dictation is offered', () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();

    const button = paletteMic();
    expect(button, 'the open palette drew no mic').not.toBeNull();
    expect(button?.getAttribute('aria-label'), 'the mic does not say what a press does').toBe(
      'dictate',
    );
  });

  /** With dictation off the palette draws no mic at all. */
  it('draws no mic with dictation off', () => {
    const wire = live();
    mountSession(wire, homeWire);
    openPalette();

    expect(paletteMic(), 'the palette drew a mic the install does not offer').toBeNull();
    expect(paletteInput(), 'the search input is still drawn').not.toBeNull();
  });

  /** A seat that cannot take input offers no palette mic, whatever the install. */
  it('draws no mic on a blocked seat', () => {
    const wire = live();
    mountSession(wire, withSeat(BLOCKED, 'Failed'), { slot: BLOCKED });
    openPalette();

    expect(palette(), 'precondition: the palette is open').not.toBeNull();
    expect(paletteMic(), 'a blocked seat offered the palette mic').toBeNull();
  });
});

describe('the palette take', () => {
  /**
   * **One microphone on the page.** Pressing the palette's mic sends one
   * `dictate_stream` on the composer surface and the seat, and the take draws
   * its shared card in the palette's pin - not in the composer row behind the
   * dialog, which draws none.
   */
  it('starts one composer take and draws its card in the pin', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();

    paletteMic()?.click();
    flushSync();
    await opened();

    const starts = wire.sent.filter((command) => command['dictate_stream'] !== undefined);
    expect(starts, 'one press is one take').toHaveLength(1);
    expect(
      starts[0]?.['dictate_stream'],
      'the palette did not use the composer take',
    ).toMatchObject({ key: ORCHESTRATOR, surface: 'composer' });

    sayTake(wire, STARTED);

    const row = pin();
    expect(row?.classList.contains('takeline'), 'the pin is not a take row').toBe(true);
    expect(row?.classList.contains('on'), 'the pin is not live').toBe(true);
    expect(row?.querySelector('input'), 'the input stayed beside the running take').toBeNull();
    expect(row?.querySelector('.tc'), "the card did not take the input's place").not.toBeNull();
    expect(
      paletteMic()?.getAttribute('aria-label'),
      'the mic does not say what its press does',
    ).toBe('stop dictating');
    expect(
      document.querySelectorAll('.tc'),
      'a second take card drew in the composer row behind the dialog',
    ).toHaveLength(1);
  });

  /**
   * **The card draws from the page's own take**, before any record frame has
   * drawn one: the press claims the palette's box and opens the capture, so
   * the card and the live row appear with no `dictate_started` on the wire.
   */
  it("draws the take card from the page's own take before any start frame", async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();

    paletteMic()?.click();
    flushSync();
    await opened();

    const row = pin();
    expect(row?.classList.contains('takeline'), 'the pin is not a take row').toBe(true);
    expect(row?.classList.contains('on'), 'the pin is not live').toBe(true);
    expect(
      row?.querySelector('.tc'),
      "the card did not draw from the page's own take",
    ).not.toBeNull();
    expect(row?.querySelector('input'), 'the input stayed beside the running take').toBeNull();
    expect(
      wire.sent.filter((command) => command['dictate_stream'] !== undefined),
      'precondition: the take did open',
    ).toHaveLength(1);
  });

  /**
   * **The press registers in the pin before the capture or the record does.**
   * With the microphone open gated, the palette's pin draws its take card and
   * goes live once the open has run past the drawn wait - before any
   * `dictate_started` frame and before `dictate_stream` goes out.
   */
  it('draws the ready card in the palette pin while the capture is opening', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    mic.held.gated = true;
    try {
      paletteMic()?.click();
      flushSync();
      expect(
        wire.sent.filter((command) => command['dictate_stream'] !== undefined),
        'precondition: the gated open has not started the take yet',
      ).toHaveLength(0);

      await vi.waitFor(
        () => {
          expect(
            document.querySelector('.pal .pin .tc'),
            'the palette pin drew no card while the capture opened',
          ).not.toBeNull();
        },
        { timeout: 2000 },
      );
      const row = pin();
      expect(row?.classList.contains('takeline'), 'the pin is not a take row while opening').toBe(
        true,
      );
      expect(row?.classList.contains('on'), 'the pin is not live while opening').toBe(true);
      expect(
        row?.querySelector('.tc .count')?.textContent,
        'the opening card did not draw in its ready phase',
      ).toBe('ready');
      expect(
        document.querySelector('.comp .line .tc'),
        'the composer row behind the dialog drew an opening card',
      ).toBeNull();
      expect(
        document.querySelector<HTMLElement>('.pal .pfoot')?.textContent ?? '',
        'the footer did not say Escape cancels the opening take',
      ).toContain('Esc cancels the take');

      releaseOpen();
      await opened();
      expect(
        wire.sent.filter((command) => command['dictate_stream'] !== undefined),
        'the released open did not start exactly one take',
      ).toHaveLength(1);
      mic.held.onFrame?.(encodeFrame([0.5]));
      flushSync();
      expect(
        document.querySelector('.pal .pin .tc .wave'),
        'the card did not move to its recording state once a sample arrived',
      ).not.toBeNull();
      expect(
        document.querySelector('.pal .pin .tc .sr')?.textContent,
        'the card does not say it is dictating',
      ).toBe('dictating');
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
    }
  });

  /**
   * **One card, wherever this page's take is drawn.** A palette take running
   * over a pending question draws its card in the palette's pin only; the
   * dock behind the dialog keeps its words row field rather than drawing a
   * second card for the same take.
   */
  it('draws one take card while a palette take runs over a pending question', async () => {
    const wire = live();
    mountSession(wire, offeredHome(), { data: { pending_asks: [questionAsk()] } });
    expect(document.querySelector('.dock'), 'precondition: the question dock drew').not.toBeNull();
    openPalette();

    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);

    expect(
      document.querySelectorAll('.tc'),
      'the palette take drew a second card in the dock behind the dialog',
    ).toHaveLength(1);
    expect(
      document.querySelector('.pal .pin .tc'),
      "the one card is not the palette pin's",
    ).not.toBeNull();
    expect(
      document.querySelector('.dock .tc'),
      'the dock drew a card for a take that belongs to the palette',
    ).toBeNull();
    expect(
      document.querySelector('.dock .opt.qrow textarea'),
      'the dock words row did not keep its field',
    ).not.toBeNull();
  });

  /**
   * **The dock says nothing about a palette take.** A held draft's dock behind
   * the dialog draws no dictating blip for a take the palette owns, so only
   * the palette's pin carries the card and the status.
   */
  it('draws no dictating blip in the dock for a palette take over a held draft', async () => {
    const wire = live();
    mountSession(wire, offeredHome(), { data: { pending_asks: [slackDraftAsk()] } });
    expect(
      document.querySelector('.dock'),
      'precondition: the held draft dock drew',
    ).not.toBeNull();
    openPalette();

    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);

    expect(document.querySelectorAll('.tc'), 'one take, one card').toHaveLength(1);
    expect(
      document.querySelector('.pal .pin .tc'),
      "the card is not the palette pin's",
    ).not.toBeNull();
    expect(
      document.querySelector('.dock .blip'),
      'the dock drew its dictating line for a take the palette owns',
    ).toBeNull();
  });

  /** A second press finishes the take with a submit. */
  it('submits the take from the second mic press', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();

    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);

    paletteMic()?.click();
    await vi.waitFor(
      () => {
        expect(
          stops(wire.sent).some((stop) => stop['submit'] === true),
          'the second press did not submit the take',
        ).toBe(true);
      },
      { timeout: 2000 },
    );
  });

  /** The card's way out abandons the take and leaves the palette open. */
  it('abandons the take from the card', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();

    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);

    const close = document.querySelector('.pal .pin .tc .x');
    if (!(close instanceof HTMLElement)) throw new Error('the take card drew no way out');
    close.click();
    flushSync();

    expect(
      stops(wire.sent).some((stop) => stop['submit'] === false),
      'the card did not abandon the take',
    ).toBe(true);
    expect(palette(), 'abandoning from the card closed the palette').not.toBeNull();
  });

  /**
   * **A landed palette take lands in the search box**: the words filter the
   * rows, the input takes the caret, the words are copied once, and the
   * composer's draft is left alone.
   */
  it('lands the take in the search input, filters the rows and copies the words', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();

    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);
    sayTake(wire, ended('compact'));

    await vi.waitFor(
      () => {
        expect(paletteInput()?.value, 'the words did not land in the search box').toBe('compact');
      },
      { timeout: 2000 },
    );
    const rows = [...document.querySelectorAll<HTMLElement>('.pal .it')];
    expect(
      rows.map((row) => row.textContent ?? ''),
      'the rows did not narrow to the command',
    ).toEqual([expect.stringContaining('/compact')]);
    await vi.waitFor(
      () => {
        expect(document.activeElement, 'the caret did not return to the input').toBe(
          paletteInput(),
        );
      },
      { timeout: 2000 },
    );
    expect(write, 'the landing was not copied once').toHaveBeenCalledTimes(1);
    expect(write).toHaveBeenCalledWith('compact');
    expect(composerField()?.value, 'the composer draft took the palette words').toBe('');
  });

  /**
   * **Landed words join what the reader already typed**: the search box's
   * own text stays in front, and the take appends after it.
   */
  it('joins landed palette words onto the text already in the search box', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    typePalette('ex');
    expect(paletteInput()?.value, 'precondition: the search box takes typing').toBe('ex');

    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);
    sayTake(wire, ended('compact'));

    await vi.waitFor(
      () => {
        expect(paletteInput()?.value, 'the words did not join the existing search text').toBe(
          'ex compact',
        );
      },
      { timeout: 2000 },
    );
  });

  /**
   * **A truncated landing says so where the words went**: the warn line is
   * the core's own copy, drawn under the palette's pin.
   */
  it('draws the truncated warning line after a cut palette landing', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();

    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);
    sayTake(wire, ended('cut words', true));

    await vi.waitFor(
      () => {
        expect(paletteInput()?.value, 'the partial words did not land').toBe('cut words');
      },
      { timeout: 2000 },
    );
    const line = document.querySelector<HTMLElement>('.pal .pal-line');
    expect(line, 'the palette drew no truncated line').not.toBeNull();
    expect(line?.classList.contains('warn'), 'the truncated line lost its warn tone').toBe(true);
    expect(line?.textContent, 'the line does not say what was cut').toBe(TRUNCATED);
  });

  /**
   * **A server line outcome on a palette take draws in the palette**, and the
   * reader's next keystroke moves past it.
   */
  it('draws a server line on the palette and dismisses it on typing', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();

    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, endedRefused('the server refused the take'));

    const line = document.querySelector<HTMLElement>('.pal .pal-line');
    expect(line, 'the palette drew no line for the refusal').not.toBeNull();
    expect(line?.classList.contains('bad'), 'the refusal line lost its bad tone').toBe(true);
    expect(line?.textContent, 'the line does not say what the server refused').toBe(
      'the server refused the take',
    );

    typePalette('x');
    expect(
      document.querySelector('.pal .pal-line'),
      'typing did not dismiss the palette line',
    ).toBeNull();
  });

  /** A new press retires the line the failed take left standing. */
  it('clears a stale palette line on a new press', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();

    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, endedRefused('the server refused the take'));
    expect(
      document.querySelector('.pal .pal-line'),
      'precondition: the refusal line is drawn',
    ).not.toBeNull();

    paletteMic()?.click();
    flushSync();
    expect(
      document.querySelector('.pal .pal-line'),
      'a new press left the stale line standing',
    ).toBeNull();
    await opened();
  });

  /**
   * **A capture the microphone refused draws in the palette**, where the
   * reader pressed, and not in the composer's notice behind the dialog.
   */
  it('shows a refused capture as the palette line, not the composer notice', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    mic.held.refuse = true;
    try {
      paletteMic()?.click();
      flushSync();
      await opened();
    } finally {
      mic.held.refuse = false;
    }

    const line = document.querySelector<HTMLElement>('.pal .pal-line');
    expect(line, 'the palette drew no line for the refused capture').not.toBeNull();
    expect(line?.classList.contains('bad'), 'the refused line lost its bad tone').toBe(true);
    expect(line?.textContent, 'the line does not say what was refused').toBe(
      'the microphone was refused \u{b7} allow it for this page and try again',
    );
    const notice = document.querySelector<HTMLElement>('.comp .notice');
    expect(
      notice?.textContent ?? '',
      'the composer notice behind the dialog took the palette failure',
    ).not.toContain('the microphone was refused');
  });
});

describe('the palette keyboard and close', () => {
  /**
   * **The open palette owns the keyboard.** A push-to-talk press with the
   * palette open leaves the caret in its input - never pulling focus into the
   * composer behind the scrim - and its take lands in the palette.
   */
  it('keeps the caret in the palette on push-to-talk and lands there', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    const field = paletteInput();
    if (field === null) throw new Error('the palette drew no input');
    field.focus();
    flushSync();
    expect(document.activeElement).toBe(field);

    holdKey('keydown');
    expect(document.activeElement, 'the key press pulled focus into the composer').toBe(field);
    expect(document.activeElement, 'the key press took the caret off the palette').not.toBe(
      composerField(),
    );
    await opened();
    holdKey('keyup');
    sayTake(wire, STARTED);
    sayTake(wire, ended('compact'));

    await vi.waitFor(
      () => {
        expect(paletteInput()?.value, 'the words did not land in the palette').toBe('compact');
      },
      { timeout: 2000 },
    );
    expect(composerField()?.value, 'the composer draft took the palette words').toBe('');
  });

  /**
   * **Closing the palette under a live take abandons it; closing after a
   * finish lets the words land in the composer draft**, never nowhere.
   */
  it('abandons a live palette take on the scrim click', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();

    paletteMic()?.click();
    flushSync();
    await opened();
    expect(wire.sent.filter((command) => command['dictate_stream'] !== undefined)).toHaveLength(1);

    const scrim = document.querySelector<HTMLElement>('.pscrim');
    if (scrim === null) throw new Error('the palette drew no scrim');
    scrim.click();
    flushSync();

    expect(
      stops(wire.sent).some((stop) => stop['submit'] === false),
      'the scrim click did not abandon the live take',
    ).toBe(true);
    expect(palette(), 'the scrim click left the palette up').toBeNull();
  });

  it('lands a finished palette take in the composer draft when the palette closes', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();

    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);
    // The reader finished the take; the dialog closes while it drains.
    paletteMic()?.click();
    flushSync();
    const scrim = document.querySelector<HTMLElement>('.pscrim');
    if (scrim === null) throw new Error('the palette drew no scrim');
    scrim.click();
    flushSync();
    expect(palette(), 'the palette stayed up').toBeNull();

    await vi.waitFor(
      () => {
        expect(
          stops(wire.sent).some((stop) => stop['submit'] === true),
          'the finish never reached the page',
        ).toBe(true);
      },
      { timeout: 2000 },
    );
    expect(
      stops(wire.sent).some((stop) => stop['submit'] === false),
      'the submitted take was abandoned by the close',
    ).toBe(false);

    sayTake(wire, ended('compact'));
    await vi.waitFor(
      () => {
        expect(composerField()?.value, 'the words did not land in the composer draft').toBe(
          'compact',
        );
      },
      { timeout: 2000 },
    );
  });

  /**
   * **Escape cancels an in-flight palette take before it closes the
   * palette** - the composer's own Escape rule - and closes the palette when
   * no palette take belongs to it.
   */
  it('cancels a live palette take on Escape and leaves the palette open', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();

    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);

    press('Escape');

    expect(
      stops(wire.sent).some((stop) => stop['submit'] === false),
      'Escape did not cancel the live palette take',
    ).toBe(true);
    expect(palette(), 'Escape closed the palette instead of cancelling the take').not.toBeNull();
  });

  /**
   * **An open in flight belongs to the palette too**: Escape while the
   * microphone is still opening cancels the take once the capture lands, and
   * the palette stays up.
   */
  it('cancels an opening palette take on Escape and leaves the palette open', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    mic.held.gated = true;
    try {
      paletteMic()?.click();
      flushSync();
      expect(
        wire.sent.filter((command) => command['dictate_stream'] !== undefined),
        'precondition: the gated open has not started the take yet',
      ).toHaveLength(0);

      press('Escape');
      expect(palette(), 'Escape closed the palette while the open was in flight').not.toBeNull();

      releaseOpen();
      await opened();
    } finally {
      mic.held.gated = false;
    }

    expect(
      stops(wire.sent).some((stop) => stop['submit'] === false),
      'Escape did not cancel the opening take once its capture landed',
    ).toBe(true);
    expect(palette(), 'the palette closed after the cancellation').not.toBeNull();
  });

  /** Closing the palette over an opening take cancels it too. */
  it('cancels an opening palette take when the scrim closes the palette', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    mic.held.gated = true;
    try {
      paletteMic()?.click();
      flushSync();
      const scrim = document.querySelector<HTMLElement>('.pscrim');
      if (scrim === null) throw new Error('the palette drew no scrim');
      scrim.click();
      flushSync();
      expect(palette(), 'the scrim left the palette up').toBeNull();

      releaseOpen();
      await opened();
    } finally {
      mic.held.gated = false;
    }

    expect(
      stops(wire.sent).some((stop) => stop['submit'] === false),
      'closing the palette over the opening take did not cancel it',
    ).toBe(true);
  });

  /**
   * **A held Escape cannot walk past the cancellation**: the repeats are the
   * dialog's own too, so the key that cancelled a take does not close the
   * palette when it auto-repeats. The cancelled take's own end is delivered
   * before the repeat, so no live or record take remains for the repeat to
   * cancel and the close decision is what the repeat guard decides.
   */
  it('ignores a repeated Escape after cancelling a live palette take', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();

    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);

    press('Escape');
    expect(palette(), 'precondition: the first Escape left the palette open').not.toBeNull();
    // The cancelled take's own end lands, leaving nothing for a repeat to cancel.
    sayTake(wire, ENDED_CANCELLED);

    window.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Escape',
        repeat: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(
      palette(),
      'a repeated Escape closed the palette after the take was cancelled',
    ).not.toBeNull();
  });

  it('closes the palette on Escape when no palette take belongs to it', () => {
    const wire = live();
    mountSession(wire, offeredHome());
    const door = document.querySelector<HTMLButtonElement>('.pal-btn');
    if (door === null) throw new Error('the header drew no palette door');
    door.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the palette door holds the caret').toBe(door);
    openPalette();
    expect(palette(), 'precondition: the palette is open').not.toBeNull();

    press('Escape');

    expect(palette(), 'Escape left the palette up').toBeNull();
    expect(stops(wire.sent), 'the close sent a take stop').toEqual([]);
    expect(document.activeElement, 'closing the palette did not restore the opener control').toBe(
      door,
    );
  });

  /**
   * **Closing the palette over a composer take leaves it running.** The take
   * belongs to the composer's box, not the dialog, so neither Escape nor the
   * scrim cancels it and its card stays drawn behind the closed dialog.
   */
  it('keeps a composer take running when the palette closes', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    const composerMic = document.querySelector<HTMLButtonElement>('.comp .line .mic');
    if (composerMic === null) throw new Error('the composer drew no mic');
    composerMic.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);
    expect(
      document.querySelector('.comp .tc'),
      'precondition: the composer draws its take card',
    ).not.toBeNull();

    openPalette();
    press('Escape');
    expect(palette(), 'Escape left the palette up').toBeNull();
    expect(
      stops(wire.sent).some((stop) => stop['submit'] === false),
      'closing the palette cancelled the composer take',
    ).toBe(false);
    expect(
      document.querySelector('.comp .tc'),
      'the composer take card left the row with the palette',
    ).not.toBeNull();

    openPalette();
    const scrim = document.querySelector<HTMLElement>('.pscrim');
    if (scrim === null) throw new Error('the palette drew no scrim');
    scrim.click();
    flushSync();
    expect(palette(), 'the scrim left the palette up').toBeNull();
    expect(
      stops(wire.sent).some((stop) => stop['submit'] === false),
      'the scrim close cancelled the composer take',
    ).toBe(false);
    expect(
      document.querySelector('.comp .tc'),
      'the composer take card left the row on the scrim close',
    ).not.toBeNull();
  });

  /**
   * **The palette owns the keyboard when a composer take starts behind it**:
   * a take begun from the composer's own mic while the dialog is up leaves
   * the caret in the palette's search box rather than on the composer mic.
   */
  it('keeps the caret in the palette when a composer take begins behind it', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    mic.held.gated = true;
    try {
      const composerMic = document.querySelector<HTMLButtonElement>('.comp .line .mic');
      if (composerMic === null) throw new Error('the composer drew no mic');
      composerMic.click();
      flushSync();
      openPalette();
      const input = paletteInput();
      if (input === null) throw new Error('the palette drew no input');
      expect(document.activeElement, 'precondition: the palette input holds the caret').toBe(input);

      releaseOpen();
      await opened();
      sayTake(wire, STARTED);
      flushSync();

      expect(document.activeElement, 'the take stole the caret from the palette').toBe(input);
      expect(document.activeElement, 'the take focused the composer mic').not.toBe(composerMic);
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
    }
  });

  /**
   * **A vault landing behind the open palette keeps the caret in its search
   * box**: the note takes the words, the note's field returns, and the next
   * keys filter the palette rather than answering the hidden vault note.
   */
  it('keeps the keyboard in the palette when a vault landing lands behind it', async () => {
    const wire = live();
    mountSession(wire, offeredHome(), { data: { pending_asks: [vaultAsk()] } });
    const noteDoor = [...document.querySelectorAll<HTMLButtonElement>('.dock .acts button')].find(
      (button) => button.textContent?.trim().startsWith('Send back with a note'),
    );
    if (noteDoor === undefined) throw new Error('the vault card drew no send-back door');
    noteDoor.click();
    flushSync();
    const vaultMic = document.querySelector<HTMLButtonElement>('.dock .sendback .mic');
    if (vaultMic === null) throw new Error('the vault note drew no mic');

    vaultMic.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);
    const finish = document.querySelector<HTMLButtonElement>('.dock .sendback .mic');
    if (finish === null) throw new Error('the vault note drew no mic to finish with');
    finish.click();
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          stops(wire.sent).some((stop) => stop['submit'] === true),
          'precondition: the take was submitted',
        ).toBe(true);
      },
      { timeout: 3000 },
    );
    sayTake(wire, { dictate_transcribing: { key: ORCHESTRATOR, generation: 1 } });

    openPalette();
    const input = paletteInput();
    if (input === null) throw new Error('the palette drew no input');
    expect(document.activeElement, 'precondition: the palette input holds the caret').toBe(input);

    sayTake(wire, ended('the vault words'));

    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.dock .sendback textarea')?.value,
          'the vault note did not take the landing',
        ).toBe('the vault words');
      },
      { timeout: 2000 },
    );
    const note = document.querySelector<HTMLTextAreaElement>('.dock .sendback textarea');
    expect(document.activeElement, 'the vault landing stole the caret from the palette').toBe(
      input,
    );
    expect(document.activeElement, 'the vault landing focused the vault note').not.toBe(note);
    typePalette('co');
    expect(paletteInput()?.value, 'typing did not go into the palette input').toBe('co');
    expect(note?.value, 'typing went into the vault note behind the palette').toBe(
      'the vault words',
    );
  });

  /**
   * **A busier microphone is refused in the palette where the mic was
   * pressed**, not in the composer's notice behind the dialog: a take left
   * running on the seat the reader moved away from refuses the palette's mic
   * by name.
   */
  it('draws a busy refusal from the palette mic as the palette line', async () => {
    const wire = live();
    seedStore(wire, OTHER);
    mountSession(wire, withSeat(OTHER), { route: currentRoute });
    const composerMic = document.querySelector<HTMLButtonElement>('.comp .line .mic');
    if (composerMic === null) throw new Error('the composer drew no mic');
    composerMic.click();
    flushSync();
    await opened();
    expect(
      wire.sent.filter((command) => command['dictate_stream'] !== undefined),
      'precondition: the take on the orchestrator seat is live',
    ).toHaveLength(1);

    openPalette();
    const row = [...document.querySelectorAll<HTMLButtonElement>('.pal .it')].find(
      (button) => button.querySelector('.nm')?.textContent?.trim() === 'other',
    );
    if (row === undefined) throw new Error('the palette listed no row for the other seat');
    row.click();
    flushSync();
    await vi.waitFor(
      () => {
        expect(location.pathname, 'the row did not move the route').toBe(
          '/session/TestOrg/proj/other',
        );
      },
      { timeout: 2000 },
    );
    flushSync();
    expect(
      stops(wire.sent).some((stop) => stop['submit'] === false),
      'moving seats cancelled the orchestrator take',
    ).toBe(false);

    openPalette();
    paletteMic()?.click();
    flushSync();

    const line = document.querySelector<HTMLElement>('.pal .pal-line');
    expect(line, 'the palette drew no refusal line for the busy microphone').not.toBeNull();
    expect(line?.classList.contains('bad'), 'the busy refusal lost its bad tone').toBe(true);
    expect(line?.textContent, 'the line does not name the microphone as busy').toContain(
      'the microphone is in use',
    );
    const notice = document.querySelector<HTMLElement>('.comp .notice');
    expect(
      notice?.textContent ?? '',
      'the composer notice behind the dialog took the palette refusal',
    ).not.toContain('the microphone is in use');
  });

  /**
   * **Tab stays inside the dialog.** From the input it reaches the mic, from
   * the mic it returns to the input, and Shift+Tab walks the other way.
   */
  it('cycles Tab between the input and the mic', () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    const field = paletteInput();
    const button = paletteMic();
    if (field === null || button === null) throw new Error('the palette drew no focusable stops');
    field.focus();
    expect(document.activeElement).toBe(field);

    keyOn(field, 'Tab');
    expect(document.activeElement, 'Tab from the input did not focus the mic').toBe(button);

    keyOn(button, 'Tab');
    expect(document.activeElement, 'Tab from the mic did not return to the input').toBe(field);

    keyOn(field, 'Tab', { shiftKey: true });
    expect(document.activeElement, 'Shift+Tab from the input did not focus the mic').toBe(button);
  });

  /** The card's cancel joins the dialog's own Tab cycle while a take runs. */
  it("cycles Tab to the take card's cancel while a palette take runs", async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();

    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);

    const button = paletteMic();
    const cancel = document.querySelector<HTMLElement>('.pal .pin .tc .x');
    if (button === null || cancel === null) throw new Error('the palette drew no take stops');
    button.focus();
    flushSync();
    expect(document.activeElement).toBe(button);

    keyOn(button, 'Tab');
    expect(document.activeElement, "Tab from the mic did not reach the card's cancel").toBe(cancel);

    keyOn(cancel, 'Tab');
    expect(document.activeElement, "Tab from the card's cancel did not return to the mic").toBe(
      button,
    );
  });

  /** Tab from outside the dialog comes to its first control, never the page behind. */
  it('lands Tab on the first dialog control from outside', () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
    expect(document.activeElement, 'precondition: focus sits outside the dialog').toBe(
      document.body,
    );

    press('Tab');

    expect(
      document.activeElement,
      'Tab from outside the dialog did not land on its first control',
    ).toBe(paletteInput());
  });

  /** Shift+Tab from outside the dialog comes to its last control, the mic. */
  it('lands Shift+Tab from outside the dialog on its last control', () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
    expect(document.activeElement, 'precondition: focus sits outside the dialog').toBe(
      document.body,
    );

    press('Tab', true);

    expect(
      document.activeElement,
      'Shift+Tab from outside the dialog did not land on its last control',
    ).toBe(paletteMic());
  });

  /**
   * **The palette owns the keyboard while it is open.** A printable key with
   * the mic focused belongs to no field: it must not type into the composer
   * behind the scrim or pull the caret there.
   */
  it('keeps a printable key out of the composer while the palette mic has focus', () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    const button = paletteMic();
    const behind = composerField();
    if (button === null) throw new Error('the palette drew no mic');
    if (behind === null) throw new Error('the composer drew no field behind the palette');
    button.focus();
    flushSync();

    press('x');

    expect(behind.value, 'the printable key typed into the composer behind the palette').toBe('');
    expect(document.activeElement, 'the printable key pulled focus into the composer').not.toBe(
      behind,
    );
    expect(document.activeElement, 'the printable key left the palette mic').toBe(button);
  });

  /**
   * **A cancelled take hands the caret back to the search box**: the card
   * leaves and the input returns; the reader's next key filters the list.
   */
  it('puts the caret back in the search box when the card is cancelled', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();

    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);

    const close = document.querySelector<HTMLElement>('.pal .pin .tc .x');
    if (close === null) throw new Error('the take card drew no way out');
    close.click();
    flushSync();
    sayTake(wire, ENDED_CANCELLED);

    await vi.waitFor(
      () => {
        expect(document.activeElement, 'the search box did not take the caret back').toBe(
          paletteInput(),
        );
      },
      { timeout: 2000 },
    );
    typePalette('compact');
    const rows = [...document.querySelectorAll<HTMLElement>('.pal .it')];
    expect(
      rows.map((row) => row.textContent ?? ''),
      'typing after the cancel did not filter the rows',
    ).toEqual([expect.stringContaining('/compact')]);
  });

  /**
   * **Choosing another seat closes the palette over a take that is still
   * live, and that take belongs to the seat it began on**: it is cancelled
   * there rather than left recording behind the new seat, and the seat moved
   * to is free to dictate.
   */
  it('cancels the palette take when choosing another seat, and the new seat can dictate', async () => {
    const wire = live();
    seedStore(wire, OTHER);
    mountSession(wire, withSeat(OTHER), { route: currentRoute });
    openPalette();

    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);

    const row = [...document.querySelectorAll<HTMLButtonElement>('.pal .it')].find(
      (button) => button.querySelector('.nm')?.textContent?.trim() === 'other',
    );
    if (row === undefined) throw new Error('the palette listed no row for the other seat');
    row.click();
    flushSync();

    await vi.waitFor(
      () => {
        expect(location.pathname, 'the row did not move the route').toBe(
          '/session/TestOrg/proj/other',
        );
      },
      { timeout: 2000 },
    );
    flushSync();

    expect(
      stops(wire.sent).some((stop) => stop['submit'] === false),
      'choosing another seat left the palette take running on the seat it began on',
    ).toBe(true);
    expect(palette(), 'the seat row left the palette up').toBeNull();

    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.comp .line .mic'),
          'the seat moved to never drew its composer mic',
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );
    const composerMic = document.querySelector<HTMLButtonElement>('.comp .line .mic');
    composerMic?.click();
    flushSync();
    await opened();

    const starts = wire.sent.filter((command) => command['dictate_stream'] !== undefined);
    expect(starts, 'the new seat did not start its own take').toHaveLength(2);
    expect(
      starts[1]?.['dictate_stream'],
      'the second take did not belong to the new seat',
    ).toMatchObject({ key: OTHER, surface: 'composer' });
    expect(document.body.textContent ?? '', 'the new seat was refused as busy').not.toContain(
      'the microphone is in use',
    );
  });

  /**
   * **An open palette keeps the keyboard on a landing behind it**: a composer
   * take landing while the dialog is up puts its words in the composer's
   * draft without stealing the caret from the palette's search box.
   */
  it('keeps the keyboard in the palette when a composer take lands behind it', async () => {
    const wire = live();
    mountSession(wire, offeredHome());

    const composerMic = document.querySelector<HTMLButtonElement>('.comp .line .mic');
    if (composerMic === null) throw new Error('the composer drew no mic');
    composerMic.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);

    openPalette();
    const input = paletteInput();
    if (input === null) throw new Error('the palette drew no input');
    expect(document.activeElement, 'precondition: the palette input holds the caret').toBe(input);

    sayTake(wire, ended('compact'));

    await vi.waitFor(
      () => {
        expect(composerField()?.value, 'the words did not land in the composer draft').toBe(
          'compact',
        );
      },
      { timeout: 2000 },
    );
    expect(document.activeElement, 'the landing stole the caret from the palette').toBe(input);
    expect(document.activeElement, 'the landing focused the composer textarea').not.toBe(
      composerField(),
    );
  });
});

describe("the palette's focus guards", () => {
  /**
   * **A locked vault card arriving behind the open palette leaves the search
   * box with the keyboard.** Its gesture and password effects are the dock's
   * own focus moves, and neither may run behind the scrim.
   */
  it('keeps the palette input focused when a locked vault card arrives behind it', async () => {
    setPlatform(
      fakePlatform({
        biometricAvailability: () => Promise.resolve({ available: true, biometric: true }),
      }),
    );
    globalThis.localStorage.setItem('forge.biometric.device', 'device-1');
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    const input = paletteInput();
    if (input === null) throw new Error('the palette drew no input');
    typePalette('zzzz');
    expect(document.activeElement, 'precondition: the palette input holds the caret').toBe(input);

    sayTake(wire, {
      vault_ask_pending: {
        key: ORCHESTRATOR,
        draft: requestOf(vaultAsk({ needs_unlock: true })),
      },
    });
    await opened();
    await opened();
    expect(document.body.textContent ?? '', 'precondition: the locked vault card drew').toContain(
      'Unlock and approve with this device',
    );
    expect(document.activeElement, 'the vault gesture focus stole the caret from the palette').toBe(
      input,
    );

    const switchButton = [
      ...document.querySelectorAll<HTMLButtonElement>('.dock .unlock button'),
    ].find((button) =>
      (button.textContent?.trim() ?? '').startsWith('use the Vaultwarden password'),
    );
    if (switchButton === undefined) throw new Error('the locked card drew no password switch');
    switchButton.click();
    flushSync();
    expect(document.activeElement, 'the password focus stole the caret from the palette').toBe(
      input,
    );
    expect(
      document.querySelector('.dock .unlock input[type="password"]'),
      'the password field did not draw',
    ).not.toBeNull();

    keyOn(input, 'Enter');
    expect(
      wire.sent.filter((command) => 'respond_vault_ask' in command),
      'Enter approved the hidden vault card',
    ).toEqual([]);
    expect(document.activeElement, 'Enter left the palette input').toBe(input);
  });

  /**
   * **A prompt change that reveals the dock behind the palette leaves the
   * search box with the keyboard**: the draft body stands down and the dock's
   * visible-restore focus move stays behind the scrim.
   */
  it('keeps the palette input focused when a prompt change reveals the dock behind it', () => {
    const wire = live();
    mountSession(wire, offeredHome());
    const field = composerField();
    if (field === null) throw new Error('the composer drew no field');
    field.value = 'a draft';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    sayTake(wire, {
      question_request: { key: ORCHESTRATOR, request: requestOf(questionAsk('tu-q1')) },
    });
    const chip = document.querySelector<HTMLElement>('[data-draft]');
    if (chip === null) throw new Error('the row drew no draft chip');
    chip.click();
    flushSync();
    expect(
      document.querySelector('.ask-body.covered'),
      'precondition: the draft has the body',
    ).not.toBeNull();
    openPalette();
    const input = paletteInput();
    if (input === null) throw new Error('the palette drew no input');
    expect(document.activeElement, 'precondition: the palette input holds the caret').toBe(input);

    sayTogether(
      wire,
      { pending_interaction_resolved: { key: ORCHESTRATOR, tool_id: 'tu-q1', question_index: 0 } },
      { question_request: { key: ORCHESTRATOR, request: requestOf(questionAsk('tu-q2')) } },
    );
    expect(
      document.querySelector('.ask-body.covered'),
      'the prompt change did not reveal the dock',
    ).toBeNull();
    expect(document.activeElement, 'revealing the dock stole the caret from the palette').toBe(
      input,
    );
    typePalette('compact');
    expect(paletteInput()?.value, 'typing did not go into the palette').toBe('compact');
  });

  /**
   * **A document filing refused behind the open palette leaves the search box
   * with the keyboard**, not the card's primary action it would return to.
   */
  it('keeps the palette input focused when a document filing is refused behind it', async () => {
    const path = '/proj/docs/plan.md';
    const scope = docScope(path);
    const draftId = 'draft-behind-palette';
    addDraft(scope, { id: draftId, line: 1, text: 'a comment', context: ['line one'] });
    try {
      const wire = live();
      let rejectFiling: ((why: Error) => void) | null = null;
      const original = wire.connection.dispatch.bind(wire.connection);
      wire.connection.dispatch = (command, slot) => {
        if (typeof command !== 'string' && 'submit_review' in command) {
          return new Promise((_, reject) => {
            rejectFiling = reject;
          });
        }
        return original(command, slot);
      };
      mountSession(wire, offeredHome(), { data: { pending_asks: [documentHandOffAsk()] } });
      const approve = [
        ...document.querySelectorAll<HTMLButtonElement>('.dock .hc-acts button'),
      ].find((button) => button.textContent?.trim() === 'Approve');
      if (approve === undefined) throw new Error('the document card drew no Approve');
      approve.focus();
      flushSync();
      approve.click();
      flushSync();
      expect(rejectFiling, 'precondition: the filing dispatch is in flight').not.toBeNull();

      openPalette();
      const input = paletteInput();
      if (input === null) throw new Error('the palette drew no input');
      expect(document.activeElement, 'precondition: the palette input holds the caret').toBe(input);

      const failFiling = (why: Error): void => {
        if (rejectFiling === null) throw new Error('the filing dispatch was not held');
        rejectFiling(why);
      };
      failFiling(new Error('the review could not be filed'));
      await opened();
      await opened();
      const refusal = document.querySelector<HTMLElement>('.dock .refusal');
      expect(refusal?.textContent ?? '', 'the filing refusal did not draw').toContain(
        'the review could not be filed',
      );
      expect(document.activeElement, 'the refused filing focused the card behind the palette').toBe(
        input,
      );
      const primary = document.querySelector<HTMLButtonElement>(
        '.dock .hc-acts [data-act="primary"]',
      );
      expect(primary, 'the card did not return its primary action').not.toBeNull();
      expect(
        document.activeElement,
        'the primary action took the caret behind the palette',
      ).not.toBe(primary);
    } finally {
      clearDrafts(scope, [draftId]);
    }
  });

  /**
   * **A connected opener gets the keyboard back on close.** The dock's
   * palette-close guard only takes the caret when the page left it on the
   * body; an opener still on screen is the page's to restore, and the dock
   * must not pull focus onto its listbox or root instead.
   */
  it('returns focus to a connected opener rather than the dock when the palette closes', () => {
    const wire = live();
    mountSession(wire, offeredHome(), { data: { pending_asks: [questionAsk()] } });
    const row = document.querySelector<HTMLTextAreaElement>('.dock .qrow textarea');
    if (row === null) throw new Error('the dock words row drew no field');
    row.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the dock field holds the caret').toBe(row);
    openPalette();
    const input = paletteInput();
    if (input === null) throw new Error('the palette drew no input');
    expect(document.activeElement, 'precondition: the palette input holds the caret').toBe(input);

    press('Escape');

    expect(palette(), 'Escape did not close the palette').toBeNull();
    expect(document.activeElement, 'focus did not return to the connected opener').toBe(row);
  });

  /**
   * **Closing the palette hands the dock the keyboard when the opener could
   * not take it back**: a prompt that arrived behind the dialog unmounted the
   * control that opened it, so the close must not leave the caret on the body.
   */
  it('focuses the dock when the palette closes over an opener the new prompt unmounted', () => {
    const wire = live();
    mountSession(wire, offeredHome());
    const field = composerField();
    if (field === null) throw new Error('the composer drew no field');
    field.focus();
    flushSync();
    openPalette();
    expect(document.activeElement, 'precondition: the palette input holds the caret').toBe(
      paletteInput(),
    );
    sayTake(wire, {
      question_request: { key: ORCHESTRATOR, request: requestOf(questionAsk()) },
    });
    expect(composerField(), 'precondition: the prompt unmounted the composer field').toBeNull();

    press('Escape');

    expect(palette(), 'Escape did not close the palette').toBeNull();
    const dock = document.querySelector<HTMLElement>('.dock');
    expect(dock, 'precondition: the dock is drawn').not.toBeNull();
    expect(document.activeElement, 'focus fell to the page body on close').not.toBe(document.body);
    expect(
      document.activeElement instanceof Node && dock?.contains(document.activeElement),
      'the dock did not take the keyboard after the palette closed',
    ).toBe(true);
  });
});

describe("the palette's focus guards on a take's landing", () => {
  /**
   * **A dock words-row take landing behind the open palette leaves the search
   * box with the keyboard**: the row's field returns with its words, but the
   * caret stays in the palette and typing still filters.
   */
  it('keeps the palette input focused when a dock words-row take lands behind it', async () => {
    const wire = live();
    mountSession(wire, offeredHome(), { data: { pending_asks: [questionAsk()] } });
    const mic = document.querySelector<HTMLButtonElement>('.dock .qrow .mic');
    if (mic === null) throw new Error('the dock words row drew no mic');
    mic.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);
    const finish = document.querySelector<HTMLButtonElement>('.dock .qrow .mic');
    if (finish === null) throw new Error('the dock words row drew no mic to finish with');
    finish.click();
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          stops(wire.sent).some((stop) => stop['submit'] === true),
          'precondition: the take was submitted',
        ).toBe(true);
      },
      { timeout: 3000 },
    );
    sayTake(wire, { dictate_transcribing: { key: ORCHESTRATOR, generation: 1 } });
    openPalette();
    const input = paletteInput();
    if (input === null) throw new Error('the palette drew no input');
    expect(document.activeElement, 'precondition: the palette input holds the caret').toBe(input);

    sayTake(wire, ended('the dock words'));

    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.dock .qrow textarea')?.value,
          'the words did not land in the words row',
        ).toBe('the dock words');
      },
      { timeout: 2000 },
    );
    expect(document.activeElement, 'the dock landing stole the caret from the palette').toBe(input);
    typePalette('compact');
    expect(paletteInput()?.value, 'typing did not go into the palette').toBe('compact');
    const rows = [...document.querySelectorAll<HTMLElement>('.pal .it')];
    expect(
      rows.map((row) => row.textContent ?? ''),
      'typing did not filter the palette',
    ).toEqual([expect.stringContaining('/compact')]);
  });

  /**
   * **A Slack send-back take landing behind the open palette leaves the
   * search box with the keyboard**: the note returns with its words, and the
   * caret stays in the palette.
   */
  it('keeps the palette input focused when a Slack send-back take lands behind it', async () => {
    const wire = live();
    mountSession(wire, offeredHome(), { data: { pending_asks: [slackDraftAsk()] } });
    buttonStarting('Send back with feedback').click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.dock .sendback .mic');
    if (mic === null) throw new Error('the send-back row drew no mic');
    mic.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);
    const finish = document.querySelector<HTMLButtonElement>('.dock .sendback .mic');
    if (finish === null) throw new Error('the send-back row drew no mic to finish with');
    finish.click();
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          stops(wire.sent).some((stop) => stop['submit'] === true),
          'precondition: the take was submitted',
        ).toBe(true);
      },
      { timeout: 3000 },
    );
    sayTake(wire, { dictate_transcribing: { key: ORCHESTRATOR, generation: 1 } });
    openPalette();
    const input = paletteInput();
    if (input === null) throw new Error('the palette drew no input');
    expect(document.activeElement, 'precondition: the palette input holds the caret').toBe(input);

    sayTake(wire, ended('the feedback words'));

    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.dock .sendback textarea')?.value,
          'the words did not land in the send-back box',
        ).toBe('the feedback words');
      },
      { timeout: 2000 },
    );
    expect(document.activeElement, 'the send-back landing stole the caret from the palette').toBe(
      input,
    );
  });

  /**
   * **A prompt arriving behind the open palette leaves the search box with
   * the keyboard**: the dock mounts behind the scrim without taking focus.
   */
  it('keeps the palette input focused when a prompt arrives behind it', () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    const input = paletteInput();
    if (input === null) throw new Error('the palette drew no input');
    expect(document.activeElement, 'precondition: the palette input holds the caret').toBe(input);

    sayTake(wire, {
      question_request: { key: ORCHESTRATOR, request: requestOf(questionAsk()) },
    });

    expect(document.querySelector('.dock'), 'precondition: the dock mounted').not.toBeNull();
    expect(document.activeElement, 'the arriving dock stole the caret from the palette').toBe(
      input,
    );
    typePalette('compact');
    expect(paletteInput()?.value, 'typing did not go into the palette').toBe('compact');
  });
});

describe("the palette's take ownership, lines and hints", () => {
  /**
   * **A cancelled palette take leaves no marker behind**: another caller's
   * record take draws no palette card, and closing the palette sends it no
   * stop.
   */
  it('does not take a foreign record take after cancelling a palette take', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);
    const close = document.querySelector<HTMLElement>('.pal .pin .tc .x');
    if (close === null) throw new Error('the take card drew no way out');
    close.click();
    flushSync();
    expect(
      stops(wire.sent).some((stop) => stop['submit'] === false),
      'precondition: the take was cancelled',
    ).toBe(true);
    await vi.waitFor(
      () => {
        expect(document.activeElement, 'the search box did not take the caret back').toBe(
          paletteInput(),
        );
      },
      { timeout: 2000 },
    );

    sayTake(wire, ENDED_CANCELLED);
    sayTake(wire, { dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 2 } });

    expect(
      document.querySelector('.pal .pin .tc'),
      "the palette drew another caller's take card",
    ).toBeNull();
    const input = paletteInput();
    expect(input, 'the palette search box did not stay').not.toBeNull();
    const before = stops(wire.sent).length;
    press('Escape');
    expect(palette(), 'Escape did not close the palette').toBeNull();
    expect(stops(wire.sent).length, "closing the palette stopped another caller's take").toBe(
      before,
    );
  });

  /**
   * **A landed vault note leaves no marker behind**: another caller's record
   * take leaves the vault send-back row dark and draws no card there.
   */
  it('keeps the vault send-back row dark for a foreign record take after its landing', async () => {
    const wire = live();
    mountSession(wire, offeredHome(), { data: { pending_asks: [vaultAsk()] } });
    buttonStarting('Send back with a note').click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.dock .sendback .mic');
    if (mic === null) throw new Error('the vault note drew no mic');
    mic.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);
    const finish = document.querySelector<HTMLButtonElement>('.dock .sendback .mic');
    if (finish === null) throw new Error('the vault note drew no mic to finish with');
    finish.click();
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          stops(wire.sent).some((stop) => stop['submit'] === true),
          'precondition: the take was submitted',
        ).toBe(true);
      },
      { timeout: 3000 },
    );
    sayTake(wire, { dictate_transcribing: { key: ORCHESTRATOR, generation: 1 } });
    openPalette();
    sayTake(wire, ended('the vault words'));
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.dock .sendback textarea')?.value,
          'the vault note did not take the landing',
        ).toBe('the vault words');
      },
      { timeout: 2000 },
    );

    sayTake(wire, { dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 2 } });

    const row = document.querySelector('.dock .sendback');
    expect(row?.classList.contains('on'), 'the foreign take lit the vault row').toBe(false);
    expect(row?.querySelector('.tc'), 'the foreign take drew a card in the vault row').toBeNull();
  });

  /**
   * **A palette take ending on a record line draws once**, under the pin:
   * the composer notice behind the scrim is stood down while the palette holds
   * the line, typing dismisses it, and the marker clears for a foreign take.
   */
  it('draws a line outcome once in the palette and clears the marker', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);
    sayTake(wire, ENDED_EMPTY);

    const line = document.querySelector<HTMLElement>('.pal .pal-line');
    expect(line, 'the palette drew no line for the empty take').not.toBeNull();
    expect(line?.classList.contains('q'), 'the empty line lost its quiet tone').toBe(true);
    expect(line?.textContent, 'the empty line does not say what happened').toBe(
      'that was all filler \u{b7} nothing to insert',
    );
    expect(
      document.querySelector<HTMLElement>('.comp .notice')?.textContent ?? '',
      'the composer notice behind the palette repeated the sentence',
    ).not.toContain('that was all filler');

    typePalette('x');
    expect(
      document.querySelector('.pal .pal-line'),
      'typing did not dismiss the palette line',
    ).toBeNull();
    expect(
      document.querySelector<HTMLElement>('.comp .notice')?.textContent ?? '',
      'dismissing the palette line let it reappear behind the scrim',
    ).not.toContain('that was all filler');

    sayTake(wire, { dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 2 } });
    expect(
      document.querySelector('.pal .pin .tc'),
      'the foreign take drew in the palette after the line outcome',
    ).toBeNull();
    expect(paletteInput(), 'the palette search box did not stay').not.toBeNull();
  });

  /** The palette line is put away with the box it belonged to. */
  it('clears a palette line when the palette closes and reopens', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);
    sayTake(wire, ENDED_EMPTY);
    expect(
      document.querySelector('.pal .pal-line'),
      'precondition: the line is drawn',
    ).not.toBeNull();

    press('Escape');
    expect(palette(), 'Escape did not close the palette').toBeNull();
    openPalette();
    expect(
      document.querySelector('.pal .pal-line'),
      'the closed palette line came back on reopen',
    ).toBeNull();
  });

  /** The footer says what Escape does in the state the palette is in. */
  it('changes the footer hint while a palette take is live and restores it after', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    const footer = () => document.querySelector<HTMLElement>('.pal .pfoot');
    expect(footer()?.textContent ?? '', 'the idle footer lost its close hint').toContain(
      'Cmd+K or Esc closes',
    );
    expect(document.querySelector('.pal .pin .esc'), 'the Esc badge left the pin').not.toBeNull();

    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);

    expect(
      footer()?.textContent ?? '',
      'the footer did not say Escape cancels the live take',
    ).toContain('Esc cancels the take');
    expect(
      footer()?.textContent ?? '',
      'the footer still promised closing while a take was live',
    ).not.toContain('Cmd+K or Esc closes');

    const close = document.querySelector<HTMLElement>('.pal .pin .tc .x');
    if (close === null) throw new Error('the take card drew no way out');
    close.click();
    flushSync();
    sayTake(wire, ENDED_CANCELLED);
    expect(footer()?.textContent ?? '', 'the footer did not restore its close hint').toContain(
      'Cmd+K or Esc closes',
    );
  });

  /**
   * **Escape cancels a transcribing palette take** (AC13): the submitted take
   * is abandoned instead of letting the palette close under it.
   */
  it('cancels a transcribing palette take on Escape and leaves the palette open', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);
    paletteMic()?.click();
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          stops(wire.sent).some((stop) => stop['submit'] === true),
          'precondition: the take was submitted',
        ).toBe(true);
      },
      { timeout: 3000 },
    );
    sayTake(wire, { dictate_transcribing: { key: ORCHESTRATOR, generation: 1 } });

    press('Escape');

    const cancel = stops(wire.sent).find((stop) => stop['submit'] === false);
    expect(cancel, 'Escape did not cancel the transcribing palette take').toBeDefined();
    expect(cancel?.['key'], 'the cancel did not name the seat').toEqual(ORCHESTRATOR);
    expect(palette(), 'Escape closed the palette instead of cancelling the take').not.toBeNull();
  });

  /**
   * **A take that landed in the composer draft leaves the box free for the
   * next palette take**, which stamps its own destination and lands in the
   * palette search box.
   */
  it('takes a fresh palette take after a submitted one lands in the composer draft', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);
    paletteMic()?.click();
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          stops(wire.sent).some((stop) => stop['submit'] === true),
          'precondition: the first take was submitted',
        ).toBe(true);
      },
      { timeout: 3000 },
    );
    const scrim = document.querySelector<HTMLElement>('.pscrim');
    if (scrim === null) throw new Error('the palette drew no scrim');
    scrim.click();
    flushSync();
    sayTake(wire, ended('first words'));
    await vi.waitFor(
      () => {
        expect(composerField()?.value, 'the first take did not land in the composer draft').toBe(
          'first words',
        );
      },
      { timeout: 2000 },
    );

    openPalette();
    const input = paletteInput();
    if (input === null) throw new Error('the palette drew no input');
    expect(document.activeElement, 'precondition: the reopened palette input holds the caret').toBe(
      input,
    );
    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, { dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 2 } });
    sayTake(wire, ended('second words', false, 2));
    await vi.waitFor(
      () => {
        expect(paletteInput()?.value, 'the fresh take did not land in the palette').toBe(
          'second words',
        );
      },
      { timeout: 2000 },
    );
  });

  /**
   * **A busy microphone on the push-to-talk key with the palette open names
   * itself in the palette**, not in the composer notice behind the dialog.
   */
  it('draws a push-to-talk busy refusal while the palette is open as the palette line', async () => {
    const wire = live();
    seedStore(wire, OTHER);
    mountSession(wire, withSeat(OTHER), { route: currentRoute });
    const composerMic = document.querySelector<HTMLButtonElement>('.comp .line .mic');
    if (composerMic === null) throw new Error('the composer drew no mic');
    composerMic.click();
    flushSync();
    await opened();
    expect(
      wire.sent.filter((command) => command['dictate_stream'] !== undefined),
      'precondition: the take on the orchestrator seat is live',
    ).toHaveLength(1);

    openPalette();
    const row = [...document.querySelectorAll<HTMLButtonElement>('.pal .it')].find(
      (button) => button.querySelector('.nm')?.textContent?.trim() === 'other',
    );
    if (row === undefined) throw new Error('the palette listed no row for the other seat');
    row.click();
    flushSync();
    await vi.waitFor(
      () => {
        expect(location.pathname, 'the row did not move the route').toBe(
          '/session/TestOrg/proj/other',
        );
      },
      { timeout: 2000 },
    );
    flushSync();
    expect(
      stops(wire.sent).some((stop) => stop['submit'] === false),
      'moving seats cancelled the orchestrator take',
    ).toBe(false);

    openPalette();
    const input = paletteInput();
    if (input === null) throw new Error('the palette drew no input');
    input.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the palette input holds the caret').toBe(input);

    holdKey('keydown');
    holdKey('keyup');

    const line = document.querySelector<HTMLElement>('.pal .pal-line');
    expect(line, 'the palette drew no refusal line for the busy key press').not.toBeNull();
    expect(line?.classList.contains('bad'), 'the busy refusal lost its bad tone').toBe(true);
    expect(line?.textContent, 'the line does not name the microphone as busy').toContain(
      'the microphone is in use',
    );
    expect(
      document.querySelector<HTMLElement>('.comp .notice')?.textContent ?? '',
      'the composer notice behind the dialog took the palette refusal',
    ).not.toContain('the microphone is in use');
  });

  /** A silent capture says so in the palette's own take card. */
  it('draws the silent sentence in the palette take card', async () => {
    vi.useFakeTimers();
    try {
      const wire = live();
      mountSession(wire, offeredHome());
      openPalette();
      paletteMic()?.click();
      flushSync();
      await opened();
      wire.say({ kind: 'update', update: STARTED });
      vi.advanceTimersByTime(20);
      flushSync();
      mic.held.onFrame?.(new Uint8Array(641));
      flushSync();
      vi.advanceTimersByTime(SILENT_NOTICE_MS);
      flushSync();
      await opened();
      await opened();

      const card = document.querySelector<HTMLElement>('.pal .pin .tc');
      expect(card, 'the palette drew no take card').not.toBeNull();
      expect(card?.classList.contains('silent'), 'the card is not marked silent').toBe(true);
      expect(
        card?.querySelector('.silent')?.textContent ?? '',
        'the silent sentence is missing',
      ).toContain('nothing is coming through it');
    } finally {
      mic.held.onFrame = null;
      vi.useRealTimers();
    }
  });

  /**
   * **A record update while the next take opens does not redraw the old line.**
   * A palette take that ended on the filler line leaves that line on the
   * record; pressing the mic again arms over it, and a seat update arriving
   * before `dictate_started` re-hands the same line. It is the notice the arm
   * was set under, not the new take's outcome - routing it would clear the
   * palette's destination mark and leave the landed words to fall into the
   * hidden composer draft.
   */
  it('keeps a palette take over the stale line notice it was pressed over', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);
    sayTake(wire, ENDED_EMPTY);
    expect(
      document.querySelector('.pal .pal-line'),
      'precondition: the filler line is drawn in the palette',
    ).not.toBeNull();

    mic.held.gated = true;
    try {
      paletteMic()?.click();
      flushSync();
      sayTake(wire, { slash_commands_changed: { key: ORCHESTRATOR, commands: [] } });
      expect(
        document.querySelector('.pal .pal-line'),
        'the stale line was redrawn as the new take outcome',
      ).toBeNull();
      expect(
        document.querySelector<HTMLElement>('.comp .notice')?.textContent ?? '',
        'the old line reappeared in the composer behind the scrim',
      ).not.toContain('that was all filler');

      await vi.waitFor(
        () => {
          expect(
            document.querySelector('.pal .pin .tc'),
            'the palette pin drew no card while the new take opened',
          ).not.toBeNull();
        },
        { timeout: 2000 },
      );
      expect(
        document.querySelector<HTMLElement>('.pal .pfoot')?.textContent ?? '',
        'the footer did not say Escape cancels the opening take',
      ).toContain('Esc cancels the take');

      releaseOpen();
      await opened();
      expect(
        document.querySelector<HTMLElement>('.comp .notice')?.textContent ?? '',
        'the old line came back behind the scrim once the card drew',
      ).not.toContain('that was all filler');
      expect(
        wire.sent.filter((command) => command['dictate_stream'] !== undefined),
        'precondition: the released open started the new take',
      ).toHaveLength(2);
      sayTake(wire, { dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 2 } });

      paletteMic()?.click();
      flushSync();
      await vi.waitFor(
        () => {
          expect(
            stops(wire.sent).filter((stop) => stop['submit'] === true),
            'precondition: the second press submitted the take',
          ).toHaveLength(1);
        },
        { timeout: 3000 },
      );
      sayTake(wire, { dictate_transcribing: { key: ORCHESTRATOR, generation: 2 } });
      sayTake(wire, ended('fresh palette words', false, 2));
      await vi.waitFor(
        () => {
          expect(paletteInput()?.value, 'the words did not land in the palette query').toBe(
            'fresh palette words',
          );
        },
        { timeout: 2000 },
      );
      expect(
        document.querySelector<HTMLTextAreaElement>('[data-editor="composer"]')?.value ?? '',
        'the landed words fell into the composer draft',
      ).toBe('');
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
    }
  });

  /**
   * **A vault send-back take over a stale line notice keeps its mark.** The
   * previous take's line is still on the record when the note's mic is
   * pressed, and a seat update during the open must not route it into the
   * note's take line or clear the vault mark, or the new words would fall
   * into the hidden composer draft.
   */
  it('keeps a vault send-back take over the stale line notice it was pressed over', async () => {
    const wire = live();
    const VAULT_ID = '0192e1c0-0000-7000-8000-0000000000cc';
    mountSession(wire, offeredHome(), { data: { pending_asks: [vaultAsk()] } });
    buttonStarting('Send back with a note').click();
    flushSync();
    const noteMic = () => document.querySelector<HTMLButtonElement>('.dock .sendback .mic');
    noteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);
    noteMic()?.click();
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          stops(wire.sent).filter((stop) => stop['submit'] === true),
          'precondition: the first vault take was submitted',
        ).toHaveLength(1);
      },
      { timeout: 3000 },
    );
    sayTake(wire, { dictate_transcribing: { key: ORCHESTRATOR, generation: 1 } });
    sayTake(wire, ENDED_EMPTY);
    expect(
      document.querySelector<HTMLElement>('.dock .refusal')?.textContent ?? '',
      'precondition: the filler line is drawn on the vault card',
    ).toContain('that was all filler');

    mic.held.gated = true;
    try {
      noteMic()?.click();
      flushSync();
      sayTake(wire, { slash_commands_changed: { key: ORCHESTRATOR, commands: [] } });
      expect(
        document.querySelector('.dock .refusal'),
        'the stale line was redrawn as the new vault take outcome',
      ).toBeNull();
      await vi.waitFor(
        () => {
          expect(
            document.querySelector('.dock .sendback .tc'),
            'the vault send-back row drew no card while the new take opened',
          ).not.toBeNull();
        },
        { timeout: 2000 },
      );

      releaseOpen();
      await opened();
      sayTake(wire, { dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 2 } });
      noteMic()?.click();
      flushSync();
      await vi.waitFor(
        () => {
          expect(
            stops(wire.sent).filter((stop) => stop['submit'] === true),
            'precondition: the second press submitted the vault take',
          ).toHaveLength(2);
        },
        { timeout: 3000 },
      );
      sayTake(wire, { dictate_transcribing: { key: ORCHESTRATOR, generation: 2 } });
      sayTake(wire, ended('vault note words', false, 2));
      await vi.waitFor(
        () => {
          expect(
            document.querySelector<HTMLTextAreaElement>('.dock .sendback textarea')?.value,
            'the words did not land in the vault note',
          ).toBe('vault note words');
        },
        { timeout: 2000 },
      );

      sayTake(wire, { vault_ask_resolved: { key: ORCHESTRATOR, id: VAULT_ID } });
      expect(
        document.querySelector<HTMLTextAreaElement>('[data-editor="composer"]')?.value ?? '',
        'the landed vault words fell into the composer draft',
      ).toBe('');
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
    }
  });

  /**
   * **A dropped palette take leaves no claim on the next one.** A socket drop
   * mid-take takes the arm and the palette's destination mark; the record
   * settles with no take. Another caller's record take that follows must not
   * draw the palette card, and Escape must close the palette rather than send
   * that take a stop.
   */
  it('does not take a foreign record take after a socket drop mid-take', async () => {
    const { wire, move } = droppable(live());
    mountSession(wire, offeredHome());
    openPalette();
    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);
    expect(
      document.querySelector('.pal .pin .tc'),
      'precondition: the palette take card draws',
    ).not.toBeNull();

    moveStatus(move, 'connecting');
    expect(
      document.querySelector('.pal .pin .tc'),
      'the dropped take kept its palette card',
    ).toBeNull();
    expect(
      document.querySelector<HTMLElement>('.pal .pfoot')?.textContent ?? '',
      'the footer still claims the dropped take is live',
    ).not.toContain('Esc cancels the take');

    sayTake(wire, ENDED_CANCELLED);
    sayTake(wire, { dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 2 } });

    expect(
      document.querySelector('.pal .pin .tc'),
      "the palette drew another caller's card after the drop",
    ).toBeNull();
    const before = stops(wire.sent).length;
    press('Escape');
    expect(palette(), 'Escape did not close the palette').toBeNull();
    expect(stops(wire.sent).length, "closing the palette stopped another caller's take").toBe(
      before,
    );
  });

  /**
   * **A drop under a standing line notice still drops the destination mark.**
   * The record's notice is the previous take's line, not null, so the
   * empty-notice branch cannot run; clearing the mark here is the socket
   * drop's own job. A foreign record take that follows draws no palette card
   * and Escape closes the palette without sending it a stop.
   */
  it('does not take a foreign record take after a socket drop under a standing line notice', async () => {
    const { wire, move } = droppable(live());
    mountSession(wire, offeredHome());
    openPalette();
    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);
    sayTake(wire, ENDED_EMPTY);
    expect(
      document.querySelector('.pal .pal-line'),
      'precondition: the filler line stands on the record',
    ).not.toBeNull();

    mic.held.gated = true;
    try {
      paletteMic()?.click();
      flushSync();
      expect(
        wire.sent.filter((command) => command['dictate_stream'] !== undefined),
        'precondition: the gated open has not started the take yet',
      ).toHaveLength(1);
      releaseOpen();
      await opened();
      expect(
        wire.sent.filter((command) => command['dictate_stream'] !== undefined),
        'precondition: the released open started the take',
      ).toHaveLength(2);

      moveStatus(move, 'connecting');
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
    }

    sayTake(wire, { dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 2 } });
    expect(
      document.querySelector('.pal .pin .tc'),
      "the palette took another caller's take after the drop over a standing line",
    ).toBeNull();
    expect(
      document.querySelector<HTMLElement>('.pal .pfoot')?.textContent ?? '',
      'the footer claimed the foreign take was live',
    ).not.toContain('Esc cancels the take');
    const before = stops(wire.sent).length;
    press('Escape');
    expect(palette(), 'Escape did not close the palette').toBeNull();
    expect(stops(wire.sent).length, "closing the palette stopped another caller's take").toBe(
      before,
    );
  });

  /**
   * **An empty notice clears a destination mark whose arm is spent.** A
   * foreign carried landing on another surface spends the arm without placing
   * words here; the record then clears its take and notice. The
   * empty-notice branch is what drops the mark, so a foreign record take that
   * follows draws no palette card and Escape closes the palette without
   * sending it a stop.
   */
  it('does not take a foreign record take after a foreign carried landing spends the arm', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);
    expect(
      document.querySelector('.pal .pin .tc'),
      'precondition: the palette take card draws',
    ).not.toBeNull();

    land(wire.say, {
      kind: 'patch',
      subject: { session: ORCHESTRATOR },
      data: {
        composer: {
          take: null,
          notice: {
            kind: 'landed',
            text: 'foreign carried words',
            truncated: false,
            carried: true,
            generation: 1,
            surface: 'files',
          },
          machine: null,
        },
      },
    });
    expect(
      document.querySelector('.pal .pin .tc'),
      'precondition: the palette card still draws over the carried landing',
    ).not.toBeNull();

    sayTake(wire, ended('foreign words', false, 1));
    land(wire.say, {
      kind: 'patch',
      subject: { session: ORCHESTRATOR },
      data: { composer: { take: null, notice: null, machine: null } },
    });

    sayTake(wire, { dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 2 } });
    expect(
      document.querySelector('.pal .pin .tc'),
      "the palette took another caller's take after the empty notice cleared the mark",
    ).toBeNull();
    expect(
      document.querySelector<HTMLElement>('.pal .pfoot')?.textContent ?? '',
      'the footer claimed the foreign take was live',
    ).not.toContain('Esc cancels the take');
    const before = stops(wire.sent).length;
    press('Escape');
    expect(palette(), 'Escape did not close the palette').toBeNull();
    expect(stops(wire.sent).length, "closing the palette stopped another caller's take").toBe(
      before,
    );
  });

  /**
   * **The core's cancelled end drops the armed palette take's arm and its
   * destination mark.** Nothing lands for that take, so a later foreign
   * record take draws no palette card and closing the palette sends it no
   * stop.
   */
  it('does not take a foreign record take after the core cancels the armed palette take', async () => {
    const wire = live();
    mountSession(wire, offeredHome());
    openPalette();
    paletteMic()?.click();
    flushSync();
    await opened();
    sayTake(wire, STARTED);
    expect(
      document.querySelector('.pal .pin .tc'),
      'precondition: the palette take card draws',
    ).not.toBeNull();

    sayTake(wire, ENDED_CANCELLED);
    sayTake(wire, { dictate_started: { key: ORCHESTRATOR, floor_db: -50, generation: 2 } });

    expect(
      document.querySelector('.pal .pin .tc'),
      "the palette drew another caller's take after the cancelled end",
    ).toBeNull();
    expect(paletteInput(), 'the palette search box did not return').not.toBeNull();

    // The arm went with the cancelled take: a foreign landing does not ride it.
    sayTake(wire, ended('foreign words', false, 2));
    expect(composerField()?.value ?? '', 'a foreign landing rode the cancelled take arm').toBe('');
    expect(paletteInput()?.value ?? '', 'a foreign landing filled the palette search box').toBe('');
    expect(
      document.querySelector<HTMLElement>('.pal .pfoot')?.textContent ?? '',
      'the footer claimed a cancelled take was live',
    ).not.toContain('Esc cancels the take');
    const before = stops(wire.sent).length;
    press('Escape');
    expect(palette(), 'Escape did not close the palette').toBeNull();
    expect(stops(wire.sent).length, "closing the palette stopped another caller's take").toBe(
      before,
    );
  });
});

describe("the palette's peek hand-off", () => {
  /**
   * **Choosing the peek opens the rail with the keyboard in it.** The dock
   * behind the scrim is a hidden prompt; leaving focus on the body let the
   * dock's palette-close guard take it and steer the next keys at that prompt.
   */
  it('moves the keyboard to the rail and keeps the parked prompt unanswered', async () => {
    narrowWindow();
    try {
      const wire = live();
      mountSession(wire, offeredHome(), { data: { pending_asks: [questionAsk()] } });
      openPalette();
      typePalette('peek at the fleet');
      const input = paletteInput();
      if (input === null) throw new Error('the palette drew no input');
      keyOn(input, 'Enter');
      await opened();

      expect(
        document.querySelector('.session-page')?.className ?? '',
        'the peek did not open the rail',
      ).toContain('rail-open');
      expect(palette(), 'the peek left the palette up').toBeNull();
      const rail = document.querySelector<HTMLElement>('.rail.left');
      if (rail === null) throw new Error('the page drew no rail');
      const active = document.activeElement;
      expect(
        active instanceof Node && rail.contains(active),
        'the keyboard did not land inside the opened rail',
      ).toBe(true);
      expect(active, 'focus stayed on the page body').not.toBe(document.body);

      const before = wire.sent.length;
      if (active instanceof HTMLElement) {
        keyOn(active, 'Enter');
        keyOn(active, 'a');
      }
      expect(
        wire.sent.filter((command) => 'respond_question' in command),
        'a key on the rail answered the hidden prompt',
      ).toHaveLength(0);
      expect(wire.sent.length, 'a key on the rail sent something').toBe(before);
    } finally {
      delete (globalThis as { matchMedia?: unknown }).matchMedia;
    }
  });

  /**
   * **Closing the rail the peek opened returns the keyboard to its opener.**
   * The hand-off focuses the rail, and Escape closing it must not leave the
   * caret on the hidden aside or the page body.
   */
  it('returns focus to the opener when Escape closes the peeked rail', async () => {
    narrowWindow();
    try {
      const wire = live();
      mountSession(wire, offeredHome());
      const opener = document.querySelector<HTMLButtonElement>('.pal-btn');
      if (opener === null) throw new Error('the header drew no palette door');
      opener.focus();
      flushSync();
      expect(document.activeElement, 'precondition: the opener holds the caret').toBe(opener);

      openPalette();
      typePalette('peek at the fleet');
      const input = paletteInput();
      if (input === null) throw new Error('the palette drew no input');
      keyOn(input, 'Enter');
      await opened();
      expect(
        document.querySelector('.session-page')?.className ?? '',
        'the peek did not open the rail',
      ).toContain('rail-open');
      const rail = document.querySelector<HTMLElement>('.rail.left');
      if (rail === null) throw new Error('the page drew no rail');
      expect(
        document.activeElement instanceof Node && rail.contains(document.activeElement),
        'precondition: the keyboard is inside the opened rail',
      ).toBe(true);

      press('Escape');

      expect(
        document.querySelector('.session-page')?.className ?? '',
        'Escape did not close the rail',
      ).not.toContain('rail-open');
      expect(document.activeElement, 'closing the rail did not restore the opener').toBe(opener);
      expect(document.activeElement, 'focus was left on the page body').not.toBe(document.body);
      expect(
        document.activeElement instanceof Node && rail.contains(document.activeElement),
        'focus was left on the hidden rail',
      ).toBe(false);
      await vi.waitFor(
        () => {
          expect(
            (history.state as { forgeRail?: string } | null)?.forgeRail,
            'the rail entry was not consumed',
          ).toBeUndefined();
        },
        { timeout: 2000 },
      );
    } finally {
      delete (globalThis as { matchMedia?: unknown }).matchMedia;
    }
  });

  /**
   * **Back closing the rail returns the keyboard the same way** as Escape:
   * the popstate restore path restores the opener rather than leaving the
   * caret on the hidden aside.
   */
  it('returns focus to the opener when Back closes the peeked rail', async () => {
    narrowWindow();
    try {
      const wire = live();
      mountSession(wire, offeredHome());
      const opener = document.querySelector<HTMLButtonElement>('.pal-btn');
      if (opener === null) throw new Error('the header drew no palette door');
      opener.focus();
      flushSync();

      openPalette();
      typePalette('peek at the fleet');
      const input = paletteInput();
      if (input === null) throw new Error('the palette drew no input');
      keyOn(input, 'Enter');
      await opened();
      expect(
        document.querySelector('.session-page')?.className ?? '',
        'the peek did not open the rail',
      ).toContain('rail-open');
      const rail = document.querySelector<HTMLElement>('.rail.left');
      if (rail === null) throw new Error('the page drew no rail');

      history.back();
      await vi.waitFor(
        () => {
          expect(
            document.querySelector('.session-page')?.className ?? '',
            'Back did not close the rail',
          ).not.toContain('rail-open');
        },
        { timeout: 2000 },
      );
      flushSync();

      expect(document.activeElement, 'Back closing the rail did not restore the opener').toBe(
        opener,
      );
      expect(document.activeElement, 'focus was left on the page body').not.toBe(document.body);
      expect(
        document.activeElement instanceof Node && rail.contains(document.activeElement),
        'focus was left on the hidden rail',
      ).toBe(false);
    } finally {
      delete (globalThis as { matchMedia?: unknown }).matchMedia;
    }
  });

  /**
   * **A rail opened by the pane door is not a hand-off.** Closing it with
   * Escape leaves the keyboard where the reader had it.
   */
  it('leaves focus alone when Escape closes a rail opened by the pane door', () => {
    narrowWindow();
    try {
      const wire = live();
      mountSession(wire, offeredHome());
      const door = document.querySelector<HTMLButtonElement>('.rail-btn');
      if (door === null) throw new Error('the header drew no pane door');
      door.focus();
      flushSync();
      door.click();
      flushSync();
      expect(
        document.querySelector('.session-page')?.className ?? '',
        'the pane door did not open the rail',
      ).toContain('rail-open');
      expect(document.activeElement, 'the pane door lost the caret on opening').toBe(door);

      press('Escape');

      expect(
        document.querySelector('.session-page')?.className ?? '',
        'Escape did not close the rail',
      ).not.toContain('rail-open');
      expect(document.activeElement, 'closing a non-handoff rail moved the caret').toBe(door);
    } finally {
      delete (globalThis as { matchMedia?: unknown }).matchMedia;
    }
  });

  /**
   * **A detached opener lands focus on the fallback**, never on the body or
   * the hidden rail.
   */
  it('lands on the composer fallback when the handoff opener is detached', async () => {
    narrowWindow();
    try {
      const wire = live();
      mountSession(wire, offeredHome());
      const stray = document.createElement('button');
      stray.type = 'button';
      stray.textContent = 'stray opener';
      document.body.append(stray);
      stray.focus();
      flushSync();

      openPalette();
      typePalette('peek at the fleet');
      const input = paletteInput();
      if (input === null) throw new Error('the palette drew no input');
      keyOn(input, 'Enter');
      await opened();
      expect(
        document.querySelector('.session-page')?.className ?? '',
        'the peek did not open the rail',
      ).toContain('rail-open');

      stray.remove();
      press('Escape');

      expect(
        document.querySelector('.session-page')?.className ?? '',
        'Escape did not close the rail',
      ).not.toContain('rail-open');
      const fallback = composerField();
      expect(fallback, 'the page drew no composer field to fall back to').not.toBeNull();
      expect(document.activeElement, 'closing the rail did not land on the fallback').toBe(
        fallback,
      );
      expect(document.activeElement, 'focus was left on the page body').not.toBe(document.body);
      const rail = document.querySelector<HTMLElement>('.rail.left');
      expect(
        rail !== null &&
          document.activeElement instanceof Node &&
          rail.contains(document.activeElement),
        'focus was left on the hidden rail',
      ).toBe(false);
    } finally {
      delete (globalThis as { matchMedia?: unknown }).matchMedia;
    }
  });

  /**
   * **With the composer field absent, the dock's own field is the fallback.**
   * A prompt holds the slot, and a detached opener's hand-off close lands on
   * the dock field rather than the body or the hidden rail.
   */
  it('lands on the dock field when the composer field is absent', async () => {
    narrowWindow();
    try {
      const wire = live();
      mountSession(wire, offeredHome(), { data: { pending_asks: [questionAsk()] } });
      expect(composerField(), 'precondition: the composer field is absent').toBeNull();
      const stray = document.createElement('button');
      stray.type = 'button';
      stray.textContent = 'stray opener';
      document.body.append(stray);
      stray.focus();
      flushSync();

      openPalette();
      typePalette('peek at the fleet');
      const input = paletteInput();
      if (input === null) throw new Error('the palette drew no input');
      keyOn(input, 'Enter');
      await opened();
      expect(
        document.querySelector('.session-page')?.className ?? '',
        'the peek did not open the rail',
      ).toContain('rail-open');

      stray.remove();
      press('Escape');

      expect(
        document.querySelector('.session-page')?.className ?? '',
        'Escape did not close the rail',
      ).not.toContain('rail-open');
      const dockField = document.querySelector<HTMLElement>('[data-editor="dock"]');
      expect(dockField, 'the dock drew no field to fall back to').not.toBeNull();
      expect(document.activeElement, 'closing the rail did not land on the dock field').toBe(
        dockField,
      );
      expect(document.activeElement, 'focus was left on the page body').not.toBe(document.body);
    } finally {
      delete (globalThis as { matchMedia?: unknown }).matchMedia;
    }
  });

  /**
   * **With the composer and dock fields absent, an open send-back note's
   * editor takes the fallback before the header's chip.** The note is the
   * text box the reader was typing into, so closing the rail returns the
   * keyboard there rather than to the header.
   */
  it('lands on the send-back note editor when the composer field is absent', async () => {
    narrowWindow();
    try {
      const wire = live();
      mountSession(wire, offeredHome(), { data: { pending_asks: [slackDraftAsk()] } });
      buttonStarting('Send back with feedback').click();
      flushSync();
      expect(composerField(), 'precondition: the composer field is absent').toBeNull();
      expect(
        document.querySelector('[data-editor="dock"]'),
        'precondition: no dock field',
      ).toBeNull();
      const note = document.querySelector<HTMLTextAreaElement>('[data-editor="feedback"]');
      expect(note, 'precondition: the send-back note is open').not.toBeNull();
      const stray = document.createElement('button');
      stray.type = 'button';
      stray.textContent = 'stray opener';
      document.body.append(stray);
      stray.focus();
      flushSync();

      openPalette();
      typePalette('peek at the fleet');
      const input = paletteInput();
      if (input === null) throw new Error('the palette drew no input');
      keyOn(input, 'Enter');
      await opened();
      expect(
        document.querySelector('.session-page')?.className ?? '',
        'the peek did not open the rail',
      ).toContain('rail-open');

      stray.remove();
      press('Escape');

      expect(
        document.querySelector('.session-page')?.className ?? '',
        'Escape did not close the rail',
      ).not.toContain('rail-open');
      expect(document.activeElement, 'closing the rail did not land on the send-back note').toBe(
        note,
      );
      expect(document.activeElement, 'focus was left on the page body').not.toBe(document.body);
    } finally {
      delete (globalThis as { matchMedia?: unknown }).matchMedia;
    }
  });

  /**
   * **A send-back note under a covered ask body is not a candidate.** The
   * reader's own draft has swapped the ask body out (`display: none`), so the
   * note's editor is still in the DOM while a browser refuses focus to it.
   * With a composer take holding the field, the fallback skips the hidden
   * note and lands on the header's always-present chip.
   */
  it('lands on the header chip when the send-back note is covered and no editor is drawn', async () => {
    narrowWindow();
    try {
      const wire = live();
      mountSession(wire, offeredHome());
      const composer = composerField();
      if (composer === null) throw new Error('the composer drew no field');
      composer.value = 'a draft';
      composer.dispatchEvent(new Event('input', { bubbles: true }));
      flushSync();

      // The slack send-back ask lands on the dock while the reader's draft waits.
      sayTake(wire, {
        slack_post_pending: { key: ORCHESTRATOR, draft: requestOf(slackDraftAsk()) },
      });
      buttonStarting('Send back with feedback').click();
      flushSync();
      const draftChip = document.querySelector<HTMLElement>('[data-draft]');
      if (draftChip === null) throw new Error('the row drew no draft chip');
      draftChip.click();
      flushSync();
      expect(
        document.querySelector('.ask-body.covered'),
        "precondition: the reader's draft covers the ask body",
      ).not.toBeNull();
      const note = document.querySelector<HTMLTextAreaElement>('[data-editor="feedback"]');
      expect(note, 'precondition: the send-back note is open').not.toBeNull();
      expect(
        note?.closest('.ask-body.covered') ?? null,
        'precondition: the note sits under the covered ask body',
      ).not.toBeNull();

      // A composer take holds the field: the composer editor is not drawn.
      holdKey('keydown');
      await opened();
      expect(composerField(), 'precondition: the composer field is absent').toBeNull();
      expect(
        document.querySelector('[data-editor="dock"]'),
        'precondition: no dock field',
      ).toBeNull();

      const stray = document.createElement('button');
      stray.type = 'button';
      stray.textContent = 'stray opener';
      document.body.append(stray);
      stray.focus();
      flushSync();

      openPalette();
      typePalette('peek at the fleet');
      const input = paletteInput();
      if (input === null) throw new Error('the palette drew no input');
      keyOn(input, 'Enter');
      await opened();
      expect(
        document.querySelector('.session-page')?.className ?? '',
        'the peek did not open the rail',
      ).toContain('rail-open');

      stray.remove();
      const scrim = document.querySelector<HTMLElement>('.session-page .scrim');
      if (scrim === null) throw new Error('the page drew no scrim to close the rail with');
      scrim.click();
      flushSync();

      expect(
        document.querySelector('.session-page')?.className ?? '',
        'the scrim did not close the rail',
      ).not.toContain('rail-open');
      const chip = document.querySelector<HTMLElement>('.session-page .needchip');
      expect(chip, 'the header drew no always-present chip to fall back to').not.toBeNull();
      expect(document.activeElement, 'closing the rail did not land on the header chip').toBe(chip);
      expect(document.activeElement, 'the hidden send-back note took the keyboard').not.toBe(note);
    } finally {
      delete (globalThis as { matchMedia?: unknown }).matchMedia;
    }
  });

  /**
   * **With neither field drawn, the header's always-present chip takes the
   * fallback.** The chip exists at fine and coarse pointers, so focus never
   * settles on the body or the hidden rail.
   */
  it('lands on the header chip when neither field is drawn', async () => {
    narrowWindow();
    try {
      const wire = live();
      const ask = permissionAsk('tu-p', {
        options: [
          { option_id: 'opt-allow', name: 'Allow', kind: 'allow', action: { kind: 'allow' } },
          { option_id: 'opt-deny', name: 'Deny', kind: 'deny', action: { kind: 'deny' } },
        ],
      });
      mountSession(wire, offeredHome(), { data: { pending_asks: [ask] } });
      expect(composerField(), 'precondition: the composer field is absent').toBeNull();
      expect(
        document.querySelector('[data-editor="dock"]'),
        'precondition: no dock field',
      ).toBeNull();
      const stray = document.createElement('button');
      stray.type = 'button';
      stray.textContent = 'stray opener';
      document.body.append(stray);
      stray.focus();
      flushSync();

      openPalette();
      typePalette('peek at the fleet');
      const input = paletteInput();
      if (input === null) throw new Error('the palette drew no input');
      keyOn(input, 'Enter');
      await opened();
      expect(
        document.querySelector('.session-page')?.className ?? '',
        'the peek did not open the rail',
      ).toContain('rail-open');

      stray.remove();
      press('Escape');

      expect(
        document.querySelector('.session-page')?.className ?? '',
        'Escape did not close the rail',
      ).not.toContain('rail-open');
      const chip = document.querySelector<HTMLElement>('.session-page .needchip');
      expect(chip, 'the header drew no always-present chip to fall back to').not.toBeNull();
      expect(document.activeElement, 'closing the rail did not land on the header chip').toBe(chip);
      expect(document.activeElement, 'focus was left on the page body').not.toBe(document.body);
      const rail = document.querySelector<HTMLElement>('.rail.left');
      expect(
        rail !== null &&
          document.activeElement instanceof Node &&
          rail.contains(document.activeElement),
        'focus was left on the hidden rail',
      ).toBe(false);
    } finally {
      delete (globalThis as { matchMedia?: unknown }).matchMedia;
    }
  });

  /**
   * **A hand-off rail closed once the layout became the column does not keep
   * its hand-off.** A later rail opened and closed by another door must not
   * steal focus through that spent opener.
   */
  it('does not let a handoff closed while columned steal focus on a later rail close', async () => {
    const windowSize = resizableWindow(true);
    try {
      const wire = live();
      mountSession(wire, offeredHome());
      const opener = document.querySelector<HTMLButtonElement>('.pal-btn');
      if (opener === null) throw new Error('the header drew no palette door');
      opener.focus();
      flushSync();
      openPalette();
      typePalette('peek at the fleet');
      const input = paletteInput();
      if (input === null) throw new Error('the palette drew no input');
      keyOn(input, 'Enter');
      await opened();
      expect(
        document.querySelector('.session-page')?.className ?? '',
        'the peek did not open the rail',
      ).toContain('rail-open');

      // The layout becomes the column while the hand-off rail stands.
      windowSize.set(false);
      expect(
        document.querySelector('.session-page')?.className ?? '',
        'the rail did not fold to the column',
      ).toContain('rail-static');
      press('Escape');
      expect(
        document.querySelector('.session-page')?.className ?? '',
        'Escape did not close the rail',
      ).not.toContain('rail-open');
      await vi.waitFor(
        () => {
          expect(
            (history.state as { forgeRail?: string } | null)?.forgeRail,
            'the rail entry was not consumed',
          ).toBeUndefined();
        },
        { timeout: 2000 },
      );
      flushSync();

      // Back to the overlay layout: the pane door opens the rail with the
      // caret on the door, and closing it must leave the caret there.
      windowSize.set(true);
      const door = document.querySelector<HTMLButtonElement>('.rail-btn');
      if (door === null) throw new Error('the header drew no pane door');
      door.focus();
      flushSync();
      door.click();
      flushSync();
      expect(
        document.querySelector('.session-page')?.className ?? '',
        'the pane door did not open the rail',
      ).toContain('rail-open');
      press('Escape');
      expect(
        document.querySelector('.session-page')?.className ?? '',
        'Escape did not close the rail',
      ).not.toContain('rail-open');
      expect(document.activeElement, 'a spent hand-off stole focus on a later rail close').toBe(
        door,
      );
    } finally {
      windowSize.restore();
    }
  });
});
