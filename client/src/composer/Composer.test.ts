// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { hideBrowser, showBrowser } from '../browser/link';
import { openSurface, selectTab, surface } from '../browser/surface.svelte';
import { repoPath } from '../repo';
import { handOff, surface as terminalSurface } from '../terminal/surface.svelte';
import { selectorMembers } from '../testing/css';
import { baseRule, RAW_SHEET, sheetRule } from '../testing/sheet';
// One frame shared with forge-server's decode test, so the dock's literal and
// the Rust decoder cannot drift into different nesting.
import vaultAnswerFrames from './vault-answer-frames.json';

/**
 * **The shell's clipboard, mockable so the landing's shell path is exercised
 * here.** A Composer case that only stubs `navigator.clipboard` cannot see
 * the path the desktop takes.
 */
const { pluginWrite } = vi.hoisted(() => ({ pluginWrite: vi.fn() }));
vi.mock('@tauri-apps/plugin-clipboard-manager', () => ({ writeText: pluginWrite }));

/**
 * The popover's virtualiser is a stub here, as it is in
 * `AutocompletePopover.test.ts`: `virtua` measures through APIs jsdom does not
 * implement, and these cases are about the box and the keys rather than the
 * window the list scrolls in.
 */
vi.mock('virtua/svelte', async () => {
  const { default: Virtualizer } = await import('./VirtualizerStub.svelte');
  const { default: VList } = await import('../chat/testing/List.svelte');
  return { Virtualizer, VList };
});

/**
 * The shell's own door, mock-able so both halves of Open's claim are testable
 * here: outside the shell the real one answers a reason, which only ever
 * proved the could-not line.
 */
vi.mock('../browser/link', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../browser/link')>();
  return {
    ...actual,
    // jsdom is not the shell: the surface gates would answer "not the
    // client" and the takeover's tests would never see their bar. The store
    // and the shell's own doors are mocked below on that basis.
    canAttach: vi.fn(() => true),
    drawsSurface: vi.fn(() => true),
    // No window in tests: the shell's raise answers the reason it could not
    // land, or null when it did. The default takes it as landing; a case
    // that wants the failure resolves the reason instead.
    showBrowser: vi.fn(() => Promise.resolve({ profile: 'example', tab: 2 })),
    hideBrowser: vi.fn(() => Promise.resolve(true)),
  };
});

/**
 * A microphone that opens without an audio stack.
 *
 * jsdom has no `getUserMedia`, and these cases are about the key, the
 * dispatch and the record rather than the audio: what the microphone DOES
 * with the frames is `capture.test.ts`'s and `take.test.ts`'s, and what it
 * costs to open one is nobody's here.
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
    /**
     * Open at once, or wait for `held.release()` while gated - or reject
     * outright while `held.refuse`, which is the permission the reader
     * refused.
     */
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

vi.mock('./mic', () => ({
  Microphone: { open: mic.open },
  // A walk a case drives: `mockResolvedValueOnce`/`mockRejectedValueOnce`.
  inputs: vi.fn((): Promise<unknown[]> => Promise.resolve([])),
  inputLine: (): string => 'the inputs could not be listed \u{b7} try again',
  // The cause readers live in the shell, and jsdom has no shell: a silent
  // capture's row draws the generic line here, which is the browser's own case.
  micSilence: (): Promise<null> => Promise.resolve(null),
  silenceCause: (): null => null,
}));

import FilePrompt from '../components/FilePrompt.svelte';
import Harness from './Harness.svelte';
import { encodeFrame } from './capture.svelte';
import Chat from '../chat/Chat.svelte';
import { conversationsFor } from '../chat/conversations';
import type { Chat as ChatStore } from '../chat/conversation';
import Queue from '../chat/Queue.svelte';
import type { Connection } from '../socket';
import { Stores } from '../stores';
import { echoes, type PendingSend } from '../chat/echoes.svelte';
import { NO_WORD_AFTER_MS } from '../chat/queue';
import { pinnedRow } from '../chat/pinnedRow.svelte';
import type { TurnInfo } from '../chat/units';
import { boxKey } from './box.svelte';
import { modelsWire } from '../models/testing';
import { subjectKey, type ServerMessage, type Subject } from '../protocol';
import { DEFAULT_AXES, type DictateAxes } from '../session/wire';
import { resetVoices } from '../voice/registry';
import {
  browserHandOffAsk,
  documentHandOffAsk,
  permissionAsk,
  questionAsk,
  record,
  seatRead,
  settingsWriteAsk,
  SLOT,
  slackDraftAsk,
  take,
  terminalHandOffAsk,
  vaultAsk,
  vaultBatchAsk,
  wire,
  type Wire,
} from './testing';
import { DEFAULT_SETTINGS, type SessionSlot } from '../wire/types';
import { axesFor, deviceFor, MODES, rememberAxes, rememberDevice, VOICE } from './dictation';
import { inputs } from './mic';
import { MAX_IMAGE_BYTES } from './paste';
import { setPlatform } from '../platform';
import { fakePlatform } from '../platform/testing';
import { tauriPlatform } from '../platform/tauri';
import { DRAIN_MS, FLUSH_SETTLE_MS, type MicSource } from './take';
import { SILENT_NOTICE_MS } from './dictate.svelte';
import { TRUNCATED, type ComposerProps, type ComposerRecord, type SeatRead } from './view';

/**
 * A submitted take's release, past its drain.
 *
 * The release holds the capture open for the drain window and asks the
 * worklet for what it still holds, and only then sends the stop - so a case
 * that reads what went on the wire after a release advances the clock first.
 */
function settle(): void {
  vi.advanceTimersByTime(DRAIN_MS + FLUSH_SETTLE_MS + 10);
}

/** Everything the page is drawing, as a reader reads it. */
const drawn = () => document.body.textContent ?? '';

/** The box's field, which every state but a dock and a blocked box draws. */
function field(): HTMLTextAreaElement {
  const found = document.querySelector('textarea');
  if (!(found instanceof HTMLTextAreaElement)) {
    throw new Error('the composer is not drawing its field');
  }
  return found;
}

/** The held draft's send-back field, which the card draws under its verbs. */
function feedbackBox(): HTMLTextAreaElement {
  const found = document.querySelector('.dock .sendback textarea');
  if (!(found instanceof HTMLTextAreaElement)) {
    throw new Error('the dock drew no send-back field');
  }
  return found;
}

/** The send-back row's field by its surface's name, which both Slack and the vault note use. */
function sendBackBox(): HTMLTextAreaElement {
  return feedbackBox();
}

/** Type into the send-back field, as the browser delivers it. */
function writeFeedback(text: string): void {
  const box = feedbackBox();
  box.value = text;
  box.dispatchEvent(new Event('input', { bubbles: true }));
  flushSync();
}

/** Pretend this page runs inside the shell, so the plugin path is taken. */
function inShell(on: boolean): void {
  const held = window as unknown as Record<string, unknown>;
  if (on) held['__TAURI_INTERNALS__'] = {};
  else delete held['__TAURI_INTERNALS__'];
  setPlatform(null);
}

/** The clipboard jsdom does not carry, where a case wants one. */
function clipboard(write: (text: string) => Promise<void>): ReturnType<typeof vi.fn> {
  const stub = vi.fn(write);
  // **The clipboard is added, not the navigator replaced.** The page reads
  // `navigator.platform` to decide its key substitutions, and a whole-object
  // stub would take that away with jsdom's clipboard-less one.
  Object.defineProperty(navigator, 'clipboard', {
    configurable: true,
    value: { writeText: stub },
  });
  return stub;
}

/** The verb inside the send-back row, which is not one of the card's acts. */
function sendBackAction(): HTMLButtonElement {
  const found = document.querySelector('.dock .sendback button');
  if (!(found instanceof HTMLButtonElement)) {
    throw new Error('the send-back row drew no verb');
  }
  return found;
}

/** Press a key with modifiers on whatever holds the keyboard. */
function pressWith(key: string, init: KeyboardEventInit): KeyboardEvent {
  const target = document.activeElement;
  if (!(target instanceof HTMLElement)) throw new Error('nothing holds the keyboard');
  const event = new KeyboardEvent('keydown', {
    key,
    bubbles: true,
    cancelable: true,
    ...init,
  });
  target.dispatchEvent(event);
  flushSync();
  return event;
}

/** Type into the box, as a reader does - the value is the browser's, the state is ours. */
function type(text: string): void {
  const box = field();
  box.value = text;
  box.dispatchEvent(new Event('input', { bubbles: true }));
  flushSync();
}

/**
 * Press a key on whatever holds the keyboard, which the box and the dock take
 * turns at - a real key goes to the focused element, and a dock that nothing
 * focuses is a dock whose keys do nothing.
 */
function press(key: string): void {
  const target = document.activeElement;
  if (!(target instanceof HTMLElement)) throw new Error('nothing holds the keyboard');
  target.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
  flushSync();
}

/**
 * The bound key's own event, as the browser delivers it.
 *
 * jsdom reports no platform, so the box takes the non-mac substitution: the
 * right Control key is what Cmd's equivalent is where there is no Cmd.
 */
function key(code: string, kind: 'keydown' | 'keyup', repeat = false): void {
  window.dispatchEvent(new KeyboardEvent(kind, { code, repeat, bubbles: true, cancelable: true }));
  flushSync();
}

/**
 * Let a take's start settle.
 *
 * Opening the microphone is a promise - the browser's permission round trip -
 * and the command goes once it resolves, so a test that read the wire on the
 * same tick would see a take that had not started.
 */
async function opened(): Promise<void> {
  for (let turn = 0; turn < 4; turn += 1) await Promise.resolve();
  flushSync();
}

let app: Record<string, unknown> | null = null;
let second: Record<string, unknown> | null = null;
let promptApp: Record<string, unknown> | null = null;

/** Unmount what a case mounted and reset the state that outlives a component. */
function resetCase(): void {
  if (app !== null) void unmount(app);
  if (second !== null) void unmount(second);
  if (promptApp !== null) void unmount(promptApp);
  app = null;
  second = null;
  promptApp = null;
  // **`mockClear` is not enough here**: it drops the call history but keeps
  // both an unconsumed `mockResolvedValueOnce` and a persistent implementation,
  // so either would decide the next case's open or lower. Both doors are reset
  // and re-armed with the defaults the module mock declares.
  vi.mocked(showBrowser).mockReset();
  vi.mocked(showBrowser).mockImplementation(() => Promise.resolve({ profile: 'example', tab: 2 }));
  vi.mocked(hideBrowser).mockReset();
  vi.mocked(hideBrowser).mockImplementation(() => Promise.resolve(true));
  document.body.innerHTML = '';
  // The pending send outlives the page that drew it, so a case that leaves one
  // behind would hand it to the next.
  echoes.clearSeat(boxKey(SLOT));
  echoes.clearSeat(boxKey(ELSEWHERE));
  // The voice registry outlives a component, so a case's cached voice and
  // its pending release would otherwise decide the next case's switch.
  resetVoices();
  // A clipboard a case stubbed is jsdom's no longer: the next case's landing
  // would write into a spy the case before still owns. The shell marker is
  // the same kind of state: left set, it hands the next case's landings to
  // the plugin path.
  vi.unstubAllGlobals();
  delete (navigator as unknown as { clipboard?: unknown }).clipboard;
  inShell(false);
  pluginWrite.mockClear();
  // The terminal surface's refusal outlives a mount too, and a case that
  // leaves one behind would decide the next case's bar.
  terminalSurface.control_reason = null;
  // The surface store is the page's own state; each case starts with nothing
  // open, exactly as a fresh page does - and with no seat, tab or ask left
  // from the case before it.
  surface.phase = 'closed';
  surface.profile = null;
  surface.reason = null;
  surface.id = null;
  surface.tab = null;
  surface.seat = null;
  surface.tabs = null;
  surface.attachedProfile = null;
  surface.viewer = null;
  surface.controller = null;
  surface.nav = { can_back: false, can_forward: false };
}

afterEach(() => {
  resetCase();
});

/** The most recent send a seat is waiting on, which the pile draws. */
function echoAt(slot: SessionSlot): PendingSend | undefined {
  return echoes.of(boxKey(slot)).at(-1);
}

/** The harness's own state, which a test sets the way a page would re-render it. */
interface Page {
  record: ComposerRecord;
  seat: SeatRead;
  /** The seat the page is showing, which moves with the record as a reader does. */
  slot: SessionSlot;
  /** Whether the seat's page is still out, which the composer holds for. */
  reading: boolean;
}

function pageOf(instance: Record<string, unknown>): Page {
  const held = instance['page'];
  if (held === null || typeof held !== 'object') throw new Error('the harness exposed no props');
  return held as Page;
}

function open(over: Partial<ComposerProps> = {}, on?: Wire) {
  const shared = on ?? wire();
  app = mount(Harness, {
    target: document.body,
    props: { wire: shared, initial: over, dictation: over.dictation ?? false },
  });
  flushSync();
  return {
    page: pageOf(app),
    sent: shared.sent,
    say: (message: ServerMessage) => shared.say(message),
  };
}

/**
 * Mount the web page's file prompt over the page, as the browser takeover
 * opens it: a modal dialog that takes the keyboard when it mounts.
 */
function openPrompt(): { closed: () => number } {
  let closed = 0;
  promptApp = mount(FilePrompt, {
    target: document.body,
    props: {
      id: 7,
      multiple: false,
      onpick: () => {},
      oncancel: () => {
        closed += 1;
      },
    },
  });
  flushSync();
  return { closed: () => closed };
}

/**
 * A modal dialog with no key handler of its own: the bare `aria-modal`
 * marker the composer's Escape handlers stand down for.
 */
function bareModal(): void {
  const modal = document.createElement('div');
  modal.setAttribute('role', 'dialog');
  modal.setAttribute('aria-modal', 'true');
  document.body.append(modal);
}

/** The phone and the desktop: two composers, one seat, one connection. */
function openBoth(over: Partial<ComposerProps> = {}) {
  const shared = wire();
  const one = open(over, shared);
  second = mount(Harness, {
    target: document.body,
    props: { wire: shared, initial: over, dictation: over.dictation ?? false },
  });
  flushSync();
  return {
    shared,
    one,
    other: {
      page: pageOf(second),
      sent: shared.sent,
      say: (message: ServerMessage) => shared.say(message),
    },
  };
}

/** A record whose composer holds what a case wants it to. */
function withNotice(
  notice: unknown,
  held: Record<string, unknown> | null = null,
  slot: SessionSlot = SLOT,
): ComposerRecord {
  return record({ slot, composer: { take: held, notice, machine: null } });
}

/** A take that landed, as the core sends one: the words, and whether they were cut. */
const LANDED = { kind: 'landed', text: 'push it once CI is green', truncated: false };

/** A seat that is not the one under test, which is the one a reader moves to. */
const ELSEWHERE: SessionSlot = { org: 'Busytools', project: 'forge', label: 'other' };

/** Send what is in the box, as the reader's Enter does. */
function sendBox(): void {
  field().dispatchEvent(
    new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
  );
  flushSync();
}

/**
 * Let a send's crossing answer.
 *
 * The box empties and the echo posts when the transport answers that the
 * frame left (#3072), which is one microtask after a fire-and-forget dispatch
 * on the live transports. A vault answer awaits its crossing inside a
 * component, where the script's own transpilation spends a few turns before
 * its continuation runs, so this settles over several - the same bound the
 * dock's own vault suite uses - and then flushes.
 */
async function crossed(): Promise<void> {
  for (let turn = 0; turn < 6; turn += 1) await Promise.resolve();
  flushSync();
}

/** The frame a turn opens with, which is where the core says a turn is in flight. */
function openTurn(): Record<string, unknown> {
  return { type: 'system', subtype: 'init', session_id: 's' };
}

/**
 * Begin a take in THIS composer's own box, as its push-to-talk key does - what
 * arms its landing - show it on the record, and let the core's own word end
 * it, so the box a take was drawing is a box again.
 *
 * The press is what makes the take this page's own: the landing's notice is
 * the seat's and reaches every client that reads the record, so the arm has to
 * come from this page's own capture rather than from what the record shows.
 */
async function beginTake(
  harness: { page: { record: ComposerRecord }; say: (message: ServerMessage) => void },
  seat: SessionSlot = SLOT,
  generation = 1,
): Promise<void> {
  key('ControlRight', 'keydown');
  await opened();
  // A tap's release keeps the take recording, so the press in flight is done
  // with and the next press begins rather than being swallowed.
  key('ControlRight', 'keyup');
  showTake(harness);
  endTake(harness, seat, generation);
}

/**
 * The same on ONE client of a two-client pair, through its own mic.
 *
 * The key is a window event: with both clients mounted one press would begin
 * a take on each, and the pair's whole subject is the take exactly one of
 * them began.
 */
async function beginTakeOn(
  at: number,
  harness: { page: { record: ComposerRecord }; say: (message: ServerMessage) => void },
  seat: SessionSlot = SLOT,
  generation = 1,
): Promise<void> {
  const button = [...document.querySelectorAll('.mic')][at];
  if (!(button instanceof HTMLElement)) throw new Error(`the client at ${String(at)} drew no mic`);
  button.click();
  await opened();
  showTake(harness);
  endTake(harness, seat, generation);
}

/** The record a begun take leaves: the seat's composer showing it. */
function showTake(
  harness: { page: { record: ComposerRecord } },
  over: Record<string, unknown> = {},
): void {
  const held = harness.page.record;
  const composer = typeof held.composer === 'object' && held.composer !== null ? held.composer : {};
  harness.page.record = { ...held, composer: { ...composer, take: take(over), notice: null } };
  flushSync();
}

/**
 * The core's own start frame for a take: the server always sends a take's
 * `dictate_started` before its `dictate_ended`, and the local capture only
 * takes that end as its own once the start named its generation.
 */
function startTake(
  harness: { say: (message: ServerMessage) => void },
  generation = 1,
  seat: SessionSlot = SLOT,
): void {
  harness.say({
    kind: 'update',
    update: { dictate_started: { key: seat, floor_db: -50, generation } },
  });
  flushSync();
}

/**
 * The core's own word ends the take, as it does when one lands.
 *
 * The outcome is the core's own shape, externally tagged with what the take
 * produced. The words in it are nobody's here - each case asserts on the
 * landing it hands over itself - but the frame is the one the core sends, and
 * it follows this take's own start frame as the server's does.
 */
function endTake(
  harness: { say: (message: ServerMessage) => void },
  seat: SessionSlot = SLOT,
  generation = 1,
): void {
  startTake(harness, generation, seat);
  harness.say({
    kind: 'update',
    update: {
      dictate_ended: {
        key: seat,
        outcome: { landed: { text: 'the words', truncated: false } },
        generation,
      },
    },
  });
  flushSync();
}

/** Both clients' boxes, in mount order, which is one field per composer. */
function bothFields(): HTMLTextAreaElement[] {
  return [...document.querySelectorAll('textarea')].map((found) => {
    if (!(found instanceof HTMLTextAreaElement)) throw new Error('a box drew no field');
    return found;
  });
}

/**
 * One question of a batch, with its options named for the question they belong
 * to.
 *
 * Distinct ids per question because the wire's are positional: a stale one from
 * question one is a valid id for question two's same row, which is what makes
 * carrying it over silent rather than rejected.
 */
function oneOf(ids: string[], index: number): unknown {
  return questionAsk(
    'tu-q',
    {
      multi_select: true,
      options: ids.map((optionId, at) => ({
        option_id: optionId,
        label: `Row ${String(at + 1)}`,
        description: null,
        preview: null,
      })),
    },
    index,
    2,
  );
}

/** Every option row the page is drawing, in order. */
function options(): HTMLElement[] {
  return [...document.querySelectorAll('.opt')].map((row) => {
    if (!(row instanceof HTMLElement)) throw new Error('an option row is not an element');
    return row;
  });
}

/** A held post's verb, or a permission's action: both are buttons, not rows. */
function action(label: string): HTMLElement {
  const found = [...document.querySelectorAll('.dock .acts button, .dock .hc-acts button')].find(
    (button) => button.textContent?.trim().startsWith(label),
  );
  if (!(found instanceof HTMLElement)) throw new Error(`the dock drew no ${label}`);
  return found;
}

/** A button on the takeover's bar, which the composer draws outside the dock. */
function barAction(label: string): HTMLButtonElement {
  const found = [...document.querySelectorAll<HTMLButtonElement>('.takeover-region .hf-btn')].find(
    (button) => button.textContent?.trim().startsWith(label),
  );
  if (!(found instanceof HTMLButtonElement)) {
    throw new Error(`the takeover bar drew no ${label}`);
  }
  return found;
}

/** Every label the takeover's bar is drawing, which is what a person can act on. */
function barButtons(): string[] {
  return [...document.querySelectorAll('.takeover-region .hf-btn')].map(
    (button) => button.textContent?.trim() ?? '',
  );
}

/** What the takeover's bar itself is saying - never the chat drawn behind it. */
function barText(): string {
  return document.querySelector('.takeover-region')?.textContent ?? '';
}

/** The dock's own words row, which a prompt's card draws in place of the box. */
function dockWordsRow(message = 'the dock drew no words row'): HTMLTextAreaElement {
  const found = document.querySelector('.dock [data-editor="dock"]');
  if (!(found instanceof HTMLTextAreaElement)) throw new Error(message);
  return found;
}

/** The dock's words row, read through the class its field wears. */
function dockNotes(message = 'the dock drew no words row'): HTMLTextAreaElement {
  const found = document.querySelector('.dock .notes');
  if (!(found instanceof HTMLTextAreaElement)) throw new Error(message);
  return found;
}

/** The dock's words row, read through the textarea it is. */
function dockNotesInput(message = 'the dock drew no words row'): HTMLTextAreaElement {
  const found = document.querySelector('.dock textarea.notes');
  if (!(found instanceof HTMLTextAreaElement)) throw new Error(message);
  return found;
}

/** The dock's preview region, which a held post or an option draws. */
function dockPreview(message = 'the dock drew no preview region'): HTMLElement {
  const found = document.querySelector('.dock .preview');
  if (!(found instanceof HTMLElement)) throw new Error(message);
  return found;
}

/** The takeover bar's mic, which is the bar's own dictation door. */
function barMic(): HTMLElement {
  const found = document.querySelector('.takeover-region .mic');
  if (!(found instanceof HTMLElement)) throw new Error('the bar drew no mic');
  return found;
}

/** The send-back box's mic, which is that row's own dictation door. */
function sendBackMic(): HTMLElement {
  const found = document.querySelector('.dock .sendback .mic');
  if (!(found instanceof HTMLElement)) throw new Error('the send-back box drew no mic');
  return found;
}

/** The takeover bar's note line. */
function barNote(message = 'the bar drew no note line'): HTMLTextAreaElement {
  const found = document.querySelector('.takeover-region textarea');
  if (!(found instanceof HTMLTextAreaElement)) throw new Error(message);
  return found;
}

/**
 * A ResizeObserver the case drives by hand. jsdom has none and lays nothing
 * out, so the component's observations are recorded, and a case fires a
 * node's callbacks when the box it reported has moved.
 */
function watchResizes(): {
  watches: (node: Element) => boolean;
  last: (node: Element) => (() => void) | undefined;
  fire: (node: Element) => void;
  fireAll: () => void;
  restore: () => void;
} {
  const original: unknown = Reflect.get(globalThis, 'ResizeObserver');
  const entries: Array<{ node: Element; run: () => void }> = [];
  class Watching {
    run: () => void;
    dead = false;
    constructor(run: () => void) {
      this.run = run;
    }
    observe(node: Element): void {
      entries.push({
        node,
        run: () => {
          if (!this.dead) this.run();
        },
      });
    }
    disconnect(): void {
      this.dead = true;
    }
  }
  Reflect.set(globalThis, 'ResizeObserver', Watching);
  return {
    watches: (node: Element): boolean => entries.some((entry) => entry.node === node),
    last: (node: Element): (() => void) | undefined =>
      entries.filter((entry) => entry.node === node).at(-1)?.run,
    fire: (node: Element): void => {
      for (const entry of entries) if (entry.node === node) entry.run();
    },
    fireAll: (): void => {
      for (const entry of entries) entry.run();
    },
    restore: (): void => {
      Reflect.set(globalThis, 'ResizeObserver', original);
    },
  };
}

/**
 * A surface raised for one seat and tab, as Open, the strip's row or a raise
 * for another seat leaves it. The shell's answer is the suite's mock.
 */
async function surfaceOn(seat: SessionSlot, tab: number): Promise<void> {
  vi.mocked(showBrowser).mockResolvedValueOnce({ profile: 'example', tab });
  await openSurface(null, seat, tab);
  flushSync();
}

/**
 * Let an Open land. **The bar's answers ride the page, not the press**: Done,
 * Not now and the note line are offered once the surface is live on the
 * tab the ask named, which is the shell's answer away.
 */
async function raised(): Promise<void> {
  await vi.waitFor(() => expect(surface.phase, 'the page the ask named is up').toBe('live'));
  flushSync();
}

/**
 * Begin a take at the takeover's own mic, which is the one door a take has
 * while the page owns the keyboard, and end it with the core's word.
 */
async function beginBarTake(
  harness: {
    page: { record: ComposerRecord };
    say: (message: ServerMessage) => void;
  },
  generation = 1,
): Promise<void> {
  const mic = barMic();
  mic.click();
  await opened();
  showTake(harness);
  endTake(harness, SLOT, generation);
}

/** Start a take at the bar's mic and leave it recording. */
async function startBarTake(): Promise<void> {
  const mic = barMic();
  mic.click();
  await opened();
}

/** The shell's answer to a raise, as the mocked door carries it. */
type OpenAnswer = Awaited<ReturnType<typeof showBrowser>>;

/**
 * Press a failed page's retry, holding the shell's answer so the surface
 * stays `opening` until the case lands it.
 */
function retryHeld(): { land: (answer: OpenAnswer) => void } {
  let land: (answer: OpenAnswer) => void = () => {};
  vi.mocked(showBrowser).mockReturnValueOnce(
    new Promise<OpenAnswer>((resolve) => {
      land = resolve;
    }),
  );
  barAction('try again').click();
  flushSync();
  return { land };
}

/**
 * End the take and let its words land on the page as it stands now, with
 * whatever ask is still parked.
 */
function landBarTake(
  harness: { page: { record: ComposerRecord }; say: (message: ServerMessage) => void },
  asks: unknown[] = [browserHandOffAsk()],
): void {
  showTake(harness);
  endTake(harness);
  harness.page.record = record({
    pending_asks: asks,
    composer: {
      take: null,
      notice: { kind: 'landed', text: 'the words', truncated: false },
      machine: null,
    },
  });
  flushSync();
}

/**
 * The one behaviour here whose failure destroys something a person typed.
 *
 * The box morphs into the dock, and the draft is the client's own state rather
 * than the field's, so the box coming back is the same person's words. This is
 * the input-loss defect the project already has an incident for, which is why
 * it is a test rather than an intention.
 */
beforeEach(() => {
  resetCase();
});

describe("the reader's draft", () => {
  it('is held while a prompt has the box, and comes back unchanged when the prompt is answered', () => {
    const harness = open();
    type('fix the flaky retry test');

    harness.page.record = record({ pending_asks: [permissionAsk()] });
    flushSync();

    expect(
      document.querySelector('[data-editor="composer"]'),
      'the dock morphs the box, so the composer draws no field of its own',
    ).toBeNull();
    expect(drawn(), 'the prompt itself is what the slot draws').toContain('Allow once');

    const answered = document.querySelector('.acts .btn');
    if (!(answered instanceof HTMLElement))
      throw new Error('the dock drew no action to answer with');
    answered.click();
    flushSync();

    harness.page.record = record();
    flushSync();

    expect(field().value, 'the reader typed this and the dock took it').toBe(
      'fix the flaky retry test',
    );
  });

  it('is held across a prompt the reader rejected', () => {
    const harness = open();
    type('ship it once CI is green');

    harness.page.record = record({ pending_asks: [permissionAsk()] });
    flushSync();

    options()[1]?.click();
    flushSync();

    harness.page.record = record();
    flushSync();

    expect(field().value, 'the draft went with the prompt').toBe('ship it once CI is green');
  });
});

/**
 * The box's other states: the take that lives inside it, the notice a take
 * leaves, and the reasons the whole thing is replaced.
 */
describe('the box', () => {
  it('sends what the reader typed, and clears the box for the next thing', async () => {
    const harness = open();
    type('push it once CI is green');
    const box = field();
    box.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
    );
    flushSync();
    await crossed();

    const [sent] = harness.sent;
    const under = sent?.command['prompt_under'] ?? {};
    expect(under['key'], 'the command is the text as typed, addressed to this seat').toEqual({
      org: 'Busytools',
      project: 'forge',
      label: 'orchestrator',
    });
    expect(under['text']).toBe('push it once CI is green');
    expect(under['attachments']).toEqual([]);
    expect(under['source']).toBe('you');
    expect(
      typeof under['uuid'],
      "the id is the send's own, minted here so the CLI's lifecycle frames and the queued row carry it back",
    ).toBe('string');
    // **The id is remembered beside the echo.** A parked reader's own send
    // from any surface that draws the column carries them to the foot, and
    // the mounted column reads that from the ids minted here.
    expect(
      echoes.owns(boxKey(SLOT), under['uuid'] as string),
      "the send is remembered as this client's own",
    ).toBe(true);
    expect(field().value, 'the box is empty once the words have gone').toBe('');
  });

  it('answers a core-answered command without ever blocking the box', async () => {
    // A forge command, a misuse and a slash name the session cannot run never
    // reach a model, so no turn carries their words and no record update
    // follows: an echo would stand as a row nothing clears, and a "Running"
    // line would hold the field away with nothing to end it (#2816).
    const catalogue = [
      { name: '/clear', description: 'Clear chat history' },
      { name: '/compact', description: 'Compact session context' },
    ];
    const harness = open({ record: record({ slash_commands: catalogue }) });
    for (const words of ['/handoff', '/resume', '/spinner now', '/model']) {
      type(words);
      // The list a slash name opens takes Enter for its own pick; Escape
      // closes it so the press below is the reader's send.
      press('Escape');
      press('Enter');
      flushSync();
      await crossed();
      expect(echoAt(SLOT), `no echo for ${words}`).toBeUndefined();
      // **No record update is delivered here**: the core answers the command
      // itself, and this is the real path the old test hid by reassigning the
      // record by hand. The field must still be there for the next thing.
      expect(
        document.querySelector('textarea'),
        `${words} leaves the field on screen`,
      ).not.toBeNull();
      expect(drawn(), `${words} raises no running line`).not.toContain(`Running ${words}`);
    }
    // A name the CLI advertised is a turn like any other, so its send is
    // echoed until the conversation carries it - and `/compact` is in the
    // client's catalogue but the core forwards it, so it is one of these.
    const settle = (): void => {
      // The page's own record moves on when the command's turn ends; the
      // harness has to say so, or the blocker keeps the field off screen.
      harness.page.record = record({ slash_commands: catalogue });
      flushSync();
    };
    for (const words of ['/clear', '/compact']) {
      type(words);
      press('Escape');
      press('Enter');
      flushSync();
      await crossed();
      expect(echoAt(SLOT)?.words, `${words} is still the reader's send`).toBe(words);
      settle();
    }
    // **An empty catalogue is forwarded.** The core cannot tell an unknown
    // name from one the CLI has not advertised yet, so the send is a turn.
    harness.page.record = record({ slash_commands: [] });
    flushSync();
    type('/spinner');
    press('Escape');
    press('Enter');
    flushSync();
    await crossed();
    expect(echoAt(SLOT)?.words, 'an empty catalogue is forwarded').toBe('/spinner');
    expect(harness.sent.length, 'every send still went').toBe(7);
  });

  it('hands an empty box up to the pile, and only an empty one', () => {
    // The page's own shape: the queue and the composer bar both sit inside
    // the chat column under the page root - the container the up-entry
    // reaches across. The pile is the minimal thing the query finds - what
    // the walk does once it has the keyboard is Queue's own test.
    const shell = document.createElement('div');
    shell.className = 'session-page';
    const column = document.createElement('div');
    column.className = 'chat';
    const pile = document.createElement('div');
    pile.className = 'pile';
    const list = document.createElement('div');
    list.setAttribute('role', 'listbox');
    list.tabIndex = -1;
    pile.append(list);
    column.append(pile);
    shell.append(column);
    const bar = document.createElement('div');
    bar.className = 'composer';
    const target = document.createElement('div');
    bar.append(target);
    column.append(bar);
    document.body.append(shell);
    app = mount(Harness, { target, props: { wire: wire(), initial: {}, dictation: false } });
    flushSync();

    field().focus();
    press('ArrowUp');
    expect(document.activeElement, 'the empty box hands the keyboard to the pile').toBe(list);

    field().focus();
    type('a draft');
    press('ArrowUp');
    expect(document.activeElement, 'a draft keeps the key for its own lines').toBe(field());
  });

  const refusedChipAndPile = (): { list: HTMLElement; chip: HTMLButtonElement } => {
    const shell = document.createElement('div');
    shell.className = 'session-page';
    const column = document.createElement('div');
    column.className = 'chat';
    // Chat draws the refused conversation before the queue's pile, the order
    // in which a single selector list would pick the chip first.
    const conv = document.createElement('div');
    conv.className = 'conv';
    const hold = document.createElement('p');
    hold.className = 'hold off';
    const chip = document.createElement('button');
    chip.className = 'chip';
    chip.type = 'button';
    chip.textContent = 'Retry';
    hold.append(chip);
    conv.append(hold);
    const pile = document.createElement('div');
    pile.className = 'pile';
    const list = document.createElement('div');
    list.setAttribute('role', 'listbox');
    list.tabIndex = -1;
    pile.append(list);
    column.append(conv, pile);
    shell.append(column);
    const bar = document.createElement('div');
    bar.className = 'composer';
    const target = document.createElement('div');
    bar.append(target);
    column.append(bar);
    document.body.append(shell);
    app = mount(Harness, { target, props: { wire: wire(), initial: {}, dictation: false } });
    flushSync();
    return { list, chip };
  };

  /** Run `body` with a layout shim so jsdom's offsetParent reads as visible. */
  function withLayout<T>(body: () => T): T {
    const sheet = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetParent');
    Object.defineProperty(HTMLElement.prototype, 'offsetParent', {
      configurable: true,
      get(this: HTMLElement) {
        return this.parentElement;
      },
    });
    try {
      return body();
    } finally {
      if (sheet !== undefined) Object.defineProperty(HTMLElement.prototype, 'offsetParent', sheet);
    }
  }

  it('prefers the pile stop over the refused conversation retry chip on ArrowUp', () => {
    const { list, chip } = refusedChipAndPile();
    field().focus();
    press('ArrowUp');
    expect(document.activeElement, 'the pile stop takes the keyboard first').toBe(list);
    expect(document.activeElement, 'not the earlier refused retry chip').not.toBe(chip);
  });

  const subAgentOnlyTurn = (): unknown[] => {
    const child = 'call-d74bf265-5fec-4a71-ae75-b1dc45e05123';
    return [
      {
        type: 'system',
        subtype: 'task_notification',
        task_id: 't-in',
        status: 'completed',
        output_file: '',
        summary: 'Test Omada controller API paths directly',
        uuid: 'n-in',
        session_id: 's',
        tool_use_id: 'call-a1a5905e-c544-43cd-b7ae-945c074e5504',
        parent_tool_use_id: child,
      },
      {
        type: 'user',
        parent_tool_use_id: child,
        uuid: 'u-in',
        session_id: 's',
        message: { role: 'user', content: [{ type: 'text', text: 'continue' }] },
      },
      {
        type: 'assistant',
        parent_tool_use_id: child,
        uuid: 'a-in',
        session_id: 's',
        message: { role: 'assistant', content: [{ type: 'text', text: 'still checking' }] },
      },
      {
        type: 'system',
        subtype: 'task_progress',
        task_id: 't-in',
        tool_use_id: child,
        uuid: 'p-in',
        session_id: 's',
      },
      {
        type: 'system',
        subtype: 'thinking_tokens',
        uuid: 'th-in',
        estimated_tokens_delta: 12,
        session_id: 's',
      },
      {
        type: 'system',
        subtype: 'task_updated',
        task_id: 't-in',
        uuid: 'up-in',
        session_id: 's',
      },
      {
        type: 'system',
        subtype: 'background_tasks_changed',
        tasks: [],
        uuid: 'bt-in',
        session_id: 's',
      },
    ];
  };

  const refusedZeroRowChat = async (): Promise<HTMLButtonElement> => {
    const shell = document.createElement('div');
    shell.className = 'session-page';
    const column = document.createElement('div');
    column.className = 'chat';
    const body = document.createElement('div');
    body.className = 'conv-body';
    const chatHost = document.createElement('div');
    body.append(chatHost);
    column.append(body);
    const bar = document.createElement('div');
    bar.className = 'composer';
    const target = document.createElement('div');
    bar.append(target);
    column.append(bar);
    shell.append(column);
    document.body.append(shell);

    const listeners = new Set<(message: ServerMessage) => void>();
    const stores = new Stores();
    const connection = {
      subscribe: () => ({ state: () => ({ kind: 'loading' }) }),
      unsubscribe: (what: unknown) => stores.close(what as Subject),
      holds: (what: Subject) => stores.count(what) > 0,
      release: (what: unknown) => {
        while (stores.count(what as Subject) > 0) stores.close(what as Subject);
      },
      refresh: () => undefined,
      dispatch: () => null,
      more: () => true,
      onMessage: (fn: (message: ServerMessage) => void) => {
        listeners.add(fn);
        return () => listeners.delete(fn);
      },
      onStatus: () => () => undefined,
      store: (what: Subject) => stores.get(what),
      settings: () => null,
      status: () => 'open',
      close: () => undefined,
    } as unknown as Connection;

    second = mount(Chat, { target: chatHost, props: { slot: SLOT, connection } });
    app = mount(Harness, { target, props: { wire: wire(), initial: {}, dictation: false } });
    flushSync();

    const send = (message: ServerMessage): void => {
      for (const fn of listeners) fn(message);
      flushSync();
    };
    const painted = async (): Promise<void> => {
      await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
      await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
      flushSync();
    };
    send({ kind: 'page', conversation: SLOT, turns: [subAgentOnlyTurn()], cursor: '2' });
    await painted();
    send({ kind: 'error', what: 'more', why: 'the conversation is not held yet' });
    await painted();

    const chip = document.querySelector<HTMLButtonElement>('.conv .hold button.chip');
    if (chip === null) throw new Error('the refused zero-row Chat drew no Retry chip');
    return chip;
  };

  it('hands an empty box to the real refused zero-row Chat retry chip', async () => {
    const chip = await refusedZeroRowChat();
    expect(
      document.querySelector('.conv .hold button.chip'),
      'the real Chat drew the retry chip in its hold box',
    ).toBe(chip);
    field().focus();
    press('ArrowUp');
    expect(
      document.activeElement,
      'the empty box hands the keyboard to the real Chat retry chip',
    ).toBe(chip);
  });

  const endingOnlyStop = (): HTMLElement => {
    const shell = document.createElement('div');
    shell.className = 'session-page';
    const column = document.createElement('div');
    column.className = 'chat';
    const conv = document.createElement('div');
    conv.className = 'conv-body';
    const pileHost = document.createElement('div');
    conv.append(pileHost);
    column.append(conv);
    const bar = document.createElement('div');
    bar.className = 'composer';
    const target = document.createElement('div');
    bar.append(target);
    column.append(bar);
    shell.append(column);
    document.body.append(shell);

    const shared = wire();
    second = mount(Queue, {
      target: pileHost,
      props: {
        rows: [],
        ended: {
          text: 'a lost prompt',
          state: 'not_sent',
          reason: 'the session ended before this prompt ran',
          source: 'you',
        },
        slot: SLOT,
        // The Wire fake carries dispatch, the only Connection member Queue uses, cast past its full prop.
        connection: shared.connection as never,
      },
    });
    app = mount(Harness, { target, props: { wire: shared, initial: {}, dictation: false } });
    flushSync();

    const ends = document.querySelector<HTMLElement>('.pile.endings .qends');
    if (ends === null) throw new Error('the ending-only pile drew no focus stop');
    return ends;
  };

  const endingRetry = (): HTMLElement => {
    const retry = endingOnlyStop().querySelector<HTMLButtonElement>('button.retry');
    if (retry === null) throw new Error('the ending-only pile drew no retry control');
    return retry;
  };

  const refusedRetryStop = (disabled = false): HTMLButtonElement => {
    const shell = document.createElement('div');
    shell.className = 'session-page';
    const column = document.createElement('div');
    column.className = 'chat';
    const conv = document.createElement('div');
    conv.className = 'conv';
    const hold = document.createElement('p');
    hold.className = 'hold off';
    const chip = document.createElement('button');
    chip.className = 'chip';
    chip.type = 'button';
    chip.textContent = 'Retry';
    chip.disabled = disabled;
    hold.append(chip);
    conv.append(hold);
    column.append(conv);
    const bar = document.createElement('div');
    bar.className = 'composer';
    const target = document.createElement('div');
    bar.append(target);
    column.append(bar);
    shell.append(column);
    document.body.append(shell);

    app = mount(Harness, {
      target,
      props: { wire: wire(), initial: {}, dictation: false },
    });
    flushSync();
    return chip;
  };

  it('hands an empty box up to the ending-only pile focus stop', () => {
    // With no cards waiting the pile draws only its ending lines, and its
    // `.qends` group is the tabindex=0 keyboard stop the queue page promises.
    // The up entry must land on that stop rather than looking only for the
    // card listbox, which this branch does not draw.
    const ends = endingOnlyStop();
    expect(
      ends.querySelector('button.retry'),
      'precondition: the ending line offers its retry control',
    ).not.toBeNull();

    field().focus();
    press('ArrowUp');
    expect(
      document.activeElement,
      'the empty box hands the keyboard to the ending-only pile focus stop',
    ).toBe(ends);
  });

  it('leaves Space to the ending-only retry control the keyboard reaches', () => {
    const cases: Array<[string, () => HTMLElement, string]> = [
      [
        'leaves Space to the ending-only retry control the keyboard reaches',
        endingRetry,
        'retry control',
      ],
      [
        'leaves Space to the refused conversation retry chip the keyboard reaches',
        refusedRetryStop,
        'retry chip',
      ],
    ];
    for (const [name, show, target] of cases) {
      const control = show();
      control.focus();
      let reached = 0;
      control.addEventListener('keydown', () => {
        reached += 1;
      });
      const key = pressWith(' ', { code: 'Space' });
      expect(key.defaultPrevented, `${name}: Space is left to the focused ${target}`).toBe(false);
      expect(reached, `${name}: the keydown reached the ${target}`).toBe(1);
      expect(document.activeElement, `${name}: focus stayed on the ${target}`).toBe(control);
      expect(field().value, `${name}: no space was typed into the box`).toBe('');
      resetCase();
    }
  });

  it('types a printable key into the box while the ending-only retry control has focus', () => {
    const cases: Array<[string, () => HTMLElement]> = [
      [
        'types a printable key into the box while the ending-only retry control has focus',
        endingRetry,
      ],
      [
        'types a printable key into the box while the refused conversation retry chip has focus',
        refusedRetryStop,
      ],
    ];
    for (const [name, show] of cases) {
      const control = show();
      control.focus();
      const key = pressWith('a', {});
      expect(key.defaultPrevented, `${name}: the printable key is taken for the box`).toBe(true);
      expect(document.activeElement, `${name}: focus moves to the box`).toBe(field());
      expect(field().value, `${name}: the letter landed in the box`).toBe('a');
      resetCase();
    }
  });

  it('returns to the box on ArrowDown from the ending-only pile focus stop', () => {
    const cases: Array<[string, string]> = [
      ['returns to the box on ArrowDown from the ending-only pile focus stop', 'ArrowDown'],
      ['returns to the box on Escape from the ending-only pile focus stop', 'Escape'],
    ];
    for (const [name, key] of cases) {
      const ends = endingOnlyStop();
      ends.focus();
      press(key);
      expect(document.activeElement, `${name}: ${key} hands the keyboard back to the box`).toBe(
        field(),
      );
      resetCase();
    }
  });

  it('hands an empty box to the refused conversation retry chip and lets Tab leave it', () => {
    const cases: Array<[string, (name: string) => HTMLElement, string]> = [
      [
        'lets Tab leave the pile listbox instead of trapping it in the box',
        () => refusedChipAndPile().list,
        'the box trap took Tab from the pile listbox',
      ],
      [
        'lets Tab leave the ending-only pile focus stop instead of trapping it in the box',
        endingOnlyStop,
        'the box trap took Tab from the pile',
      ],
      [
        'lets Tab leave the ending retry control inside the pile',
        endingRetry,
        'the box trap took Tab from the ending retry control',
      ],
      [
        'hands an empty box to the refused conversation retry chip and lets Tab leave it',
        (name) => {
          const chip = refusedRetryStop();
          field().focus();
          press('ArrowUp');
          expect(
            document.activeElement,
            `${name}: the empty box hands the keyboard to the refused conversation retry chip`,
          ).toBe(chip);
          return chip;
        },
        'the box trap took Tab from the retry chip',
      ],
    ];
    for (const [name, show, message] of cases) {
      const stop = show(name);
      withLayout(() => {
        field().focus();
        const inBox = pressWith('Tab', {});
        expect(
          inBox.defaultPrevented,
          `${name}: precondition: the box trap took Tab from the field`,
        ).toBe(true);
        stop.focus();
        const tab = pressWith('Tab', {});
        expect(tab.defaultPrevented, `${name}: ${message}`).toBe(false);
      });
      resetCase();
    }
  });

  /**
   * A conversation leaf with the load-earlier control under its summary, the
   * shape an expanded agent row draws: a disclosure the keyboard reaches, and
   * a native button inside it that the next Tab must land on.
   */
  const leafLoadEarlier = (): {
    summary: HTMLElement;
    older: HTMLButtonElement;
    outside: HTMLButtonElement;
  } => {
    const shell = document.createElement('div');
    shell.className = 'session-page';
    const column = document.createElement('div');
    column.className = 'chat';
    const conv = document.createElement('div');
    conv.className = 'conv';
    const details = document.createElement('details');
    details.className = 'leaf';
    details.open = true;
    const summary = document.createElement('summary');
    const title = document.createElement('span');
    title.className = 'tn';
    title.textContent = 'review the fold';
    summary.append(title);
    const body = document.createElement('div');
    body.className = 'body';
    const row = document.createElement('div');
    row.className = 'sg-older-row';
    const older = document.createElement('button');
    older.className = 'sg-older';
    older.type = 'button';
    older.textContent = 'Load earlier';
    row.append(older);
    body.append(row);
    details.append(summary, body);
    conv.append(details);
    column.append(conv);
    const outside = document.createElement('button');
    outside.type = 'button';
    outside.textContent = 'outside the leaf';
    column.append(outside);
    shell.append(column);
    const bar = document.createElement('div');
    bar.className = 'composer';
    const target = document.createElement('div');
    bar.append(target);
    column.append(bar);
    document.body.append(shell);

    app = mount(Harness, { target, props: { wire: wire(), initial: {}, dictation: false } });
    flushSync();
    return { summary, older, outside };
  };

  it('leaves Tab to the conversation leaf disclosures and their controls', () => {
    const { summary, older, outside } = leafLoadEarlier();
    withLayout(() => {
      field().focus();
      const inBox = pressWith('Tab', {});
      expect(
        inBox.defaultPrevented,
        'precondition: the box trap still takes Tab from the field',
      ).toBe(true);

      outside.focus();
      const fromOutside = pressWith('Tab', {});
      expect(
        fromOutside.defaultPrevented,
        'a control outside the leaf still hands Tab to the box',
      ).toBe(true);
      expect(document.activeElement, 'the box took the key from outside the leaf').toBe(field());

      summary.focus();
      expect(document.activeElement, 'precondition: the summary holds the keyboard').toBe(summary);
      const fromSummary = pressWith('Tab', {});
      expect(
        fromSummary.defaultPrevented,
        'Tab from the leaf summary is not taken by the box, so it reaches the load-earlier button',
      ).toBe(false);
      expect(document.activeElement, 'Tab from the summary did not jump into the box').toBe(
        summary,
      );

      older.focus();
      const fromButton = pressWith('Tab', {});
      expect(
        fromButton.defaultPrevented,
        'Tab from the button inside the leaf is left to the browser',
      ).toBe(false);
      expect(document.activeElement, 'focus stayed on the button outside the box trap').toBe(older);
    });
    resetCase();
  });

  it('leaves Space to a focused button inside a conversation leaf', () => {
    const { older } = leafLoadEarlier();
    older.focus();
    let reached = 0;
    older.addEventListener('keydown', () => {
      reached += 1;
    });
    const space = pressWith(' ', { code: 'Space' });
    expect(space.defaultPrevented, 'Space is left to the focused load-earlier button').toBe(false);
    expect(reached, 'the keydown reached the load-earlier button').toBe(1);
    expect(document.activeElement, 'focus stayed on the load-earlier button').toBe(older);
    expect(field().value, 'no space was typed into the box').toBe('');

    const letter = pressWith('a', {});
    expect(letter.defaultPrevented, 'a printable key is still taken for the box').toBe(true);
    expect(field().value, 'the letter landed in the box').toBe('a');
    resetCase();
  });

  it('leaves Space to a focused summary inside a conversation leaf', () => {
    const { summary } = leafLoadEarlier();
    summary.focus();
    let reached = 0;
    summary.addEventListener('keydown', () => {
      reached += 1;
    });
    const space = pressWith(' ', { code: 'Space' });
    expect(space.defaultPrevented, 'Space is left to the focused leaf summary').toBe(false);
    expect(reached, 'the keydown reached the summary').toBe(1);
    expect(document.activeElement, 'focus stayed on the summary').toBe(summary);
    expect(field().value, 'no space was typed into the box').toBe('');

    const letter = pressWith('a', {});
    expect(letter.defaultPrevented, 'a printable key is still taken for the box').toBe(true);
    expect(field().value, 'the letter landed in the box').toBe('a');
    resetCase();
  });

  it('routes Space to the box from a summary outside a conversation leaf', () => {
    leafLoadEarlier();
    const details = document.createElement('details');
    const summary = document.createElement('summary');
    summary.textContent = 'outside the leaf';
    details.append(summary);
    document.body.append(details);
    summary.focus();
    expect(document.activeElement, 'precondition: the summary holds the keyboard').toBe(summary);

    const space = pressWith(' ', { code: 'Space' });
    expect(space.defaultPrevented, 'Space from outside details.leaf belongs to the box').toBe(true);
    expect(document.activeElement, 'the box took the keyboard').toBe(field());
    expect(field().value, 'and the space landed in the box').toBe(' ');
    resetCase();
  });

  it('leaves ArrowUp to the box when the refused retry chip is disabled and no pile is drawn', () => {
    const chip = refusedRetryStop(true);
    field().focus();
    const arrow = pressWith('ArrowUp', {});
    expect(arrow.defaultPrevented, 'no stop drew, so the key is not taken').toBe(false);
    expect(document.activeElement, 'focus stayed in the field').toBe(field());
    expect(document.activeElement, 'not the disabled chip').not.toBe(chip);
  });

  it('returns to the box from the refused retry chip on Escape and ArrowDown', () => {
    const chip = refusedRetryStop();
    for (const key of ['Escape', 'ArrowDown']) {
      chip.focus();
      const event = pressWith(key, {});
      expect(event.defaultPrevented, `${key} is taken by the retry chip`).toBe(true);
      expect(document.activeElement, `${key} hands the keyboard back to the box`).toBe(field());
    }
  });

  it('sends on a plain-http origin, where randomUUID does not exist', () => {
    // This client is reached over a LAN, and `crypto.randomUUID` is
    // secure-context-only: the send has to leave under a real id anyway, which
    // is what the mint's own fallbacks are for. Stubbed at the global rather
    // than the helper, because the helper being right is not the send being
    // right.
    const real = globalThis.crypto;
    Object.defineProperty(globalThis, 'crypto', {
      value: { getRandomValues: real.getRandomValues.bind(real) },
      configurable: true,
    });
    try {
      const harness = open();
      type('no secure context here');
      field().dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
      );
      flushSync();

      const [sent] = harness.sent;
      const under = sent?.command['prompt_under'] ?? {};
      expect(under['text'], 'the words went').toBe('no secure context here');
      expect(typeof under['uuid'], 'and an id went with them').toBe('string');
      expect(under['uuid'], 'a real one, not a blank').not.toBe('');
    } finally {
      Object.defineProperty(globalThis, 'crypto', { value: real, configurable: true });
    }
  });

  /**
   * The one control that is not the reader's words.
   *
   * A turn in flight is the state the core reports, so the control follows
   * that rather than anything this composer sent: a turn a cron or another
   * page started is the same turn to stop. It is drawn with an empty box,
   * which is exactly when a reader wants it.
   */
  it('stops the running turn, and offers the control only while one runs', () => {
    const harness = open({ record: record({ header: { turn_in_flight: true } }) });

    const stop = document.querySelector('.stop');
    expect(stop, 'a turn in flight draws the stop, empty box and all').not.toBeNull();
    (stop as HTMLButtonElement).click();
    flushSync();

    expect(harness.sent, 'the stop is addressed to this seat, like a send').toEqual([
      {
        command: { cancel: { key: { org: 'Busytools', project: 'forge', label: 'orchestrator' } } },
      },
    ]);

    harness.page.record = record({ header: { turn_in_flight: false } });
    flushSync();
    expect(document.querySelector('.stop'), 'no turn, no control').toBeNull();
  });

  /**
   * **Escape is the stop's other door** (the maintainer, 2026-10-15). The view this
   * client replaced bound the key to the same dispatch the button makes, and
   * this client never wired it - so the key fell through to the OS and left
   * fullscreen instead. A take consumes the key first: one press is one
   * command.
   */
  it('stops the running turn on Escape, with a take keeping the key before it', () => {
    const harness = open({
      dictation: true,
      record: record({ header: { turn_in_flight: true } }),
    });

    press('Escape');
    expect(harness.sent, 'Escape stops the turn the button would').toEqual([
      {
        command: { cancel: { key: { org: 'Busytools', project: 'forge', label: 'orchestrator' } } },
      },
    ]);

    // A live take keeps the key for itself: the press drops the take, and
    // the running turn is left alone.
    harness.sent.length = 0;
    harness.page.record = record({
      header: { turn_in_flight: true },
      composer: { take: take(), notice: null, machine: null },
    });
    flushSync();
    press('Escape');
    expect(
      harness.sent.some(
        (sent) => 'command' in sent && 'cancel' in (sent.command as Record<string, unknown>),
      ),
      'the turn keeps running: the take took the key',
    ).toBe(false);
  });

  /**
   * **A local take live before its record frame owns Escape too**: the press
   * cancelled it rather than stopping the turn running behind it, even with
   * the caret on the page and no prompt holding the slot.
   */
  it('cancels a local take on Escape instead of stopping the running turn', async () => {
    const harness = open({
      dictation: true,
      record: record({ header: { turn_in_flight: true } }),
    });
    const mic = document.querySelector<HTMLButtonElement>('.comp .line .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    flushSync();
    await opened();
    (document.activeElement as HTMLElement | null)?.blur();
    flushSync();
    expect(document.activeElement, 'precondition: the caret sits on the page').toBe(document.body);

    press('Escape');

    expect(harness.sent, 'Escape did not cancel the local take').toContainEqual({
      command: { dictate_stop: { key: SLOT, submit: false } },
    });
    expect(
      harness.sent.some((sent) => 'cancel' in sent.command),
      'Escape stopped the running turn instead of cancelling the take',
    ).toBe(false);
  });

  /**
   * **The key is not the dictation toggle's.** An install with dictation off
   * still has the turn's stop and its Escape must still reach it - that
   * install is exactly the one whose key fell through to the OS, so the
   * gate's `!running` half is half the fix.
   */
  it('stops the running turn on Escape with dictation off', () => {
    const harness = open({ record: record({ header: { turn_in_flight: true } }) });

    press('Escape');
    expect(harness.sent, 'the stop is not behind the dictation toggle').toEqual([
      {
        command: { cancel: { key: { org: 'Busytools', project: 'forge', label: 'orchestrator' } } },
      },
    ]);
  });

  /**
   * **The list under the field keeps its own Escape** (the rule the take
   * case above states): it closes on a key nobody else took, and the turn -
   * a stop the reader could also click - is not a claim above a surface they
   * are reading. One press closes the list and stops nothing.
   */
  it('gives Escape to the list rather than to the running turn', () => {
    const harness = open({ record: record({ header: { turn_in_flight: true } }) });
    type('/');
    expect(document.querySelector('.ac'), 'a list is open under the field').not.toBeNull();

    press('Escape');

    expect(harness.sent, 'the turn keeps running: the list took the key').toEqual([]);
    expect(document.querySelector('.ac'), 'and the list closed').toBeNull();
  });

  /**
   * **An open file prompt owns Escape.** The prompt is a modal over the whole
   * window, but the composer's turn-stop listener was registered earlier on
   * the same window; without standing down for the modal, one Escape both
   * closes the prompt and stops the running turn behind it.
   */
  it('gives Escape to an open file prompt rather than stopping the running turn', () => {
    const harness = open({
      dictation: true,
      record: record({ header: { turn_in_flight: true } }),
    });
    const prompt = openPrompt();
    expect(
      document.querySelector('[aria-modal="true"]'),
      'precondition: the prompt is up',
    ).not.toBeNull();

    press('Escape');

    expect(prompt.closed(), 'the prompt closed on Escape').toBe(1);
    expect(harness.sent, 'the running turn was stopped behind the prompt').toEqual([]);
  });

  /**
   * **A live dictation take must not trap Escape from the modal.** The
   * composer's capture handler consumed Escape for a live take and stopped
   * its propagation, so the open file prompt never heard it and stayed up.
   */
  it('lets Escape close an open file prompt while a live dictation take keeps running', () => {
    const harness = open({ dictation: true });
    harness.page.record = record({
      header: { turn_in_flight: true },
      composer: { take: take(), notice: null, machine: null },
    });
    flushSync();
    const prompt = openPrompt();
    expect(
      document.querySelector('[aria-modal="true"]'),
      'precondition: the prompt is up',
    ).not.toBeNull();

    press('Escape');

    expect(prompt.closed(), 'the live take trapped Escape and the prompt stayed open').toBe(1);
    expect(harness.sent, 'the live take took Escape from the prompt').toEqual([]);
  });

  it('gives Escape to a bare modal dialog rather than stopping the running turn', () => {
    const harness = open({ record: record({ header: { turn_in_flight: true } }) });
    bareModal();
    press('Escape');
    expect(harness.sent, 'the running turn was stopped behind a modal dialog').toEqual([]);
  });

  it('gives Escape to a bare modal dialog rather than dropping a live take', () => {
    const harness = open({ dictation: true });
    harness.page.record = record({
      header: { turn_in_flight: true },
      composer: { take: take(), notice: null, machine: null },
    });
    flushSync();
    bareModal();
    press('Escape');
    expect(harness.sent, 'the live take took Escape from a modal dialog').toEqual([]);
  });

  /**
   * `/resume`'s list is the record's, drawn by the one popover and written by
   * the one pick: a record the composer never reads is a popover that opens
   * nothing, and nothing on screen says the field was the missing link.
   */
  it("offers the seat's resumable sessions after /resume and picks one by id", () => {
    open({
      record: record({
        resume_sessions: [
          { session_id: '7f3a92e0-1c2b', summary: 'the resume picker' },
          { session_id: 'c40d18aa-2b3c', summary: 'the auth timeout fix' },
        ],
      }),
    });

    type('/resume ');
    const list = document.querySelector('.ac');
    expect(list, 'the space opens the list').not.toBeNull();
    expect(list?.textContent, 'the ids are drawn, and what each one was').toContain(
      '7f3a92e0-1c2b',
    );
    expect(list?.textContent).toContain('the auth timeout fix');

    type('/resume 7f');
    expect(
      document.querySelector('.ac')?.textContent,
      'a partial narrows it to the one id it starts',
    ).not.toContain('c40d18aa-2b3c');

    press('Enter');

    expect(document.querySelector('.ac'), 'the pick closes the list').toBeNull();
    expect(field().value, 'and leaves the ordinary command, ready to send').toBe(
      '/resume 7f3a92e0-1c2b ',
    );
  });

  it("draws the take on the draft's own line, and takes it away when it resolves", () => {
    const harness = open();

    harness.page.record = record({
      composer: { take: take(), notice: null, machine: null },
    });
    flushSync();

    const card = document.querySelector('.line .tc');
    expect(card, "the take did not take the draft's own line").not.toBeNull();
    expect(
      document.querySelector('.line textarea'),
      'the field still draws beside a live take',
    ).toBeNull();
    expect(document.querySelector('.foot'), 'the take grew a second row').toBeNull();

    harness.page.record = record();
    flushSync();

    expect(document.querySelector('.tc'), 'the card goes with the take').toBeNull();
    expect(document.querySelector('.line textarea'), 'and the field comes back').not.toBeNull();
  });

  /**
   * **A take is the body's row, so the controls ride it.** The card takes the
   * draft's own line, the controls ride that line, and the band's height is the
   * same before, during and after a press. The hints stand down with the field
   * they name: the take unmounted it, and a hint about keys that do nothing is
   * worse than a row without them.
   */
  it('keeps the controls on the take row over a draft, drawn once', async () => {
    const harness = open({ dictation: true });
    type('fix the');

    // A live take over the draft, which is the press's own state: the capture
    // is open and the record shows the take.
    key('ControlRight', 'keydown');
    await opened();
    key('ControlRight', 'keyup');
    showTake(harness);

    expect(document.querySelector('.line .tc'), "the card takes the draft's line").not.toBeNull();
    expect(document.querySelector('.line .ctls .mic'), 'the controls ride the row').not.toBeNull();
    expect(
      document.querySelectorAll('.comp .ctls'),
      'the controls are drawn once, not beside a second row',
    ).toHaveLength(1);
    expect(document.querySelector('.foot'), 'a second row came back under the take').toBeNull();
    expect(
      document.querySelector('.line .hints'),
      'the key hints promise keys a field the take unmounted cannot take',
    ).toBeNull();
  });

  it('draws no wire counts for a take this page did not start', () => {
    const harness = open();
    harness.page.record = withNotice(null, take());
    flushSync();

    expect(document.querySelector('.tc'), 'the record still draws the take').not.toBeNull();
    expect(
      document.querySelector('.tc .fr'),
      'a take this page did not capture has no count here',
    ).toBeNull();
  });

  it("lands a take's words at the caret and takes one green beat before easing back", async () => {
    vi.useFakeTimers();
    try {
      const harness = open({ dictation: true });
      type('fix the');

      // The take has to be one this composer began: the words a notice
      // carries are the take's, and only a take this page started is its
      // own to put in the box.
      await beginTake(harness);

      harness.page.record = record({
        composer: {
          take: null,
          notice: { kind: 'landed', text: 'flaky retry test', truncated: false },
          machine: null,
        },
      });
      flushSync();

      expect(field().value, 'the words land where the reader was about to type').toBe(
        'fix the flaky retry test',
      );
      expect(document.querySelector('.surf')?.classList.contains('done'), 'one green beat').toBe(
        true,
      );

      vi.advanceTimersByTime(1000);
      flushSync();

      expect(
        document.querySelector('.surf')?.classList.contains('done'),
        "and the border eases back to the box's own",
      ).toBe(false);
      expect(field().value, 'the words stay').toBe('fix the flaky retry test');
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * The keyboard comes with the words.
   *
   * The maintainer's report: a take lands, they press Enter straight away, and
   * nothing sends - the key went to whatever still held the focus, so they had
   * to click back into the box first.
   */
  it('moves the keyboard to the box a take landed in, so an immediate Enter sends', async () => {
    const harness = open({ dictation: true });
    expect(document.activeElement, 'the field starts with the keyboard').toBe(field());

    const mic = document.querySelector('.mic');
    if (!(mic instanceof HTMLElement)) throw new Error('the box drew no mic');
    mic.focus();
    flushSync();
    expect(
      document.activeElement,
      'the mic took it, which is the state the take then lands into',
    ).not.toBe(field());

    // A take this page began, which is what makes the landing below the thing
    // that runs: without it the field's own remount brings the keyboard back
    // and the landing asserts nothing.
    await beginTake(harness);
    harness.page.record = record({
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'push it once CI is green', truncated: false },
        machine: null,
      },
    });
    flushSync();

    expect(field().value, 'the words landed').toBe('push it once CI is green');
    expect(
      document.activeElement,
      'and the take brings it back, so an immediate Enter submits',
    ).toBe(field());
  });

  /**
   * **The browser takeover owns the keyboard while it is up.** Its bar takes
   * it on open (#2571), and the composer's own reclaim must not pull it back
   * - the phone's typing once landed in the chat behind the picture
   * (measured on the dev stack).
   */
  it('leaves the keyboard to the browser takeover while it is up', () => {
    open({});
    expect(document.activeElement, 'the box owns it while no takeover').toBe(field());

    surface.phase = 'live';
    flushSync();
    const active = document.activeElement;
    expect(
      active instanceof HTMLElement &&
        document.querySelector('.takeover-region')?.contains(active) === true,
      'the takeover owns the keyboard while it is up',
    ).toBe(true);
    expect(document.activeElement, 'and the box behind it does not').not.toBe(field());

    surface.phase = 'closed';
    flushSync();
    expect(document.activeElement, 'and the box takes it back when it lowers').toBe(field());
  });

  /**
   * **The box behind the picture is inert** (#2571): the bar owns the
   * keyboard while the surface is up, so the composer's own markup must say
   * so even before the bar's mount walk runs - the server render carries it.
   */
  it('marks the composer inert while the takeover is up', async () => {
    await surfaceOn(SLOT, 2);
    open({ record: record({ pending_asks: [browserHandOffAsk()] }) });
    flushSync();
    const box = document.querySelector('.surf');
    expect(box?.hasAttribute('inert'), 'the composer behind the picture is inert').toBe(true);
    surface.phase = 'closed';
    flushSync();
    expect(box?.hasAttribute('inert'), 'and it is given back with the chat').toBe(false);
  });

  /**
   * **The box is the keyboard's** (the maintainer, 2026-10-15): the first printable key
   * with nothing focused lands in the composer, and Tab never walks the pane -
   * it comes to the box from outside and cycles the box's own controls once
   * it is there, so a reader typing never watches the focus wander.
   */
  it('takes the first typed key and keeps Tab inside the box', () => {
    open({});
    // jsdom measures no layout, so every element's offsetParent is null: the
    // shim is what lets the visibility filter see the box's controls.
    const sheet = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetParent');
    Object.defineProperty(HTMLElement.prototype, 'offsetParent', {
      configurable: true,
      get(this: HTMLElement) {
        return this.parentElement;
      },
    });
    try {
      (document.activeElement as HTMLElement | null)?.blur();
      window.dispatchEvent(
        new KeyboardEvent('keydown', { code: 'KeyA', key: 'a', bubbles: true, cancelable: true }),
      );
      flushSync();
      expect(field().value, 'the first key lands in the box').toBe('a');

      const outside = document.createElement('button');
      document.body.append(outside);
      outside.focus();
      flushSync();
      window.dispatchEvent(
        new KeyboardEvent('keydown', { code: 'Tab', key: 'Tab', bubbles: true, cancelable: true }),
      );
      flushSync();
      expect(document.activeElement, 'Tab from the pane comes to the box').toBe(field());

      window.dispatchEvent(
        new KeyboardEvent('keydown', { code: 'Tab', key: 'Tab', bubbles: true, cancelable: true }),
      );
      flushSync();
      const at = document.activeElement;
      expect(
        at instanceof HTMLElement && document.querySelector('.comp')?.contains(at) === true,
        'and from the field it cycles the box, never the pane',
      ).toBe(true);
      expect(at, 'off the field, onto one of its controls').not.toBe(field());
      outside.remove();
    } finally {
      if (sheet !== undefined) Object.defineProperty(HTMLElement.prototype, 'offsetParent', sheet);
    }
  });

  /**
   * **An icon's SVG `<use>` is not a tab stop.** The ask chip on the live row
   * carries an icon whose `<use href>` matched the old `[href]` selector, and
   * focusing an SVG use is a no-op, so forward Tab stalled on `document
   * waiting` and the dock card's own doors were unreachable.
   */
  it('walks the dock card doors instead of stalling on an SVG use node', () => {
    open({ record: record({ pending_asks: [documentHandOffAsk()] }) });
    const sheet = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetParent');
    Object.defineProperty(HTMLElement.prototype, 'offsetParent', {
      configurable: true,
      get(this: HTMLElement) {
        return this.parentElement;
      },
    });
    try {
      const chip = document.querySelector<HTMLButtonElement>('.comp .live-door[data-ask]');
      if (!(chip instanceof HTMLButtonElement)) throw new Error('the ask chip was not drawn');
      expect(chip.textContent, 'the chip names the waiting document').toContain('document waiting');
      expect(
        chip.querySelector('svg use[href]'),
        'precondition: the chip icon carries an SVG use href',
      ).not.toBeNull();
      chip.focus();
      flushSync();
      expect(document.activeElement, 'precondition: the chip holds focus').toBe(chip);

      const visited: string[] = [];
      let wrapped = false;
      for (let steps = 0; steps < 24; steps += 1) {
        window.dispatchEvent(
          new KeyboardEvent('keydown', {
            code: 'Tab',
            key: 'Tab',
            bubbles: true,
            cancelable: true,
          }),
        );
        flushSync();
        const active = document.activeElement;
        if (!(active instanceof HTMLElement)) {
          throw new Error('Tab left focus off an element');
        }
        if (active === chip) {
          wrapped = true;
          break;
        }
        const label =
          active.textContent?.trim() || active.getAttribute('aria-label') || active.title || '';
        visited.push(label);
      }
      expect(wrapped, 'Tab cycles back to the ask chip').toBe(true);
      expect(visited, 'the dock card doors are reachable by forward Tab').toContain(
        'Open document',
      );
      expect(visited, 'and so is Approve').toContain('Approve');
      expect(visited, 'and so is Not now').toContain('Not now');
    } finally {
      if (sheet !== undefined) Object.defineProperty(HTMLElement.prototype, 'offsetParent', sheet);
    }
  });

  /**
   * **The landing itself is what moves the keyboard, when it has somewhere to
   * move it to.** The case above lands while the field is unmounted - the take
   * card has its row - so the field mounts back afterwards and its own mount
   * takes the caret, which leaves the landing's focus untested. A take whose
   * field is back in the row before its words land (the quick release the
   * arm-at-press fix was written for) is the shape that reaches it.
   */
  it('brings the keyboard to a field the landing found already drawn', async () => {
    const harness = open({ dictation: true });

    // A press and a release: the take is over on this side before its record
    // ever shows one, so the field is drawn again by the time the words land.
    key('ControlRight', 'keydown');
    await opened();
    key('ControlRight', 'keyup');
    endTake(harness);
    flushSync();
    expect(document.querySelector('.line textarea'), 'the field is back in the row').not.toBeNull();

    // The caret is somewhere else, as it is after a click away.
    field().blur();
    flushSync();
    expect(document.activeElement, 'and the caret is not in the box').not.toBe(field());

    harness.page.record = withNotice(LANDED);
    flushSync();

    expect(field().value, 'the words land').toBe(LANDED.text);
    expect(document.activeElement, 'and the landing brings the keyboard to them').toBe(field());
  });

  /**
   * A landing this page never took must not be placed. The words are the
   * reader's own, already sent, and the box they would come back in is not a
   * draft: it is the message they wrote, handed to them to send twice. Take
   * news reaches the client that began the take alone, so this case is the
   * safety for a page handed a notice it never took.
   */
  it('opens empty over a landed notice the server was already holding', () => {
    open({
      record: record({
        composer: {
          take: null,
          notice: {
            kind: 'landed',
            text: 'But where are we on the rate limiting side on our end?',
            truncated: false,
          },
          machine: null,
        },
      }),
    });

    expect(field().value, 'the box owes the reader nothing back').toBe('');
    expect(drawn(), 'and the notice draws no row of its own').not.toContain('rate limiting');
  });

  /**
   * A capped take is the one whose words are most likely still unsent, and its
   * row says to carry on from the end. Drawn on a client that never saw the
   * take, that is a note about words that are not there.
   */
  it("does not draw a truncated take's row on a client that never saw it", () => {
    open({
      record: record({
        composer: {
          take: null,
          notice: { kind: 'landed', text: 'this is what fitted', truncated: true },
          machine: null,
        },
      }),
    });

    expect(field().value, 'the words did not land here').toBe('');
    expect(document.querySelector('.notice.warn'), 'and nothing says they were cut').toBeNull();
  });

  it("lands a truncated take's words and still says the take was cut", async () => {
    const harness = open({ dictation: true });
    await beginTake(harness);

    harness.page.record = record({
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'this is what fitted', truncated: true },
        machine: null,
      },
    });
    flushSync();

    expect(field().value, 'the words land').toBe('this is what fitted');
    expect(
      document.querySelector('.notice.warn')?.textContent,
      'and the row says the take was cut rather than that they stopped speaking',
    ).toBe(TRUNCATED);

    // The page hands the same landing over again, as every frame does. The
    // arm is spent by now, so the row has to read the words this box holds
    // rather than the arm alone: reading the arm, it vanished on this
    // hand-over with the words still in the draft (the gate's failure axis,
    // 2026-10-15).
    harness.page.record = record({
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'this is what fitted', truncated: true },
        machine: null,
      },
    });
    flushSync();

    expect(field().value, 'the words are still there').toBe('this is what fitted');
    expect(
      document.querySelector('.notice.warn')?.textContent,
      'and the row still says the take was cut on the hand-over after the landing',
    ).toBe(TRUNCATED);
  });

  /**
   * The dock takes the box while a prompt waits, and it says what happens to a
   * take that lands behind it. That is the path the notice exists for, and the
   * words still have to be there when the box comes back.
   */
  it('holds a take that lands while a prompt has the box, and lands its words when the box returns', async () => {
    const harness = open({ dictation: true });
    type('ship it once CI is green');

    // **The take starts in the composer's own box** - that is the moment its
    // destination is captured - and the prompt arrives mid-flight, which does
    // not take words that were spoken for the draft the reader was in.
    await beginTake(harness);

    const watching = record({
      pending_asks: [permissionAsk()],
      composer: { take: take(), notice: null, machine: null },
    });
    harness.page.record = watching;
    flushSync();

    expect(document.querySelector('.dock'), 'the prompt has the box').not.toBeNull();

    harness.page.record = record({
      pending_asks: [permissionAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'push it once CI is green', truncated: false },
        machine: null,
      },
    });
    flushSync();

    harness.page.record = record();
    flushSync();

    expect(field().value, 'the take landed in the draft the box was holding').toBe(
      'ship it once CI is green push it once CI is green',
    );
  });

  it('draws the notice a take left instead of a row', () => {
    const harness = open();
    harness.page.record = record({
      composer: {
        take: null,
        notice: {
          kind: 'line',
          tone: 'q',
          text: 'nothing above -50 dBFS in 4s · loudest was -38.2 · try again',
        },
        machine: null,
      },
    });
    flushSync();

    expect(drawn(), 'what went wrong is the row the reader gets').toContain(
      'nothing above -50 dBFS in 4s',
    );
    expect(document.querySelector('.notice.q')).not.toBeNull();
    expect(document.querySelector('.dict'), 'a notice wins the row').toBeNull();
  });

  it('hints in the terminal own words, three dots and all', () => {
    // The placeholder is the whole of what the box says while it is empty, and
    // it was the one of the three lines nothing pinned: reverting it to the
    // single ellipsis character left every other test green.
    open({});

    expect(field().placeholder).toBe('Type a message...');
  });

  it('replaces the box entirely for each reason it cannot take keys, and says why', () => {
    const cases: [Partial<ComposerProps>, string, string | null][] = [
      [{ seat: seatRead({ lifecycle: 'Spawning' }) }, 'Waking up agent...', null],
      [{ seat: seatRead({ lifecycle: 'Sleeping' }) }, 'Waking up agent...', null],
      [
        {
          record: record({
            composer: { take: null, notice: null, machine: 'compacting' },
          }),
        },
        'compacting this session',
        null,
      ],
      [
        {
          record: record({
            composer: { take: null, notice: null, machine: 'handoff' },
          }),
        },
        'handing this session over',
        null,
      ],
      [
        { seat: seatRead({ lifecycle: 'Failed', reason: 'the CLI exited with status 1' }) },
        'Input disabled due to error',
        'the CLI exited with status 1',
      ],
      [
        // The shape the session page hands over for a ORCHESTRATOR nothing has
        // started: no roster row, so no lifecycle and `waking` true together -
        // and the page's own open dispatches the spawn, so the line is the
        // wake rather than a refusal.
        {
          seat: seatRead({
            lifecycle: null,
            waking: true,
            reason: 'no session has been started here',
          }),
        },
        'Waking up agent...',
        null,
      ],
      [
        // A thread's seat with nothing behind it has no spawn coming - only
        // its orchestrator can start it - so its line keeps saying so.
        {
          slot: { org: 'Busytools', project: 'forge', label: 'w1' },
          seat: seatRead({
            lifecycle: null,
            waking: true,
            reason: 'no session has been started here',
          }),
        },
        'not running',
        'no session has been started here',
      ],
    ];

    for (const [props, line, sub] of cases) {
      open(props);
      expect(drawn(), `the slot says why: ${line}`).toContain(line);
      if (sub !== null) expect(drawn(), 'and what to do about it').toContain(sub);
      expect(document.querySelector('textarea'), 'a blocked box takes no keys').toBeNull();
      void unmount(app as Record<string, unknown>);
      app = null;
      document.body.innerHTML = '';
    }
  });

  /**
   * **Every narrative hold draws the same way: one band, the sweep, only the
   * text changing.** The selector is the pin - a pin on the line alone would
   * survive the animation being dropped, which is how it goes missing. The
   * error state shares the band in its own tone, and the thread's stop draws
   * no motion at all, because neither is progress.
   */
  it('draws every narrative hold with the one sweep, and no motion on a stop', () => {
    const cases: [Partial<ComposerProps>, string][] = [
      [{ seat: seatRead({ lifecycle: 'Spawning' }) }, 'Waking up agent...'],
      [{ seat: seatRead({ waking: true, lifecycle: null, reason: null }) }, 'Waking up agent...'],
      [
        {
          record: record({
            composer: { take: null, notice: null, machine: 'compacting' },
          }),
        },
        'compacting this session',
      ],
      [
        {
          record: record({
            composer: { take: null, notice: null, machine: 'handoff' },
          }),
        },
        'handing this session over',
      ],
      [{ reading: true }, 'Reading the conversation...'],
    ];
    for (const [props, line] of cases) {
      open(props);
      expect(drawn(), `the band says ${line}`).toContain(line);
      expect(
        document.querySelector('.blocked .b1 .shimmer')?.textContent,
        `${line} lost the sweep`,
      ).toBe(line);
      void unmount(app as Record<string, unknown>);
      app = null;
      document.body.innerHTML = '';
    }

    // The error: the same band, its own tone, no motion.
    open({ seat: seatRead({ lifecycle: 'Failed', reason: 'the CLI exited with status 1' }) });
    expect(drawn(), 'the error line moved').toContain('Input disabled due to error');
    expect(document.querySelector('.blocked.err'), 'the error lost its tone').not.toBeNull();
    expect(document.querySelector('.blocked .shimmer'), 'the error is not progress').toBeNull();

    // The thread's stop: a dead seat, said plainly.
    void unmount(app as Record<string, unknown>);
    app = null;
    document.body.innerHTML = '';
    open({
      slot: { org: 'Busytools', project: 'forge', label: 'w1' },
      seat: seatRead({ waking: true, lifecycle: null, reason: null }),
    });
    expect(drawn(), 'the stop line moved').toContain('not running');
    expect(document.querySelector('.blocked .shimmer'), 'a stop is not progress').toBeNull();
  });

  /**
   * **A machine turn takes the box and hands it back with the draft.** The
   * handoff and a compaction are turns the person cannot type into, so the
   * box stands down while they run - and the words already typed are the
   * reader's, so they come back with the box rather than going with the turn.
   */
  it('keeps a draft through a machine turn and hands it back after', () => {
    const harness = open({ dictation: true });
    type('the next thing I want to say');
    expect(document.querySelector('.mic'), 'the control is there before the turn').not.toBeNull();

    for (const [machine, line] of [
      ['handoff', 'handing this session over'],
      ['compacting', 'compacting this session'],
    ] as const) {
      harness.page.record = record({
        composer: { take: null, notice: null, machine },
      });
      flushSync();
      expect(drawn(), 'the composer says what is running').toContain(line);
      expect(document.querySelector('textarea'), 'a machine turn takes the box').toBeNull();
      expect(document.querySelector('.send'), 'and the send').toBeNull();
      expect(document.querySelector('.mic'), 'and the mic').toBeNull();
      expect(document.querySelector('.b1 .shimmer'), 'and it draws the sweep').not.toBeNull();
      expect(document.querySelector('.b1 .ring'), 'and no second animation beside it').toBeNull();
    }

    harness.page.record = record({
      composer: { take: null, notice: null, machine: null },
    });
    flushSync();
    expect(field().value, "the reader's words come back with the box").toBe(
      'the next thing I want to say',
    );
  });

  /**
   * **A parked ask outranks the machine blocker.** Both machine turns are
   * ordinary tool-using turns - the judgment turn writes memory files and
   * stops processes - so they raise permission asks, and this composer is the
   * only surface that answers them. A machine line drawn over one would wedge
   * the seat: the dock could not draw, and the CLI would wait for an answer
   * nobody can give for ever.
   */
  /**
   * **The bound key opens nothing under a machine turn.** The box draws no
   * mic and no field there, so the absence of a control proves nothing: the
   * key is a window listener, and without the gate it would open the capture
   * and land the words in a draft nobody can see.
   */
  it('opens no capture from the bound key while a machine turn owns the box', async () => {
    // **The control first.** An empty send below proves nothing unless the
    // same press begins a take on a live box - the key is a window listener,
    // and a misspelt code would read exactly like the gate working.
    const live = open({ dictation: true });
    key('ControlRight', 'keydown');
    await opened();
    expect(live.sent, 'the control: a live box begins the take').toHaveLength(1);
    void unmount(app as Record<string, unknown>);
    app = null;
    document.body.innerHTML = '';

    const harness = open({
      dictation: true,
      record: record({
        composer: { take: null, notice: null, machine: 'handoff' },
      }),
    });

    key('ControlRight', 'keydown');
    // The same turns the control gave the open, so an empty send means the
    // gate refused rather than the promise not having settled.
    await opened();

    expect(harness.sent, 'the key begins nothing under a machine turn').toEqual([]);
  });

  it('draws and answers a parked ask through a machine turn', () => {
    const harness = open({
      record: record({
        composer: { take: null, notice: null, machine: 'handoff' },
        pending_asks: [permissionAsk()],
      }),
    });

    expect(drawn(), 'the ask is what the slot draws').toContain('Allow once');
    expect(drawn(), 'and the machine line stays out of its way').not.toContain(
      'handing this session over',
    );

    const allow = [...document.querySelectorAll('.dock .acts .btn')].find((button) =>
      button.textContent?.includes('Allow once'),
    );
    if (!(allow instanceof HTMLElement)) throw new Error('the dock drew no allow');
    allow.click();
    flushSync();

    const [sent] = harness.sent;
    expect(sent?.command['respond_permission'], 'the answer reaches the core').toMatchObject({
      key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
      tool_id: 'tu-1',
      outcome: { outcome: 'selected', option_id: 'opt-once' },
    });
  });

  /**
   * The waking line carries its own motion: a sweep through the words rather
   * than the ring, because a ring beside a moving line is two animations
   * saying one thing. The loads guidance's shape - a gradient sweep reads as
   * loading more clearly than a pulse, and one loop is the whole of it.
   */
  it('draws the waking line as a sweep, with no second animation beside it', () => {
    open({ seat: seatRead({ lifecycle: 'Spawning' }) });

    expect(drawn(), 'the box lost the waking line').toContain('Waking up agent...');
    expect(document.querySelector('.b1 .shimmer'), 'the waking line does not sweep').not.toBeNull();
    expect(
      document.querySelector('.b1 .ring'),
      'the waking line draws a ring beside its own motion',
    ).toBeNull();

    // The orchestrator's own wake arm carries the same pair: an edit that left the
    // sweep on the spawn arm alone would keep everything above green.
    void unmount(app as Record<string, unknown>);
    app = null;
    document.body.innerHTML = '';
    open({ seat: seatRead({ lifecycle: null, waking: true, reason: null }) });
    expect(
      document.querySelector('.b1 .shimmer'),
      "the orchestrator's wake lost its sweep",
    ).not.toBeNull();
    expect(document.querySelector('.b1 .ring'), 'a ring joined the orchestrator wake').toBeNull();
  });

  /**
   * **A question raised while the turn is still running is drawn.**
   *
   * A render pin, not a reproduction of the 2026-12-02 stall: every ask is
   * raised mid-turn (the asking tool runs inside the turn), so a dock gated
   * on an idle seat would hide all of them until the turn ended, and this
   * pins the state the composer draws when the record carries one.
   */
  it('draws a question raised while the turn is still running', () => {
    open({ record: record({ header: { turn_in_flight: true }, pending_asks: [questionAsk()] }) });
    expect(drawn(), 'the question is the body while the turn runs').toContain(
      'Pick the environments to deploy to.',
    );
  });

  it('takes the mark off a send the core has started, and keeps the words', async () => {
    const harness = open();
    type('push it once CI is green');
    press('Enter');
    await crossed();
    expect(echoAt(SLOT)?.state, 'the send is on its way').toBe('sending');

    harness.page.record = record({ header: { turn_in_flight: true } });
    flushSync();

    // The press is the core's from here: the sending card goes, and the chat
    // row the turn drew is the words' one home.
    expect(echoAt(SLOT), 'the taken send leaves the pile').toBeUndefined();
  });

  /**
   * A send into a turn that was already running did not start it.
   *
   * `turn_in_flight` says the core has a turn, not that it has THIS send. On a
   * seat already running, the take effect fired the moment the echo was posted
   * and flipped it straight to `taken` - and `refuse` rewrites only a send
   * still on its way, so the server's refusal landed nowhere: the words stayed
   * drawn with no mark, no reason and no way to send them again.
   */
  it('keeps a mid-turn send on its way, so a refusal can land on it', async () => {
    const harness = open({ record: record({ header: { turn_in_flight: true } }) });
    type('run the gate again');
    sendBox();
    await crossed();

    expect(echoAt(SLOT)?.state, 'the turn was already running, so this send did not start it').toBe(
      'sending',
    );

    harness.say({ kind: 'error', what: 'dispatch', why: 'the session is not running' });
    flushSync();

    expect(echoAt(SLOT), 'and the refusal has somewhere to land').toMatchObject({
      state: 'not_sent',
      words: 'run the gate again',
      reason: 'the session is not running',
    });
  });

  it('ignores a seat-named dispatch transcript error', async () => {
    const harness = open({ record: record({ header: { turn_in_flight: true } }) });
    type('run the gate again');
    sendBox();
    await crossed();
    expect(echoAt(SLOT)?.state, 'the send is on its way').toBe('sending');

    harness.say({
      kind: 'error',
      what: 'dispatch',
      why: 'forge holds no session for Busytools/forge/orchestrator',
      seat: SLOT,
    });
    flushSync();

    expect(echoAt(SLOT)?.state, 'the transcript refusal left the send alone').toBe('sending');
    expect(drawn(), 'and no refusal was drawn on the box').not.toContain('holds no session');
  });

  /**
   * **A send reads the seat's state as it is now, not as the page last drew
   * it.** The record this box draws is written once per painted frame, so the
   * frame that opened a turn can be on the seat and not yet in the record -
   * and a send read off the record posts as "no turn was running", is taken by
   * the very publish that carries the turn, and loses the refusal that comes
   * for it, which a taken send can no longer be given.
   */
  it('keeps a send on its way for a turn applied but not drawn yet', async () => {
    const on = wire();
    // The turn is on the seat already...
    on.hold(SLOT, { chat_appended: { key: SLOT, msg: openTurn() } });
    // ...while the record this box draws has not been written with it.
    const harness = open({ record: record({ header: { turn_in_flight: false } }) }, on);
    type('run the gate again');
    sendBox();
    await crossed();

    // The paint that carries the turn arrives.
    harness.page.record = record({ header: { turn_in_flight: true } });
    flushSync();

    expect(
      echoAt(SLOT)?.state,
      'a send into the turn already on the seat was taken by the paint carrying it',
    ).toBe('sending');
  });

  /**
   * The record in hand can be another seat's - the page keeps this composer
   * mounted across a switch - and its turn says nothing about this seat.
   */
  it("does not take this seat's send with another seat's record in hand", async () => {
    const harness = open();
    type('for the seat I am on');
    sendBox();
    await crossed();
    expect(echoAt(SLOT)?.state, 'on its way').toBe('sending');

    harness.page.record = record({ slot: ELSEWHERE, header: { turn_in_flight: true } });
    flushSync();

    expect(echoAt(SLOT)?.state, "another seat's turn is not this send being taken").toBe('sending');
  });

  /**
   * A send the reader walked away from is still theirs.
   *
   * Leaving a seat used to drop every other seat's send still on its way, so a
   * refusal that arrived after the switch was heard by nobody: the row, the
   * reason and the way to send it again all went with the echo.
   */
  it('keeps a send the reader left, so a refusal still finds it', async () => {
    const harness = open();
    type('send it before I move on');
    sendBox();
    await crossed();

    harness.page.slot = ELSEWHERE;
    harness.page.record = record({ slot: ELSEWHERE });
    flushSync();

    harness.say({ kind: 'error', what: 'dispatch', why: 'the session is not running' });
    flushSync();

    expect(echoAt(SLOT), 'the send the reader left behind still hears the refusal').toMatchObject({
      state: 'not_sent',
      words: 'send it before I move on',
      reason: 'the session is not running',
    });
  });

  /**
   * A seat switch leaves the keyboard in the box, which is the page's resting
   * focus (#1669): nothing on a switch steals the caret. The composer stays
   * mounted across a switch, so the field a reader was typing in is the field
   * they are typing in still - and that is exactly what this pins, that no
   * effect keyed on the seat grabs the keyboard or lets it go. A remount would
   * re-run the mount's own focus effect and the caret would never reach the
   * body, which is the draft tests' ground rather than this one's.
   */
  it('leaves the keyboard in the box across a seat switch', () => {
    const harness = open();
    expect(document.activeElement, 'the box starts with the keyboard').toBe(field());

    harness.page.slot = ELSEWHERE;
    harness.page.record = record({ slot: ELSEWHERE });
    flushSync();

    expect(document.activeElement, 'and still has it after the switch').toBe(field());
  });

  it('names the slash command a turn is still working on', async () => {
    const harness = open();
    type('/compact');
    // Enter takes the row the list is offering - the command itself - and the
    // next one sends it, which is the order a reader's hands move in.
    press('Enter');
    press('Enter');
    flushSync();
    await crossed();

    harness.page.record = record({ header: { turn_in_flight: true } });
    flushSync();

    expect(drawn(), 'the reader is told what they are waiting for').toContain('Running /compact');
    expect(
      document.querySelector('.blocked .b1 .shimmer')?.textContent,
      'the command line lost the same sweep every hold draws',
    ).toBe('Running /compact');
  });

  it('rests as one row when it has nothing to put in a footer', () => {
    open();

    expect(
      document.querySelector('.foot'),
      'a box with no controls and no draft drew a footer row',
    ).toBeNull();
  });

  /**
   * **An idle bar is one row, whatever else the seat is doing** (the maintainer,
   * 2026-10-09), so the controls ride the field's own line.
   *
   * The gate was `filled || dictation || running`, which made a seat with a
   * live turn two rows tall for a stop button nobody was looking at. **Both
   * arms of the new gate are pinned by nothing else**: reverting it whole, or
   * keeping `filled` alone, leaves every other test in this file green.
   */
  it('rests as one row with its controls on the field, draftless with a turn running', () => {
    open({ dictation: true, record: record({ header: { turn_in_flight: true } }) });

    expect(document.querySelector('.foot'), 'an idle bar drew a second row').toBeNull();
    expect(document.querySelector('.line .mic'), 'the mic left the field line').not.toBeNull();
    expect(document.querySelector('.line .stop'), 'the stop left the field line').not.toBeNull();
  });

  /** The other arm: a recording takes the draft's own line, controls on it. */
  it("gives a recording the draft's own line, with the controls on it", () => {
    const harness = open({ dictation: true });
    harness.page.record = record({
      composer: { take: take(), notice: null, machine: null },
    });
    flushSync();

    expect(document.querySelector('.line .tc'), 'the take took no row').not.toBeNull();
    expect(
      document.querySelector('.line .mic'),
      'the mic did not stay on the row the take runs in',
    ).not.toBeNull();
    expect(document.querySelector('.foot'), 'a recording grew a second row').toBeNull();
  });

  /**
   * **The mic keeps the caret when a started take redraws it.**
   *
   * The gate destroys and rebuilds the button as the take takes the row, so a
   * reader who pressed the mic from the keyboard would lose the caret to the
   * body - Enter could no longer finish the take.
   */
  it('keeps the caret on the mic when a started take redraws its row', () => {
    const harness = open({ dictation: true });
    const resting = document.querySelector('.line .mic');
    expect(resting, 'precondition: the mic rests on the field line').not.toBeNull();

    (resting as HTMLElement).focus();
    (resting as HTMLElement).click();
    harness.page.record = record({
      composer: { take: take(), notice: null, machine: null },
    });
    flushSync();

    expect(
      document.querySelector('.line .mic'),
      'precondition: the take redrew the mic for its row',
    ).not.toBeNull();
    expect(document.activeElement?.className, 'the caret fell off the mic').toContain('mic');
  });

  /**
   * **The body is one row, so a draft never grows a second one.** The controls
   * ride the field's own line at every width; the keys are a pointer's detail
   * on that same line. A foot returning here is the band growing for a draft,
   * which is the height this cut removes.
   */
  it('keeps the controls on the field row, so a draft grows no second row', () => {
    open({ dictation: true, record: record({ header: { turn_in_flight: true } }) });
    type('a draft');

    for (const control of ['.line .mic', '.line .stop', '.line .send']) {
      expect(
        document.querySelector(control),
        `${control} left the field's line for a row of its own`,
      ).not.toBeNull();
    }
    expect(
      document.querySelector('.foot'),
      'the band grew a second row under the draft',
    ).toBeNull();
  });

  /**
   * The field's row draws for a draft alone: an install that cannot dictate
   * has no mic, and a gate tightened to `dictation || running` would take the
   * send and both hints with it - the reachable case, since the router makes
   * dictation false whenever the wire omits it.
   */
  it('draws the send and the keys for a draft alone, with no dictation', () => {
    open();
    type('a draft');

    expect(document.querySelector('.line .send'), 'a draft drew no way to send it').not.toBeNull();
    expect(document.querySelector('.line .hints'), 'the keys went with the mic').not.toBeNull();
    expect(document.querySelector('.mic'), 'an install that cannot dictate drew a mic').toBeNull();
  });

  it('offers the way in only when this install can dictate, and a press is the trigger', async () => {
    open();
    expect(
      document.querySelector('.mic'),
      'a control it cannot honour is worse than none',
    ).toBeNull();
    void unmount(app as Record<string, unknown>);
    app = null;
    document.body.innerHTML = '';

    const harness = open({ dictation: true });
    const mic = document.querySelector('.mic');
    if (!(mic instanceof HTMLElement))
      throw new Error('an install that can dictate draws no way in');
    vi.useFakeTimers();
    try {
      // The press as a finger delivers it: down, up, then the click - with the
      // release cancelling the hold, so advancing past the threshold after it
      // must open nothing.
      mic.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
      vi.advanceTimersByTime(100);
      mic.dispatchEvent(new MouseEvent('pointerup', { bubbles: true }));
      mic.click();
      vi.advanceTimersByTime(400);
    } finally {
      vi.useRealTimers();
    }
    for (let turn = 0; turn < 4; turn += 1) await Promise.resolve();
    flushSync();

    expect(harness.sent.at(-1)?.command['dictate_stream'], 'a press is the trigger').toBeDefined();
    expect(harness.sent, 'and only the one take began').toHaveLength(1);
    expect(document.querySelector('.pop'), 'a quick press opens no panel').toBeNull();
  });

  it('opens the settings on a hold, and the release starts nothing', async () => {
    vi.useFakeTimers();
    try {
      const harness = open({ dictation: true });
      const mic = document.querySelector('.mic');
      if (!(mic instanceof HTMLElement))
        throw new Error('an install that can dictate draws no way in');

      mic.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
      vi.advanceTimersByTime(450);
      for (let turn = 0; turn < 4; turn += 1) await Promise.resolve();
      flushSync();

      expect(document.querySelector('.pop'), 'the hold is the door').not.toBeNull();
      expect(harness.sent, 'and the hold starts no take').toEqual([]);

      mic.dispatchEvent(new MouseEvent('pointerup', { bubbles: true }));
      mic.click();
      for (let turn = 0; turn < 4; turn += 1) await Promise.resolve();
      flushSync();
      expect(harness.sent, 'the release does not read as a press').toEqual([]);
      expect(document.querySelector('.pop'), 'and the settings stay open').not.toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("re-anchors the swallow at the release, so a long hold's click is not a press", async () => {
    vi.useFakeTimers();
    try {
      const harness = open({ dictation: true });
      const mic = document.querySelector('.mic');
      if (!(mic instanceof HTMLElement))
        throw new Error('an install that can dictate draws no way in');

      // A slow hold: past the threshold AND past the swallow's window measured
      // from the fire - the release's click is still the hold's, not a press.
      mic.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
      vi.advanceTimersByTime(450);
      vi.advanceTimersByTime(900);
      mic.dispatchEvent(new MouseEvent('pointerup', { bubbles: true }));
      mic.click();
      for (let turn = 0; turn < 4; turn += 1) await Promise.resolve();
      flushSync();

      expect(document.querySelector('.pop'), 'the hold is still the door').not.toBeNull();
      expect(harness.sent, 'a long hold does not start a take on release').toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it('expires the swallow, so a hold with no trailing click does not eat the next press', async () => {
    vi.useFakeTimers();
    try {
      const harness = open({ dictation: true });
      const mic = document.querySelector('.mic');
      if (!(mic instanceof HTMLElement))
        throw new Error('an install that can dictate draws no way in');

      // A hold whose click never arrives (a drag off, or a touch long-press):
      // the swallow must lapse, or the NEXT activation silently does nothing.
      mic.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
      vi.advanceTimersByTime(450);
      mic.dispatchEvent(new MouseEvent('pointerup', { bubbles: true }));
      vi.advanceTimersByTime(900);
      mic.click();
      for (let turn = 0; turn < 4; turn += 1) await Promise.resolve();
      flushSync();

      expect(
        harness.sent.at(-1)?.command['dictate_stream'],
        'a stale swallow ate the next press',
      ).toBeDefined();
    } finally {
      vi.useRealTimers();
    }
  });

  it('opens the settings from the keyboard door, with no take', () => {
    const harness = open({ dictation: true });
    const mic = document.querySelector('.mic');
    if (!(mic instanceof HTMLElement))
      throw new Error('an install that can dictate draws no way in');

    mic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();

    expect(document.querySelector('.pop'), 'Shift+Enter is the hold for a keyboard').not.toBeNull();
    expect(harness.sent, 'and starting nothing').toEqual([]);
  });
});

/**
 * The push-to-talk key, which starts a take from anywhere in the box.
 *
 * The binding and the mode are read off the record rather than assumed: they
 * are the user's `forge.toml`, and a page that hardcoded a chord would honour a
 * different key on every install that moved it. `dictate-key.test.ts` pins what
 * a press MEANS; this pins what the box DOES with it.
 */
describe('the key', () => {
  /** A record whose composer carries the binding and the mode under test. */
  /** The seat's own storage key, which the page reads its pick and default by. */
  const SEAT = subjectKey({ session: SLOT });

  const bound = (bind: string, mode: string, take: Record<string, unknown> | null = null) =>
    record({
      composer: { take, notice: null, machine: null, bind, mode },
    });

  it('brings the keyboard to the box before the take starts', async () => {
    const harness = open({ dictation: true });
    harness.page.record = bound('right_cmd', 'auto');
    flushSync();

    // The reader's hands are elsewhere - a rail link, the mic button, the body
    // - and the shortcut is meant to move the focus to the box first, so the
    // transcript lands where the keys would (#1669's third transition).
    field().blur();
    expect(document.activeElement, 'the control starts with the caret off the box').not.toBe(
      field(),
    );

    key('ControlRight', 'keydown');
    expect(document.activeElement, 'the start brings the keyboard to the box').toBe(field());
    await opened();
    expect(harness.sent, 'and only then starts listening').toHaveLength(1);
  });

  it('starts a take on the bound key, and transcribes it when the key is held', async () => {
    vi.useFakeTimers();
    try {
      const harness = open({ dictation: true });
      harness.page.record = bound('right_cmd', 'auto');
      flushSync();

      key('ControlRight', 'keydown');
      await opened();
      expect(harness.sent, 'the key is how a take begins').toEqual([
        {
          command: {
            dictate_stream: {
              key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
              options: { styling: 'semi_formal', structure: 'prose', context: 'general' },
              surface: 'composer',
            },
          },
        },
      ]);

      vi.advanceTimersByTime(500);
      key('ControlRight', 'keyup');
      settle();
      expect(harness.sent.at(-1)?.command, 'a hold released transcribes what was said').toEqual({
        dictate_stop: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          submit: true,
        },
      });
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * The states a take passes through, named in order.
   *
   * This is the lie the maintainer reported: the row said recording while the microphone
   * was still warming up, so the first words were spoken into a take that
   * already claimed to be keeping them. **The open is the band's own state
   * now, and adds no line** - the words read here are its status line for a
   * screen reader, which is the state said rather than drawn - and then the
   * row says `ready` until a frame carries a real sample, which is where
   * recording actually begins.
   */
  it('names the open, says ready, and only calls it recording on real audio', async () => {
    mic.held.gated = true;
    try {
      const harness = open({ dictation: true });
      harness.page.record = bound('right_cmd', 'auto');
      flushSync();

      key('ControlRight', 'keydown');
      flushSync();
      expect(
        document.querySelector('.tc'),
        'no row claims a take that does not exist yet',
      ).toBeNull();
      expect(
        document.querySelector('.comp .slot > .notice'),
        'and the press writes no line into the composer',
      ).toBeNull();

      mic.held.release?.();
      await opened();
      expect(drawn(), 'the capture is open, and nothing has arrived yet').toContain('ready');
      expect(document.querySelector('.tc'), 'the row is up once there is a take').not.toBeNull();

      // A frame of digital silence is a device still waking, not a reader
      // speaking: the row must not call that recording.
      mic.held.onFrame?.(new Uint8Array(641));
      flushSync();
      expect(drawn(), 'silence is not speech').toContain('ready');
      expect(document.querySelector('.tc .wave'), 'and there is no audio to draw').toBeNull();

      mic.held.onFrame?.(encodeFrame([0.5]));
      flushSync();
      expect(
        document.querySelector('.tc .wave'),
        'the first real sample starts the graph',
      ).not.toBeNull();
      expect(
        document.querySelector('.tc .sr')?.textContent,
        'and the state a screen reader hears says so',
      ).toBe('dictating');
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
    }
  });

  /**
   * A capture the device is feeding nothing is said out loud, while it is
   * happening.
   *
   * A device layer that hands digital silence - a per-app mic mode, a privacy
   * toggle, another app on the microphone - reads `ready` for the whole take
   * and draws no graph, and until now the reader only learned it once the take
   * ended. The line is withdrawn the moment a sample lands, so it can never
   * stand over a take that is speaking.
   */
  it('says the capture is producing nothing once a take has run without signal', async () => {
    mic.held.gated = true;
    try {
      vi.useFakeTimers();
      const harness = open({ dictation: true });
      harness.page.record = bound('right_cmd', 'auto');
      flushSync();

      key('ControlRight', 'keydown');
      mic.held.release?.();
      await opened();
      mic.held.onFrame?.(new Uint8Array(641));

      vi.advanceTimersByTime(SILENT_NOTICE_MS - 1);
      flushSync();
      expect(document.querySelector('.tc .silent'), 'nothing is said inside the bound').toBeNull();

      vi.advanceTimersByTime(1);
      flushSync();
      expect(
        document.querySelector('.tc .silent')?.textContent,
        'the capture has produced nothing for seconds, so the take line says so',
      ).toContain('nothing is coming through it');

      mic.held.onFrame?.(encodeFrame([0.5]));
      flushSync();
      expect(
        document.querySelector('.tc .silent'),
        'and a real sample withdraws it at once',
      ).toBeNull();
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
      vi.useRealTimers();
    }
  });

  /**
   * A release inside the bound is not the row's to speak into.
   *
   * The take is still non-null while it drains, and `flowing` is still false
   * on a take that never spoke, so the bound firing mid-drain would flash the
   * sentence over a take that is already ending.
   */
  it('never says it for a take released at the bound', async () => {
    mic.held.gated = true;
    try {
      vi.useFakeTimers();
      const harness = open({ dictation: true });
      harness.page.record = bound('right_cmd', 'auto');
      flushSync();

      key('ControlRight', 'keydown');
      mic.held.release?.();
      await opened();
      mic.held.onFrame?.(new Uint8Array(641));
      flushSync();

      vi.advanceTimersByTime(SILENT_NOTICE_MS - 100);
      key('ControlRight', 'keyup');
      flushSync();
      vi.advanceTimersByTime(100);
      flushSync();
      expect(
        document.querySelector('.tc .silent'),
        'the bound landing mid-drain must not say the capture is silent',
      ).toBeNull();
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
      vi.useRealTimers();
    }
  });

  /**
   * What the guards together buy, rather than either one alone: the bound
   * never sets its flag over a take that spoke (the timer's check), and the
   * line never draws over a take that is speaking (its own check, which is
   * the one the sibling above has teeth on - it dies on that guard removed).
   * The property here is the reader's: a take with a voice in it is never
   * called silent, whichever of the two is holding it up.
   */
  it('never says it for a take that speaks inside the bound', async () => {
    mic.held.gated = true;
    try {
      vi.useFakeTimers();
      const harness = open({ dictation: true });
      harness.page.record = bound('right_cmd', 'auto');
      flushSync();

      key('ControlRight', 'keydown');
      mic.held.release?.();
      await opened();
      mic.held.onFrame?.(encodeFrame([0.5]));
      flushSync();

      vi.advanceTimersByTime(SILENT_NOTICE_MS * 4);
      flushSync();
      expect(
        document.querySelector('.tc .silent'),
        'a take with a voice in it is never called silent',
      ).toBeNull();
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
      vi.useRealTimers();
    }
  });

  /**
   * A press inside the release's drain window is absorbed, not refused.
   *
   * The release keeps the capture open for a moment so the audio in flight
   * lands, and the take is still on this side until it does. The press has
   * nothing to start - the take it would refuse is the one the reader just
   * let go of - so it is a no-op rather than the "in use" line, which would
   * name the reader's own take back at them.
   */
  it('absorbs a press that lands while the release is draining', async () => {
    vi.useFakeTimers();
    try {
      const harness = open({ dictation: true });
      harness.page.record = bound('right_cmd', 'auto');
      flushSync();

      key('ControlRight', 'keydown');
      await opened();
      vi.advanceTimersByTime(500); // a hold, not a tap
      key('ControlRight', 'keyup'); // the release starts the drain
      flushSync();

      key('ControlRight', 'keydown'); // a press inside the window
      flushSync();
      expect(harness.sent, 'nothing new starts').toHaveLength(1);
      expect(drawn(), 'and nothing is refused by name').not.toContain('in use');

      settle();
      await Promise.resolve();
      expect(harness.sent.at(-1)?.command, 'and the take still stops once').toEqual({
        dictate_stop: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          submit: true,
        },
      });
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **A take whose capture never opened takes its arm with it.** A refused
   * permission draws the line, and no start ever reaches the server - so the
   * record's notice never goes null, and an arm left standing was ridden by
   * the next landing on the seat, which is another client's take (the gate's
   * Important, 2026-10-15).
   */
  it('drops the arm of a take whose capture never opened', async () => {
    const harness = open({ dictation: true });
    mic.held.refuse = true;
    try {
      key('ControlRight', 'keydown');
      await opened();
      key('ControlRight', 'keyup');

      expect(drawn(), 'the failure draws its line').toContain('the microphone was refused');
      expect(harness.sent, 'and nothing reached the server, so no start ever comes').toEqual([]);

      harness.page.record = withNotice(LANDED);
      flushSync();

      expect(field().value, "the failed take's arm rode a landing that was not its own").toBe('');
    } finally {
      mic.held.refuse = false;
    }
  });

  /**
   * The press writes no line into the composer.
   *
   * The maintainer, in the #2159 look: "the layout of the composer shifts up and down
   * ... the text comes in between". The open is the band's own state now - a
   * colour that breathes, and a status line for a screen reader - so pressing
   * the key adds no row and moves nothing.
   */
  it('draws the open on the band only once it takes a moment', async () => {
    mic.held.gated = true;
    try {
      vi.useFakeTimers();
      const harness = open({ dictation: true });
      harness.page.record = bound('right_cmd', 'auto');
      flushSync();
      expect(document.querySelector('.comp .slot > .notice'), 'nothing is said yet').toBeNull();

      key('ControlRight', 'keydown');
      flushSync();
      expect(
        document.querySelector('.comp .surf')?.classList.contains('load'),
        'a press alone draws nothing: the desktop open is tens of milliseconds',
      ).toBe(false);

      // An open that outlasts the delay is a state worth drawing: a browser's
      // is the permission round trip and the audio graph's start.
      vi.advanceTimersByTime(500);
      flushSync();
      expect(
        document.querySelector('.comp .surf')?.classList.contains('load'),
        'an open that takes a moment says so on the band',
      ).toBe(true);
      expect(document.querySelector('.comp .sr')?.textContent, 'and a screen reader hears it').toBe(
        'opening the microphone',
      );
      expect(document.querySelector('.comp .slot > .notice'), 'and no line is added').toBeNull();

      mic.held.release?.();
      await opened();
      expect(
        document.querySelector('.comp .slot > .notice'),
        'and none once the open is over either',
      ).toBeNull();
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
      vi.useRealTimers();
    }
  });

  /**
   * A record still transcribing is not what the band is about once this page
   * holds a take of its own.
   *
   * The record keeps the last take through its transcription, so it can still
   * be showing one while this page's next take is live - and the band must
   * follow this page's own take rather than the one the record is finishing
   * (the maintainer, in the look: "the color changes, and then goes back to orange").
   */
  it("keeps the band on this page's take while the record shows a transcribing one", async () => {
    const harness = open({ dictation: true });
    harness.page.record = bound('right_cmd', 'auto');
    flushSync();

    key('ControlRight', 'keydown');
    await opened();

    // The record now carries the previous take, still transcribing.
    harness.page.record = bound(
      'right_cmd',
      'auto',
      take({ phase: 'transcribing', progress: [1, 4] }),
    );
    flushSync();

    const surf = () => document.querySelector('.comp .surf');
    expect(surf()?.classList.contains('tr'), "the record's transcribing must not win").toBe(false);
    expect(surf()?.classList.contains('rec'), "the band is this page's own take").toBe(true);
  });

  /**
   * The card's counts move, rather than freezing at their first draw.
   *
   * The card draws them from the ring's own signals, so frames pushed while
   * the take runs keep moving it; a card stuck at its first draw would show
   * the first second of a thirty-second take, which is the reading the counts
   * exist to make impossible.
   */
  it('moves the card counts as the take produces frames', async () => {
    const shared = wire();
    const harness = open({ dictation: true }, shared);
    harness.page.record = bound('right_cmd', 'auto');
    flushSync();

    key('ControlRight', 'keydown');
    await opened();
    // The server's `dictate_started` is what puts the take on the record, and
    // with it the card this test reads.
    harness.page.record = bound('right_cmd', 'auto', take());
    flushSync();

    const card = () => document.querySelector('.tc')?.textContent ?? '';
    const frame = new Uint8Array(641);
    for (let at = 0; at < 12; at += 1) mic.held.onFrame?.(frame);
    flushSync();
    expect(card(), 'the count at the first draw').toContain('12 fr');
    expect(card(), 'and the bytes the socket took with them').toContain('7.5 KB');

    // The socket stops taking and the take keeps producing: the two halves
    // move apart, and the frames the socket did not take are named rather
    // than left to be inferred from the gap.
    shared.takes = false;
    for (let at = 0; at < 100; at += 1) mic.held.onFrame?.(frame);
    flushSync();
    expect(card(), 'the frames produced, a hundred of them later').toContain('112 fr');
    expect(card(), 'while the bytes taken stay where the socket left them').toContain('7.5 KB');
  });

  /**
   * The pace is a live reading, not the one the card opened on.
   *
   * It is computed from the ring's own samples when the card draws, so a card
   * that only recomputed when the pace ITSELF changed would freeze on the
   * zero it opened with - the frame counter is what has to bring the repaint,
   * and this walks a second of the take's own cadence to prove it does.
   */
  it('shows a pace that moved with the take', async () => {
    vi.useFakeTimers();
    try {
      const harness = open({ dictation: true });
      harness.page.record = bound('right_cmd', 'auto');
      flushSync();

      key('ControlRight', 'keydown');
      await opened();
      harness.page.record = bound('right_cmd', 'auto', take());
      flushSync();

      const card = () => document.querySelector('.tc')?.textContent ?? '';
      expect(card(), 'the pace it opened on, before a frame has moved').toContain('0 KB/s');

      // Fifty frames twenty milliseconds apart: 641 bytes each over the
      // window's own 0.98 s, which is 32_050 B/s.
      for (let at = 0; at < 50; at += 1) {
        vi.advanceTimersByTime(20);
        mic.held.onFrame?.(new Uint8Array(641));
      }
      flushSync();

      expect(card(), 'the pace a second of the take later').toContain('31 KB/s');
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * The graph reads this side's own frames, not the record's echo of them.
   *
   * The record's levels are whatever the core last metered and sent back; the
   * card's own reading is the audio it just produced. This drives frames the
   * socket does not take at all, which the record's levels never see - so a
   * card drawing those would hold still and this one moves.
   */
  it("reads the graph off its own frames, not the record's levels", async () => {
    const shared = wire();
    const harness = open({ dictation: true }, shared);
    harness.page.record = bound('right_cmd', 'auto');
    flushSync();

    key('ControlRight', 'keydown');
    await opened();
    harness.page.record = bound('right_cmd', 'auto', take());
    flushSync();

    // The take spans the draft's line, so the graph is the envelope: its
    // newest point is the last reading, and its y is what that reading drew.
    const newest = (): number | undefined => {
      const d = document.querySelector('.tc .wave path.area')?.getAttribute('d') ?? '';
      const match = / 100 ([\d.]+) L 100 100 L 0 100 Z$/.exec(d);
      return match === null ? undefined : Number(match[1]);
    };
    mic.held.onFrame?.(encodeFrame([0.9]));
    flushSync();
    expect(newest(), "a loud frame's own reading (94% tall, so y 6)").toBe(6);

    // A quieter frame the socket does not take: the record's levels never see
    // it, and the card's graph reads it anyway.
    shared.takes = false;
    mic.held.onFrame?.(encodeFrame([0.4]));
    flushSync();
    expect(newest(), 'and a quieter one, read where it was produced (83%, y 17)').toBe(17);
  });

  /**
   * The counts outlive the capture, because the take does.
   *
   * A local take lets go of the microphone at the release, while the record
   * keeps drawing the same take through transcription - so the counts the
   * page produced are kept until the card that draws them goes.
   */
  it('keeps the card counts while the take transcribes, after the release', async () => {
    vi.useFakeTimers();
    try {
      const harness = open({ dictation: true });
      harness.page.record = bound('right_cmd', 'auto');
      flushSync();

      key('ControlRight', 'keydown');
      await opened();
      harness.page.record = bound('right_cmd', 'auto', take());
      flushSync();

      for (let at = 0; at < 12; at += 1) mic.held.onFrame?.(new Uint8Array(641));
      vi.advanceTimersByTime(500);
      key('ControlRight', 'keyup');

      // The server moves the same take to transcribing, which is the card the
      // reader is looking at now; the page's own capture is already gone.
      harness.page.record = bound(
        'right_cmd',
        'auto',
        take({ phase: 'transcribing', progress: [2, 6] }),
      );
      flushSync();

      expect(drawn(), 'the card draws the take transcribing').toContain('2 of 6');
      expect(drawn(), 'with the frames it sent still beside it').toContain('12 fr');
      expect(drawn(), 'and no pace, which is a reading of a take still producing').not.toContain(
        'KB/s',
      );
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * The card's way out is Escape's way out.
   *
   * Both go through the take's own action, so the microphone is let go of
   * locally whichever the socket is doing, and the stop goes out when it can:
   * a close that only dispatched would do nothing at all on a closed socket.
   */
  it('abandons the take from the card, as Escape does', async () => {
    const harness = open({ dictation: true });
    harness.page.record = bound('right_cmd', 'auto');
    flushSync();

    key('ControlRight', 'keydown');
    await opened();
    harness.page.record = bound('right_cmd', 'auto', take());
    flushSync();

    const stops = mic.held.stops;
    const close = document.querySelector('.tc .x');
    if (!(close instanceof HTMLElement)) throw new Error('the card drew no way out');
    close.click();
    flushSync();

    expect(harness.sent.at(-1)?.command, 'the stop goes out as an abandon').toEqual({
      dictate_stop: {
        key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
        submit: false,
      },
    });
    expect(mic.held.stops, 'and the microphone is let go of on this side too').toBe(stops + 1);
  });

  /**
   * **A surface that goes stops its own take.** The microphone is the
   * client's, and a take left recording by a surface that unmounted is one no
   * live surface can stop: the next surface's start is refused by it, and the
   * refusal used to release the take that was still recording.
   */
  it('stops its take when the surface unmounts', async () => {
    const harness = open({ dictation: true });
    harness.page.record = bound('right_cmd', 'auto');
    flushSync();

    key('ControlRight', 'keydown');
    await opened();
    harness.page.record = bound('right_cmd', 'auto', take());
    flushSync();

    const stops = mic.held.stops;
    await unmount(app as Record<string, unknown>);
    app = null;
    flushSync();

    expect(harness.sent.at(-1)?.command, 'the take is abandoned, not left recording').toEqual({
      dictate_stop: {
        key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
        submit: false,
      },
    });
    expect(mic.held.stops, 'and the microphone is let go of on this side too').toBe(stops + 1);
  });

  /**
   * **A submit under way is the reader's words already kept.** A cancel on a
   * draining take sends `submit:false` and clears the drain, so the words are
   * spent; the unmount must leave it alone.
   */
  it('leaves a submitting take alone when the surface unmounts', async () => {
    vi.useFakeTimers();
    try {
      const harness = open({ dictation: true });
      harness.page.record = bound('right_cmd', 'auto');
      flushSync();

      key('ControlRight', 'keydown');
      await opened();
      harness.page.record = bound('right_cmd', 'auto', take());
      flushSync();

      vi.advanceTimersByTime(500);
      key('ControlRight', 'keyup');
      flushSync();
      const sent = harness.sent.length;

      await unmount(app as Record<string, unknown>);
      app = null;
      flushSync();

      expect(harness.sent.length, 'a submit under way is not cancelled').toBe(sent);
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **An open in flight is the orphan one step earlier.** `take` is still null
   * while `opening` is true, and the awaited open would install the take after
   * the surface is gone. The queued cancel ends it the moment it exists.
   */
  it('cancels a take that lands after the surface unmounts', async () => {
    mic.held.gated = true;
    try {
      const harness = open({ dictation: true });
      harness.page.record = bound('right_cmd', 'auto');
      flushSync();

      key('ControlRight', 'keydown');
      await opened();
      expect(harness.sent, 'nothing has started while the open is in flight').toHaveLength(0);

      await unmount(app as Record<string, unknown>);
      app = null;
      flushSync();

      mic.held.release?.();
      await opened();

      expect(harness.sent.at(-1)?.command, 'the take that landed is abandoned').toEqual({
        dictate_stop: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          submit: false,
        },
      });
    } finally {
      mic.held.gated = false;
    }
  });

  /**
   * **A take this page did not start is not its to stop.** The record can
   * show one - a reloaded page, another view's on the seat - and the unmount
   * must not reach `act('cancel')`, whose `shown()` path would stop it.
   */
  it('does not stop a take this page did not start when the surface unmounts', async () => {
    const harness = open({ dictation: true });
    harness.page.record = bound('right_cmd', 'auto', take());
    flushSync();

    const sent = harness.sent.length;
    await unmount(app as Record<string, unknown>);
    app = null;
    flushSync();

    expect(harness.sent.length, 'a take this page did not start is not its to stop').toBe(sent);
  });

  /**
   * **A finish queued during the open is the reader's submit.** The unmount
   * must not overwrite it with a cancel: that spends the words they pressed
   * stop to keep.
   */
  it('lands a finish queued during the open when the surface unmounts', async () => {
    mic.held.gated = true;
    vi.useFakeTimers();
    try {
      const harness = open({ dictation: true });
      harness.page.record = bound('right_cmd', 'auto');
      flushSync();

      key('ControlRight', 'keydown');
      await opened();
      vi.advanceTimersByTime(500);
      key('ControlRight', 'keyup');
      flushSync();

      await unmount(app as Record<string, unknown>);
      app = null;
      flushSync();

      mic.held.release?.();
      await opened();
      vi.advanceTimersByTime(DRAIN_MS + FLUSH_SETTLE_MS + 10);

      expect(harness.sent.at(-1)?.command, 'the queued submit lands').toEqual({
        dictate_stop: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          submit: true,
        },
      });
    } finally {
      vi.useRealTimers();
      mic.held.gated = false;
    }
  });

  it('learns what the system default is from the first take that opens it', async () => {
    mic.held.resolved = { id: 'mic-2', label: 'Shure SM7B' };
    try {
      localStorage.removeItem('forge.dictate.default');
      const harness = open({ dictation: true });
      harness.page.record = bound('right_cmd', 'auto');
      flushSync();

      key('ControlRight', 'keydown');
      await opened();
      key('ControlRight', 'keyup');

      expect(
        localStorage.getItem('forge.dictate.default'),
        'the panel names the default from then on',
      ).toBe(JSON.stringify({ id: 'mic-2', label: 'Shure SM7B' }));
    } finally {
      mic.held.resolved = null;
      localStorage.removeItem('forge.dictate.default');
    }
  });

  it('learns nothing when the take opened a picked device', async () => {
    rememberDevice(SEAT, 'mic-9');
    mic.held.resolved = { id: 'mic-9', label: 'MacBook Pro Microphone' };
    try {
      const harness = open({ dictation: true });
      harness.page.record = bound('right_cmd', 'auto');
      flushSync();

      key('ControlRight', 'keydown');
      await opened();
      key('ControlRight', 'keyup');

      expect(
        localStorage.getItem('forge.dictate.default'),
        'a picked device is not the machine default',
      ).toBeNull();
    } finally {
      mic.held.resolved = null;
      rememberDevice(SEAT, null);
    }
  });

  it('learns nothing when the pick was cleared while the open ran', async () => {
    rememberDevice(SEAT, 'mic-2');
    mic.held.resolved = { id: 'mic-2', label: 'Shure SM7B' };
    mic.held.gated = true;
    try {
      const harness = open({ dictation: true });
      harness.page.record = bound('right_cmd', 'auto');
      flushSync();

      key('ControlRight', 'keydown'); // startTake captures the pick here
      await Promise.resolve();
      rememberDevice(SEAT, null); // the reader resets while the prompt is up
      mic.held.release?.(); // the permission lands; the picked stream resolves
      await opened();

      expect(
        localStorage.getItem('forge.dictate.default'),
        'the take asked for the picked device, so it names no default',
      ).toBeNull();
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
      mic.held.resolved = null;
      rememberDevice(SEAT, null);
    }
  });

  /**
   * A second seat reaches the server, which owns the refusal.
   *
   * The take is one per connection, and a page's guard sees only its own:
   * a second seat's page holds take state of its own, so its press goes out
   * on the same connection - and the server, which alone knows what that
   * connection already holds, refuses it by name. A client that blocked
   * locally would be guessing about a take it cannot see.
   */
  it('lets a second seat reach the server, which owns the refusal', async () => {
    const shared = wire();
    app = mount(Harness, {
      target: document.body,
      props: {
        wire: shared,
        initial: { record: bound('right_cmd', 'auto'), dictation: true },
        dictation: true,
      },
    });
    flushSync();
    second = mount(Harness, {
      target: document.body,
      props: {
        wire: shared,
        initial: {
          record: record({
            slot: ELSEWHERE,
            composer: {
              take: null,
              notice: null,
              machine: null,
              bind: 'right_cmd',
              mode: 'auto',
            },
          }),
          slot: ELSEWHERE,
          dictation: true,
        },
        dictation: true,
      },
    });
    flushSync();

    // One press: the window listener is each page's own, so both pages hear
    // the same key and each asks for its own seat's take.
    key('ControlRight', 'keydown');
    await opened();
    key('ControlRight', 'keyup');

    const seats = shared.sent
      .flatMap((sent) => {
        const start = sent.command['dictate_stream'];
        return start === undefined ? [] : [(start as { key: SessionSlot }).key.label];
      })
      .sort();
    expect(seats, 'both seats pressed once, and both starts reach the one connection').toEqual([
      'orchestrator',
      'other',
    ]);
  });

  /**
   * A gesture that lands while the microphone is still opening must END the
   * take it belongs to.
   *
   * The permission prompt is the everyday case for a first take in an
   * origin, and it is seconds long: a release dropped during it records past
   * the reader's hand until the next press stops it, which is the one gesture
   * this path had no cover for.
   */
  it('holds a release that lands while the microphone is opening', async () => {
    vi.useFakeTimers();
    mic.held.gated = true;
    mic.held.stops = 0;
    try {
      const harness = open({ dictation: true });
      harness.page.record = bound('right_cmd', 'hold');
      flushSync();

      key('ControlRight', 'keydown'); // the open begins and waits
      await Promise.resolve();
      key('ControlRight', 'keyup'); // the reader lets go during the prompt
      mic.held.release?.(); // the permission lands
      await opened();

      settle();
      expect(mic.held.stops, 'the take lets go of the microphone once its drain is done').toBe(1);
      expect(
        mic.held.onFrame,
        'and unhook the frames: audio posted after the release must go nowhere',
      ).toBeNull();
      expect(harness.sent.at(-1)?.command, 'the take is submitted, not left open').toEqual({
        dictate_stop: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          submit: true,
        },
      });
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
      vi.useRealTimers();
    }
  });

  /**
   * Escape inside the open window is the TAKE's, not the page's: a reader
   * cannot see the difference between a take that is opening and one that is
   * live, so the key has to consume there too - and the take it cancels must
   * never record a sample.
   */
  it('consumes Escape inside the open window', async () => {
    mic.held.gated = true;
    mic.held.stops = 0;
    try {
      const harness = open({ dictation: true });
      harness.page.record = bound('right_cmd', 'hold');
      flushSync();

      key('ControlRight', 'keydown'); // the open begins and waits
      await Promise.resolve();
      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
      );
      flushSync();
      mic.held.release?.(); // the permission lands
      await opened();

      expect(harness.sent.at(-1)?.command, 'the take is cancelled, not left open').toEqual({
        dictate_stop: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          submit: false,
        },
      });
      expect(mic.held.stops, 'and the microphone goes with it').toBe(1);
      expect(mic.held.onFrame, 'nothing records for a take the reader cancelled').toBeNull();
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
    }
  });

  it('takes the binding off the record rather than assuming one', async () => {
    const harness = open({ dictation: true });
    harness.page.record = bound('left_cmd', 'auto');
    flushSync();

    key('ControlRight', 'keydown');
    await opened();
    expect(harness.sent, 'the key the config did not name is not the trigger').toEqual([]);

    key('ControlLeft', 'keydown');
    await opened();
    expect(harness.sent, 'the configured key is').toHaveLength(1);
  });

  it('arms nothing when the binding is off', () => {
    const harness = open({ dictation: true });
    harness.page.record = bound('off', 'auto');
    flushSync();

    key('ControlRight', 'keydown');
    key('MetaRight', 'keydown');
    expect(harness.sent, 'a key the config turned off starts no take').toEqual([]);
  });

  it('takes the mode off the record: a toggle stops on the press itself', () => {
    const harness = open({ dictation: true });
    harness.page.record = bound('right_cmd', 'toggle', take());
    flushSync();

    key('ControlRight', 'keydown');
    key('ControlRight', 'keyup');

    expect(harness.sent, 'the press IS the stop, and the release says nothing').toEqual([
      {
        command: {
          dictate_stop: {
            key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
            submit: true,
          },
        },
      },
    ]);
  });

  it('leaves a chord alone: the take its press began is abandoned, not transcribed', async () => {
    const harness = open({ dictation: true });
    harness.page.record = bound('right_cmd', 'auto');
    flushSync();

    key('ControlRight', 'keydown');
    await opened();
    // Another key while the modifier is down is a chord, not a dictation.
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'c', code: 'KeyC', ctrlKey: true }));
    flushSync();
    key('ControlRight', 'keyup');

    expect(
      harness.sent.at(-1)?.command,
      'the speculative take goes, nothing is transcribed',
    ).toEqual({
      dictate_stop: {
        key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
        submit: false,
      },
    });
  });

  it('abandons a live take on Escape, and leaves Escape alone otherwise', () => {
    const harness = open({ dictation: true });
    harness.page.record = bound('right_cmd', 'auto');
    flushSync();

    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    flushSync();
    expect(harness.sent, 'Esc takes a live take, and does nothing when there is none').toEqual([]);

    harness.page.record = bound('right_cmd', 'auto', take());
    flushSync();
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    flushSync();
    expect(harness.sent, 'a live take consumes Esc').toEqual([
      {
        command: {
          dictate_stop: {
            key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
            submit: false,
          },
        },
      },
    ]);
  });

  it('starts nothing on an install that cannot dictate', () => {
    const harness = open();
    harness.page.record = bound('right_cmd', 'auto');
    flushSync();

    key('ControlRight', 'keydown');
    expect(harness.sent, 'the key follows the mic: no dictation, no take').toEqual([]);
  });

  /**
   * A stray modifier is not a chord. Any other bare modifier is consumed
   * without marking the hold chorded, because a modifier is not text and not a
   * shortcut - and the client marking one would DISCARD the take its press
   * began, losing the reader's words to a key they brushed.
   */
  it('leaves a stray modifier alone rather than chording the take', async () => {
    vi.useFakeTimers();
    try {
      const harness = open({ dictation: true });
      harness.page.record = bound('right_cmd', 'auto');
      flushSync();

      key('ControlRight', 'keydown');
      await opened();
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Shift', code: 'ShiftLeft' }));
      flushSync();
      vi.advanceTimersByTime(500);
      key('ControlRight', 'keyup');
      settle();

      expect(
        harness.sent.at(-1)?.command,
        'a brushed modifier must not lose what the reader said',
      ).toEqual({
        dictate_stop: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          submit: true,
        },
      });
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * A live take consumes Escape, the same rule the view this client replaced
   * applied and why the client's surfaces cannot both have it: the list under
   * the field closes on an Escape nobody else took, and the dock's own Escape
   * is the take's.
   */
  it('gives Escape to a live take rather than to the list underneath it', () => {
    const harness = open({ dictation: true });
    // The state is reachable one way now: the reader types the `/` that opens
    // the list, and the take arrives while it stands. (A take owns the draft's
    // line, so it cannot be typed into once one runs.)
    type('/');
    expect(document.querySelector('.ac'), 'a list is open under the field').not.toBeNull();

    harness.page.record = bound('right_cmd', 'auto', take());
    flushSync();

    press('Escape');

    expect(harness.sent, 'the take takes the key').toEqual([
      {
        command: {
          dictate_stop: {
            key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
            submit: false,
          },
        },
      },
    ]);
    expect(document.querySelector('.ac'), 'and the list stands').not.toBeNull();
  });

  /**
   * A held key repeats, and the view this client replaced treated every repeat
   * as carrying no instruction. Without the same here a toggle take stops once
   * per repeat: one stopping press and two repeats gave three stops for one
   * keypress.
   */
  it('ignores a key repeat rather than stopping once per repeat', () => {
    const harness = open({ dictation: true });
    harness.page.record = bound('right_cmd', 'toggle', take());
    flushSync();

    key('ControlRight', 'keydown');
    key('ControlRight', 'keydown', true);
    key('ControlRight', 'keydown', true);

    expect(harness.sent, 'one press asks for one stop, however long the key is held').toHaveLength(
      1,
    );
  });

  it('abandons once when the dock holds both the take and the keyboard', () => {
    const harness = open({
      dictation: true,
      record: record({
        pending_asks: [permissionAsk()],
        composer: { take: take(), notice: null, machine: null },
      }),
    });
    flushSync();
    expect(document.querySelector('.dock'), 'the dock has the box').not.toBeNull();

    press('Escape');

    expect(harness.sent, 'one keypress is one command').toEqual([
      {
        command: {
          dictate_stop: {
            key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
            submit: false,
          },
        },
      },
    ]);
  });
});

/**
 * The seat's landed words are not every surface's to take.
 *
 * A take begun on another page of the same seat - a review box, a document's
 * hand-off box, the files page - lands on the seat, and the record re-hands
 * it with `carried` for the page that reloaded mid-landing. The composer took
 * any carried landing, so returning to the session filled its draft with
 * words the reader had already put in a review box.
 */
describe('a landing the seat carries', () => {
  it('does not take a carried landing another surface began', () => {
    open({
      record: withNotice({ ...LANDED, carried: true, surface: 'review' }),
      dictation: true,
    });
    expect(field().value, 'the review box already took these words').toBe('');
  });

  it('does not take a live landing another surface began', async () => {
    const harness = open({ dictation: true });
    key('ControlRight', 'keydown');
    await opened();
    // The server sends this take's own start before its end, so the local
    // capture can tell the end apart from a previous take's.
    startTake(harness, 1);
    harness.page.record = withNotice({ ...LANDED, surface: 'review' });
    flushSync();
    // The take has to end for the box to draw its field again. Ending it with
    // no words leaves the foreign landing as the only thing that could have
    // reached this draft.
    harness.say({
      kind: 'update',
      update: { dictate_ended: { key: SLOT, outcome: 'cancelled', generation: 1 } },
    });
    flushSync();
    expect(field().value, 'this box began no review take, and keeps its words out').toBe('');
  });

  /**
   * **The page that comes back to the session** (or reloads) reads the record
   * once, and the seat's carried landing is its own take's words: the composer
   * still places them - and the record's next hand-over of the same notice
   * appends nothing.
   */
  it('takes its own carried landing after the page comes back, once', () => {
    // The page placed this take before the reload, which is what wrote the
    // stored proof; the carried re-hand then needs no arm.
    const key = `forge.dictate.take.${boxKey(SLOT)}`;
    localStorage.setItem(key, ':9');
    try {
      const carried = { ...LANDED, generation: 9, carried: true, surface: 'composer' };
      const harness = open({ record: withNotice(carried), dictation: true });
      expect(field().value, "a re-handed composer take is still the composer's to place").toBe(
        LANDED.text,
      );
      harness.page.record = withNotice(carried);
      flushSync();
      expect(field().value, 'the second hand-over of the same notice appends nothing').toBe(
        LANDED.text,
      );
    } finally {
      localStorage.removeItem(key);
    }
  });

  /**
   * **A server older than the field degrades to the old behaviour**: the
   * record names no surface, so nothing refuses the words and the landing
   * places as it always did - never a silent drop.
   */
  it('places a carried landing a record without a surface re-hands', () => {
    open({ record: withNotice({ ...LANDED, carried: true }), dictation: true });
    expect(field().value, 'the old server has no surface to refuse').toBe(LANDED.text);
  });

  /**
   * **A busy seat's record never drew the take** (#3221 review, V1): the
   * composer draws before the seat's first whole read lands, so the take
   * frames are dropped and the record never shows the take. The take's own
   * start frame still names its generation, and the carried re-hand that
   * follows is the only delivery - it must place.
   */
  /**
   * **A record draw with no notice still seeds the take's generation**
   * (#3221 review, Te3): the composer's empty-notice branch of the landing
   * effect is where a take drawn on the record (and its generation) is
   * first seen on a fresh install, and the carried re-hand after it must
   * place.
   */
  it('keeps the take generation from a record draw with no notice', () => {
    const pending = `forge.dictate.pending.${boxKey(SLOT)}`;
    const landed = `forge.dictate.take.${boxKey(SLOT)}`;
    try {
      const harness = open({ dictation: true });

      // The record draws the take with no notice: the generation is learned
      // from this draw.
      showTake(harness, { generation: 1 });
      // A record answer arrives with no take; no notice arrives.
      harness.page.record = withNotice(null);
      flushSync();

      harness.page.record = withNotice({
        kind: 'landed',
        text: 'the words',
        truncated: false,
        generation: 1,
        carried: true,
        surface: 'composer',
      });
      flushSync();
      expect(
        field().value,
        'the empty-notice draw lost the generation and refused its landing',
      ).toContain('the words');
    } finally {
      localStorage.removeItem(pending);
      localStorage.removeItem(landed);
    }
  });

  it('places its own carried landing when the record never drew the take', async () => {
    const harness = open({ dictation: true });
    key('ControlRight', 'keydown');
    await opened();
    key('ControlRight', 'keyup');

    // The take's own start frame names generation 7; the record shows no
    // take at any point.
    harness.say({
      kind: 'update',
      update: { dictate_started: { key: SLOT, floor_db: -50, generation: 7 } },
    });
    flushSync();
    // The core's end finds no take in the record, so its live notice is
    // dropped; the carried re-hand is the only delivery.
    harness.say({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SLOT,
          outcome: { landed: { text: 'the words', truncated: false } },
          generation: 7,
        },
      },
    });
    flushSync();

    harness.page.record = withNotice({
      kind: 'landed',
      text: 'the words',
      truncated: false,
      generation: 7,
      carried: true,
      surface: 'composer',
    });
    flushSync();
    expect(
      field().value,
      "the arm missed the start frame and the seat's carried landing was dropped",
    ).toContain('the words');
  });

  /**
   * **A stale record generation is never adopted into a fresh arm.** The
   * record still draws an older generation while the fresh take is live, and
   * the fresh take's own carried re-hand still places its words. The record's
   * next write clears the take and the notice together, so the carried notice
   * is never re-handed with no take behind it.
   */
  it('places a fresh take carried landing over a stale record generation', async () => {
    const harness = open({ dictation: true });
    vi.useFakeTimers();
    try {
      key('ControlRight', 'keydown');
      await opened();
      key('ControlRight', 'keyup');
    } finally {
      vi.useRealTimers();
    }
    startTake(harness, 2);

    // The record still draws an older generation while the fresh take is live.
    harness.page.record = withNotice(null, take({ generation: 1 }));
    flushSync();

    // The fresh take's own carried re-hand arrives over the stale take. The
    // next write clears both the take and the notice, so the carried notice
    // has no second delivery with no take behind it.
    const carried = {
      kind: 'landed',
      text: 'the fresh words',
      truncated: false,
      generation: 2,
      carried: true,
      surface: 'composer',
    };
    harness.page.record = withNotice(carried, take({ generation: 1 }));
    flushSync();
    harness.page.record = withNotice(null, null);
    flushSync();
    // End the capture so the draft field is on screen again.
    harness.say({
      kind: 'update',
      update: { dictate_ended: { key: SLOT, outcome: 'cancelled', generation: 2 } },
    });
    flushSync();
    expect(field().value, 'the fresh carried landing never reached the draft').toBe(
      'the fresh words',
    );
  });
});

/**
 * #1411: a message the reader has sent must not come back into the box.
 *
 * The draft is cleared on send, so the words arriving again are the second
 * reading rather than the first: something wire-driven writes them back. The
 * only wire-driven write is a take landing, and the guard on it is what these
 * cases are about.
 */
describe('a sent message', () => {
  /**
   * The composer's own contract, and the one this file can speak for: a
   * landing that is still the record's notice lands ONCE, however many times
   * the record is handed over. **The spent arm is what holds it** - the words
   * are placed by the take's own outcome, and there is no arm left to place
   * them again on a re-hand-over.
   *
   * **What this is not evidence for.** #1411's defect is a whole-record read
   * published while it was older than the frames applied since, which
   * re-delivers a landing the box has already taken - and the guard for that
   * is the page's, in `session/live.ts`, because the composer cannot tell a
   * re-delivered landing from a new take's: the words and the notice are the
   * same. So a page that hands this component the stale record still gets the
   * words landed twice, and this test passing says nothing about the page's.
   * The two are separate rules and neither stands for the other.
   */
  it('lands the words once while the notice is held', async () => {
    const harness = open({ dictation: true });
    await beginTake(harness);
    harness.page.record = withNotice(LANDED);
    flushSync();
    expect(field().value, 'the take lands in the box').toBe(LANDED.text);

    harness.page.record = withNotice(LANDED);
    flushSync();

    expect(field().value, 'the words land once, not once per record handed over').toBe(LANDED.text);
  });

  /**
   * **The arm survives the landing it was set under, re-handed.** The press for
   * the next take happens while the previous landing still sits on the record
   * (the notice only goes null when the server's take-start arrives), and any
   * frame in that window hands that same notice over again as a fresh object:
   * consuming the arm on it left the new take's own words nowhere to go (the maintainer,
   * live, 2026-10-15).
   */
  it('places a take pressed under a landing the record re-hands', async () => {
    const harness = open({ dictation: true });
    await beginTake(harness);
    harness.page.record = withNotice(LANDED);
    flushSync();
    sendBox();

    // The next take is pressed with that landing still on the record, and the
    // record hands it over AGAIN before the take's own start.
    key('ControlRight', 'keydown');
    await opened();
    key('ControlRight', 'keyup');
    harness.page.record = withNotice(LANDED);
    flushSync();

    // The take's start, then its own landing.
    harness.page.record = withNotice(null);
    flushSync();
    endTake(harness, SLOT, 2);
    harness.page.record = withNotice({ ...LANDED, text: 'and run the gate too' });
    flushSync();

    expect(field().value, 'the take set under a landing still places its own words').toBe(
      'and run the gate too',
    );
  });

  /**
   * **The same words spoken twice are two landings.** The record hands a
   * notice over on every write, so the take's own number is what tells the
   * first landing re-read from a second take that spoke the same words - and
   * this second take is quick, its start folded into one write, so no record
   * ever clears the first notice before its own lands (the gate's F2,
   * 2026-10-15).
   */
  it('places the same words a second time when another take spoke them', async () => {
    const harness = open({ dictation: true });
    await beginTake(harness);
    harness.page.record = withNotice({ ...LANDED, generation: 1 });
    flushSync();
    sendBox();

    // The second take is quick: the press happens under the first landing's
    // notice, and its own words land without any record clearing it.
    key('ControlRight', 'keydown');
    await opened();
    key('ControlRight', 'keyup');
    endTake(harness, SLOT, 2);
    harness.page.record = withNotice({ ...LANDED, generation: 2 });
    flushSync();

    expect(field().value, 'the second take lands words of its own').toBe(LANDED.text);
  });

  it('still takes a landing whose words are new', async () => {
    const harness = open({ dictation: true });
    await beginTake(harness);
    harness.page.record = withNotice(LANDED);
    flushSync();
    sendBox();

    // The next take begins here too, with the previous landing still on the
    // record at the press: an arm is spent by the landing it placed, so the
    // words of a take this page never began are not its own, and the notice
    // already showing must not spend the arm either (the maintainer, live, 2026-10-15).
    await beginTake(harness);
    harness.page.record = withNotice({ ...LANDED, text: 'and run the gate too' });
    flushSync();

    expect(field().value, "the next take's words land as they always did").toBe(
      'and run the gate too',
    );
  });

  /**
   * #1499, the same property one move over: words the reader already sent must
   * not come back into the box.
   *
   * The page hands this component one record after another as the reader moves
   * between seats, and the composer itself stays mounted across that move. The
   * landed notice is the SEAT's, and the core holds it until that seat starts
   * another take - so a box that reads the notice it meets on returning as a
   * landing it has not taken puts back words that were sent before the reader
   * left.
   */
  it("does not put a sent take's words back when the reader leaves the seat and returns", async () => {
    const harness = open({ dictation: true });
    await beginTake(harness);
    harness.page.record = withNotice(LANDED);
    flushSync();
    // The premise, without which a landing that settles nothing leaves this
    // case green: the take is in the box, and the words that come back are the
    // ones the reader sent out of it.
    expect(field().value, 'the take lands in the box').toBe(LANDED.text);
    sendBox();
    await crossed();
    expect(field().value, 'the reader sent the words, so the box is empty').toBe('');

    // Another seat, which has no take of its own.
    harness.page.slot = ELSEWHERE;
    harness.page.record = withNotice(null);
    flushSync();

    // Back to the seat the take landed on, whose notice the core still holds.
    harness.page.slot = SLOT;
    harness.page.record = withNotice(LANDED);
    flushSync();

    expect(field().value, 'the words the reader already sent came back into the box').toBe('');
  });

  /**
   * **A client that restarts still holds a sent take's words** (row
   * d182ae95). The box was emptied by the send, and the component's own
   * memory went with the restart - but browser storage survives, and the
   * seat's record can still re-hand the landing when a send the core did not
   * read as spending it left the words standing. The stored proof of a take
   * already sent must not make the page that comes back take it again.
   *
   * **The dock's answer is a send too**, as is the permission's own-words row
   * and the bar's line: each send door spends the proof, and the page after a
   * restart refuses the re-hand.
   */
  it("does not put a sent take's words back after the client restarts", async () => {
    const cases: Array<{
      name: string;
      send: (name: string, key: string) => Promise<void> | void;
      message: string;
    }> = [
      {
        name: "does not put a sent take's words back after the client restarts",
        send: async (name) => {
          const harness = open({ dictation: true });
          await beginTake(harness);
          harness.page.record = withNotice({ ...LANDED, generation: 1 });
          flushSync();
          expect(field().value, `${name}: precondition: the take landed in the box`).toBe(
            LANDED.text,
          );
          sendBox();
          await crossed();
          expect(field().value, `${name}: precondition: the send emptied the box`).toBe('');
        },
        message:
          'the words were sent before the restart, so the page that came back took them again',
      },
      {
        name: "does not put a sent answer's words back after the client restarts",
        send: async (name) => {
          const ask = questionAsk();
          const harness = open({ dictation: true, record: record({ pending_asks: [ask] }) });
          await beginTake(harness);
          harness.page.record = record({
            pending_asks: [ask],
            composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
          });
          flushSync();
          const notes = dockWordsRow();
          expect(notes.value, `${name}: precondition: the take landed in the dock`).toBe(
            LANDED.text,
          );

          // The answer keeps the take's words and more around them, as a draft
          // spoken in several takes does.
          notes.value = `More context. ${LANDED.text}`;
          notes.dispatchEvent(new Event('input', { bubbles: true }));
          flushSync();
          notes.dispatchEvent(
            new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
          );
          await crossed();
          expect(
            harness.sent.some((entry) => 'respond_question' in entry.command),
            `${name}: precondition: the answer crossed`,
          ).toBe(true);
          // The core takes the answer, so the prompt leaves the record: that is
          // the moment the words it carried left their box.
          harness.page.record = record({ pending_asks: [] });
          flushSync();
        },
        message: 'the answer was sent before the restart, so the page that came back took it again',
      },
      {
        name: "does not put a sent permission answer's words back after the client restarts",
        send: async (name, key) => {
          const ask = permissionAsk();
          const harness = open({ dictation: true, record: record({ pending_asks: [ask] }) });
          await beginTake(harness);
          harness.page.record = record({
            pending_asks: [ask],
            composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
          });
          flushSync();
          const row = dockWordsRow();
          expect(row.value, `${name}: precondition: the take landed in the words row`).toBe(
            LANDED.text,
          );

          // A permission's words leave with the decision that carries them.
          action('Deny with these words').click();
          await crossed();
          expect(
            harness.sent.some((entry) => 'respond_permission' in entry.command),
            `${name}: precondition: the decision crossed`,
          ).toBe(true);
          // The core refuses this one and the prompt stays parked: a refusal sent
          // nothing, so the proof must stand.
          harness.say({ kind: 'error', what: 'dispatch', why: 'that prompt is no longer waiting' });
          flushSync();
          expect(drawn(), `${name}: the refusal is drawn beside the words`).toContain(
            'no longer waiting',
          );
          expect(
            localStorage.getItem(key),
            `${name}: a refused decision sent nothing, so the proof must stand`,
          ).not.toBeNull();

          // The reader sends it again, and this one is taken.
          action('Deny with these words').click();
          await crossed();
          harness.page.record = record({ pending_asks: [] });
          flushSync();
        },
        message: 'the permission answer was sent before the restart, so the page took it again',
      },
      {
        name: 'does not put sent bar words back after the client restarts',
        send: async (name) => {
          const harness = open({
            dictation: true,
            record: record({ pending_asks: [browserHandOffAsk()] }),
          });
          action('Open browser').click();
          await raised();
          const mic = barMic();
          mic.click();
          await opened();
          showTake(harness, { generation: 1 });
          endTake(harness);
          harness.page.record = record({
            pending_asks: [browserHandOffAsk()],
            composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
          });
          flushSync();
          const line = barNote();
          expect(line.value, `${name}: precondition: the take landed on the bar`).toBe(LANDED.text);

          barAction('send').click();
          await vi.waitFor(() => expect(surface.phase, `${name}: the chat is back`).toBe('closed'));
          flushSync();
          harness.page.record = record({ pending_asks: [] });
          flushSync();
        },
        message: 'the bar sent the words before the restart, so the page took them again',
      },
    ];
    for (const { name, send, message } of cases) {
      const key = `forge.dictate.take.${boxKey(SLOT)}`;
      try {
        await send(name, key);

        // The client restarts: the component and its memory go, storage stays.
        if (app !== null) await unmount(app);
        app = null;
        open({
          record: withNotice({ ...LANDED, generation: 1, carried: true, surface: 'composer' }),
        });
        expect(field().value, `${name}: ${message}`).toBe('');
      } finally {
        localStorage.removeItem(key);
        resetCase();
      }
    }
  });

  /**
   * **The send-back box is a send door too** (row d182ae95). A take dictated
   * there leaves with the note; the core never reads that note as the take's
   * words, so the box's own send is what spends the proof.
   */
  it('spends the proof of a take sent back from the send-back box', async () => {
    const key = `forge.dictate.take.${boxKey(SLOT)}`;
    try {
      const ask = slackDraftAsk();
      const harness = open({ dictation: true, record: record({ pending_asks: [ask] }) });

      action('Send back with feedback').click();
      flushSync();
      const mic = sendBackMic();
      mic.click();
      flushSync();
      await opened();
      startTake(harness, 1);

      harness.say({
        kind: 'update',
        update: {
          dictate_ended: {
            key: SLOT,
            outcome: { landed: { text: 'say staging, not prod', truncated: false } },
            generation: 1,
          },
        },
      });
      harness.page.record = record({
        pending_asks: [ask],
        composer: {
          take: null,
          notice: {
            kind: 'landed',
            text: 'say staging, not prod',
            truncated: false,
            generation: 1,
          },
          machine: null,
        },
      });
      flushSync();
      expect(feedbackBox().value, 'precondition: the take landed in the send-back box').toBe(
        'say staging, not prod',
      );

      // The row's mic is a button too, and it draws before the verb.
      const verb = [...document.querySelectorAll('.dock .sendback button')].find(
        (found) => found.textContent?.trim() === 'Send back',
      );
      if (!(verb instanceof HTMLElement)) throw new Error('the send-back row drew no verb');
      verb.click();
      flushSync();
      // The core takes the send-back, so the prompt leaves the record.
      harness.page.record = record({ pending_asks: [] });
      flushSync();
      expect(
        localStorage.getItem(key),
        'the send-back carried the take out, so its proof must go',
      ).toBeNull();

      // The observable: the page that comes back refuses the re-hand.
      if (app !== null) await unmount(app);
      app = null;
      open({
        record: withNotice({
          kind: 'landed',
          text: 'say staging, not prod',
          truncated: false,
          generation: 1,
          carried: true,
          surface: 'composer',
        }),
      });
      expect(
        field().value,
        'the send-back sent the words before the restart, so the page took them again',
      ).toBe('');
    } finally {
      localStorage.removeItem(key);
    }
  });

  /**
   * **Words carried off the bar are the draft's** (row d182ae95): lowering
   * the takeover moves them into the composer's draft, and a reopened
   * hand-off answered with nothing must not spend the take they came from.
   */
  it("keeps carried bar words' proof when the hand-off is reopened", async () => {
    const key = `forge.dictate.take.${boxKey(SLOT)}`;
    try {
      const ask = browserHandOffAsk();
      const harness = open({ dictation: true, record: record({ pending_asks: [ask] }) });
      action('Open browser').click();
      await raised();
      const mic = barMic();
      mic.click();
      await opened();
      showTake(harness, { generation: 1 });
      endTake(harness);
      harness.page.record = record({
        pending_asks: [ask],
        composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
      });
      flushSync();

      // The bar is lowered under the parked hand-off, so the words go to the
      // chat's draft; the hand-off's card draws again.
      barAction('back to chat').click();
      await vi.waitFor(() => expect(surface.phase, 'the chat is back').toBe('closed'));
      flushSync();
      expect(drawn(), 'precondition: the words reached the draft').toContain(
        "What you said at the bar is in the chat's draft",
      );

      // The reader reopens the same hand-off and answers it with nothing.
      action('Open browser').click();
      await raised();
      barAction('Done').click();
      await vi.waitFor(() => expect(surface.phase, 'the chat is back').toBe('closed'));
      flushSync();
      harness.page.record = record({
        pending_asks: [],
        composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
      });
      flushSync();

      expect(
        localStorage.getItem(key),
        'a reopened hand-off spent a take whose words never left the draft',
      ).toBe(':1');
      expect(field().value, 'the carried words are still the draft to send').toContain(LANDED.text);
    } finally {
      localStorage.removeItem(key);
    }
  });

  /**
   * **The bar's words spend at their prompt's crossing** (row d182ae95), not
   * only when the hand-off's ending is taken: the words already reached the
   * session, so an ending refused or resolved elsewhere must not leave their
   * proof to re-hand them.
   */
  it("spends the bar's take when its prompt crosses, whatever the ending", async () => {
    const key = `forge.dictate.take.${boxKey(SLOT)}`;
    const shared = wire();
    try {
      const ask = browserHandOffAsk();
      const harness = open({ dictation: true, record: record({ pending_asks: [ask] }) }, shared);
      action('Open browser').click();
      await raised();
      const mic = barMic();
      mic.click();
      await opened();
      showTake(harness, { generation: 1 });
      endTake(harness);
      harness.page.record = record({
        pending_asks: [ask],
        composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
      });
      flushSync();

      shared.deferred = true;
      try {
        barAction('send').click();
        await crossed();
        expect(localStorage.getItem(key), 'precondition: nothing crossed yet').toBe(':1');
        shared.releaseDispatches();
        await crossed();
      } finally {
        shared.deferred = false;
      }
      expect(
        localStorage.getItem(key),
        'the bar prompt crossed, so its take must be spent before the ending',
      ).toBeNull();

      shared.releaseDispatches();
      await crossed();
    } finally {
      localStorage.removeItem(key);
    }
  });

  /**
   * **Words left on the bar when the hand-off is answered elsewhere are
   * carried with their take** (row d182ae95): the carry runs before the
   * prompt box's marks reset, so the draft's send spends the take.
   *
   * **The draft spends a carried bar take when it sends the words**: carrying
   * moves the take with its words, so the draft's own send is what clears the
   * proof.
   */
  it('moves the bar take into the draft when the hand-off is answered elsewhere', async () => {
    const cases: Array<{ name: string; lower: boolean; restart: boolean }> = [
      {
        name: 'moves the bar take into the draft when the hand-off is answered elsewhere',
        lower: false,
        restart: false,
      },
      {
        name: 'spends a carried bar take when the draft sends it',
        lower: true,
        restart: true,
      },
    ];
    for (const { name, lower, restart } of cases) {
      const key = `forge.dictate.take.${boxKey(SLOT)}`;
      try {
        const ask = browserHandOffAsk();
        const harness = open({ dictation: true, record: record({ pending_asks: [ask] }) });
        action('Open browser').click();
        await raised();
        const mic = barMic();
        mic.click();
        await opened();
        showTake(harness, { generation: 1 });
        endTake(harness);
        harness.page.record = record({
          pending_asks: [ask],
          composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
        });
        flushSync();

        if (lower) {
          // The bar is lowered: the words and their take go to the chat's draft.
          barAction('back to chat').click();
          await vi.waitFor(() => expect(surface.phase, `${name}: the chat is back`).toBe('closed'));
          flushSync();
        }

        // The hand-off resolves from another view; the draft keeps its words,
        // and the seat's record still holds the landing nobody has sent.
        harness.page.record = record({
          pending_asks: [],
          composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
        });
        flushSync();
        expect(field().value, `${name}: precondition: the carried words are the draft`).toContain(
          LANDED.text,
        );

        sendBox();
        await crossed();
        expect(
          localStorage.getItem(key),
          `${name}: the draft sent the carried take's words, so its proof must go`,
        ).toBeNull();

        if (restart) {
          if (app !== null) await unmount(app);
          app = null;
          open({
            record: withNotice({ ...LANDED, generation: 1, carried: true, surface: 'composer' }),
          });
          expect(field().value, `${name}: the sent words came back after the restart`).toBe('');
        }
      } finally {
        localStorage.removeItem(key);
        resetCase();
      }
    }
  });

  /**
   * **An emptied bar line carries no take into the draft** (row d182ae95): a
   * draft send of the reader's own words must not spend a take whose words
   * never left the bar.
   */
  it("keeps the take's proof when an emptied bar line's draft sends", async () => {
    const key = `forge.dictate.take.${boxKey(SLOT)}`;
    try {
      const ask = browserHandOffAsk();
      const harness = open({ dictation: true, record: record({ pending_asks: [ask] }) });
      action('Open browser').click();
      await raised();
      const mic = barMic();
      mic.click();
      await opened();
      showTake(harness, { generation: 1 });
      endTake(harness);
      harness.page.record = record({
        pending_asks: [ask],
        composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
      });
      flushSync();

      // The reader blanks the line, lowers the bar, and sends their own words.
      const line = barNote();
      line.value = '';
      line.dispatchEvent(new Event('input', { bubbles: true }));
      flushSync();
      barAction('back to chat').click();
      await vi.waitFor(() => expect(surface.phase, 'the chat is back').toBe('closed'));
      flushSync();
      // The hand-off resolves; the draft is the composer's again.
      harness.page.record = record({
        pending_asks: [],
        composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
      });
      flushSync();
      expect(field().value, 'precondition: the draft took no words').toBe('');
      type('my own words');
      sendBox();
      await crossed();
      expect(
        localStorage.getItem(key),
        'a draft send spent a take whose words never left the bar',
      ).toBe(':1');
    } finally {
      localStorage.removeItem(key);
    }
  });

  /// **A refused cancel keeps its door live**: a closed socket marks nothing,
  /// so the reader can refuse the question after the reconnect.
  it('keeps the question cancel door live when the socket refused it', () => {
    const shared = wire();
    try {
      const harness = open({ record: record({ pending_asks: [questionAsk()] }) }, shared);
      const notes = dockWordsRow();
      notes.focus();
      flushSync();
      expect(document.activeElement, 'precondition: the words row holds the keyboard').toBe(notes);

      shared.down = true;
      try {
        press('Escape');
      } finally {
        shared.down = false;
      }
      // The mark was not set, so the same door answers after the reconnect.
      press('Escape');
      flushSync();
      expect(
        harness.sent.some((entry) => 'respond_question' in entry.command),
        'the card was marked answered although its refusal never crossed',
      ).toBe(true);
    } finally {
      shared.down = false;
    }
  });

  /**
   * **A hand-off leaving while its bar prompt crosses carries nothing**
   * (row d182ae95): the send owns the line until its crossing answers, so
   * the ask's leave must not move in-flight words into the chat's draft.
   *
   * **Lowering the bar under a crossing carries nothing**: the line belongs
   * to the send until its crossing answers, so the lower path defers to the
   * settle like the ask's leave does.
   */
  it('does not carry the bar in-flight words when the hand-off leaves', async () => {
    const cases: Array<{
      name: string;
      resolveAfter: boolean;
      fieldMessage: string;
      leave: (name: string, harness: ReturnType<typeof open>, shared: Wire) => Promise<void>;
    }> = [
      {
        name: 'does not carry the bar in-flight words when the hand-off leaves',
        resolveAfter: false,
        fieldMessage: 'in-flight words were carried into the draft and can be sent again',
        leave: async (_name, harness, shared) => {
          // Another view answers the hand-off while the prompt is in flight.
          harness.page.record = record({
            pending_asks: [],
            composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
          });
          flushSync();
          shared.releaseDispatches();
          await crossed();
        },
      },
      {
        name: 'does not carry the bar in-flight words when the bar is lowered',
        resolveAfter: true,
        fieldMessage: 'the draft holds a copy of words the prompt sent',
        leave: async (name, _harness, shared) => {
          // The reader lowers the bar while the prompt is still crossing.
          barAction('back to chat').click();
          await vi.waitFor(() => expect(surface.phase, `${name}: the chat is back`).toBe('closed'));
          flushSync();
          expect(drawn(), `${name}: the in-flight words were carried under the bar`).not.toContain(
            'What you said at the bar',
          );
          shared.releaseDispatches();
          await crossed();
        },
      },
    ];
    for (const { name, resolveAfter, fieldMessage, leave } of cases) {
      const key = `forge.dictate.take.${boxKey(SLOT)}`;
      const shared = wire();
      try {
        const ask = browserHandOffAsk();
        const harness = open({ dictation: true, record: record({ pending_asks: [ask] }) }, shared);
        action('Open browser').click();
        await raised();
        const mic = barMic();
        mic.click();
        await opened();
        showTake(harness, { generation: 1 });
        endTake(harness);
        harness.page.record = record({
          pending_asks: [ask],
          composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
        });
        flushSync();

        shared.deferred = true;
        try {
          barAction('send').click();
          await crossed();
          await leave(name, harness, shared);
        } finally {
          shared.deferred = false;
        }
        if (resolveAfter) {
          // The hand-off resolves; the composer's draft holds none of the sent words.
          harness.page.record = record({
            pending_asks: [],
            composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
          });
          flushSync();
        }
        expect(field().value, `${name}: ${fieldMessage}`).toBe('');
        expect(localStorage.getItem(key), `${name}: the crossed prompt spent its take`).toBeNull();
        shared.releaseDispatches();
        await crossed();
      } finally {
        localStorage.removeItem(key);
        resetCase();
      }
    }
  });

  /**
   * **A bar prompt that never crossed hands its words on** (row d182ae95):
   * the ask may leave while the write is failing, so the failure must carry
   * the still-unsent line into the chat's draft - the bar it was on is gone.
   */
  it("carries the bar line when its lost write's ask has left", async () => {
    const key = `forge.dictate.take.${boxKey(SLOT)}`;
    const shared = wire();
    try {
      const ask = browserHandOffAsk();
      const harness = open({ dictation: true, record: record({ pending_asks: [ask] }) }, shared);
      action('Open browser').click();
      await raised();
      const mic = barMic();
      mic.click();
      await opened();
      showTake(harness, { generation: 1 });
      endTake(harness);
      harness.page.record = record({
        pending_asks: [ask],
        composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
      });
      flushSync();

      shared.dead = true;
      try {
        barAction('send').click();
        // The hand-off leaves while the write is failing.
        harness.page.record = record({
          pending_asks: [],
          composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
        });
        flushSync();
        await crossed();
      } finally {
        shared.dead = false;
      }
      expect(field().value, 'the unsent line was lost with the bar it was on').toContain(
        LANDED.text,
      );
      expect(localStorage.getItem(key), 'a write that never crossed spent its take').toBe(':1');
    } finally {
      localStorage.removeItem(key);
    }
  });

  /// **A shell write the connection took and lost takes the mark back**: the
  /// same door answers after the rejection.
  it('takes the mark back when the shell lost the write', async () => {
    const shared = wire();
    try {
      const harness = open({ record: record({ pending_asks: [questionAsk()] }) }, shared);
      const notes = dockWordsRow();
      notes.value = 'an answer';
      notes.dispatchEvent(new Event('input', { bubbles: true }));
      flushSync();

      shared.dead = true;
      try {
        notes.dispatchEvent(
          new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
        );
        await crossed();
      } finally {
        shared.dead = false;
      }
      // The rejection took the mark back, so the same door answers.
      notes.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
      );
      await crossed();
      expect(
        harness.sent.some((entry) => 'respond_question' in entry.command),
        'the card stayed marked answered after the write was lost',
      ).toBe(true);
    } finally {
      shared.dead = false;
    }
  });

  /// **No door marks an answer its socket refused**: each card answers again.
  it('marks no door answered when the socket refused its press', async () => {
    const doors = [
      { ask: slackDraftAsk(), verb: 'Do not post', command: 'respond_slack_post' },
      { ask: settingsWriteAsk(), verb: 'Write it', command: 'respond_settings_write' },
      { ask: browserHandOffAsk(), verb: 'Not now', command: 'respond_browser_hand_off' },
      { ask: terminalHandOffAsk(), verb: 'Not now', command: 'respond_terminal_hand_off' },
      { ask: documentHandOffAsk(), verb: 'Not now', command: 'answer_document_hand_off' },
    ];
    for (const door of doors) {
      if (app !== null) {
        await unmount(app);
        app = null;
        document.body.innerHTML = '';
      }
      const shared = wire();
      const harness = open({ record: record({ pending_asks: [door.ask] }) }, shared);
      shared.down = true;
      try {
        action(door.verb).click();
        flushSync();
      } finally {
        shared.down = false;
      }
      action(door.verb).click();
      flushSync();
      expect(
        harness.sent.some((entry) => door.command in entry.command),
        `the ${door.command} door stayed marked answered after a refused press`,
      ).toBe(true);
    }
  });

  /**
   * **The bar's take is the one in the line at the press** (row d182ae95):
   * a landing that arrives while the prompt crosses owns the bar's mark, but
   * the prompt carried the earlier take's words, and the newer, unsent take
   * keeps its proof.
   */
  it('spends the bar take the prompt carried, not a later landing', async () => {
    const key = `forge.dictate.take.${boxKey(SLOT)}`;
    const later = { kind: 'landed' as const, text: 'the second words', truncated: false };
    const shared = wire();
    try {
      const ask = browserHandOffAsk();
      const harness = open({ dictation: true, record: record({ pending_asks: [ask] }) }, shared);
      action('Open browser').click();
      await raised();
      const mic = barMic();
      mic.click();
      await opened();
      showTake(harness, { generation: 1 });
      endTake(harness);
      harness.page.record = record({
        pending_asks: [ask],
        composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
      });
      flushSync();

      shared.deferred = true;
      try {
        barAction('send').click();
        await crossed();
        // A second take lands on the bar while the prompt waits.
        await beginBarTake(harness, 2);
        harness.page.record = record({
          pending_asks: [ask],
          composer: { take: null, notice: { ...later, generation: 2 }, machine: null },
        });
        flushSync();
        expect(localStorage.getItem(key), 'precondition: take 2 owns the proof').toBe(':2');
        shared.releaseDispatches();
        await crossed();
      } finally {
        shared.deferred = false;
      }
      expect(localStorage.getItem(key), 'the bar spent a landing its prompt never carried').toBe(
        ':2',
      );
      const line = barNote();
      expect(line.value, 'the line the reader built during the crossing was wiped').toContain(
        later.text,
      );
      shared.releaseDispatches();
      await crossed();
    } finally {
      localStorage.removeItem(key);
    }
  });

  /// **A refused dock press leaves its card live**: the same door answers
  /// after the socket is back.
  it('keeps the dock card live when its press was refused', async () => {
    const shared = wire();
    try {
      const harness = open(
        { dictation: true, record: record({ pending_asks: [questionAsk()] }) },
        shared,
      );
      await beginTake(harness);
      harness.page.record = record({
        pending_asks: [questionAsk()],
        composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
      });
      flushSync();
      const notes = dockWordsRow();

      shared.down = true;
      try {
        notes.dispatchEvent(
          new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
        );
        await crossed();
      } finally {
        shared.down = false;
      }
      // The same door answers once the socket is back.
      notes.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
      );
      await crossed();
      expect(
        harness.sent.some((entry) => 'respond_question' in entry.command),
        'the card was marked answered although nothing crossed, so it cannot retry',
      ).toBe(true);
    } finally {
      shared.down = false;
    }
  });

  /**
   * **A take in one prompt's dock belongs to that prompt** (row d182ae95):
   * when that prompt leaves unanswered, a later prompt answered with other
   * words must not spend its proof.
   */
  it("keeps a closed prompt's dock take when a later prompt is answered", async () => {
    const key = `forge.dictate.take.${boxKey(SLOT)}`;
    try {
      const first = questionAsk();
      const second = questionAsk('tu-q2', { multi_select: true }, 0, 1);
      const harness = open({ dictation: true, record: record({ pending_asks: [first] }) });
      await beginTake(harness);
      harness.page.record = record({
        pending_asks: [first],
        composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
      });
      flushSync();

      // The first prompt leaves unanswered, and the next one arrives.
      harness.page.record = record({ pending_asks: [second] });
      flushSync();
      // The reader answers the second with typed words, not a take's.
      const notes = dockWordsRow();
      notes.value = 'typed answer';
      notes.dispatchEvent(new Event('input', { bubbles: true }));
      flushSync();
      notes.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
      );
      await crossed();
      harness.page.record = record({ pending_asks: [] });
      flushSync();
      expect(
        localStorage.getItem(key),
        "a later prompt's answer spent the closed prompt's take",
      ).toBe(':1');
    } finally {
      localStorage.removeItem(key);
    }
  });

  /**
   * **A batch answers one question at a time** (row d182ae95): the answered
   * question's words are spent when it leaves, and a later question resolving
   * from another view must not spend a landing this box never answered with.
   */
  it("keeps a later question's proof when an earlier one was answered", async () => {
    const key = `forge.dictate.take.${boxKey(SLOT)}`;
    const later = { kind: 'landed' as const, text: 'the second words', truncated: false };
    try {
      const q0 = oneOf(['a0', 'a1'], 0);
      const q1 = oneOf(['b0', 'b1'], 1);
      const harness = open({ dictation: true, record: record({ pending_asks: [q0] }) });
      await beginTake(harness);
      harness.page.record = record({
        pending_asks: [q0],
        composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
      });
      flushSync();
      const notes = dockWordsRow();
      notes.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
      );
      await crossed();

      // The core moves to the batch's second question, and the reader
      // dictates its own answer there. The answered question's take is spent
      // as it leaves.
      harness.page.record = record({ pending_asks: [q1] });
      flushSync();
      expect(
        localStorage.getItem(key),
        "the answered question's take must be spent as it leaves",
      ).toBeNull();
      await beginTake(harness, SLOT, 2);
      harness.page.record = record({
        pending_asks: [q1],
        composer: { take: null, notice: { ...later, generation: 2 }, machine: null },
      });
      flushSync();

      // The second question resolves from another view: this box never
      // answered it, so its words were not sent.
      harness.page.record = record({ pending_asks: [] });
      flushSync();
      expect(localStorage.getItem(key), 'a question this box never answered spent its take').toBe(
        ':2',
      );

      if (app !== null) await unmount(app);
      app = null;
      open({ record: withNotice({ ...later, generation: 2, carried: true, surface: 'composer' }) });
      expect(field().value, 'the second question still owes its words').toBe(later.text);
    } finally {
      localStorage.removeItem(key);
    }
  });

  /**
   * **The take spent is the one in the box when the answer was pressed**
   * (row d182ae95): a landing that arrives while the prompt waits owns the
   * box's mark, but the answer carried the earlier take's words - so the
   * newer, unsent landing keeps its proof.
   */
  it('spends the take the answer carried, not a later landing', async () => {
    const key = `forge.dictate.take.${boxKey(SLOT)}`;
    const later = { kind: 'landed' as const, text: 'the second words', truncated: false };
    try {
      const ask = questionAsk();
      const harness = open({ dictation: true, record: record({ pending_asks: [ask] }) });
      await beginTake(harness);
      harness.page.record = record({
        pending_asks: [ask],
        composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
      });
      flushSync();
      const notes = dockWordsRow();
      notes.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
      );
      await crossed();

      // A second take lands into the same box while the prompt still waits.
      await beginTake(harness, SLOT, 2);
      harness.page.record = record({
        pending_asks: [ask],
        composer: { take: null, notice: { ...later, generation: 2 }, machine: null },
      });
      flushSync();
      expect(localStorage.getItem(key), 'precondition: take 2 owns the proof').toBe(':2');

      // The prompt leaves: only the take the answer carried may be spent.
      harness.page.record = record({ pending_asks: [] });
      flushSync();
      expect(localStorage.getItem(key), 'the spend took a landing the answer never carried').toBe(
        ':2',
      );

      if (app !== null) await unmount(app);
      app = null;
      open({ record: withNotice({ ...later, generation: 2, carried: true, surface: 'composer' }) });
      expect(field().value, 'the newer take still owes its words').toBe(later.text);
    } finally {
      localStorage.removeItem(key);
    }
  });

  /// **A prompt the socket refused sent nothing**: the proof stands, and so do
  /// the other paths that send no words.
  it("keeps a take's proof when the prompt never crossed", async () => {
    /** Dictate a take whose landing is the seat's, in the ask the case holds (or none). */
    const taking = async (
      ask: unknown,
      shared: Wire = wire(),
      extra: Partial<ComposerRecord> = {},
    ): Promise<ReturnType<typeof open>> => {
      const held = ask === null ? [] : [ask];
      const harness = open(
        { dictation: true, record: record({ pending_asks: held, ...extra }) },
        shared,
      );
      await beginTake(harness);
      harness.page.record = record({
        pending_asks: held,
        ...extra,
        composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
      });
      flushSync();
      return harness;
    };
    const cases: Array<{
      name: string;
      owes: boolean;
      run: (name: string, key: string) => Promise<void>;
    }> = [
      {
        // **A refused answer keeps the proof** (row d182ae95). The core refused
        // the answer while the prompt stayed parked with the words still in its
        // box, so nothing was sent: the stored proof must stand, or a restart
        // would find no way back to words the reader never sent.
        name: 'keeps the proof when the answer is refused',
        owes: true,
        run: async (name, key) => {
          const harness = await taking(questionAsk());
          const notes = dockWordsRow();
          notes.dispatchEvent(
            new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
          );
          await crossed();
          // The core refused the answer and the prompt is still waiting.
          harness.say({ kind: 'error', what: 'dispatch', why: 'the session is not running' });
          flushSync();
          expect(
            document.querySelector('.dock'),
            `${name}: precondition: the prompt is still the core's`,
          ).not.toBeNull();
          expect(
            localStorage.getItem(key),
            `${name}: a refused answer sent nothing, so the proof must stand`,
          ).not.toBeNull();

          // The prompt later leaves because another view resolved it: the refused
          // answer's intent is gone, so nothing is spent and the words stay owed.
          harness.page.record = record({ pending_asks: [] });
          flushSync();
          expect(
            localStorage.getItem(key),
            `${name}: a refused answer spent words it never sent`,
          ).not.toBeNull();
        },
      },
      {
        // **An allow carries no words** (row d182ae95): clicking it with the
        // take's words still in the row sends nothing, so the proof stands and
        // the next page still places the unsent words.
        name: "keeps a take's proof when an allow is clicked with words in the row",
        owes: true,
        run: async (name, key) => {
          const harness = await taking(permissionAsk());
          action('Allow once').click();
          await crossed();
          harness.page.record = record({ pending_asks: [] });
          flushSync();
          expect(localStorage.getItem(key), `${name}: an allow sent no words`).not.toBeNull();
        },
      },
      {
        // **A lost write spends nothing**: the prompt leaving later finds no
        // intent, and the rebuilt page still places the words.
        name: 'spends nothing when the shell lost the write',
        owes: true,
        run: async (name, key) => {
          const shared = wire();
          const harness = await taking(questionAsk(), shared);
          const notes = dockWordsRow();

          shared.dead = true;
          try {
            notes.dispatchEvent(
              new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
            );
            await crossed();
          } finally {
            shared.dead = false;
          }
          harness.page.record = record({
            pending_asks: [],
            composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
          });
          flushSync();
          expect(
            localStorage.getItem(key),
            `${name}: a write the shell lost spent the take it carried`,
          ).toBe(':1');
        },
      },
      {
        // **A dock press the socket refused marks nothing** (row d182ae95): the
        // card stays live, and when the prompt later leaves from another view
        // the refused answer spends no words it never sent.
        name: 'spends nothing when the dock press never crossed',
        owes: true,
        run: async (name, key) => {
          const shared = wire();
          const harness = await taking(questionAsk(), shared);
          const notes = dockWordsRow();

          shared.down = true;
          try {
            notes.dispatchEvent(
              new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
            );
            await crossed();
          } finally {
            shared.down = false;
          }
          expect(
            document.querySelector('.dock'),
            `${name}: precondition: the card stays live`,
          ).not.toBeNull();

          // The prompt leaves from another view: the refused press sent nothing.
          harness.page.record = record({
            pending_asks: [],
            composer: { take: null, notice: { ...LANDED, generation: 1 }, machine: null },
          });
          flushSync();
          expect(
            localStorage.getItem(key),
            `${name}: a press the socket refused spent words it never sent`,
          ).toBe(':1');
        },
      },
      {
        // **A row answer carries no words**: the proof stands, and the seat's
        // unsent words still place on the page that comes back.
        name: "keeps a take's proof when the dock is answered by a row",
        owes: true,
        run: async (name, key) => {
          const harness = await taking(questionAsk('tu-q', { multi_select: false }));
          // The reader takes the words out of the box, then answers by a row: no
          // words leave with it.
          const box = dockWordsRow();
          box.value = '';
          box.dispatchEvent(new Event('input', { bubbles: true }));
          flushSync();
          options()[1]?.click();
          await crossed();
          harness.page.record = record({ pending_asks: [] });
          flushSync();
          expect(
            localStorage.getItem(key),
            `${name}: a row answer sent no words, so the proof must stand`,
          ).not.toBeNull();
        },
      },
      {
        // **A command the core answers sends nothing**: the take's words stay owed.
        name: "keeps a take's proof when a core-answered command is sent",
        owes: false,
        run: async (name, key) => {
          const catalogue = [{ name: '/model', description: 'Show / set session model' }];
          const harness = await taking(null, wire(), { slash_commands: catalogue });
          expect(field().value, `${name}: precondition: the take landed in the draft`).toBe(
            LANDED.text,
          );

          type('/model');
          // The list a slash name opens takes Enter for its own pick.
          press('Escape');
          press('Enter');
          flushSync();
          await crossed();
          expect(
            harness.sent.some((entry) => 'prompt_under' in entry.command),
            `${name}: precondition: the command crossed`,
          ).toBe(true);
          expect(
            localStorage.getItem(key),
            `${name}: the core answered the command, so no words were sent`,
          ).not.toBeNull();
        },
      },
      {
        name: "keeps a take's proof when the prompt never crossed",
        owes: false,
        run: async (name, key) => {
          const shared = wire();
          await taking(null, shared);
          expect(field().value, `${name}: precondition: the take landed in the draft`).toBe(
            LANDED.text,
          );

          shared.dead = true;
          try {
            sendBox();
            await crossed();
          } finally {
            shared.dead = false;
          }
          expect(
            echoAt(SLOT),
            `${name}: the refused send is kept as not sent, with its reason`,
          ).toMatchObject({
            state: 'not_sent',
            reason: 'the socket is closed',
          });
          expect(
            localStorage.getItem(key),
            `${name}: a prompt that never left sent no words`,
          ).not.toBeNull();
        },
      },
    ];
    for (const { name, owes, run } of cases) {
      const key = `forge.dictate.take.${boxKey(SLOT)}`;
      try {
        await run(name, key);
        if (owes) {
          if (app !== null) await unmount(app);
          app = null;
          open({
            record: withNotice({ ...LANDED, generation: 1, carried: true, surface: 'composer' }),
          });
          expect(field().value, `${name}: the seat still owes its unsent words`).toBe(LANDED.text);
        }
      } finally {
        localStorage.removeItem(key);
        resetCase();
      }
    }
  });

  /// **The spend names the press's seat**, not the box shown when the
  /// crossing answers: a switch mid-crossing must not spend another seat.
  it("spends the press's seat when the reader moves before the crossing answers", async () => {
    const sentSeat = `forge.dictate.take.${boxKey(SLOT)}`;
    const otherSeat = `forge.dictate.take.${boxKey(ELSEWHERE)}`;
    const shared = wire();
    try {
      const harness = open({ dictation: true }, shared);
      await beginTake(harness);
      harness.page.record = withNotice({ ...LANDED, generation: 1 });
      flushSync();
      localStorage.setItem(otherSeat, ':1');

      shared.deferred = true;
      try {
        sendBox();
        harness.page.slot = ELSEWHERE;
        harness.page.record = record({ slot: ELSEWHERE });
        flushSync();
      } finally {
        shared.deferred = false;
      }
      shared.releaseDispatches();
      await crossed();

      expect(localStorage.getItem(sentSeat), 'the sent seat kept its spent proof').toBeNull();
      expect(localStorage.getItem(otherSeat), "another seat's proof was spent by this send").toBe(
        ':1',
      );
    } finally {
      localStorage.removeItem(sentSeat);
      localStorage.removeItem(otherSeat);
    }
  });
});

/**
 * The box belongs to the seat, not to this component.
 *
 * The page hands the composer one record after another as the reader moves
 * between seats, and the composer stays mounted across the move: so everything
 * the reader's own doing leaves behind - their words, the landing they have
 * taken, what a send is still waiting on - is kept per seat and swapped when
 * the seat is. A view holds the same state the same way, on its own session
 * record rather than on the app, which is what makes a draft come back with
 * its seat and stops one seat's words reaching another's box.
 */
describe('the seat the box belongs to', () => {
  it('keeps the draft for its own seat, and shows none of it on another', () => {
    const harness = open();
    type('fix the flaky retry');

    harness.page.slot = ELSEWHERE;
    flushSync();
    expect(field().value, "another seat's box is not this reader's draft").toBe('');

    harness.page.slot = SLOT;
    flushSync();
    expect(field().value, 'the draft comes back with the seat it was typed on').toBe(
      'fix the flaky retry',
    );
  });

  it('lands a take only on the seat that watched it, and lands it there', async () => {
    const harness = open({ dictation: true });
    // The seat's own take, which is what arms a landing for THIS box.
    await beginTake(harness);

    // A landing on another seat is not this box's to take: this box never
    // watched that seat's take, so the words would be put back where nothing of
    // the reader's was ever typed.
    harness.page.slot = ELSEWHERE;
    harness.page.record = withNotice(LANDED);
    flushSync();
    expect(field().value, 'a take this box never watched is not its to land').toBe('');

    // And back on the seat whose take it did watch, a landing lands HERE - the
    // seat the record says it belongs to, not the one just left.
    harness.page.slot = SLOT;
    harness.page.record = withNotice({ ...LANDED, text: 'and run the gate too' });
    flushSync();
    expect(field().value, 'the words land in the box of the seat they belong to').toBe(
      'and run the gate too',
    );
  });

  /**
   * The move itself is not enough when the destination box has taken a take
   * of its own before, which is every seat the reader dictates on: what stops
   * this landing is which seat the record in hand belongs to - and right after
   * a move that record is still the seat being LEFT's, until the one being
   * moved to answers.
   */
  it('does not land the left seat take in the box of the seat it moved to', async () => {
    const harness = open({ dictation: true });
    // Both seats are the reader's, so both boxes have watched a take: a fresh
    // box would refuse the landing below for the wrong reason.
    await beginTake(harness);
    harness.page.slot = ELSEWHERE;
    harness.page.record = withNotice(null, null, ELSEWHERE);
    flushSync();
    await beginTake(harness, ELSEWHERE);

    // On the first seat a take lands and the reader sends it. The core keeps
    // the landed notice after the take is gone.
    harness.page.slot = SLOT;
    harness.page.record = withNotice(LANDED);
    flushSync();
    expect(field().value, 'the take lands on its own seat').toBe(LANDED.text);
    sendBox();
    await crossed();
    expect(field().value, 'the reader sent the words, so the box is empty').toBe('');

    // The reader moves, and the page has not answered with the new seat yet:
    // what it still holds is the seat they left, landing and all.
    harness.page.slot = ELSEWHERE;
    flushSync();

    expect(
      field().value,
      "the seat they left's landing was put into the box of the seat they moved to",
    ).toBe('');
  });

  /**
   * **The arm lives on the box the take began on, not the one on screen.** A
   * press on one seat, a move to another while the microphone opens, and the
   * cancel that follows: clearing the arm on the seat being SHOWN leaves the
   * take's own box armed, and a landing there is then placed by a take that
   * was cancelled (the gate's Important, 2026-10-15).
   */
  it('drops the arm on the box the take began on, cancelled from another seat', async () => {
    const harness = open({ dictation: true });

    key('ControlRight', 'keydown');
    await opened();
    key('ControlRight', 'keyup');

    // The reader moves on while the take they began is still this page's, and
    // abandons it there.
    harness.page.slot = ELSEWHERE;
    harness.page.record = withNotice(null, take(), ELSEWHERE);
    flushSync();
    press('Escape');

    // Back on the seat the take began on, where another client's take lands.
    harness.page.slot = SLOT;
    harness.page.record = withNotice(LANDED);
    flushSync();

    expect(field().value, "the cancelled take's arm rode a landing that was not its own").toBe('');
  });

  /**
   * **The record's own copy of the armed take's landing reaches the box.**
   * A whole-record read taken across the landing frame carries the words as
   * `carried`, and the take's generation - which the page holds while its
   * take is drawn - is what tells them from an older re-hand and places them,
   * rather than leaving them for a frame that never comes (#2283).
   */
  it("places the armed take's own carried landing from the record", async () => {
    const harness = open({ dictation: true });

    key('ControlRight', 'keydown');
    await opened();
    key('ControlRight', 'keyup');
    // The take's own start frame names its generation; the page holds it
    // across the record read that carries the words back.
    harness.say({
      kind: 'update',
      update: { dictate_started: { key: SLOT, floor_db: -50, generation: 4 } },
    });
    flushSync();

    // The read lands holding the take the microphone is still recording,
    // with that take's own landing re-handed beside it. A live take draws its
    // card rather than the field, so the take has to end before the box it
    // filled is on screen.
    const carried = {
      kind: 'landed',
      text: 'the words',
      truncated: false,
      generation: 4,
      carried: true,
    };
    harness.page.record = withNotice(carried, take({ generation: 4 }));
    flushSync();
    endTake(harness, SLOT, 4);
    harness.page.record = withNotice(carried);
    flushSync();

    expect(field().value, "the take's own words land in the box").toBe('the words');
  });

  it('does not mark a refused send on a seat that never sent it', async () => {
    const shared = wire();
    const harness = open({}, shared);
    type('push it once CI is green');
    sendBox();
    await crossed();
    // The premise, without which a refusal that never reaches any seat leaves
    // this case green: this seat's own send really is outstanding, so a
    // refusal names it.
    shared.say({ kind: 'error', what: 'dispatch', why: 'the seat is busy' });
    flushSync();
    expect(echoAt(SLOT), 'the seat waiting on it is the one a refusal names').toMatchObject({
      state: 'not_sent',
      reason: 'the seat is busy',
    });

    // Sent again, and the reader moves on before the core answers. The send
    // stays with the seat it belongs to rather than going with the reader: a
    // refusal that arrives now still has to reach the row that is waiting on
    // it, and a page that dropped the send here would lose it in silence.
    type('and the gate too');
    sendBox();
    await crossed();
    expect(harness.sent, 'the second send went out too').toHaveLength(2);
    harness.page.slot = ELSEWHERE;
    flushSync();
    expect(
      echoAt(SLOT),
      'leaving a seat does not give up the send it was waiting on',
    ).toMatchObject({ state: 'sending', words: 'and the gate too' });

    // The core refuses that one, and the connection says so to every page on it
    // - the error names the operation, never the seat.
    shared.say({ kind: 'error', what: 'dispatch', why: 'that seat is gone' });
    flushSync();

    expect(echoAt(SLOT), 'the refusal lands on the seat that sent it').toMatchObject({
      state: 'not_sent',
      reason: 'that seat is gone',
    });
    expect(
      echoAt(ELSEWHERE),
      'a seat that sent nothing is not where a refusal lands',
    ).toBeUndefined();
    expect(field().value, 'and its box is not where it lands either').toBe('');
  });

  /**
   * **A refusal names the press it refuses.** The server echoes the dispatch
   * id the send minted, so two seats waiting on a send are not both marked by
   * one refusal - and a refusal that arrives after the reader moved still
   * finds the seat it belongs to (#1583).
   */
  it('routes a refusal to the dispatch it names, not to every waiting seat', async () => {
    const shared = wire();
    const harness = open({}, shared);
    type('push it once CI is green');
    sendBox();
    await crossed();
    const first = harness.sent[0]?.command['prompt_under'] as Record<string, unknown>;

    // The reader moves on with that send still outstanding, and sends again
    // from the seat they moved to.
    harness.page.slot = ELSEWHERE;
    flushSync();
    type('and the gate too');
    sendBox();
    await crossed();
    expect(harness.sent, 'both sends went out').toHaveLength(2);
    const second = harness.sent[1]?.command['prompt_under'] as Record<string, unknown>;
    expect(first['dispatch_id'], 'each press minted its own id').not.toBe(second['dispatch_id']);

    shared.say({
      kind: 'error',
      what: 'dispatch',
      why: 'that seat is gone',
      dispatch_id: first['dispatch_id'] as number,
    });
    flushSync();

    expect(echoAt(SLOT), 'the seat the refusal names is the one marked').toMatchObject({
      state: 'not_sent',
      reason: 'that seat is gone',
    });
    expect(
      echoAt(ELSEWHERE),
      'and the seat still waiting on its own send is untouched',
    ).toMatchObject({ state: 'sending', words: 'and the gate too' });
  });

  /**
   * **A numbered refusal whose press is gone marks nothing.** A second quick
   * send takes the seat's one echo, so the older press may hold none - and
   * that older reason must not be read against the live send (#1583).
   */
  /**
   * **A core-answered command draws its refusal where the press stood.**
   * `/new` and its family never reach a model, so the send posts no echo - and
   * a refusal that matched no echo used to be dropped, with the draft already
   * cleared: the press did nothing and said nothing.
   */
  it('draws the refusal of a core-answered command', async () => {
    const shared = wire();
    const harness = open({}, shared);
    const sent = harness.sent;
    type('/new');
    // The list a slash name opens takes Enter for its own pick; Escape closes
    // it so the press below is the reader's send.
    press('Escape');
    press('Enter');
    flushSync();
    await crossed();
    const dispatched = sent[0]?.command['prompt_under'] as Record<string, unknown>;
    expect(dispatched?.['text'], 'precondition: the press went out').toBe('/new');
    expect(echoAt(SLOT), 'the core answers it, so no echo stands in for a row').toBeUndefined();

    harness.say({
      kind: 'error',
      what: 'dispatch',
      why: 'the session is closed',
      dispatch_id: dispatched['dispatch_id'] as number,
    });
    flushSync();

    expect(drawn(), 'the press draws its reason where it stood').toContain('the session is closed');
  });

  /**
   * **A core-answered refusal lands on the seat that pressed it.** The reader
   * may have moved on before the answer arrives; the reason belongs on the
   * seat whose box minted the dispatch id, never on the seat shown now.
   */
  it('scopes a core-answered refusal to the press seat', async () => {
    const shared = wire();
    const harness = open({}, shared);
    type('/model');
    press('Escape');
    press('Enter');
    flushSync();
    await crossed();
    const dispatched = harness.sent[0]?.command['prompt_under'] as Record<string, unknown>;

    harness.page.slot = ELSEWHERE;
    flushSync();
    harness.say({
      kind: 'error',
      what: 'dispatch',
      why: 'the model is gone',
      dispatch_id: dispatched['dispatch_id'] as number,
    });
    flushSync();
    expect(drawn(), 'the shown seat is not where the refusal lands').not.toContain(
      'the model is gone',
    );

    harness.page.slot = SLOT;
    flushSync();
    expect(drawn(), "the press's own seat draws the reason").toContain('the model is gone');
  });

  it('drops a numbered refusal whose own press the seat has replaced', async () => {
    const shared = wire();
    const harness = open({}, shared);
    type('the first words');
    sendBox();
    await crossed();
    const first = harness.sent[0]?.command['prompt_under'] as Record<string, unknown>;

    type('the second words');
    sendBox();
    await crossed();
    expect(harness.sent, 'both sends went out').toHaveLength(2);
    const second = harness.sent[1]?.command['prompt_under'] as Record<string, unknown>;
    expect(first['dispatch_id']).not.toBe(second['dispatch_id']);

    shared.say({
      kind: 'error',
      what: 'dispatch',
      why: 'that seat is gone',
      dispatch_id: first['dispatch_id'] as number,
    });
    flushSync();

    expect(
      echoAt(SLOT),
      'the send on screen is not marked with the press it replaced',
    ).toMatchObject({ state: 'sending', words: 'the second words' });
  });
});

const sheet = RAW_SHEET;

/**
 * A rule's left padding, from its `padding` shorthand or its own property.
 *
 * Reading only `padding-left` misses a shorthand, so a guard looking for the
 * property finds no declaration and takes the row for flush. Declarations are
 * read in source order, because a later `padding` wins the left side the way
 * the cascade does.
 */
function leftInset(declared: string): number {
  let left = 0;
  for (const match of declared.matchAll(/(?:^|[;{])\s*(padding-left|padding):\s*([^;]+)/g)) {
    const property = match[1];
    const value = (match[2] ?? '').trim();
    if (property === 'padding-left') {
      left = Number.parseFloat(value);
      continue;
    }
    // 1 value: every side; 2: vertical horizontal; 3: top horizontal bottom;
    // 4: top right bottom left.
    const parts = value.split(/\s+/).map((part) => Number.parseFloat(part));
    left =
      parts.length === 1 ? (parts[0] ?? 0) : parts.length === 4 ? (parts[3] ?? 0) : (parts[1] ?? 0);
  }
  return left;
}

/**
 * The ring the box draws, resolved the way a browser resolves it.
 *
 * The ring's colour is a precedence question rather than a text one: a rule
 * that relies on where it sits in the sheet reads exactly like one that states
 * what it means, and the two part company only when a state arrives in the
 * wrong place. So every rule the sheet writes for the box ITSELF is matched
 * against the classes the component set and whether the keyboard is inside it,
 * the most specific wins, and source order settles a tie.
 */

/** What a box rule asks of the element it paints. */
interface Need {
  /** Classes the box must carry. */
  classes: string[];
  /** Whether the keyboard must be inside it. */
  focus: boolean;
  /** Classes it must not carry, one per `:not(...)` argument. */
  without: string[];
}

/** A rule the sheet writes that names the box itself. */
interface BoxRule {
  /** The part of the selector that names the box, as the sheet writes it. */
  selector: string;
  /** The rule's own text, which is where a second device on the box would be. */
  body: string;
  need: Need;
  strength: number;
}

/** A rule that paints the box's ring, which is what a state is read from. */
interface Ring extends BoxRule {
  colour: string;
}

/**
 * What a selector asks of a box.
 *
 * `null` is only for a rule that selects something INSIDE the box, which is
 * not the box's own ring. Anything else the resolver cannot read throws: a
 * rule it skipped is invisible to every check here, so the suite would read
 * green about a state it never saw.
 */
function need(selector: string): Need | null {
  const rest = selector.replace(/^\.surf/, '');
  if (/[\s>+~]/.test(rest.replace(/\([^)]*\)/g, ''))) return null;
  const found: Need = { classes: [], focus: false, without: [] };
  let at = 0;
  while (at < rest.length) {
    const tail = rest.slice(at);
    const classy = /^\.([a-z0-9-]+)/.exec(tail);
    const focused = /^:focus-within/.exec(tail);
    const excluded = /^:not\(([^)]*)\)/.exec(tail);
    if (classy?.[1] !== undefined) {
      found.classes.push(classy[1]);
      at += classy[0].length;
    } else if (focused !== null) {
      found.focus = true;
      at += focused[0].length;
    } else if (excluded?.[1] !== undefined) {
      found.without.push(...excluded[1].split(',').map((name) => name.trim().replace(/^\./, '')));
      at += excluded[0].length;
    } else {
      throw new Error(`a rule for the box in a form this resolver cannot read: ${selector}`);
    }
  }
  return found;
}

/**
 * The border colour a rule paints, written longhand or in the shorthand, or
 * `null` when it paints no border at all - which is a rule about something
 * other than the ring. A shorthand it cannot read throws, for the reason
 * `need` does.
 */
function painted(body: string): string | null {
  const longhand = /border-color:\s*([^;]+)/.exec(body);
  if (longhand?.[1] !== undefined) return longhand[1].trim();
  const shorthand = /border:\s*([^;]+)/.exec(body);
  if (shorthand?.[1] === undefined) return null;
  // Width, style, colour: the colour is the third token. Fewer than three
  // names none at all, which is a reset and not a ring; more than three is not
  // a border shorthand, so it is a form this resolver cannot read.
  const parts = shorthand[1].trim().split(/\s+/);
  if (parts.length < 3) return null;
  if (parts.length > 3) {
    throw new Error(`a border on the box in a form this resolver cannot read: ${shorthand[0]}`);
  }
  return parts[2] ?? null;
}

/** A selector naming the frame itself: the class is bounded after its letters. */
const BOX = /^\.surf(?![a-z0-9-])/;

/**
 * Every rule the sheet writes that names the box itself, in source order.
 *
 * The set is every flat rule rather than every line that starts with the
 * class, because the sheet groups selectors and a rule naming the box paints
 * the box wherever in the list it sits. A part selecting something inside the
 * box is not the box's own rule; a selector the resolver cannot read throws,
 * for the reason `need` gives.
 */
function boxRules(text: string): BoxRule[] {
  const found: BoxRule[] = [];
  // Comments go first: a comment sitting above a rule is otherwise read as part
  // of that rule's selector, and a comment inside a body as part of the body -
  // where a rule that is only talked about would read as a rule that is drawn.
  const sheet = text.replace(/\/\*[\s\S]*?\*\//g, '');
  const rules = [...sheet.matchAll(/^[ \t]*([^@{}][^{}]*?)\s*\{([^{}]*)\}/gm)];
  for (const rule of rules) {
    const body = rule[2] ?? '';
    for (const selector of selectorMembers(rule[1] ?? '')) {
      if (!BOX.test(selector)) continue;
      const ask = need(selector);
      if (ask === null) continue;
      // A class and a pseudo-class are one of specificity each, and a
      // `:not(...)` is its most specific argument rather than all of them.
      const strength = ask.classes.length + (ask.focus ? 1 : 0) + (ask.without.length > 0 ? 1 : 0);
      found.push({ selector, body, need: ask, strength });
    }
  }
  return found;
}

/** The rules that paint the box's ring, which is what a state is read from. */
function rings(text: string): Ring[] {
  const found: Ring[] = [];
  for (const rule of boxRules(text)) {
    const colour = painted(rule.body);
    if (colour === null) continue;
    found.push({ ...rule, colour });
  }
  return found;
}

/** Every rule naming the box that draws the inset line, which is the device this change deletes. */
function insetRules(text: string): string[] {
  return boxRules(text)
    .filter((rule) => /box-shadow:[^;]*inset/.test(rule.body))
    .map((rule) => rule.selector);
}

/** The colour the sheet gives a box carrying `classes`, keyboard in or out. */
function ring(text: string, classes: string[], focus: boolean): string {
  const contenders = rings(text).filter((rule) => {
    if (rule.need.focus && !focus) return false;
    if (rule.need.classes.some((name) => !classes.includes(name))) return false;
    return rule.need.without.every((name) => !classes.includes(name));
  });
  const winner = contenders.reduce<Ring | null>(
    (best, rule) => (best === null || rule.strength >= best.strength ? rule : best),
    null,
  );
  if (winner === null) throw new Error(`the sheet paints no ring for .box.${classes.join('.')}`);
  return winner.colour;
}

/**
 * The frame is one ring with one meaning: the composer focuses its field on
 * mount, so the box a reader types into carries the accent, and what the box is
 * DOING takes the ring from focus. An ordering that happens to pick the right
 * colour reads the same as a stated precedence, so the colour is resolved here
 * the way a browser resolves it.
 */
describe('the frame', () => {
  /** Every state the box draws, and the colour the ring takes for it. */
  const STATES: readonly [state: string, colour: string][] = [
    ['rec', 'color-mix(in srgb, var(--accent) 35%, var(--hot))'],
    ['tr', 'var(--blue)'],
    ['done', 'var(--ok)'],
    ['err', 'var(--bad)'],
  ];

  it('answers the keyboard at rest: the accent when it is here, the control border when it is not', () => {
    expect(ring(sheet, [], false), 'a box at rest with the keyboard elsewhere').toBe('var(--ctl)');
    expect(ring(sheet, [], true), 'a box at rest with the keyboard here').toBe('var(--accent)');
  });

  for (const [state, colour] of STATES) {
    it(`draws ${state} in its own colour, whatever the keyboard is doing`, () => {
      expect(ring(sheet, [state], false), `${state}, keyboard elsewhere`).toBe(colour);
      expect(ring(sheet, [state], true), `${state}, keyboard here`).toBe(colour);
    });
  }

  /**
   * The precedence, resolved over the sheet rather than pattern-matched: the
   * states come from the sheet itself, so one arriving in the wrong place is
   * covered the moment it exists.
   */
  it('lets every state the sheet draws take the ring from focus', () => {
    const states = new Set(rings(sheet).flatMap((rule) => rule.need.classes));
    expect(states.size, 'the sheet draws no state of its own').toBeGreaterThan(0);
    for (const state of states) {
      expect(ring(sheet, [state], true), `focus repaints the ring while the box is ${state}`).toBe(
        ring(sheet, [state], false),
      );
    }
  });

  /**
   * The control for the check above: on a box doing nothing, focus DOES change
   * the ring, so a resolver that could see no difference at all would be
   * caught rather than read as precedence holding.
   */
  it('can tell focus apart where the box is doing nothing', () => {
    expect(ring(sheet, [], true), 'the check sees no difference focus makes').not.toBe(
      ring(sheet, [], false),
    );
  });

  /**
   * The negative control, and the failure the precedence check exists for: a
   * state added ahead of the focus rule, where a cascade relying on source
   * order silently repaints it. This is the sheet with one such state spliced
   * in, and the check has to report it.
   */
  it('reports a state that arrived in front of the focus rule', () => {
    const mutated = sheet.replace(
      '.surf:focus-within',
      '.surf.warn { border-color: var(--warn); }\n.surf:focus-within',
    );
    expect(
      ring(mutated, ['warn'], true),
      'a state the focus rule silently overpaints is not reported',
    ).not.toBe(ring(mutated, ['warn'], false));
  });

  /**
   * The denominator under the two checks above: a rule for the box that this
   * resolver cannot read must fail rather than be skipped, because a skipped
   * rule is invisible to both of them and the suite reads green about a state
   * it never saw.
   */
  it('fails on a rule for the box it cannot read, rather than skipping it', () => {
    const spliced = sheet.replace(
      '.surf:focus-within',
      '.surf[data-phase="warn"] { border-color: var(--warn); }\n.surf:focus-within',
    );
    expect(
      () => ring(spliced, ['warn'], false),
      'a rule for the box this resolver cannot read is skipped',
    ).toThrow(/cannot read/);
  });

  /**
   * The other failing direction, and the one that is valid CSS: a border that
   * names no colour is a reset rather than a ring, so it paints nothing for the
   * resolver to read and must not fail for saying so.
   */
  it('skips a border that names no colour rather than reading it as the ring', () => {
    const spliced = sheet.replace('.surf.rec', '.surf.reset { border: 0; }\n.surf.rec');
    expect(ring(spliced, ['reset'], false), 'a reset is read as a ring colour').toBe('var(--ctl)');
  });

  it('draws no second device: no rule for the box paints an inset line', () => {
    expect(insetRules(sheet), 'a rule for the box draws the inset line again').toEqual([]);
  });

  /**
   * One box, one left margin. The field's words, a notice and the blocking
   * states all start at the same inset from the card's edge.
   *
   * The field's text is inset by its ROW's padding, so a notice with no
   * padding of its own starts 14px left of every word typed below it -
   * measured in the app at 1600, the reading line at 333 against the
   * placeholder's 347. The notice therefore carries the drawing's own
   * `8px 14px 0`, and this compares the two insets as one number. jsdom
   * performs no layout, so the declarations are what is read.
   */
  it("starts the notice and the blocked lines at the field's own left inset", () => {
    const field = leftInset(sheetRule('.surf .slot > .line'));
    expect(
      field,
      "the field row's left inset is not the 14px the notice and blocked lines are measured against",
    ).toBe(14);
    expect(sheetRule('.comp .notice'), "the notice lost the drawing's own inset").toContain(
      'padding: 8px 14px 0',
    );
    expect(leftInset(sheetRule('.comp .notice')), 'the notice starts left of the field').toBe(
      field,
    );
    // The inset is the row's whole: a field that pads inside it moves the
    // words the notice is measured against.
    expect(leftInset(sheetRule('.line .txt')), 'the field insets itself inside its row').toBe(0);
    for (const tone of ['.comp .notice.q', '.comp .notice.bad', '.comp .notice.warn']) {
      expect(leftInset(sheetRule(tone)), `${tone} moves the notice off the field's inset`).toBe(0);
    }
    expect(leftInset(sheetRule('.blocked')), 'a blocked line starts left of the field').toBe(field);
    expect(leftInset(sheetRule('.blocked .b2')), 'the blocking sub-line insets itself twice').toBe(
      0,
    );
  });

  it("reads a rule's left inset in source order, as the cascade does", () => {
    expect(leftInset('padding-left: 3px; padding: 8px 14px 0;'), 'a later shorthand lost').toBe(14);
    expect(leftInset('padding: 8px 14px 0; padding-left: 3px;'), 'a later property lost').toBe(3);
  });

  /**
   * **The surface is still a container, for what rides on it.** The card's
   * ladder measures the card itself now (#2842), so the surface's remaining
   * needs are the dock's chip-layout queries and the preview's stacked-table
   * query, which resolve against it.
   */
  it('keeps the surface a container for the dock', () => {
    expect(
      baseRule('.surf'),
      "the surface lost its containment, so the dock's chip queries and the preview's tables go with it",
    ).toContain('container-type: inline-size');
  });

  it('caps a long option list rather than growing the lane past the viewport', () => {
    // Review Focus 4: eight options on a phone must scroll in place, with the
    // words row below them still reachable. **Deliberately not pointer-scoped**
    // (the plan said "under a coarse pointer"): a lane should not grow past the
    // viewport on any input, and 46vh/420px is a generous desktop measure too.
    const rule = baseRule('.dock .opts');
    expect(rule, 'the option list has no cap').toContain('max-height');
    // The 46vh component is what holds the decision above: a cap weakened to
    // a fixed 4000px would still read as "a cap" without this.
    expect(rule, 'the cap no longer measures against the viewport').toContain('46vh');
    expect(rule, 'and does not scroll').toContain('overflow-y: auto');
  });

  it('resets the UA button chrome off the folded bar', () => {
    // The bar is a real `<button>`, so without the house reset it wears the
    // UA sheet - measured against the real sheet: an rgb(239,239,239) ground,
    // a 2px outset border around it, Arial - light-mode chrome inside the
    // dark surface, visible whenever a prompt is folded.
    const rule = baseRule('.dock .qbar');
    expect(rule, 'the bar keeps the UA ground').toContain('background: none');
    expect(rule, 'and the UA border').toContain('border: 0');
    expect(rule, 'and the UA font').toContain('font: inherit');
  });

  /**
   * The card's ladder: as the card narrows, one reading leaves at a time from
   * the left, and the dot and the way out are never among them.
   *
   * Read off the sheet by name, because jsdom performs no layout: what it can
   * hold is the ORDER and the never-removed pair, which is the shape a later
   * edit would plausibly break by hiding something else at a smaller width.
   */
  it('removes the card readings one at a time from the left, and never the dot', () => {
    const steps = [
      ...sheet.matchAll(/@container \(max-width: (\d+)px\) \{ ([^{]+) \{ display: none; \} \}/g),
    ]
      .map((match) => ({ width: Number(match[1]), hidden: (match[2] ?? '').trim() }))
      // The sheet holds container queries for other surfaces too; this asks
      // only about the card's own steps.
      .filter((step) => step.hidden.startsWith('.tc'));
    // The section bar and the count are the transcribing anatomy of the same
    // two slots, so they leave with the graph and the tally they replace.
    const leaving = [
      '.tc .clock',
      '.tc .wave, .tc .ticks, .tc .bar',
      '.tc .ready, .tc .count',
      '.tc .fr',
      '.tc .kb',
      '.tc .pace',
    ];
    expect(
      steps.map((step) => step.hidden),
      'the ladder hides something other than the readings, or reorders them',
    ).toEqual(leaving);
    expect(
      steps.map((step) => step.width),
      'the take reading ladder moved off the widths it was measured at',
    ).toEqual([505, 456, 330, 266, 195, 124]);
    for (let at = 1; at < steps.length; at += 1) {
      expect(
        steps[at]?.width,
        'a step is wider than the one before it, so the order would flip',
      ).toBeLessThan(steps[at - 1]?.width ?? 0);
    }
    for (const kept of ['.tc .dot', '.tc .spin', '.tc .x']) {
      expect(sheet, `the ladder removes ${kept}, which no width may`).not.toMatch(
        new RegExp(`@container[^}]*${kept.replace('.', '\\.')}`),
      );
    }
  });

  /**
   * The composer's notice row shares its class with the chat's delivery
   * notices, so its rules are scoped to the composer: a bare rule sits later in
   * the sheet than the chat's and wins for every delivery on the page, which
   * measured as a delivery losing its padding, margin, radius and border.
   */
  it('resets the notice row without reaching the chat deliveries that share the class', () => {
    // The bare rule first: it is the one a later reader would write, and the
    // scoped rule below would throw before this ever ran. The match takes the
    // class wherever a member's first compound names it - `.notice`, a
    // variant, a type-dressed `div.notice` - and a scoped member, whose
    // `.notice` sits behind `.comp`, is not a member this rule asks about.
    expect(sheet, 'a bare notice rule strips chrome a delivery needs').not.toMatch(
      /(^|,)\s*[a-z]*\.notice[^,{}]*\{[^}]*padding:\s*0/m,
    );
    expect(sheetRule('.comp .notice'), 'the row does not state its own chrome').toContain(
      'padding: 8px 14px 0',
    );
  });

  /**
   * The check above has to see every rule that names the box, including the
   * ones that paint no border: the device it guards against is an inset
   * SHADOW, so a rule re-adding it would carry no border colour and an
   * iterator over the ring rules would walk straight past it.
   */
  it('sees an inset line on a rule for the box that paints no border', () => {
    const spliced = sheet.replace(
      '.surf.rec',
      '.surf.shadow { box-shadow: inset 0 -2px 0 var(--accent); }\n.surf.rec',
    );
    expect(insetRules(spliced), 'a borderless rule for the box draws the inset line').toEqual([
      '.surf.shadow',
    ]);
  });

  /**
   * The class name is bounded at both ends of a selector, so a neighbour's
   * class beginning with the same letters is not read as the box - reading it
   * would throw and take every test here with it.
   */
  it("does not read a neighbour's class as the box", () => {
    const spliced = sheet.replace(
      '.surf.rec',
      '.surfrow { border-color: var(--warn); }\n.surf.rec',
    );
    expect(ring(spliced, ['rec'], false), 'a class beginning with the same letters').toBe(
      'color-mix(in srgb, var(--accent) 35%, var(--hot))',
    );
  });

  /**
   * A grouped selector naming the box paints the box, wherever in the list it
   * sits: grouping is the sheet's own idiom, and a rule that named the box and
   * was skipped would be invisible to both checks above.
   */
  it('reads a grouped selector that names the box, first or second', () => {
    const colour = 'color-mix(in srgb, var(--accent) 35%, var(--hot))';
    for (const grouped of ['.surf.rec, .other {', '.other, .surf.rec {']) {
      const spliced = sheet.replace('.surf.rec {', grouped);
      expect(ring(spliced, ['rec'], false), `a rule grouped as ${JSON.stringify(grouped)}`).toBe(
        colour,
      );
    }
  });

  it('fails on a border shorthand it cannot read, rather than skipping it', () => {
    const spliced = sheet.replace(
      '.surf.rec',
      '.surf.odd { border: 1px solid var(--ok) inset; }\n.surf.rec',
    );
    expect(
      () => ring(spliced, ['rec'], false),
      'a border shorthand this resolver cannot read is skipped',
    ).toThrow(/cannot read/);
  });

  it('puts the controls at the right end of whichever row holds them', () => {
    // The bar is one row while the field is empty and the controls ride it;
    // a draft takes the second row and they follow it down. One rule serves
    // both, so neither row can drop them to the left of the field.
    expect(sheetRule('.ctls'), 'the controls lost the right end they take in either row').toContain(
      'margin-left: auto',
    );
    expect(() => sheetRule('.line .mic'), 'the mic still holds a column of the draft open').toThrow(
      /writes no rule/,
    );
  });

  /**
   * A narrow box cannot hold the hints and the controls on one row - measured,
   * the widest set needs 371px with a mouse's glyphs and 431px with a finger's
   * - so the keys go and the controls keep the row, the finger's set first.
   */
  it('keeps the key hints a pointer-only detail on the field row', () => {
    // The band cannot spare a row for the keys, and a finger has no use for
    // them, so they are the pointer's own detail on the field's line. Drawn
    // under a finger they cost the row its width; gone entirely, the rules
    // are a promise the field does not keep.
    expect(sheet, 'the hints are drawn under a finger').toMatch(
      /\.line \.hints \{ display: none; \}/,
    );
    expect(sheet, 'the hints never come back for a pointer that can see them').toMatch(
      /@media \(pointer: fine\) \{\n {2}\.line \.hints \{ display: inline-flex;/,
    );
  });

  /**
   * **The phone's floors are read on the block itself**, because the coarse
   * rules sit inside the media query, where the per-selector scan above
   * reaches only their base rules - and that is exactly how they went unpinned
   * while two changes crossed.
   */
  it("keeps the glyph controls and the panel's close at a finger's size, and the mic's accent", () => {
    // A rule per control rather than one selector pinned whole, so a control
    // that leaves the shared glyph rule for one of its own still has to state
    // both floors.
    const coarse = [...sheet.matchAll(/@media \(pointer: coarse\) \{\n([\s\S]*?)\n\}/g)]
      .map((match) => match[1])
      .join('\n');
    for (const control of ['mic', 'send', 'stop']) {
      const rule = new RegExp(`\\.${control}(?:, [^{]*)? \\{([^}]*)\\}`).exec(coarse)?.[1];
      expect(rule, `.${control} has no rule in a coarse-pointer block`).toBeDefined();
      expect(rule, `.${control} lost its height floor on a finger`).toContain('min-height: 44px');
      expect(rule, `.${control} lost its width floor on a finger`).toContain('min-width: 44px');
    }
    expect(coarse, "the panel's close lost its width floor").toContain(
      '.pop .hd .x { min-width: 44px; }',
    );
    // The fold control's floor lives in the dock's own multiline coarse block,
    // where the one-line pattern above cannot reach it: read from the media
    // query to the control's own line, the lines between allowed. **Both
    // floors**: a width-only rule leaves a finger a 44 by 15 sliver.
    expect(sheet, 'the fold control lost its size floors on a finger').toMatch(
      /@media \(pointer: coarse\) \{\n(?: {2}[^\n]*\n)*? {2}\.dock \.chevb \{ min-width: 44px; min-height: 44px; \}/,
    );
    expect(sheetRule('.mic:hover'), 'the mic lost its accent hover').toContain(
      'color: var(--accent)',
    );
  });

  it('keeps the separation the rows above the draft had before C moved the field and the footer', () => {
    expect(sheet, 'a row above the draft lost the 8px the box used to give it').toMatch(
      /\.comp \.notice \+ \.line[^{]*\{[^}]*margin-top: 8px/,
    );
  });

  it('centres the send in whatever box it gets, with no offset of its own', () => {
    const rule = sheetRule('.send');
    expect(rule, 'the send is not centred, so its icon tops out at the 44px phone floor').toContain(
      'place-items: center',
    );
    expect(
      rule,
      'the send carries an offset, which was a nudge for the alignment axis C moved',
    ).not.toContain('padding-top');
  });

  it('gives the controls the same pointer floor in either row', () => {
    for (const control of ['.mic', '.stop', '.send']) {
      const rule = sheetRule(control);
      expect(rule, `${control} is a bare glyph rather than a 24px target`).toContain('width: 24px');
      expect(rule, `${control} takes no height of its own`).toContain('height: 24px');
    }
  });

  it('draws no ring on the field, because the box is the only focus mark', () => {
    expect(
      sheetRule('.line .txt:focus'),
      'the field draws a second accent rectangle inside the box',
    ).toContain('outline: none');
  });
});

/**
 * The strip lane: the composer's surface is where the pin is drawn now.
 *
 * **A behaviour the column's tests used to pin**: the strip stands on a seat
 * with no conversation state to speak of - coming up, refused, not yet read,
 * empty - because the rows are the whole way into the seat's tree, tasks and
 * watchers. The column publishes the row through `pinnedRow` (see `Chat.test.ts
 * > the chat column as it draws`); this is where it draws, as the surface's
 * first lane.
 */
describe('the strip lane', () => {
  const SEAT = subjectKey({ session: SLOT });

  /** One running row, which is what the lane is handed. */
  const running: TurnInfo = {
    running: true,
    failed: false,
    duration_ms: 4200,
    api_ms: null,
    ended_at_utc: null,
    model: null,
    thinking_tokens: null,
    input_tokens: 700,
    output_tokens: 20,
    cache_read_tokens: null,
    cache_written_tokens: null,
    session_cost_usd: null,
  };

  afterEach(() => {
    pinnedRow.set(SEAT, null);
  });

  it("draws as the card's own first row, above the body", () => {
    pinnedRow.set(SEAT, running);
    open({});

    const row = document.querySelector('.live-row');
    const surf = document.querySelector('.surf');
    expect(row, 'the live row did not draw').not.toBeNull();
    expect(surf, 'the surface did not draw').not.toBeNull();
    if (row === null || surf === null) return;
    expect(surf.firstElementChild, 'the live row is the surface first child').toBe(row);
    expect(
      row.nextElementSibling?.classList.contains('slot'),
      'the live row is directly above the body slot',
    ).toBe(true);
    expect(row.textContent, 'the row the pin published').toContain('700');
  });

  it('keeps its popovers floating and reads no composer reserve', () => {
    for (const selector of ['.surf > .ac', '.pop']) {
      const rule = sheetRule(selector);
      expect(rule, `${selector} is out of flow`).toContain('position: absolute');
      expect(rule, `${selector} hangs above the card`).toContain('bottom: calc(100% +');
    }
    expect(sheet, 'the sheet reads a composer reserve again').not.toMatch(/--composer-(rest|live)/);
  });

  it("shows one seat's pin only", () => {
    pinnedRow.set('session:somebody-else', running);
    open({});

    // The shown seat's terminal door is its own row; another seat's figures
    // must not ride it.
    expect(
      document.querySelector('.live-row')?.textContent ?? '',
      "another seat's pin drew on this surface",
    ).not.toContain('700');
    expect(document.querySelector('.live-row')?.textContent ?? '').toContain('terminal');
  });

  it('draws only the terminal door when nothing else has anything to say', () => {
    open({});

    const lane = document.querySelector('.live-row')?.textContent ?? '';
    expect(lane, 'the person has no door to the seat terminal').toContain('terminal');
    expect(lane).toContain('start');
  });

  it('draws no terminal door on a seat that holds no session', () => {
    open({ refused: 'forge holds no session for Busytools/forge/orchestrator' });

    const lane = document.querySelector('.live-row')?.textContent ?? '';
    expect(lane).toContain('the seat has no session yet - start it first');
    expect(
      document.querySelector('.live-row button.tm-tog'),
      'a seat with no session gets no door',
    ).toBeNull();
  });

  it('follows the seat when the page moves', () => {
    // The pin is read under the SHOWN seat: a page that moves must swap the
    // lanes with it, never keep drawing the seat being left's figures.
    const other: SessionSlot = { org: 'Busytools', project: 'forge', label: 'thread' };
    const otherKey = subjectKey({ session: other });
    pinnedRow.set(SEAT, running);
    pinnedRow.set(otherKey, { ...running, input_tokens: 42 });
    const harness = open({});

    expect(document.querySelector('.live-row')?.textContent, "the first seat's figures").toContain(
      '700',
    );

    harness.page.slot = other;
    flushSync();

    expect(
      document.querySelector('.live-row')?.textContent,
      'the figures did not follow the shown seat',
    ).toContain('42');
    pinnedRow.set(otherKey, null);
  });

  it('stands in every surface state: under a prompt, and on a blocked seat', () => {
    // The breadth the column's own test used to hold (four conversation
    // states): the lane is the surface's first child in EVERY arm - the
    // normal box, the prompt's lane, and the blocked line.
    pinnedRow.set(SEAT, running);
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });
    expect(
      document.querySelector('.surf .live-row'),
      'no strip lane under a prompt',
    ).not.toBeNull();

    harness.page.record = record();
    harness.page.seat = seatRead({ lifecycle: null, waking: true });
    flushSync();

    expect(document.querySelector('.dock'), 'precondition: the prompt is gone').toBeNull();
    expect(document.querySelector('.blocked'), 'precondition: the seat is blocked').not.toBeNull();
    expect(
      document.querySelector('.surf .live-row'),
      'no strip lane on a blocked seat',
    ).not.toBeNull();
  });
});

/**
 * **The card's body is one slot.** Exactly one of the field, an ask, a take's
 * card or a blocked line draws there, and the live row stands above it in
 * every one of those states. Two drawing at once is the stack this cut
 * removes.
 */
describe('the one body slot', () => {
  const KEY = subjectKey({ session: SLOT });
  afterEach(() => pinnedRow.set(KEY, null));

  it('draws exactly one of the field, an ask, a take and a blocked line', () => {
    // A pinned turn, so the row has something to say in every state below;
    // whether the row draws with nothing to say is its own test.
    pinnedRow.set(KEY, {
      running: true,
      failed: false,
      duration_ms: 0,
      api_ms: null,
      ended_at_utc: null,
      model: null,
      thinking_tokens: null,
      input_tokens: 1,
      output_tokens: null,
      cache_read_tokens: null,
      cache_written_tokens: null,
      session_cost_usd: null,
    });
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });

    expect(document.querySelector('.surf .slot .dock'), 'the ask holds the body').not.toBeNull();
    expect(document.querySelector('.surf .slot > .line'), 'and the field stands down').toBeNull();

    harness.page.record = record({ composer: { take: take(), notice: null, machine: null } });
    flushSync();
    expect(
      document.querySelector('.surf .slot > .line .tc'),
      'the take holds the body',
    ).not.toBeNull();
    expect(document.querySelector('.surf .slot .dock'), 'and the ask is gone').toBeNull();

    harness.page.seat = seatRead({ lifecycle: null, waking: true });
    flushSync();
    expect(
      document.querySelector('.surf .slot > .blocked'),
      'the blocked line holds the body',
    ).not.toBeNull();
    expect(document.querySelector('.surf .slot > .line'), 'and nothing else does').toBeNull();
    expect(
      document.querySelector('.surf .live-row'),
      'the live row stands above every one of them',
    ).not.toBeNull();
  });

  it('draws no ask chip over a blocked line', () => {
    // The blocker outranks the ask, so a chip for the ask would be a door onto
    // nothing. The row is pinned here so its absence is the chip's, not the
    // row's.
    pinnedRow.set(KEY, {
      running: true,
      failed: false,
      duration_ms: 0,
      api_ms: null,
      ended_at_utc: null,
      model: null,
      thinking_tokens: null,
      input_tokens: 1,
      output_tokens: null,
      cache_read_tokens: null,
      cache_written_tokens: null,
      session_cost_usd: null,
    });
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });
    expect(
      document.querySelector('.live-row .live-door.att'),
      'precondition: the ask chip drew',
    ).not.toBeNull();

    harness.page.seat = seatRead({ lifecycle: null, waking: true });
    flushSync();

    expect(document.querySelector('.live-row'), 'precondition: the row stands').not.toBeNull();
    expect(document.querySelector('.slot > .blocked'), 'precondition: blocked').not.toBeNull();
    expect(
      document.querySelector('.live-row .live-door.att'),
      'the ask chip drew over a line the body is not showing',
    ).toBeNull();
  });

  it('holds the box with the read wait, like every other narrative state', () => {
    // **The read wait is a hold, not a row above the field.** A line that
    // came and went above a live field grew the composer and shrank it again
    // before the chat appeared (the maintainer, 2026-11-03); it takes the body now, and
    // the reader has nothing to type into until the page lands.
    const page = open({ reading: true });

    expect(
      document.querySelector('.slot > .blocked')?.textContent,
      'the box is not held while the page is out',
    ).toContain('Reading the conversation');
    expect(
      document.querySelector('.slot > .blocked')?.getAttribute('role'),
      'the read wait lost its live region',
    ).toBe('status');
    expect(document.querySelector('.comp .line'), 'the read wait left the field live').toBeNull();

    page.page.reading = false;
    flushSync();
    expect(
      document.querySelector('textarea'),
      'the field did not come back with the page',
    ).not.toBeNull();
  });

  it('keeps a live take ahead of the read wait', () => {
    // A take is the reader's own row: the hold would cover the card and leave
    // a recording with nowhere to draw until the page landed.
    open({
      reading: true,
      record: record({ composer: { take: take(), notice: null, machine: null } }),
    });

    expect(document.querySelector('.slot > .blocked'), 'the read hold covered a take').toBeNull();
    expect(document.querySelector('.line .tc'), 'the live take lost its card').not.toBeNull();
  });

  it('keeps a parked ask ahead of the read wait', () => {
    // The dock is the body when an ask waits: the read hold would cover the
    // one thing the reader can answer.
    open({ reading: true, record: record({ pending_asks: [questionAsk()] }) });

    expect(document.querySelector('.slot .dock'), 'the wait covered the ask').not.toBeNull();
    expect(
      document.querySelector('.slot > .blocked'),
      'the read wait drew beside a parked ask',
    ).toBeNull();
  });

  it('opens no capture from the bound key while the read wait holds the box', async () => {
    // **The control first**, the same shape as the machine-turn case: an
    // empty send below proves nothing unless the same press begins a take on
    // a live box.
    const live = open({ dictation: true });
    key('ControlRight', 'keydown');
    await opened();
    expect(live.sent, 'the control: a live box begins the take').toHaveLength(1);
    void unmount(app as Record<string, unknown>);
    app = null;
    document.body.innerHTML = '';

    const harness = open({ dictation: true, reading: true });

    key('ControlRight', 'keydown');
    await opened();

    expect(harness.sent, 'the key begins nothing under the read wait').toEqual([]);
  });

  it('still begins a take under a non-read hold while the page is out', async () => {
    // The gate keys on the read hold, not on `reading`: a Failed seat draws
    // its own hold and may still begin a take while the page is still out.
    const harness = open({
      dictation: true,
      reading: true,
      seat: seatRead({ lifecycle: 'Failed', reason: 'the CLI exited' }),
    });

    key('ControlRight', 'keydown');
    await opened();

    expect(harness.sent, 'a hold that is not the read hold refused the take').toHaveLength(1);
  });

  it('inserts the live region when the read wait takes over from a waking hold', () => {
    // The announced node must be a fresh insert, not a role added to the
    // waking hold's node: screen readers reliably announce the former.
    const page = open({
      reading: true,
      seat: seatRead({ lifecycle: null, waking: true }),
    });
    const before = document.querySelector('.slot > .blocked');
    expect(before, 'precondition: the waking hold draws').not.toBeNull();

    page.page.seat = seatRead({ lifecycle: 'Running' });
    flushSync();
    const after = document.querySelector('.slot > .blocked');

    expect(after, 'the read hold did not draw').not.toBeNull();
    expect(after, 'the live region reused the waking hold node').not.toBe(before);
    expect(after?.getAttribute('role'), 'the read hold lost its live region').toBe('status');
  });

  it("opens the autocomplete as the card's own popover, not a lane of the body", () => {
    // The list took the band from 121px to 557px while it sat in the box's
    // flow. It is a child of the card now, placed by a rule of its own: a
    // static child there is the menu back in the flow and the band growing
    // again.
    open();
    type('/');

    expect(
      document.querySelector('.surf > .ac'),
      "the list is not the card's child",
    ).not.toBeNull();
    expect(document.querySelector('.slot .ac'), 'the list went back into the body').toBeNull();
    expect(sheetRule('.surf > .ac'), 'the popover is back in the flow').toContain(
      'position: absolute',
    );
    // **The body slot is the card body's layout scroller**, and neither
    // popover sits inside it, so neither can be clipped by the scroller of
    // an over-tall card: the list is a child of `.surf` beside `.slot`, and
    // the dictation panel a child of `.comp` beside `.surf` (the field
    // textarea and the popovers' own lists scroll independently).
    expect(sheetRule('.slot'), 'the card body slot stopped scrolling').toContain(
      'overflow-y: auto',
    );
    expect(
      sheetRule('.session-page .composer'),
      'the composer is a scroll container again',
    ).not.toContain('overflow-y: auto');
  });
});

/**
 * The dock's own round trip: what an answer carries, who has the keyboard, and
 * what happens to a take that is still running behind it.
 */
describe('the dock', () => {
  /** A message stamp as the wire sends it, read by every Slack card below. */
  const STAMP = '1758901234.482910';

  /** Every command the composer sent, in order. */
  const commands = (harness: { sent: { command: Record<string, unknown> }[] }) =>
    harness.sent.map((entry) => entry.command);

  it('draws the words row once, and typing in it turns no option on', () => {
    // The words are the answer's annotation, not a selection: the boxes a set
    // draws never see them, and the row they are written in is not one of the
    // options.
    open({ record: record({ pending_asks: [questionAsk()] }) });

    const field = dockNotesInput();

    const boxes = (): boolean[] =>
      [...document.querySelectorAll('.dock .box2')].map((box) => box.classList.contains('on'));

    expect(boxes(), 'nothing typed, nothing checked').toEqual([false, false]);

    field.value = 'a teal, not listed';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    expect(boxes(), 'and typed words turn no option on').toEqual([false, false]);
  });

  it('draws a single-answer question as one pick, not a set of boxes', () => {
    // The regression this pins: every question drawn with the checkbox a SET
    // takes, so a question that accepts one row read as one that accepts many.
    open({ record: record({ pending_asks: [questionAsk('tu-q', { multi_select: false })] }) });

    expect(
      document.querySelectorAll('.dock .box2'),
      'a question that takes one row drew the boxes a set takes',
    ).toHaveLength(0);
    expect(
      document.querySelectorAll('.dock .opt .cur'),
      'and no mark stands in the slot the boxes hold',
    ).toHaveLength(0);
    expect(
      [...document.querySelectorAll('.dock .opt .radio')].map((dot) =>
        dot.classList.contains('on'),
      ),
      'the circle fills on the row being taken, and only there',
    ).toEqual([true, false]);
    expect(
      document.querySelectorAll('.dock .opt.sel'),
      'the marked row itself is what says which one is to be taken',
    ).toHaveLength(1);
  });

  it('stands down once its answer is on its way, and says so', () => {
    // The view this client replaced popped its prompt at submit; this dock
    // stands instead, with the mark the reader's own words carry while they are
    // out - so a second Enter is not read as a second answer to a prompt
    // already answered.
    const harness = open({
      record: record({ pending_asks: [questionAsk('tu-q', { multi_select: false })] }),
    });

    options()[1]?.click();
    flushSync();
    expect(commands(harness), 'the answer went').toHaveLength(1);
    expect(drawn(), 'and the dock says it is on its way').toContain('sending');

    options()[1]?.click();
    flushSync();
    expect(commands(harness), 'and nothing else can be sent from it').toHaveLength(1);
  });

  it('answers a question with the row that was clicked, and only that row', () => {
    const harness = open({
      record: record({ pending_asks: [questionAsk('tu-q', { multi_select: false })] }),
    });

    options()[1]?.click();
    flushSync();

    expect(commands(harness), 'a single-select answer is the clicked row').toEqual([
      {
        respond_question: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          tool_id: 'tu-q',
          outcome: {
            outcome: 'answered',
            selected_option_ids: ['q-prod'],
            annotation: null,
          },
        },
      },
    ]);
  });

  it('toggles the rows of a multi-select question, and answers with every row that is on', () => {
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });

    options()[0]?.click();
    options()[1]?.click();
    flushSync();

    expect(
      [...document.querySelectorAll('.opt .box2')].map((box) => box.classList.contains('on')),
      'the boxes carry what is toggled',
    ).toEqual([true, true]);
    expect(commands(harness), 'a toggle is not an answer').toEqual([]);

    press('Enter');

    expect(commands(harness)).toEqual([
      {
        respond_question: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          tool_id: 'tu-q',
          outcome: {
            outcome: 'answered',
            selected_option_ids: ['q-staging', 'q-prod'],
            annotation: null,
          },
        },
      },
    ]);
  });

  it('toggles the marked row from the keyboard, which is the key its chip names', () => {
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });
    const list = document.querySelector('.dock [role="listbox"]');
    if (!(list instanceof HTMLElement)) throw new Error('the dock drew no listbox');

    // The listbox is what holds the keys by default; a row an earlier click
    // focused is the other path, and it is reachable - `tabindex="-1"` takes
    // focus on click, just not by Tab. This leg is the listbox's.
    press(' ');
    expect(
      [...document.querySelectorAll('.dock .box2')].map((box) => box.classList.contains('on')),
      'space turns the marked row on',
    ).toEqual([true, false]);

    press(' ');
    expect(
      [...document.querySelectorAll('.dock .box2')].map((box) => box.classList.contains('on')),
      'and off again',
    ).toEqual([false, false]);
    expect(harness.sent, 'a toggle is never an answer').toEqual([]);
  });

  it('toggles once when the row itself holds the focus, rather than twice', () => {
    open({ record: record({ pending_asks: [questionAsk()] }) });

    // A browser focuses a `tabindex="-1"` row when it is clicked, so the row's
    // own key handler and the listbox's both see the next key: without the row
    // stopping it, one Space toggles the box on and the other straight back.
    // Focus is moved by hand because jsdom does not focus on click, and the
    // state under test is the one Chromium reaches.
    const row = options()[0];
    if (!(row instanceof HTMLElement)) throw new Error('the dock drew no options');
    row.focus();
    flushSync();
    expect(document.activeElement, 'the row is holding the keyboard').toBe(row);

    press(' ');

    expect(
      [...document.querySelectorAll('.dock .box2')].map((box) => box.classList.contains('on')),
      'the row turned on and stayed on',
    ).toEqual([true, false]);
  });

  it('keeps the keyboard with the mark, so a key after an arrow acts on the marked row', () => {
    open({ record: record({ pending_asks: [questionAsk()] }) });

    const row = options()[0];
    if (!(row instanceof HTMLElement)) throw new Error('the dock drew no options');
    row.focus();
    flushSync();

    press('ArrowDown');
    expect(document.querySelector('.dock .opt.sel')?.textContent, 'the mark moved').toContain(
      'Production',
    );
    expect(document.activeElement, 'and the keyboard moved with it').toBe(
      document.querySelector('.dock [role="listbox"]'),
    );

    press(' ');

    expect(
      [...document.querySelectorAll('.dock .box2')].map((box) => box.classList.contains('on')),
      'so the toggle lands on the row the reader can see is marked',
    ).toEqual([false, true]);
  });

  it('answers from Enter on a focused row, rather than only toggling it', () => {
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });

    const row = options()[0];
    if (!(row instanceof HTMLElement)) throw new Error('the dock drew no options');
    row.focus();
    flushSync();

    press('Enter');

    expect(
      harness.sent.map((entry) => entry.command),
      'the keys line says Enter submits, and the row is where the keyboard is',
    ).toEqual([
      {
        respond_question: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          tool_id: 'tu-q',
          outcome: { outcome: 'answered', selected_option_ids: ['q-staging'], annotation: null },
        },
      },
    ]);
    expect(
      [...document.querySelectorAll('.dock .box2')].map((box) => box.classList.contains('on')),
      'Enter answers rather than toggling',
    ).toEqual([false, false]);
  });

  it('sends nothing when Enter lands in the words row with nothing said', () => {
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });

    const field = dockNotesInput();
    field.focus();
    flushSync();

    press('Enter');

    expect(harness.sent, 'nothing said is not an answer, and not a rejection').toEqual([]);
    expect(document.activeElement, 'and the caret stays where the reader is writing').toBe(field);
  });

  it('hands the keyboard back to the options from the words row', () => {
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });
    const list = document.querySelector('.dock [role="listbox"]');
    if (!(list instanceof HTMLElement)) throw new Error('the dock drew no listbox');

    // The words row is a row like any other: the arrows have to keep working
    // from it, or it is a trap with no way back to the choices.
    const field = dockNotesInput();
    field.focus();
    flushSync();

    press('ArrowUp');

    expect(document.activeElement, 'a key hands the keyboard back to the options').toBe(list);
    expect(harness.sent, 'moving the mark answers nothing').toEqual([]);
  });

  it('rejects a question on Escape, which is a way out the dock did not have', () => {
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });

    press('Escape');

    expect(commands(harness)).toEqual([
      {
        respond_question: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          tool_id: 'tu-q',
          outcome: { outcome: 'cancelled' },
        },
      },
    ]);
  });

  it('rejects a question from its words row, rather than only from the options', () => {
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });

    const field = dockNotesInput();
    field.focus();
    flushSync();
    expect(document.activeElement, 'the words row is where the question takes words').toBe(field);

    press('Escape');

    expect(commands(harness), 'the same way out from both places').toEqual([
      {
        respond_question: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          tool_id: 'tu-q',
          outcome: { outcome: 'cancelled' },
        },
      },
    ]);
  });

  it('names the reject key on a question, which the keys line used to leave out', () => {
    open({ record: record({ pending_asks: [questionAsk()] }) });

    expect(drawn(), 'the keys line says what Escape does here').toContain('Esc reject');
  });

  it('draws a lone question with no batch marks, and a batch with its own', () => {
    const harness = open({ record: record({ pending_asks: [questionAsk('tu-q', {}, 0, 1)] }) });

    expect(
      document.querySelectorAll('.dock .segs i'),
      'the ordinary case carries no batch marks',
    ).toHaveLength(0);

    harness.page.record = record({ pending_asks: [questionAsk('tu-q', {}, 1, 3)] });
    flushSync();

    const marks = [...document.querySelectorAll('.dock .segs i')];
    expect(marks, 'a batch draws one mark per question').toHaveLength(3);
    expect(
      marks.findIndex((mark) => mark.classList.contains('on')),
      'with the one this question is lit, which is the mock the design settled on',
    ).toBe(1);
    expect(drawn(), 'and the position in words, which is what a screen reader reads').toContain(
      'question 2 of 3',
    );
  });

  it("draws an option's description under its name, where the terminal draws it", () => {
    open({ record: record({ pending_asks: [questionAsk()] }) });

    const row = options()[0];
    if (!(row instanceof HTMLElement)) throw new Error('the dock drew no options');
    const name = row.querySelector('.lbl');
    const vs = row.querySelector('.why');

    expect(vs?.textContent, 'the description is drawn').toBe('The pre-production cluster');
    expect(
      vs?.parentElement,
      'and it shares the name column, so the two align rather than the name being pushed around',
    ).toBe(name?.parentElement);
  });

  /**
   * **A preview is a document, so it is bounded and scrolls in place.** A
   * forty-line issue body used to grow the composer lane past the window, and
   * `.session-page` clips its grid - so the tail of the very thing being
   * approved was unreachable, with nothing on screen to say it was there. One
   * rule covers both panels, because both are the same region.
   *
   * Read off the sheet because the bound IS a declaration: jsdom lays out
   * nothing, so `scrollHeight > clientHeight` here would be asserting this
   * test's own stubs. The measured geometry at both widths rides the pull
   * request instead.
   */
  it('bounds a preview panel, so a long one scrolls rather than clipping', () => {
    // Off the working directory, which the suite runs from the client root:
    // jsdom's `import.meta.url` is an http one, so it cannot name the file.
    const sheet = readFileSync('src/assets/web.css', 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    const rule = /\.dock \.preview\s*\{([^}]*)\}/.exec(sheet)?.[1];
    expect(rule, 'the sheet bounds the panel both previews are drawn in').toBeDefined();
    expect(rule, 'to a height the window decides').toMatch(/max-height:\s*min\([^)]*\)/);
    expect(rule, 'and gives it its own scroll').toMatch(/overflow-y:\s*(auto|scroll)/);
  });

  /**
   * **The preview owns the scroll keys while the keyboard is in it.** Tab is
   * how a reader with no wheel gets into the region, and the dock's own key
   * map would otherwise take the arrow to move the mark - so the tab stop
   * would scroll nothing and the rest of the document would stay unread.
   */
  it('keeps the scroll keys for the preview while the keyboard is in it', () => {
    const long = Array.from(
      { length: 40 },
      (_, at) => `paragraph ${String(at + 1)} of the preview`,
    ).join('\n\n');
    open({
      record: record({
        pending_asks: [
          questionAsk('tu-q', {
            options: [
              { option_id: 'q-long', label: 'The long one', description: null, preview: long },
              { option_id: 'q-prod', label: 'Production', description: null, preview: null },
            ],
          }),
        ],
      }),
    });

    const preview = dockPreview();
    expect(preview.tabIndex, 'the region is a tab stop, or no keyboard reaches it').toBe(0);
    expect(preview.getAttribute('role'), 'and it is named for what it is').toBe('region');
    expect(
      preview.getAttribute('aria-label'),
      "with the marked option's label, which is what a screen reader says over its prose",
    ).toBe("the marked option's preview");
    preview.focus();
    flushSync();

    press('ArrowDown');

    expect(
      options()[0]?.getAttribute('aria-selected'),
      'an arrow over the preview scrolls it rather than moving the mark',
    ).toBe('true');
    expect(document.activeElement, 'and the keyboard stays in the document being read').toBe(
      preview,
    );
  });

  /**
   * **A preview is line-structured ASCII, so it is drawn as its own source.**
   * A plan, a diff, a list of steps: a line beginning `+`, `-` or `#` is that
   * line, not a list item or a heading, and its indentation is its own. The
   * markdown renderer read all four as structure, which is the wrong document
   * rather than a wrapping of the right one (#1634).
   */
  it('draws a preview payload as its own source, not as markdown', () => {
    const payload = 'plan:\n+ added\n- removed\n# not a heading\n    indented';
    open({
      record: record({
        pending_asks: [
          questionAsk('tu-q', {
            options: [
              { option_id: 'q-plan', label: 'The plan', description: null, preview: payload },
            ],
          }),
        ],
      }),
    });

    const preview = dockPreview();
    expect(preview.textContent, 'the payload is drawn line for line').toBe(payload);
    expect(
      preview.querySelector('ul, ol, h1, h2, pre code'),
      'and no line of it is read as markdown',
    ).toBeNull();
  });

  /**
   * **The rest of the keys are still the dock's.** The region takes the keys
   * that scroll it and gives every other one back: a character typed while the
   * keyboard is in the preview is the first character of the reader's own
   * answer, and swallowing it there would break the type-to-start path the
   * dock has everywhere else.
   */
  it('still takes a character typed from the preview as the answer', () => {
    open({ record: record({ pending_asks: [questionAsk()] }) });

    const preview = dockPreview();
    preview.focus();
    flushSync();
    expect(
      document.activeElement,
      'the keyboard is in the region, or the dock would take the character without it',
    ).toBe(preview);

    press('k');

    const field = dockNotesInput();
    expect(field.value, 'the dock received the character').toBe('k');
    expect(document.activeElement, 'and the caret went where the character landed').toBe(field);
  });

  /**
   * **A link inside the region is the link's.** The region draws rendered
   * markdown, which can carry a link, and a reader tabbed onto one presses
   * Enter to follow it - the dock's own Enter would answer the marked row
   * instead. jsdom runs no native activation, so what these assertions pin is
   * the half this component owns: the dock must not swallow the key on its
   * way to the link. The region itself keeps the key, so the exemption is the
   * link rather than the panel: a guard on the panel would take Enter from
   * the reader who tabbed into it to answer.
   */
  it('answers the marked row on Enter in the preview region', () => {
    // **An option's preview is drawn as its own source** (#1634), so it holds
    // no link for Enter to land on - the region's own Enter is the row's
    // answer. (The held post keeps markdown, and its link rule has its own
    // case below.)
    const harness = open({
      record: record({
        pending_asks: [
          questionAsk('tu-q', {
            options: [
              { option_id: 'q-run', label: 'The runbook', description: null, preview: 'run it' },
              { option_id: 'q-prod', label: 'Production', description: null, preview: null },
            ],
          }),
        ],
      }),
    });

    const preview = dockPreview();
    expect(preview.querySelector('a'), 'the source preview draws no link').toBeNull();

    const onRegion = new KeyboardEvent('keydown', {
      key: 'Enter',
      bubbles: true,
      cancelable: true,
    });
    preview.dispatchEvent(onRegion);
    flushSync();

    expect(onRegion.defaultPrevented, 'the region answers its own Enter').toBe(true);
    expect(commands(harness), 'and answers the marked row').toEqual([
      {
        respond_question: {
          key: SLOT,
          tool_id: 'tu-q',
          outcome: { outcome: 'answered', selected_option_ids: ['q-run'], annotation: null },
        },
      },
    ]);
  });

  /**
   * **The held post's half of the link rule.** On a held post the old path
   * answered nothing either way, so a commands-only assertion would call the
   * broken dock fixed: what tells them apart is whether Enter was swallowed
   * on its way to the post's link.
   */
  it("does not swallow Enter on a held post's link", () => {
    const harness = open({
      record: record({
        pending_asks: [
          slackDraftAsk({
            text: 'Deploy finished. See [the runbook](https://example.com/runbook).',
          }),
        ],
      }),
    });

    const link = document.querySelector('.dock .preview a');
    if (!(link instanceof HTMLAnchorElement)) throw new Error('the held post drew no link');

    const event = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true });
    link.dispatchEvent(event);
    flushSync();

    expect(event.defaultPrevented, "the post's link kept its Enter").toBe(false);
    expect(commands(harness), 'and nothing was answered on its way').toEqual([]);
  });

  /**
   * **The held post is the same document, so it is the same region.** A long
   * Slack post grew the composer lane exactly as a long option preview did,
   * and `.session-page` clips its grid - the words the reader is asked to
   * approve, with their tail unreachable and nothing on screen to say so.
   * Both panels are drawn by one snippet, so the post gets the very region the
   * option preview gets rather than a second copy of it.
   *
   * What the bound IS is a declaration in the sheet, asserted by the case
   * above; the overflow it produces is measured against the running page at
   * both widths, because jsdom lays out nothing and reading `scrollHeight`
   * against `clientHeight` here would assert this test's own stubs.
   */
  it('draws a held post in the bounded region an option preview uses', () => {
    const long = Array.from(
      { length: 40 },
      (_, at) => `paragraph ${String(at + 1)} of the post`,
    ).join('\n\n');
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });

    const option = dockPreview('the dock drew no option preview');
    const shape = (el: HTMLElement) => ({
      tag: el.tagName,
      classes: el.className,
      role: el.getAttribute('role'),
      tabIndex: el.tabIndex,
      scrollRegion: el.hasAttribute('data-preview'),
    });

    harness.page.record = record({ pending_asks: [slackDraftAsk({ text: long })] });
    flushSync();

    const post = dockPreview('the dock drew no held post region');
    expect(shape(post), 'the post gets the very panel the option preview gets').toEqual(
      shape(option),
    );
    expect(post.tabIndex, 'the region is a tab stop, or no keyboard reaches it').toBe(0);
    expect(post.getAttribute('role'), 'and it is named for what it is').toBe('region');
    expect(
      post.getAttribute('aria-label'),
      "with the post's own label, not the option preview's",
    ).toBe('the post held for approval');
    expect(
      drawn(),
      'the key line leads with the Tab that reaches the region, where the arrows scroll',
    ).toContain('Tab into the card, then ↑↓ scroll it');
    expect(drawn(), 'and names the second Tab for the actions').toContain(
      "Tab again for the card's actions",
    );
  });

  /**
   * **The region takes only the keys that scroll it.** Escape is one it must
   * give back, and it is the held post's own dock key - "don't send" - which
   * makes it the key this kind of prompt can prove: a held post draws no words
   * row, so a typed character has nothing to land in, and the character path
   * is the option preview's case above.
   */
  it("lets a held post's Escape through the region to the dock's own don't send", () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    const post = dockPreview('the dock drew no held post region');
    post.focus();
    flushSync();
    expect(
      document.activeElement,
      'the keyboard is in the region, or a dock key would pass this without it',
    ).toBe(post);

    press('Escape');

    expect(commands(harness), "the region gave the key back to the post's own dock").toEqual([
      {
        respond_slack_post: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-000000000000',
          answer: 'decline',
        },
      },
    ]);
  });

  it("offers the reader's own words as the agent's, which is the wording rule", () => {
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });

    expect(
      document.querySelector('.dock textarea.notes')?.getAttribute('placeholder'),
      'the words row says agent, never the vendor',
    ).toContain('agent something else');

    // A permission's field is the name the core sent rather than this client's
    // own: the rule reaches that one where the name is written, not here, and a
    // local rename would put the dock's row out of step with the wire.
    harness.page.record = record({ pending_asks: [permissionAsk()] });
    flushSync();

    expect(
      document.querySelector('.dock textarea.notes')?.getAttribute('placeholder'),
      "so a permission draws the core's own name",
    ).toContain('agent something else');
  });

  it("does not deny on the reader's behalf from a permission's words row", () => {
    const harness = open({ record: record({ pending_asks: [permissionAsk()] }) });

    const notes = dockNotesInput();
    notes.focus();
    flushSync();
    press('Enter');

    expect(harness.sent, 'nothing said is nothing sent').toEqual([]);
  });

  it("carries the reader's own words as the answer's annotation, not as an option", () => {
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });

    const notes = dockNotes('the dock drew no words row to write in');
    notes.focus();
    notes.value = 'Also bump the queue worker concurrency';
    notes.dispatchEvent(new Event('input', { bubbles: true }));
    press('Enter');

    expect(commands(harness)).toEqual([
      {
        respond_question: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          tool_id: 'tu-q',
          outcome: {
            outcome: 'answered',
            selected_option_ids: [],
            annotation: { preview: null, notes: 'Also bump the queue worker concurrency' },
          },
        },
      },
    ]);
  });

  it('gives the words their own send, so an answer needs no option selected', () => {
    // The words-only answer used to be reachable only from the field's own
    // Enter, and every visible commit was selection-shaped - which read as a
    // selection being mandatory before the words could go.
    const harness = open({
      record: record({ pending_asks: [questionAsk('tu-q', { multi_select: false })] }),
    });

    expect(
      document.querySelector('.dock .sendb'),
      'nothing written yet, so there is nothing for the button to send',
    ).toBeNull();

    const notes = dockNotes('no words row');
    notes.value = 'custom only';
    notes.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    const send = document.querySelector('.dock .sendb');
    if (!(send instanceof HTMLElement)) throw new Error('the send button did not appear');
    send.click();
    flushSync();

    expect(commands(harness)).toEqual([
      {
        respond_question: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          tool_id: 'tu-q',
          outcome: {
            outcome: 'answered',
            selected_option_ids: [],
            annotation: { preview: null, notes: 'custom only' },
          },
        },
      },
    ]);
  });

  it('carries words written before a row is clicked, beside that row', () => {
    const harness = open({
      record: record({ pending_asks: [questionAsk('tu-q', { multi_select: false })] }),
    });

    const notes = dockNotes('no words row');
    notes.value = 'and afterwards';
    notes.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    options()[0]?.click();
    flushSync();

    expect(commands(harness), 'the row and the words ride together').toEqual([
      {
        respond_question: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          tool_id: 'tu-q',
          outcome: {
            outcome: 'answered',
            selected_option_ids: ['q-staging'],
            annotation: { preview: null, notes: 'and afterwards' },
          },
        },
      },
    ]);
  });

  it('sends toggled rows and the words together', () => {
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });

    options()[0]?.click();
    flushSync();
    const notes = dockNotes('no words row');
    notes.value = 'and afterwards';
    notes.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    notes.focus();
    flushSync();
    press('Enter');

    expect(commands(harness), 'the set and the words ride together').toEqual([
      {
        respond_question: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          tool_id: 'tu-q',
          outcome: {
            outcome: 'answered',
            selected_option_ids: ['q-staging'],
            annotation: { preview: null, notes: 'and afterwards' },
          },
        },
      },
    ]);
  });

  it('draws the words row past the last option, where arriving lands the caret', () => {
    const harness = open({
      record: record({ pending_asks: [questionAsk('tu-q', { multi_select: false })] }),
    });

    expect(
      [...document.querySelectorAll('.dock .opt .lbl')].map((held) => held.textContent),
      'the options are exactly what the wire sent',
    ).toEqual(['Staging', 'Production']);

    // The row past the last option IS the input: one step onto it lands the
    // caret, and the words alone are the answer.
    press('ArrowDown');
    press('ArrowDown');

    const notes = dockNotes('no words row');
    expect(
      document.activeElement,
      'the row past the last option did not put the caret in the words',
    ).toBe(notes);
    expect(commands(harness), 'arriving answers nothing').toEqual([]);

    notes.value = 'custom only';
    notes.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    const send = document.querySelector('.dock .sendb');
    if (!(send instanceof HTMLElement)) throw new Error('no send button');
    send.click();
    flushSync();

    expect(commands(harness), 'the words alone are the answer').toEqual([
      {
        respond_question: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          tool_id: 'tu-q',
          outcome: {
            outcome: 'answered',
            selected_option_ids: [],
            annotation: { preview: null, notes: 'custom only' },
          },
        },
      },
    ]);
  });

  it('lands the caret on the words row with an ArrowUp off the first option', () => {
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });

    // The words row is the last row: an ArrowUp from the first wraps to it,
    // and arriving there is what puts the caret in the field.
    press('ArrowUp');
    flushSync();

    const notes = document.querySelector('.dock .notes');
    expect(document.activeElement, 'the wrap did not put the caret in the words').toBe(notes);
    expect(commands(harness), 'arriving answers nothing').toEqual([]);
  });

  it("hands a permission's words to its deny, which carries them", () => {
    const harness = open({ record: record({ pending_asks: [permissionAsk()] }) });

    const notes = dockNotes('the dock drew no words row to write in');
    notes.value = 'not this branch';
    notes.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    const deny = [...document.querySelectorAll('.dock .acts .btn')].find((button) =>
      button.textContent?.includes('Deny'),
    );
    if (!(deny instanceof HTMLElement)) throw new Error('the dock drew no deny');
    expect(deny.textContent, 'the deny says what it would carry').toContain('with these words');
    deny.click();
    flushSync();

    expect(commands(harness)).toEqual([
      {
        respond_permission: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          tool_id: 'tu-1',
          outcome: {
            outcome: 'selected',
            option_id: 'opt-notes',
            action: { kind: 'deny' },
            notes_text: 'not this branch',
          },
        },
      },
    ]);
  });

  it('takes the keyboard when a prompt takes the box, and gives it back when the prompt is gone', () => {
    const harness = open();
    type('keep this');

    harness.page.record = record({ pending_asks: [permissionAsk()] });
    flushSync();

    expect(document.activeElement, 'the dock owns the keyboard it was handed').toBe(
      document.querySelector('.dock'),
    );
    expect(
      document.querySelector('[data-editor="composer"]'),
      'and the composer is not mounted beside it',
    ).toBeNull();

    harness.page.record = record();
    flushSync();

    expect(document.activeElement, 'the box takes the keyboard back').toBe(field());
  });

  /**
   * A take lands where the reader is looking. While a prompt has the slot that
   * is the dock's own field - the composer draws no box of its own here - so
   * words written to the draft land on nothing at all.
   *
   * **The dictation the dock's row never touched still belongs to the dock.**
   * A take started by a keyboard shortcut, with a question holding the slot,
   * used to land its words in the composer's draft - a box that is not even
   * drawn while the prompt is up - so the answer could never carry them.
   */
  it("lands a take's words in the dock when the take began under the question", async () => {
    const cases: Array<{
      name: string;
      focus: boolean;
      landed: string;
      message: string;
    }> = [
      {
        name: "puts a take's words in the box that is actually showing",
        focus: true,
        landed: 'the words',
        message: 'the words land in the dock, because that is the box on screen',
      },
      {
        name: "lands a take's words in the dock when the take began under the question",
        focus: false,
        landed: 'custom words',
        message: 'the words landed in the box the prompt is drawing',
      },
    ];
    for (const { name, focus, landed, message } of cases) {
      const harness = open({
        dictation: true,
        record: record({ pending_asks: [questionAsk()] }),
      });

      if (focus) {
        expect(dockWordsRow().value, `${name}: the box the reader opened starts empty`).toBe('');
        // The reader is in the row, which is what makes this dock the destination.
        dockWordsRow().focus();
        flushSync();
      }

      // The take begins while the dock holds the slot, which is where its words
      // were spoken to go.
      await beginTake(harness);
      harness.page.record = record({
        pending_asks: [questionAsk()],
        composer: {
          take: null,
          notice: { kind: 'landed', text: landed, truncated: false },
          machine: null,
        },
      });
      flushSync();

      expect(dockWordsRow().value, `${name}: ${message}`).toBe(landed);
      if (focus) {
        expect(
          document.querySelector('[data-editor="composer"]'),
          `${name}: and the composer is not mounted at all while a prompt is up`,
        ).toBeNull();
      }
      resetCase();
    }
  });

  /**
   * **The destination is captured per TAKE, not once per box.** One seat takes
   * several in a row, and a capture that never re-runs hands the second take
   * the first one's answer - the headline defect, from take two on.
   */
  it('gives each take its own destination: a later take under the question lands there', async () => {
    const harness = open({ dictation: true });

    // Take one begins with no prompt, so its words belong to the draft.
    await beginTake(harness);
    harness.page.record = record({
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'first words', truncated: false },
        machine: null,
      },
    });
    flushSync();

    // Then a question arrives, and take two begins under it.
    harness.page.record = record({ pending_asks: [questionAsk()] });
    flushSync();
    await beginTake(harness);
    harness.page.record = record({
      pending_asks: [questionAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'second words', truncated: false },
        machine: null,
      },
    });
    flushSync();

    const dockBox = dockWordsRow();
    expect(
      dockBox.value,
      'the second take landed where IT began, not where the first one did',
    ).toBe('second words');
  });

  it('gives each take its own destination: a later take begun in the composer stays there', async () => {
    const harness = open({
      dictation: true,
      record: record({ pending_asks: [questionAsk()] }),
    });

    // Take one begins under the question and lands in its row.
    await beginTake(harness);
    harness.page.record = record({
      pending_asks: [questionAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'first words', truncated: false },
        machine: null,
      },
    });
    flushSync();

    // The question resolves, and take two begins in the composer.
    harness.page.record = record();
    flushSync();
    await beginTake(harness);

    // A question arrives mid-flight; this take's words are still the draft's.
    harness.page.record = record({
      pending_asks: [questionAsk()],
      composer: { take: take(), notice: null, machine: null },
    });
    flushSync();
    harness.page.record = record({
      pending_asks: [questionAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'second words', truncated: false },
        machine: null,
      },
    });
    flushSync();

    const dockBox = dockWordsRow();
    expect(
      dockBox.value,
      'a prompt arriving mid-take did not take words spoken for the draft',
    ).toBe('');

    harness.page.record = record();
    flushSync();
    expect(field().value, 'the words are in the draft the take was spoken into').toContain(
      'second words',
    );
  });

  /**
   * **A take can end while the reader is on another seat.** The clear has to
   * run for that take too: a flag left open swallows the next take's capture,
   * and that take lands by the one before it.
   */
  it('captures the next take after one ended while another seat was shown', async () => {
    const harness = open({ dictation: true });

    // Take one begins with no prompt, so its words belong to the draft.
    await beginTake(harness);

    // The reader moves to another seat, and the take ends while they are away.
    harness.page.slot = ELSEWHERE;
    flushSync();
    harness.page.record = record({
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'first words', truncated: false },
        machine: null,
      },
    });
    flushSync();

    // They come back with a question up, and take two begins under it: the
    // destination is captured per take, so the one before it cannot hand
    // this one the prompt that arrived in between.
    harness.page.slot = SLOT;
    harness.page.record = record({ pending_asks: [questionAsk()] });
    flushSync();
    await beginTake(harness);
    harness.page.record = record({
      pending_asks: [questionAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'second words', truncated: false },
        machine: null,
      },
    });
    flushSync();

    const dockBox = dockWordsRow();
    expect(dockBox.value, 'the take after the unwatched one landed where it began').toBe(
      'second words',
    );
  });

  /**
   * **A prompt that resolves before the words land is not the destination.**
   * The capture says where the take began; the landing also checks what is
   * still on screen - a dock that has gone leaves its words to the draft.
   */
  it('lands in the draft when the question resolved before the take did', async () => {
    const harness = open({
      dictation: true,
      record: record({ pending_asks: [questionAsk()] }),
    });

    await beginTake(harness);
    harness.page.record = record({
      composer: { take: take(), notice: null, machine: null },
    });
    flushSync();
    harness.page.record = record({
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'orphan words', truncated: false },
        machine: null,
      },
    });
    flushSync();

    expect(field().value, 'the words went to the box that still exists').toContain('orphan words');
  });

  /**
   * **The cut row belongs to the box the words went into.** A truncated take
   * begun under the dock leaves its words in the dock's own row, and when the
   * prompt resolves the composer's draft never held them - so a warn row over
   * that draft is a note about words that are not there (the gate's round
   * three, 2026-10-15).
   */
  it("draws no cut row over a draft the dock's take never filled", async () => {
    const harness = open({
      dictation: true,
      record: record({ pending_asks: [questionAsk()] }),
    });

    await beginTake(harness);
    harness.page.record = record({
      pending_asks: [questionAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'this is what fitted', truncated: true },
        machine: null,
      },
    });
    flushSync();

    const dockBox = dockWordsRow();
    expect(dockBox.value, 'the words went into the dock, where the take began').toBe(
      'this is what fitted',
    );

    // The prompt resolves, the notice still on the record.
    harness.page.record = record({
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'this is what fitted', truncated: true },
        machine: null,
      },
    });
    flushSync();

    expect(field().value, 'the draft never held those words').toBe('');
    expect(
      document.querySelector('.notice.warn'),
      'a cut row over a draft the words never reached',
    ).toBeNull();
  });

  it('lands in the draft under a permission that offers no words row', async () => {
    const bare = permissionAsk('tu-1', {
      options: [
        { option_id: 'opt-once', name: 'Allow once', kind: 'allow', action: { kind: 'allow' } },
        { option_id: 'opt-deny', name: 'Deny', kind: 'deny', action: { kind: 'deny' } },
      ],
    });
    const harness = open({ dictation: true, record: record({ pending_asks: [bare] }) });

    await beginTake(harness);
    harness.page.record = record({
      pending_asks: [bare],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'draft words', truncated: false },
        machine: null,
      },
    });
    flushSync();

    harness.page.record = record();
    flushSync();
    expect(field().value, 'no words row, so the draft is the box').toContain('draft words');
  });

  it('hides the send while a take draws in the words row', () => {
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });

    const notes = dockNotes('no words row');
    notes.value = 'words';
    notes.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    expect(document.querySelector('.dock .sendb'), 'words typed, a send to go').not.toBeNull();

    harness.page.record = record({
      pending_asks: [questionAsk()],
      composer: { take: take(), notice: null, machine: null },
    });
    flushSync();
    expect(
      document.querySelector('.dock .sendb'),
      'the take draws its own controls, not the send',
    ).toBeNull();

    harness.page.record = record({
      pending_asks: [questionAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'more', truncated: false },
        machine: null,
      },
    });
    flushSync();
    expect(
      document.querySelector('.dock .sendb'),
      'the card is gone, the send returns',
    ).not.toBeNull();
  });

  /**
   * The dock is a destination only while its box is on screen. A seat can fail
   * with a prompt still waiting, which puts the blocker in the slot and takes
   * the dock away with it - and a landing then has no box of the dock's to go
   * to, so the words belong to the draft, which is held across the morph.
   */
  it("keeps a take's words when the blocker takes the dock away before they land", async () => {
    const harness = open({
      dictation: true,
      record: record({ pending_asks: [questionAsk()] }),
    });

    expect(
      document.querySelector('.dock [data-editor="dock"]'),
      'the dock draws the box the words would go in',
    ).not.toBeNull();

    harness.page.seat = seatRead({ lifecycle: 'Failed', reason: 'the CLI exited with status 1' });
    flushSync();
    expect(document.querySelector('.dock'), 'and then the dock is gone').toBeNull();

    // The take begins with no dock on screen, so the draft is its destination.
    await beginTake(harness);
    harness.page.record = record({
      pending_asks: [questionAsk()],
      composer: { take: take(), notice: null, machine: null },
    });
    flushSync();
    harness.page.record = record({
      pending_asks: [questionAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'the words', truncated: false },
        machine: null,
      },
    });
    flushSync();

    harness.page.seat = seatRead();
    harness.page.record = record();
    flushSync();

    expect(
      field().value,
      'the words are still the reader to send, because no dock was there to take them',
    ).toBe('the words');
  });

  /**
   * What was written in a prompt's own-words box goes with that prompt: the
   * next prompt opens the box empty, whether an empty frame falls between the
   * two or the record swaps the prompts in one frame.
   *
   * The box's draft is the composer's state now rather than the dock's, so the
   * prompt unmounting no longer takes it - which makes this the one leg of that
   * hoist with nothing under it. A page re-render is one assignment, so the
   * harness reaches the one-frame shape even though driving the CLI into it is
   * a different question - and a release keyed on the ask being absent cannot
   * see it.
   */
  it("opens the next prompt's own-words box empty when the prompts change in one frame", () => {
    const cases: Array<{ name: string; between: boolean }> = [
      {
        name: "opens the next prompt's own-words box empty, whatever was written in the last one",
        between: true,
      },
      {
        name: "opens the next prompt's own-words box empty when the prompts change in one frame",
        between: false,
      },
    ];
    for (const { name, between } of cases) {
      const harness = open({ record: record({ pending_asks: [questionAsk('tu-q')] }) });

      /** The words row of whatever dock is up, which is always drawn. */
      const ownWords = (): HTMLTextAreaElement => dockWordsRow();

      const box = ownWords();
      box.value = 'leftover words';
      box.dispatchEvent(new Event('input', { bubbles: true }));
      flushSync();

      if (between) {
        harness.page.record = record();
        flushSync();
      }
      // The next prompt arrives, in the same frame or after an empty one.
      harness.page.record = record({ pending_asks: [questionAsk('tu-q2')] });
      flushSync();

      expect(
        ownWords().value,
        `${name}: the last prompt's words do not come back in this one`,
      ).toBe('');
      resetCase();
    }
  });

  /**
   * One tool call carries every question of a batch - the core reuses the tool
   * id and advances only the index - so two questions of one call are two
   * prompts, and the box question one was written in is not question two's.
   */
  it("opens the next question's own-words box empty when one call carries two", () => {
    const harness = open({ record: record({ pending_asks: [questionAsk('tu-q', {}, 0, 2)] }) });

    const ownWords = (): HTMLTextAreaElement => {
      const box = dockWordsRow();
      return box;
    };

    const box = ownWords();
    box.value = 'words meant for question one';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    // Answered, and the batch moves to its second question under the same call.
    press('Enter');
    harness.page.record = record({ pending_asks: [questionAsk('tu-q', {}, 1, 2)] });
    flushSync();

    expect(ownWords().value, "question one's words do not come back in question two's box").toBe(
      '',
    );
  });

  /**
   * A parallel batch parks two asks at once, and the queue draws the front.
   *
   * Two AskUserQuestion calls in ONE assistant message carry different tool
   * ids, so the record holds both while the reader answers the first. Its
   * resolution leaves the second as the front, drawn live: the stand-down is
   * keyed on the answered prompt itself, so it cannot outlive it and swallow
   * the ask behind.
   */
  it('draws the second of a parallel pair once the first is answered', () => {
    const harness = open({
      record: record({
        pending_asks: [
          questionAsk('tu-a', { multi_select: false }),
          questionAsk('tu-b', { multi_select: false }),
        ],
      }),
    });

    options()[0]?.click();
    flushSync();

    expect(commands(harness), 'the front ask is the one an answer names').toEqual([
      {
        respond_question: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          tool_id: 'tu-a',
          outcome: { outcome: 'answered', selected_option_ids: ['q-staging'], annotation: null },
        },
      },
    ]);
    expect(
      drawn(),
      'and the answered ask holds the dock down while its resolution is on the way',
    ).toContain('sending');

    // The resolution lands: the record falls to the ask that was behind.
    harness.page.record = record({ pending_asks: [questionAsk('tu-b', { multi_select: false })] });
    flushSync();

    expect(drawn(), 'the ask behind is drawn live, not swallowed by the stand-down').not.toContain(
      'sending',
    );

    options()[0]?.click();
    flushSync();

    expect(commands(harness).at(-1), 'and an answer names it').toEqual({
      respond_question: {
        key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
        tool_id: 'tu-b',
        outcome: { outcome: 'answered', selected_option_ids: ['q-staging'], annotation: null },
      },
    });
  });

  /**
   * The other half of that release: it is keyed on the prompt's identity, so a
   * frame carrying the same question must leave the box alone - its words and
   * its caret. A key that moved on every render would clear the box under the
   * reader, which is worse than the leak it fixes.
   *
   * The record is replaced on every frame and on the session poll, so `ask` is
   * a fresh object while the prompt is the same one. The dock took the keyboard
   * again on each of those, keyed on the object rather than on the prompt: a
   * reader typing in the notes row lost the caret to the option list
   * mid-sentence, and the rest of their typing went to the listbox.
   */
  it('keeps the caret in the own-words box when the same prompt re-renders', () => {
    const cases: Array<{
      name: string;
      ask: () => unknown;
      typed: string;
      focus: boolean;
      missing: string;
      check: (name: string, box: HTMLTextAreaElement) => void;
    }> = [
      {
        name: 'keeps what the reader wrote when the same prompt arrives again',
        ask: () => questionAsk('tu-q'),
        typed: 'keep me',
        focus: false,
        missing: 'the dock drew no words row',
        check: (name, _box) => {
          expect(
            dockWordsRow().value,
            `${name}: a re-render does not clear the box under the reader`,
          ).toBe('keep me');
        },
      },
      {
        name: 'keeps the caret in the own-words box when the same prompt re-renders',
        ask: () => questionAsk(),
        typed: 'half a sentence',
        focus: true,
        missing: 'the own-words row drew no box',
        check: (name, box) => {
          expect(
            document.activeElement,
            `${name}: the same prompt re-drawn does not take the caret`,
          ).toBe(box);
          expect(box.value, `${name}: and the half-typed sentence is still there`).toBe(
            'half a sentence',
          );
        },
      },
    ];
    for (const { name, ask, typed, focus, missing, check } of cases) {
      const harness = open({ record: record({ pending_asks: [ask()] }) });

      if (focus) {
        const own = dockNotesInput();
        own.focus();
        flushSync();
      }

      const box = dockWordsRow(missing);
      if (focus) {
        expect(document.activeElement, `${name}: the box the row opened holds the keyboard`).toBe(
          box,
        );
      }
      box.value = typed;
      box.dispatchEvent(new Event('input', { bubbles: true }));
      flushSync();

      // The same question as a fresh frame carries it: a new object, one id.
      harness.page.record = record({ pending_asks: [ask()] });
      flushSync();

      check(name, box);
      resetCase();
    }
  });

  /**
   * The words come with the keyboard, and while a prompt has the slot the box
   * they land in is the dock's own. Opening that box puts the keyboard in it,
   * so this is the state left after the reader has clicked away from it.
   */
  it("brings the keyboard back to the dock's box when a take lands in it", async () => {
    const harness = open({
      dictation: true,
      record: record({ pending_asks: [questionAsk()] }),
    });

    const own = dockNotesInput();
    own.focus();
    flushSync();

    const box = (): HTMLTextAreaElement | null => {
      const found = document.querySelector('.dock [data-editor="dock"]');
      return found instanceof HTMLTextAreaElement ? found : null;
    };
    expect(document.activeElement, 'opening the box puts the keyboard in it').toBe(box());

    // The reader clicks somewhere else, which is the state the take finds them in.
    box()?.blur();
    flushSync();
    expect(document.activeElement, 'and the keyboard is elsewhere now').not.toBe(box());

    await beginTake(harness);
    harness.page.record = record({
      pending_asks: [questionAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'the words', truncated: false },
        machine: null,
      },
    });
    flushSync();

    expect(box()?.value, 'the words land in the box that was open').toBe('the words');
    expect(document.activeElement, 'and they bring the keyboard with them').toBe(box());
  });

  /**
   * The keys a prompt's own box answers to are the box's own, and that routing
   * is by the editor the box names rather than by its class - a restyle that
   * renamed the class would otherwise reroute them in silence.
   */
  it('hands the keyboard back to the dock when Escape lands in the words row', () => {
    const harness = open({ record: record({ pending_asks: [permissionAsk()] }) });

    const own = dockNotesInput();
    own.focus();
    flushSync();

    const box = document.querySelector('.dock [data-editor="dock"]');
    expect(document.activeElement, 'the words row holds the keyboard').toBe(box);

    press('Escape');

    expect(
      document.activeElement,
      'and a permission steps back out of the field rather than denying on the reader',
    ).not.toBe(box);
    // The distinction the routing turns on: a key the dock reads as the field's
    // own moves the mark, and the same key read as the dock's answers the
    // prompt - which for a permission is a deny nobody asked for.
    expect(harness.sent, 'a key in the field does not answer the prompt').toEqual([]);
  });

  /**
   * **Escape in the dock does not interrupt the parked turn.** A parked ask
   * holds the turn open - `turn_in_flight` is true exactly then - and the
   * turn's Escape rung must decline it: interrupting would kill the prompt
   * and the words the reader typed into it. Same press, same nothing sent.
   */
  it('leaves the parked turn alone when Escape steps out of the dock', () => {
    const harness = open({
      record: record({ header: { turn_in_flight: true }, pending_asks: [permissionAsk()] }),
    });

    const own = dockNotesInput();
    own.focus();
    flushSync();

    press('Escape');

    expect(
      harness.sent,
      'the parked prompt and its words survive: this turn is not the reader to stop',
    ).toEqual([]);

    // And with the keyboard anywhere else - the dock up but nothing in it
    // focused - the dock's own key answers the prompt, and the rung STILL
    // declines: no interrupt may ride that press.
    own.blur();
    flushSync();
    harness.sent.length = 0;
    press('Escape');
    expect(
      harness.sent.some(
        (sent) => 'command' in sent && 'cancel' in (sent.command as Record<string, unknown>),
      ),
      'still no interrupt, focus or not: the parked turn is not the reader to stop',
    ).toBe(false);
  });

  /**
   * Shift+Enter is the box's own, which is the one key the fall-through gets
   * wrong in the other direction: the field's branch checks the shift and the
   * dock's does not, so a newline reaches `submit` and the prompt is answered
   * with words the reader was still writing.
   */
  it('keeps Shift+Enter the box own, so a newline does not answer the prompt', () => {
    const harness = open({ record: record({ pending_asks: [permissionAsk()] }) });

    const own = dockNotesInput();
    own.focus();
    flushSync();

    const box = dockWordsRow('the own-words row drew no box');
    // Words already in the box, because an empty one is refused rather than
    // sent - the harm is a half-written answer going out.
    box.value = 'not this branch';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    box.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();

    expect(harness.sent, 'a newline in the box is not an answer').toEqual([]);
    expect(
      document.querySelector('.dock [data-editor="dock"]'),
      'and the box is still there to write in',
    ).not.toBeNull();
  });

  it('answers the next question with its own rows, not the ones the last one left', () => {
    const harness = open({
      record: record({ pending_asks: [oneOf(['q1-a', 'q1-b', 'q1-c', 'q1-d'], 0)] }),
    });

    // A row turned on for question one, and the mark left four rows down it.
    options()[3]?.click();
    flushSync();
    expect(
      [...document.querySelectorAll('.dock .box2')].map((box) => box.classList.contains('on')),
      'question one has its fourth row on',
    ).toEqual([false, false, false, true]);

    harness.page.record = record({ pending_asks: [oneOf(['q2-a', 'q2-b'], 1)] });
    flushSync();

    press('Enter');

    // This shape exercises the mark: it sat past the question's rows, so on a
    // dock that carried it over nothing would draw as marked and Enter would
    // answer with nothing until the reader arrowed. A fresh dock draws its own
    // first row marked instead, which is where the answer below comes from - and
    // the test beneath this one is the one that reaches the toggle.
    expect(commands(harness), 'Enter answers with the row this question drew').toEqual([
      {
        respond_question: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          tool_id: 'tu-q',
          outcome: { outcome: 'answered', selected_option_ids: ['q2-a'], annotation: null },
        },
      },
    ]);
  });

  /**
   * The toggle-only path, which the test above cannot reach: there the mark sat
   * past the question's rows, so nothing was dispatched for the toggle to show
   * itself in. Here the row turned on for question one is the one whose id
   * question two also draws, so a toggle that carried over would be drawn as on
   * for a question the reader has not answered.
   */
  it("draws the next question with nothing turned on, when a row shares the last one's id", () => {
    const harness = open({
      record: record({ pending_asks: [oneOf(['question_0', 'question_1'], 0)] }),
    });

    // The second row, whose id is the one question two draws first: turning on
    // any other would leave the id shared with nothing and the check below
    // holding whatever the toggle did.
    options()[1]?.click();
    flushSync();
    expect(
      [...document.querySelectorAll('.dock .box2')].map((box) => box.classList.contains('on')),
      'question one has its second row on',
    ).toEqual([false, true]);

    harness.page.record = record({ pending_asks: [oneOf(['question_1', 'question_2'], 1)] });
    flushSync();

    expect(
      [...document.querySelectorAll('.dock .box2')].map((box) => box.classList.contains('on')),
      'and the question the reader has not answered draws with nothing on',
    ).toEqual([false, false]);
  });

  it('keeps what the reader turned on through a repaint of the same question', () => {
    const harness = open({
      record: record({ pending_asks: [oneOf(['q1-a', 'q1-b'], 0)] }),
    });

    options()[0]?.click();
    flushSync();

    // The same question as a fresh frame carries it: a new object, one key.
    harness.page.record = record({ pending_asks: [oneOf(['q1-a', 'q1-b'], 0)] });
    flushSync();

    expect(
      [...document.querySelectorAll('.dock .box2')].map((box) => box.classList.contains('on')),
      'a repaint does not clear what the reader turned on',
    ).toEqual([true, false]);
  });

  it('moves the mark from the keyboard once the dock has the slot', () => {
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });
    const list = document.querySelector('.dock [role="listbox"]');
    if (!(list instanceof HTMLElement)) throw new Error('the dock drew no listbox');

    list.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
    flushSync();

    expect(document.querySelector('.opt.sel')?.textContent).toContain('Production');
    expect(
      list.getAttribute('aria-activedescendant'),
      'and the listbox points at the row it moved to',
    ).toContain('q-prod');

    // One more step wraps onto the words row, which is NOT an option: the
    // attribute has to be absent there, or a screen reader keeps hearing an
    // option while the caret is in the input.
    press('ArrowUp');
    press('ArrowUp');
    expect(
      list.getAttribute('aria-activedescendant'),
      'the listbox still points at an option while the mark is on the words row',
    ).toBeNull();
    void harness;
  });

  it('keeps a running take visible while a prompt holds the slot, and abandons it on escape', () => {
    const harness = open({
      record: record({
        pending_asks: [permissionAsk()],
        composer: { take: take(), notice: null, machine: null },
      }),
    });

    expect(
      document.querySelector('.dock .qrow .tc'),
      'the take draws on the row its words land in, rather than being swallowed',
    ).not.toBeNull();

    const dock = document.querySelector('.dock');
    if (!(dock instanceof HTMLElement)) throw new Error('the dock drew nothing');
    dock.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    flushSync();

    expect(commands(harness), 'the first escape belongs to the take').toEqual([
      {
        dictate_stop: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          submit: false,
        },
      },
    ]);
  });

  it('leaves a refused send in the column, and says why, rather than refilling the box', async () => {
    const harness = open();
    type('push it once CI is green');
    press('Enter');
    await crossed();
    expect(field().value, 'the box is cleared for the next thing').toBe('');

    harness.say({ kind: 'error', what: 'dispatch', why: 'the session is not running' });
    flushSync();

    expect(field().value, 'the box is not refilled over whatever was typed since').toBe('');
    expect(drawn(), 'and the box draws no line of its own about it').not.toContain(
      'the session is not running',
    );
    expect(echoAt(SLOT), 'the row carrying the words is the one that says why').toMatchObject({
      state: 'not_sent',
      words: 'push it once CI is green',
      reason: 'the session is not running',
    });
  });

  it('draws a held post as the terminal draws it: where it goes, and the words in full', () => {
    open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    expect(drawn()).toContain('Post to Slack');
    expect(drawn()).toContain('Acme · #granite-staging-alerts');
    expect(drawn(), 'the words being approved are shown in full').toContain(
      'Deploy finished on staging.',
    );
    expect(drawn(), 'and does not claim options this view never drew').not.toContain(
      'arrived before this view attached',
    );
  });

  it('names the people a held post mentions in the words it would send', () => {
    const cases: Array<[string, () => unknown, (name: string, body: string) => void]> = [
      [
        'names the people a held post mentions in the words it would send',
        () =>
          slackDraftAsk({
            text: 'Confirmed <@U0442|rena> and <@U0442> are on the deploy.',
            tagged: [{ id: 'U0442', name: 'rena' }],
          }),
        (name, body) => {
          expect(body, `${name}: a mention reads as the name Slack itself draws`).toContain(
            'Confirmed @rena and @rena are on the deploy.',
          );
          expect(body, `${name}: the raw mention markup never reaches the reader`).not.toContain(
            '<@',
          );
        },
      ],
      [
        'keeps an unnamed mention as its id in the words it would send',
        () => slackDraftAsk({ text: 'Confirmed <@U9>.', tagged: [{ id: 'U9', name: null }] }),
        (name, body) => {
          expect(
            body,
            `${name}: an unnamed mention keeps its id rather than being dropped`,
          ).toContain('Confirmed U9.');
        },
      ],
      [
        'leaves a mention inside code as written, as Slack draws it',
        () =>
          slackDraftAsk({
            text: 'Raw is `<@U0442>` and fenced:\n```\n<@U0442>\n```\nConfirmed <@U0442>.',
            tagged: [{ id: 'U0442', name: 'rena' }],
          }),
        (name, body) => {
          expect(body, `${name}: a mention outside code reads as its name`).toContain(
            'Confirmed @rena.',
          );
          expect(
            body.match(/<@U0442>/g)?.length,
            `${name}: both the inline span and the fence keep the raw mention`,
          ).toBe(2);
        },
      ],
    ];
    for (const [name, ask, check] of cases) {
      open({ record: record({ pending_asks: [ask()] }) });
      const body = document.querySelector('.dock .preview')?.textContent ?? '';
      check(name, body);
      resetCase();
    }
  });

  /** The card's destination line, with its whitespace collapsed for a read. */
  function dest(): string {
    return (document.querySelector('.dock .dest')?.textContent ?? '').replace(/\s+/g, ' ').trim();
  }

  // The core bounds an excerpt to ~80 characters at a word boundary and
  // marks the cut, so nothing longer than this can arrive on the wire.
  const excerpt = 'the canary is holding at 1% and every check is green, but the p99 is still...';

  it('names the thread a reply goes into and the people it tags', () => {
    const cases: Array<{
      name: string;
      ask: () => unknown;
      dest?: [string, string];
      destAbsent?: Array<[string, string]>;
      drawn?: Array<[string, string]>;
      notDrawn?: Array<[string, string]>;
      extra?: (name: string) => void;
    }> = [
      {
        name: 'names the thread a reply goes into and the people it tags',
        ask: () =>
          slackDraftAsk({
            thread_ts: STAMP,
            thread: { author: 'alice', excerpt: 'the staging deploy is green...' },
            tagged: [
              { id: 'U2', name: 'bob' },
              { id: 'U3', name: 'carol' },
            ],
          }),
        // The `·` before the thread is CSS; the one before the tags is a DOM item
        // (`.tsep`) so a wrapped tag row never opens with it. The gaps are the
        // layout's, which is why the names carry commas but no spaces.
        dest: [
          `Acme · #granite-staging-alerts thread: @alice "the staging deploy is green..." · tags: @bob,@carol`,
          'the thread is named by its author and its opening words',
        ],
        drawn: [['Reply in Slack', 'the dock leads with Reply in Slack']],
        notDrawn: [['slack__post', 'the dock says where it goes, not which tool asked']],
      },
      {
        name: "names a root post's target where a reply's thread would sit",
        ask: () => slackDraftAsk({ tagged: [{ id: 'U2', name: 'bob' }] }),
        dest: [
          'Acme · #granite-staging-alerts root message · tags: @bob',
          'a root post says where it lands rather than saying nothing',
        ],
        destAbsent: [['thread:', 'and it never claims a thread it does not reply into']],
      },
      {
        name: 'names a root upload as a root message too',
        ask: () => slackDraftAsk({ operation: 'upload' }),
        dest: [
          'Acme · #granite-staging-alerts root message',
          "an upload's thread field is a destination, so a null one is the root",
        ],
      },
      {
        name: 'draws no tag segment when the draft tags nobody',
        ask: () =>
          slackDraftAsk({
            thread_ts: STAMP,
            thread: { author: 'alice', excerpt: 'should we roll the rest of the fleet now?' },
          }),
        dest: [
          `Acme · #granite-staging-alerts thread: @alice "should we roll the rest of the fleet now?"`,
          'a label with no names behind it would read as a failed read',
        ],
        destAbsent: [['tags:', 'a draft that tags nobody draws no tags segment']],
      },
      {
        name: 'draws an unresolved tag as its id and an unreadable thread as a thread',
        ask: () =>
          slackDraftAsk({
            thread_ts: STAMP,
            thread: null,
            tagged: [{ id: 'U3', name: null }],
          }),
        dest: [
          'Acme · #granite-staging-alerts thread: a thread · tags: U3',
          'a thread nobody could name is still named as a thread',
        ],
        destAbsent: [[STAMP, 'and the raw stamp never reaches the reader']],
        extra: (name) => {
          expect(
            document.querySelector('.dock .dest .ex')?.getAttribute('title'),
            `${name}: nor is it reachable from the line title`,
          ).toBeNull();
        },
      },
      {
        name: 'draws the server-cut excerpt with the same line in its title',
        ask: () => slackDraftAsk({ thread_ts: STAMP, thread: { author: 'priya.raman', excerpt } }),
        extra: (name) => {
          const ex = document.querySelector('.dock .dest .ex');
          expect(ex?.textContent, `${name}: the card draws the excerpt the core resolved`).toBe(
            `"${excerpt}"`,
          );
          expect(
            ex?.getAttribute('title'),
            `${name}: and the whole excerpt is reachable from it`,
          ).toBe(excerpt);
        },
      },
      {
        name: 'draws a named thread whose parent carried no text without an empty quote',
        ask: () => slackDraftAsk({ thread_ts: STAMP, thread: { author: 'alice', excerpt: '' } }),
        dest: [
          `Acme · #granite-staging-alerts thread: @alice`,
          'no excerpt means no quote marks and no empty pair',
        ],
      },
    ];
    for (const { name, ask, dest: expected, destAbsent, drawn: has, notDrawn, extra } of cases) {
      open({ record: record({ pending_asks: [ask()] }) });
      if (expected !== undefined) {
        expect(dest(), `${name}: ${expected[1]}`).toBe(expected[0]);
      }
      for (const [value, message] of has ?? []) {
        expect(drawn(), `${name}: ${message}`).toContain(value);
      }
      for (const [value, message] of notDrawn ?? []) {
        expect(drawn(), `${name}: ${message}`).not.toContain(value);
      }
      for (const [value, message] of destAbsent ?? []) {
        expect(dest(), `${name}: ${message}`).not.toContain(value);
      }
      extra?.(name);
      resetCase();
    }
  });

  it('names the channel with its `#` on the folded bar too', () => {
    open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    const fold = document.querySelector<HTMLElement>('.dock .chevb');
    expect(fold, 'the dock draws its fold control').not.toBeNull();
    fold?.click();
    flushSync();

    expect(document.querySelector('.qbar .t')?.textContent).toBe('Acme · #granite-staging-alerts');
  });

  /**
   * The line's two measured classes, driven through the same fake observer the
   * panel's cap test uses: jsdom lays nothing out, so the widths are supplied
   * as own properties and the observer's callback is fired by hand. The
   * `tags-below` and `pill-stacked` decisions are the whole of what the layout
   * resting under the mock depends on.
   */
  it('measures the line and lets the tags and the chip yield in order', () => {
    const resize = watchResizes();
    const widths = (el: Element | null, value: number): void => {
      if (!(el instanceof HTMLElement)) return;
      for (const key of ['offsetWidth', 'scrollWidth', 'clientWidth']) {
        Object.defineProperty(el, key, { configurable: true, value });
      }
    };
    try {
      open({
        record: record({
          pending_asks: [
            slackDraftAsk({
              thread_ts: STAMP,
              thread: { author: 'alice', excerpt: 'the deploy is green' },
              tagged: [{ id: 'U2', name: 'bob' }],
            }),
          ],
        }),
      });

      const dest = document.querySelector('.dock .dest');
      expect(dest, 'the dock draws its destination line').not.toBeNull();
      if (!(dest instanceof HTMLElement)) throw new Error('no destination line');

      widths(dest.querySelector('.pin'), 100);
      widths(dest.querySelector('.pin .ws'), 70);
      widths(dest.querySelector('.pin .ch'), 30);
      widths(dest.querySelector('.thr'), 120);
      widths(dest.querySelector('.thr .lbl'), 40);
      widths(dest.querySelector('.thr .who'), 20);
      widths(dest.querySelector('.thr .ex'), 60);
      widths(dest.querySelector('.tgs'), 90);
      widths(dest.querySelector('.tgs .lbl'), 40);
      for (const name of dest.querySelectorAll('.tgs .nm')) widths(name, 25);
      const measured = resize.last(dest);
      expect(measured, 'the line is measured when the dock arrives').toBeDefined();

      widths(dest, 1000);
      measured?.();
      flushSync();
      expect(dest.classList.contains('tags-below'), 'a wide line holds pill, thread and tags').toBe(
        false,
      );
      expect(dest.classList.contains('pill-stacked'), 'and the chip has room').toBe(false);

      widths(dest, 220);
      measured?.();
      flushSync();
      expect(dest.classList.contains('tags-below'), 'a crowded line moves the tags below').toBe(
        true,
      );
      expect(dest.classList.contains('pill-stacked'), 'while the chip still shares its line').toBe(
        false,
      );

      widths(dest, 100);
      measured?.();
      flushSync();
      expect(dest.classList.contains('pill-stacked'), 'a chip with no room stacks its halves').toBe(
        true,
      );
    } finally {
      resize.restore();
    }
  });

  /**
   * H1's shape, pinned where jsdom cannot see it: a container query adds no
   * specificity, so the crowded thread's four-class rule must live ABOVE the
   * narrow breakpoint or it outranks the 980 block's one-row thread and the
   * narrow layout never happens. The stylesheet is the only place this can be
   * checked without a browser.
   */
  it('keeps the crowded thread rule above the narrow breakpoint', () => {
    const css = readFileSync(repoPath('client/src/assets/web.css'), 'utf8');

    /** The first `@container (header)` block, braces balanced. */
    function container(header: string): string {
      const start = css.indexOf(header);
      if (start === -1) return '';
      let depth = 0;
      let out = '';
      for (let at = start; at < css.length; at += 1) {
        const char = css[at];
        if (char === '{') depth += 1;
        if (depth > 0 && char !== undefined) out += char;
        if (char === '}') {
          depth -= 1;
          if (depth === 0) break;
        }
      }
      return out;
    }

    expect(
      container('@container (min-width: 981px)'),
      'the crowded thread fills its row only above the narrow breakpoint',
    ).toContain('.dock .dest.tags-below .thr');
    expect(
      container('@container (max-width: 980px)'),
      'and below it the narrow block still gives the thread its own row',
    ).toContain('.dock .thr { flex: 0 0 100%; }');
    expect(
      css.match(/\.dock \.dest\.tags-below \.thr/g)?.length,
      'one rule, in the min-width block, so nothing outranks the narrow block',
    ).toBe(1);
  });

  it('draws a held config write with its key and both values', () => {
    const cases: [string, () => unknown, [string, string][], [string, string][]][] = [
      [
        'draws a held config write with its key and both values',
        () => settingsWriteAsk(),
        [
          ['config write', 'the card names itself a config write'],
          ['orgs.Default.projects.forge.max_threads', 'the key is drawn'],
          ['2', 'the value it holds now is shown'],
          ['4', 'the value it would leave is shown'],
          ['Write it', 'the approve verb is drawn'],
          ["Don't write", 'the decline verb is drawn'],
        ],
        [],
      ],
      [
        'draws every key of a batch in the one card that would write them',
        () =>
          settingsWriteAsk({
            edits: [
              { key: 'vault.url', current: null, proposed: 'https://vault.test', unset: false },
              { key: 'vault.email', current: null, proposed: 'me@vault.test', unset: false },
            ],
          }),
        [
          ['vault.url', 'the first key is drawn'],
          ['vault.email', 'the second key is drawn'],
          ['https://vault.test', 'the first proposed value is drawn'],
          ['me@vault.test', 'the second proposed value is drawn'],
          ['Write it', 'the approve verb is drawn'],
        ],
        [],
      ],
      [
        'draws an unset write as a removal, not as a null value',
        () =>
          settingsWriteAsk({
            edits: [
              {
                key: 'orgs.Default.projects.forge.max_threads',
                current: 2,
                proposed: null,
                unset: true,
              },
            ],
          }),
        [
          ['cleared to its default', 'the card names the removal'],
          ['2', 'the value it holds now is shown'],
        ],
        [['null', 'the cleared value is not drawn as `null`']],
      ],
      [
        'draws an account removed from the configuration, not cleared to its default',
        () =>
          settingsWriteAsk({
            edits: [
              {
                key: 'accounts.Qwen4-Local',
                current: {
                  display_name: 'Qwen4-Local',
                  provider: 'anthropic',
                  base_url: 'http://127.0.0.1:4010',
                  token: '<masked>',
                  models: ['qwen4-35b-a3b'],
                },
                proposed: null,
                unset: true,
                removed: true,
              },
            ],
          }),
        [
          ['accounts.Qwen4-Local', 'the removed account is named'],
          ['<masked>', 'the token is drawn masked'],
          ['removed from the configuration', 'the card says the entry is removed'],
          ['Write it', 'the approve verb is drawn'],
        ],
        [
          ['cleared to its default', 'a removed entry is not drawn as cleared to its default'],
          ['null', 'the removed value is not drawn as `null`'],
        ],
      ],
      [
        'draws a key with no value as currently unset',
        () =>
          settingsWriteAsk({
            edits: [{ key: 'gotify.url', current: null, proposed: 'https://x', unset: false }],
          }),
        [
          ['currently unset', 'the card says the key is currently unset'],
          ['would become', 'the proposed value is labelled'],
        ],
        [['null', 'no placeholder null is drawn']],
      ],
    ];
    for (const [name, ask, present, absent] of cases) {
      open({ record: record({ pending_asks: [ask()] }) });
      const text = drawn();
      for (const [value, message] of present) {
        expect(text, `${name}: ${message}`).toContain(value);
      }
      for (const [value, message] of absent) {
        expect(text, `${name}: ${message}`).not.toContain(value);
      }
      resetCase();
    }
  });

  it('answers a held config write from the verb the reader picks, by its own id', () => {
    const harness = open({ record: record({ pending_asks: [settingsWriteAsk()] }) });

    action('Write it').click();
    flushSync();

    expect(commands(harness)).toEqual([
      {
        respond_settings_write: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          id: '0192e1c0-0000-7000-8000-0000000000bb',
          approved: true,
        },
      },
    ]);
    expect(document.querySelector('.dock'), 'the dock goes with the answer').toBeNull();
  });

  it('never writes on a decline', () => {
    const harness = open({ record: record({ pending_asks: [settingsWriteAsk()] }) });

    action("Don't write").click();
    flushSync();

    expect(commands(harness)).toEqual([
      {
        respond_settings_write: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          id: '0192e1c0-0000-7000-8000-0000000000bb',
          approved: false,
        },
      },
    ]);
  });

  it('draws a held vault call with the facts it would act on, and no secret value', () => {
    open({
      record: record({
        pending_asks: [
          vaultAsk({
            tool: 'vault__update',
            summary: "change the login for 'bank'",
            masked_diff: 'password: ********',
            attachment: { name: 'notes.txt', size: 97, replaces: null },
            destination: '/tmp/forge-vault-1/password',
            // **A value planted on an unknown key must never reach the card.**
            // The draft's contract is that it carries no secret, and drawing
            // only the fields the card names is what keeps that true whatever
            // a newer server puts beside them.
            secret: 'hunter2-never-drawn',
          }),
        ],
      }),
    });

    expect(drawn(), 'the summary leads').toContain("change the login for 'bank'");
    expect(drawn(), 'the tool is named as its wire spelling').toContain('vault__update');
    expect(drawn(), 'the item').toContain('bank');
    expect(drawn(), 'and its id').toContain('cipher-id');
    expect(drawn(), 'the field').toContain('password');
    expect(drawn(), 'the masked diff').toContain('password: ********');
    expect(
      document.querySelector('.dock pre.wv')?.getAttribute('aria-label'),
      'the single card keeps its own region label',
    ).toBe('the change with every secret value masked');
    expect(drawn(), 'the attachment').toContain('notes.txt (97 bytes)');
    expect(drawn(), 'where the plaintext lands').toContain('/tmp/forge-vault-1/password');
    expect(drawn(), 'no secret planted beside the draft is drawn').not.toContain('hunter2');
    expect(
      document.querySelector('.dock input[type="password"]'),
      'an unlocked card draws no unlock field',
    ).toBeNull();
  });

  /**
   * **A vault card stands down on the core's word, never on the click.** The
   * 2026-12-01 incident: the click marked the card answered while the answer
   * never crossed, so the card disappeared and the ask stayed parked with
   * nothing on screen saying so. The seat's pending read is the confirmation:
   * the card stays (saying the answer is on its way) until the ask leaves it.
   */
  it('keeps the vault card standing until the pending read says the ask is gone', async () => {
    const harness = open({ record: record({ pending_asks: [vaultAsk()] }) });

    action('Approve').click();
    await crossed();

    expect(commands(harness)).toEqual([
      {
        respond_vault_ask: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-0000000000cc',
          answer: { decision: 'approve' },
        },
      },
    ]);
    expect(
      document.querySelector('.dock'),
      'the click does not stand the card down while the core still lists the ask',
    ).not.toBeNull();
    expect(drawn(), 'and the card says the answer is on its way').toContain(
      'it holds until the core takes it',
    );

    // The ask leaving the seat's pending read is the confirmation that lands
    // the stand-down.
    harness.page.record = record({ pending_asks: [] });
    flushSync();
    expect(
      document.querySelector('.dock'),
      'the pending read is what stands the card down',
    ).toBeNull();
  });

  /**
   * **A send that never crossed is not an answer.** The desktop transport
   * answers its dispatch only once the frame is on the socket, and rejects
   * when the link went between the page's status and the write; a card that
   * marked itself answered on the press would vanish with the ask still
   * parked and nothing sent. The refusal is drawn on the card, which stays.
   */
  it('keeps the vault card live when the answer never crossed the socket', async () => {
    const shared = wire();
    const harness = open({ record: record({ pending_asks: [vaultAsk()] }) }, shared);
    shared.dead = true;

    action('Approve').click();
    await crossed();

    expect(commands(harness), 'nothing reached the wire').toEqual([]);
    expect(document.querySelector('.dock'), 'the card is still there').not.toBeNull();
    expect(drawn(), 'and says why nothing was sent').toContain('the answer was not sent');
  });

  /** A locked vault card up, its key-free facts pinned, and its masked password field. */
  function lockedCard(): {
    harness: ReturnType<typeof open>;
    password: HTMLInputElement;
  } {
    const harness = open({
      record: record({ pending_asks: [vaultAsk({ needs_unlock: true })] }),
    });

    expect(drawn(), 'the locked card draws no item line').not.toContain('item:');
    expect(drawn(), 'nor any decrypted item name').not.toContain('bank');
    expect(drawn(), 'only the id the core named').toContain('id: cipher-id');

    const password = document.querySelector('.dock input[type="password"]');
    if (!(password instanceof HTMLInputElement)) {
      throw new Error('the locked card drew no masked password field');
    }
    return { harness, password };
  }

  /**
   * The locked card's approve guard is a path that drew nothing: a key that
   * approved with no unlock material returned in silence, so the press looked
   * ignored. It now says why it did not send, on the card that is still open.
   */
  it('says why a locked card did not send when no password was entered', async () => {
    const { harness } = lockedCard();

    const twoFactor = [...document.querySelectorAll<HTMLInputElement>('.dock .unlock input')][1];
    if (twoFactor === undefined) throw new Error('the locked card drew no 2FA field');
    twoFactor.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
    );
    await crossed();

    expect(commands(harness), 'nothing was sent').toEqual([]);
    expect(drawn(), 'the card says why it did not send').toContain('the vault is locked');
    const alert = document.querySelector('.dock .unlock [role="alert"]');
    expect(alert?.textContent, 'the guard refusal draws inside the unlock block').toContain(
      'the vault is locked',
    );
    const helper = Array.from(document.querySelectorAll('.dock .desc')).find(
      (line) => line.textContent?.trim() === 'Unlocking approves and runs this call.',
    );
    expect(helper, 'the helper line draws below the unlock block').toBeDefined();
    expect(helper?.closest('.unlock'), 'outside the unlock block').toBeNull();
    expect(
      alert !== null && helper !== undefined
        ? (alert.compareDocumentPosition(helper) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0
        : false,
      'the refusal precedes the helper line',
    ).toBe(true);
    expect(document.querySelector('.dock'), 'and the card stays open').not.toBeNull();
  });

  /**
   * **A crossing answer marks the card it was pressed on, never its
   * successor.** The vault's answered mark lands after the frame crossed, and
   * the ask can settle and a fresh card arrive inside that window (a refused
   * unlock settling and its retry card arriving is exactly that shape). The
   * stale mark must not stand the next card down as answered.
   */
  it('does not mark the next card answered when the ask changes under the crossing', async () => {
    const harness = open({ record: record({ pending_asks: [vaultAsk()] }) });

    action('Approve').click();
    // The ask settles and the next one arrives before the frame's crossing
    // answers, so the answered mark is still outstanding.
    harness.page.record = record({
      pending_asks: [vaultAsk({ id: '0192e1c0-0000-7000-8000-0000000000dd', item_name: 'mail' })],
    });
    flushSync();
    await crossed();

    expect(drawn(), 'the next card is not drawn as answered').not.toContain(
      'it holds until the core takes it',
    );
    action('Decline').click();
    await crossed();
    expect(commands(harness), 'and the next card answers on its own id').toEqual([
      {
        respond_vault_ask: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-0000000000cc',
          answer: { decision: 'approve' },
        },
      },
      {
        respond_vault_ask: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-0000000000dd',
          answer: { decision: 'decline' },
        },
      },
    ]);
  });

  /**
   * **A connection that leaves `open` takes the answered mark with it.** The
   * transport accepts a frame before the server has it, so a link that dies
   * in between re-lists the same parked ask on the next connection with the
   * card still marked answered - every verb inert, no way back but a route
   * remount. The re-listed ask must be answerable again. **Both statuses a
   * live transport reports on a drop are driven**: the shell's `connecting`
   * and the browser's `closed`, so handling only one of them fails.
   */
  for (const status of ['connecting', 'closed'] as const) {
    it(`makes the vault card answerable again on a ${status} drop under the mark`, async () => {
      const shared = wire();
      const harness = open({ record: record({ pending_asks: [vaultAsk()] }) }, shared);

      action('Approve').click();
      await crossed();
      expect(drawn(), 'the answer is marked on the crossing').toContain(
        'it holds until the core takes it',
      );

      // The frame was accepted but the link died before the server had it;
      // the new connection re-lists the same ask.
      shared.move(status);
      flushSync();
      harness.page.record = record({ pending_asks: [vaultAsk()] });
      flushSync();

      expect(drawn(), 'the re-listed card is live again').not.toContain(
        'it holds until the core takes it',
      );
      action('Decline').click();
      await crossed();
      expect(commands(harness), 'and it answers again').toHaveLength(2);
    });
  }

  /**
   * **The mark belongs to the connection, not to the seat on screen.** A
   * reader can switch seats with a vault answer outstanding; the drop then
   * lands while another seat is shown, and the mark on the first seat's box
   * must go too - otherwise the re-listed ask comes back inert.
   */
  it('makes the vault card answerable again when the drop lands on another seat', async () => {
    const shared = wire();
    const harness = open({ record: record({ pending_asks: [vaultAsk()] }) }, shared);

    action('Approve').click();
    await crossed();
    expect(drawn(), 'the answer is marked on the crossing').toContain(
      'it holds until the core takes it',
    );

    // The reader moves to another seat while the call is parked.
    harness.page.slot = ELSEWHERE;
    harness.page.record = record({ slot: ELSEWHERE, pending_asks: [] });
    flushSync();

    // The link drops while the other seat is on screen.
    shared.move('connecting');
    flushSync();

    // Back on the seat, the ask is re-listed by the new connection.
    harness.page.slot = SLOT;
    harness.page.record = record({ pending_asks: [vaultAsk()] });
    flushSync();

    expect(drawn(), 'the re-listed card is live again').not.toContain(
      'it holds until the core takes it',
    );
    action('Decline').click();
    await crossed();
    expect(commands(harness), 'and it answers again').toHaveLength(2);
  });

  /**
   * **A crossing that answers after the connection left `open` is not
   * marked.** The shell can resolve its dispatch after the status move, so a
   * mark set then would survive the clear that move already ran.
   */
  it('does not mark a vault answer that crossed after the connection left open', async () => {
    const shared = wire();
    const harness = open({ record: record({ pending_asks: [vaultAsk()] }) }, shared);
    shared.deferred = true;

    action('Approve').click();
    await crossed();
    expect(drawn(), 'the crossing is drawn').toContain('it holds until the core takes it');

    // The link moves before the shell answers the dispatch.
    shared.move('connecting');
    flushSync();
    shared.releaseDispatches();
    await crossed();

    expect(drawn(), 'the late crossing is not marked answered').not.toContain(
      'it holds until the core takes it',
    );
    action('Decline').click();
    await crossed();
    expect(commands(harness), 'the card answers').toHaveLength(2);
  });

  /**
   * **A writer that never answers must not hold the card for ever.** The
   * shell takes a dispatch and a wedged writer never settles it, so the
   * crossing is bounded by the queue's own 30 s; the card then says the
   * answer may still go through and only that verb is offered again. A retry
   * the core has already settled is refused by name.
   */
  it('releases the crossing wait at the bound when the writer never answers', async () => {
    vi.useFakeTimers();
    try {
      const shared = wire();
      const harness = open({ record: record({ pending_asks: [vaultAsk()] }) }, shared);
      shared.wedged = true;

      action('Approve').click();
      await crossed();

      expect(drawn(), 'the crossing is drawn').toContain('it holds until the core takes it');
      expect(action('Approve').hasAttribute('disabled'), 'the verbs wait with it').toBe(true);

      vi.advanceTimersByTime(NO_WORD_AFTER_MS);
      await crossed();

      expect(drawn(), 'the wait is released with its reason').toContain('may still go through');
      expect(action('Approve').hasAttribute('disabled'), 'the timed-out verb answers again').toBe(
        false,
      );

      shared.wedged = false;
      action('Approve').click();
      await crossed();
      expect(commands(harness), 'the same answer is re-sent').toHaveLength(2);
      expect(commands(harness)[1]).toEqual(commands(harness)[0]);
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **A different decision must not race a timed-out answer.** The shell's
   * writer is FIFO: an Approve whose crossing timed out may still flush, so a
   * Decline pressed after the timeout would queue behind it - the vault runs
   * approved and the reader's later choice is refused. Only the timed-out
   * verb is offered again.
   */
  it('after a timeout offers only the verb that timed out', async () => {
    vi.useFakeTimers();
    try {
      const shared = wire();
      const harness = open({ record: record({ pending_asks: [vaultAsk()] }) }, shared);
      shared.wedged = true;

      action('Approve').click();
      await crossed();
      vi.advanceTimersByTime(NO_WORD_AFTER_MS);
      await crossed();

      expect(drawn(), 'the timeout says the answer may still go through').toContain(
        'may still go through',
      );
      expect(
        action('Approve').hasAttribute('disabled'),
        'the timed-out verb is offered again',
      ).toBe(false);
      expect(
        action('Decline').hasAttribute('disabled'),
        'a different decision waits behind it',
      ).toBe(true);
      expect(action('Send back with a note').hasAttribute('disabled')).toBe(true);
      expect(drawn(), 'Escape is not promised while it cannot act').not.toContain('Esc declines');

      // The other decision cannot go; the same verb can.
      action('Decline').click();
      await crossed();
      expect(commands(harness), 'the different decision is not sent').toHaveLength(1);
      shared.wedged = false;
      action('Approve').click();
      await crossed();
      expect(commands(harness), 'the same verb is re-sent').toHaveLength(2);
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **A timed-out answer that lands later is the reader's own.** The ending
   * for that id must not be drawn as another view's answer: the box
   * remembers the id it sent.
   */
  it("does not attribute the reader's own timed-out answer to another view", async () => {
    vi.useFakeTimers();
    try {
      const shared = wire();
      const harness = open({ record: record({ pending_asks: [vaultAsk()] }) }, shared);
      shared.wedged = true;

      action('Approve').click();
      await crossed();
      vi.advanceTimersByTime(NO_WORD_AFTER_MS);
      await crossed();

      // The queued answer lands after the bound, and the ask leaves the
      // record.
      harness.say({
        kind: 'update',
        update: {
          vault_ask_resolved: {
            key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
            id: '0192e1c0-0000-7000-8000-0000000000cc',
            ending: 'approved',
          },
        },
      });
      harness.page.record = record({ pending_asks: [] });
      flushSync();

      expect(drawn(), "the reader's own answer is not another view's").not.toContain(
        'from another view',
      );
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **A frame the socket refused to carry is nobody's attempt.** After a
   * failed send, another view's answer to the same call must be named as
   * another view's - not suppressed as the reader's own.
   */
  it("names another view's answer after the reader's own send failed", async () => {
    const shared = wire();
    const harness = open({ record: record({ pending_asks: [vaultAsk()] }) }, shared);
    shared.dead = true;

    action('Approve').click();
    await crossed();
    expect(drawn(), 'the send failed').toContain('the answer was not sent');

    shared.dead = false;
    harness.say({
      kind: 'update',
      update: {
        vault_ask_resolved: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          id: '0192e1c0-0000-7000-8000-0000000000cc',
          ending: 'approved',
        },
      },
    });
    harness.page.record = record({ pending_asks: [] });
    flushSync();

    expect(drawn(), "another view's answer is named").toContain('from another view');
  });

  it('unlocks before approving a locked vault call, and carries the password and 2FA', async () => {
    const { harness, password } = lockedCard();
    expect(drawn(), 'the locked card says unlocking approves and runs this call').toContain(
      'Unlocking approves and runs this call.',
    );
    expect(
      [...document.querySelectorAll('.dock .unlock input')],
      'the optional 2FA field is drawn beside it',
    ).toHaveLength(2);
    expect(
      action('Approve').hasAttribute('disabled'),
      'the approval is what unlocks, so it waits for the password',
    ).toBe(true);

    password.value = 'open sesame';
    password.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    expect(action('Approve').hasAttribute('disabled'), 'a password makes it available').toBe(false);

    const twoFactor = [...document.querySelectorAll<HTMLInputElement>('.dock .unlock input')][1];
    if (twoFactor === undefined) throw new Error('the locked card drew no 2FA field');
    twoFactor.value = '123456';
    twoFactor.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    action('Approve').click();
    await crossed();

    expect(commands(harness)).toEqual([vaultAnswerFrames.approve]);
  });

  it('draws a retry card under a fresh id after the refused unlock', async () => {
    const { harness, password } = lockedCard();
    password.value = 'open sesame';
    password.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    const twoFactor = [...document.querySelectorAll<HTMLInputElement>('.dock .unlock input')][1];
    if (twoFactor === undefined) throw new Error('the locked card drew no 2FA field');
    twoFactor.value = '123456';
    twoFactor.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    action('Approve').click();
    await crossed();
    expect(commands(harness), 'the unlock answer crosses first').toEqual([
      vaultAnswerFrames.approve,
    ]);

    // **The spent card's id is settled, and the refused unlock re-parks a
    // retry card under a fresh id**: a press still in flight for the old card
    // cannot answer the retry.
    harness.say({
      kind: 'update',
      update: {
        vault_ask_resolved: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-0000000000cc',
          ending: 'approved',
        },
      },
    });
    const retry = vaultAsk({
      id: '0192e1c0-0000-7000-8000-0000000000dd',
      needs_unlock: true,
      item_name: null,
      summary: 'the master password was refused; type it again to retry',
    }) as { request: Record<string, unknown> };
    harness.say({
      kind: 'update',
      update: { vault_ask_pending: { key: SLOT, draft: retry.request } },
    });
    harness.page.record = record({ pending_asks: [retry] });
    flushSync();

    expect(drawn(), 'the retry card names the refusal').toContain(
      'the master password was refused; type it again to retry',
    );
    expect(drawn(), 'the key-free retry card names no item').not.toContain('item:');
    expect(
      document.querySelectorAll('.dock .unlock input'),
      'the retry card draws the unlock fields',
    ).toHaveLength(2);
    const retryPassword = document.querySelector('.dock input[type="password"]');
    if (!(retryPassword instanceof HTMLInputElement)) {
      throw new Error('the retry card drew no masked password field');
    }
    expect(
      action('Approve').hasAttribute('disabled'),
      'the retry approve waits for the master password',
    ).toBe(true);

    retryPassword.value = 'open sesame again';
    retryPassword.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    expect(action('Approve').hasAttribute('disabled'), 'a password makes it available').toBe(false);
    action('Approve').click();
    await crossed();

    expect(
      commands(harness),
      'the retry answer carries the master password on the retry id',
    ).toEqual([
      vaultAnswerFrames.approve,
      {
        respond_vault_ask: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-0000000000dd',
          answer: { decision: 'approve', master_password: 'open sesame again' },
        },
      },
    ]);
  });

  /**
   * **An answered card never goes live again.** Another call's unlock
   * restamps a card this composer already answered; the answer stands, and
   * the card must not take a second one. The card is still standing, with
   * the core's confirmation outstanding, so this is a guard rather than a
   * missing card.
   */
  it('does not take a second answer when a restamp arrives', async () => {
    const harness = open({ record: record({ pending_asks: [vaultAsk()] }) });
    action('Approve').click();
    await crossed();
    expect(commands(harness)).toHaveLength(1);
    expect(
      document.querySelector('.dock'),
      'the card stands while the core still lists the ask',
    ).not.toBeNull();

    harness.say({
      kind: 'update',
      update: {
        vault_ask_pending: {
          key: SLOT,
          draft: (vaultAsk({ needs_unlock: false }) as { request: unknown }).request,
        },
      },
    });
    harness.page.record = record({ pending_asks: [vaultAsk({ needs_unlock: false })] });
    flushSync();

    expect(
      document.querySelector('.dock'),
      'the restamp does not take the card away',
    ).not.toBeNull();
    action('Approve').click();
    await crossed();
    expect(commands(harness), 'a second press answers nothing').toHaveLength(1);
  });

  it('declines a locked vault call with Escape in a masked field', async () => {
    const { harness, password } = lockedCard();
    password.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    await crossed();

    expect(commands(harness)).toEqual([
      {
        respond_vault_ask: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-0000000000cc',
          answer: { decision: 'decline' },
        },
      },
    ]);
  });

  it('sends a vault call back with the note the reader writes', async () => {
    const harness = open({ record: record({ pending_asks: [vaultAsk()] }) });

    action('Send back with a note').click();
    flushSync();

    const note = document.querySelector('.dock .sendback textarea');
    if (!(note instanceof HTMLTextAreaElement)) throw new Error('the dock drew no note field');
    expect(document.activeElement, 'the field arrives with the keyboard').toBe(note);
    expect(sendBackAction().hasAttribute('disabled'), 'no words, no answer').toBe(true);

    note.value = 'ask for the password, not the TOTP';
    note.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    expect(sendBackAction().hasAttribute('disabled'), 'words make it available').toBe(false);

    sendBackAction().click();
    await crossed();

    expect(commands(harness)).toEqual([vaultAnswerFrames.send_back]);
  });

  it('declines a vault call without running it', async () => {
    const harness = open({ record: record({ pending_asks: [vaultAsk()] }) });

    action('Decline').click();
    await crossed();

    expect(commands(harness)).toEqual([
      {
        respond_vault_ask: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-0000000000cc',
          answer: { decision: 'decline' },
        },
      },
    ]);
  });

  it('draws a held vault batch with its chip, its approve-all verb and its keyed answer', async () => {
    const harness = open({ record: record({ pending_asks: [vaultBatchAsk()] }) });

    const chip = document.querySelector('.live-row .live-door.att');
    expect(chip?.textContent, 'the live row names the batch as a vault waiting').toContain(
      'vault waiting',
    );
    expect(chip?.querySelector('use')?.getAttribute('href'), 'and wears the decide mark').toBe(
      '#i-decide',
    );
    const head = document.querySelector('.dock .d-head .q');
    expect(head?.textContent?.replace(/\s+/g, ' ').trim(), 'the head counts the actions').toBe(
      '3 actions',
    );
    expect(drawn(), 'the approve verb names the count').toContain('Approve all 3');

    action('Approve all 3').click();
    await crossed();

    expect(commands(harness)).toEqual([
      {
        respond_vault_ask: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-0000000000db',
          answer: { decision: 'approve' },
        },
      },
    ]);
    expect(
      document.querySelector('.dock'),
      'the card stands while the core still lists the ask',
    ).not.toBeNull();
    expect(drawn(), 'and says the answer is on its way').toContain(
      'it holds until the core takes it',
    );
  });

  it('clears a held vault batch by its own id and says what became of it', () => {
    const harness = open({ record: record({ pending_asks: [vaultBatchAsk()] }) });
    expect(document.querySelector('.dock'), 'precondition: the dock is up').not.toBeNull();

    // Another view answered it: the stand-down carries the ending, and the
    // record goes with it as the apply arm leaves it.
    harness.say({
      kind: 'update',
      update: {
        vault_ask_resolved: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-0000000000db',
          ending: 'approved',
        },
      },
    });
    harness.page.record = record();
    flushSync();

    expect(document.querySelector('.dock'), 'the dock stands down').toBeNull();
    expect(drawn(), 'and the row says the vault call was approved').toContain(
      'The vault call was approved from another view.',
    );
  });

  it('takes the vault sending line away with the settled call', async () => {
    const harness = open({ record: record({ pending_asks: [vaultAsk()] }) });

    action('Send back with a note').click();
    flushSync();
    const note = document.querySelector('.dock .sendback textarea');
    if (!(note instanceof HTMLTextAreaElement)) throw new Error('the dock drew no note field');
    note.value = 'ask for the password, not the TOTP';
    note.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    sendBackAction().click();
    await crossed();
    expect(drawn(), 'the press is acknowledged while it is in flight').toContain(
      'Sending your note to the agent',
    );

    // The core settles it and the seat's pending read drops the ask, which
    // is the confirmation the card was waiting for: the line goes with the
    // card it was drawn on.
    harness.say({
      kind: 'update',
      update: {
        vault_ask_resolved: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          id: '0192e1c0-0000-7000-8000-0000000000cc',
          ending: 'sent_back',
        },
      },
    });
    harness.page.record = record({ pending_asks: [] });
    flushSync();
    expect(drawn(), 'the sending line goes with the settled call').not.toContain(
      'Sending your note to the agent',
    );
  });

  /**
   * **An abandoned ending is the one ending a reader who answered must be
   * told.** Every other ending repeats the click; `abandoned` says the
   * answer did not land and nothing ran, so it is drawn where the card stood
   * rather than suppressed with the sending line.
   */
  it('tells a reader their own answer was abandoned, rather than repeating the click', async () => {
    const harness = open({ record: record({ pending_asks: [vaultAsk()] }) });

    action('Approve').click();
    await crossed();
    expect(drawn(), 'the answer is marked on the crossing').toContain(
      'it holds until the core takes it',
    );

    harness.say({
      kind: 'update',
      update: {
        vault_ask_resolved: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          id: '0192e1c0-0000-7000-8000-0000000000cc',
          ending: 'abandoned',
        },
      },
    });
    harness.page.record = record({ pending_asks: [] });
    flushSync();

    expect(drawn(), 'the ending is drawn where the card stood').toContain(
      'asking session went away',
    );
  });

  /**
   * **A refusal that lands after the click re-raises the card it is about.**
   * The card no longer stands down on the press, so the sentence is drawn on
   * the card that is still waiting - and the card is live again, because an
   * answer the core did not take is not an answer.
   */
  it('keeps the vault card standing with its sentence when the core refuses the answer', async () => {
    const harness = open({ record: record({ pending_asks: [vaultAsk()] }) });

    action('Decline').click();
    await crossed();
    harness.say({
      kind: 'error',
      what: 'respond_vault_ask',
      why: 'that vault call is no longer waiting: it has been answered',
    });
    flushSync();

    expect(document.querySelector('.dock'), 'the card is still there').not.toBeNull();
    expect(drawn(), 'the reason is not dropped').toContain('no longer waiting');
    // The refused answer is not an answer: the card takes another one.
    action('Approve').click();
    await crossed();
    expect(commands(harness), 'the card answers again after the refusal').toHaveLength(2);
  });

  it('posts the held draft from the verb the reader picks, addressed by its own id', () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Post').click();
    flushSync();

    expect(commands(harness)).toEqual([
      {
        respond_slack_post: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          id: '0192e1c0-0000-7000-8000-000000000000',
          answer: 'approve',
        },
      },
    ]);
  });

  it('says why when the core refuses the draft, rather than dropping it in silence', () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Post').click();
    flushSync();

    harness.say({ kind: 'error', what: 'dispatch', why: 'the connector is not configured' });
    flushSync();

    expect(document.querySelector('.dock'), 'the dock comes back with the refusal').not.toBeNull();
    expect(drawn()).toContain('the connector is not configured');
  });

  it('clears the refusal it showed when the reader answers the draft again', () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Post').click();
    flushSync();
    harness.say({ kind: 'error', what: 'dispatch', why: 'the connector is not configured' });
    flushSync();

    // The retry is the only thing the reader can do about a refusal, and the
    // reason belonged to the attempt that failed: left standing it reads as a
    // verdict on this one.
    action('Post').click();
    flushSync();

    expect(commands(harness), 'the answer went out again').toHaveLength(2);
    expect(drawn(), "and the first failure's reason goes with it").not.toContain(
      'the connector is not configured',
    );
    expect(document.querySelector('.dock'), 'the dock goes with the answer').toBeNull();
  });

  it('takes the dock away once the draft is answered, before any frame says so', () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Post').click();
    flushSync();

    expect(commands(harness), 'the approval went out').toHaveLength(1);
    expect(document.querySelector('.dock'), 'and the dock goes with it').toBeNull();
    expect(
      document.querySelector('[data-editor="composer"]'),
      'the box takes the slot back',
    ).not.toBeNull();
  });

  it('does not raise an answered draft again, while the next one still draws', () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Post').click();
    flushSync();

    // A frame read before the resolution still carries the draft - the seat was
    // parked on it when the read was taken - so the answer's own mark is what
    // holds the dock down until the stand-down for it lands.
    harness.page.record = record({ pending_asks: [slackDraftAsk()] });
    flushSync();
    expect(document.querySelector('.dock'), 'a repaint does not raise it again').toBeNull();

    harness.page.record = record({
      pending_asks: [slackDraftAsk({ id: '0192e1c0-0000-7000-8000-000000000001' })],
    });
    flushSync();
    expect(document.querySelector('.dock'), 'while the next draft is a new prompt').not.toBeNull();
  });

  it('says what became of a draft that left without this reader answering', () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });
    expect(document.querySelector('.dock'), 'the dock is up').not.toBeNull();

    // Another view answered it: the stand-down carries the ending, and the
    // record goes with it as the apply arm leaves it.
    harness.say({
      kind: 'update',
      update: {
        slack_draft_resolved: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-000000000000',
          ending: { answered: { approved: true } },
        },
      },
    });
    harness.page.record = record();
    flushSync();

    expect(document.querySelector('.dock'), 'the dock stands down').toBeNull();
    expect(drawn(), 'and the row says which ending took it').toContain('posted from another view');
  });

  it('says what became of a config write that left without this reader answering', () => {
    const harness = open({ record: record({ pending_asks: [settingsWriteAsk()] }) });
    expect(document.querySelector('.dock'), 'the dock is up').not.toBeNull();

    // Another view answered it: the stand-down carries the ending, and the
    // record goes with it as the apply arm leaves it.
    harness.say({
      kind: 'update',
      update: {
        settings_write_resolved: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-0000000000bb',
          ending: 'applied',
        },
      },
    });
    harness.page.record = record();
    flushSync();

    expect(document.querySelector('.dock'), 'the dock stands down').toBeNull();
    expect(drawn(), 'and the row says a write was applied').toContain(
      'config write was applied from another view',
    );
    expect(drawn(), 'never the Slack draft line').not.toContain('Slack');
  });

  it("clears an ending line on the reader's next move in the field", () => {
    const harness = open({ record: record({ pending_asks: [vaultAsk()] }) });
    expect(document.querySelector('.dock'), 'precondition: the dock is up').not.toBeNull();

    // Another view answered it: the ending is drawn where the dock stood.
    harness.say({
      kind: 'update',
      update: {
        vault_ask_resolved: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-0000000000cc',
          ending: 'approved',
        },
      },
    });
    harness.page.record = record();
    flushSync();
    expect(drawn(), 'the ending line is shown, not taken by the box regaining the field').toContain(
      'The vault call was approved from another view.',
    );

    // A reader's focus in the field is the move.
    field().blur();
    field().focus();
    flushSync();
    expect(drawn(), "the ending line went with the reader's focus in the field").not.toContain(
      'approved from another view',
    );

    // And so is a key - on another ending kind, because the lifetime is the
    // class's rather than any one handler's.
    harness.page.record = record({ pending_asks: [slackDraftAsk()] });
    flushSync();
    harness.say({
      kind: 'update',
      update: {
        slack_draft_resolved: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-000000000000',
          ending: { answered: { approved: true } },
        },
      },
    });
    harness.page.record = record();
    flushSync();
    expect(drawn(), 'the next ending kind draws its own line').toContain(
      'The Slack draft was posted from another view.',
    );
    field().dispatchEvent(
      new KeyboardEvent('keydown', { key: 'a', bubbles: true, cancelable: true }),
    );
    flushSync();
    expect(drawn(), "the ending line went with the reader's first key").not.toContain(
      'posted from another view',
    );
  });

  it('clears an ending line when the reader moves to another seat', () => {
    const harness = open({ record: record({ pending_asks: [vaultAsk()] }) });

    harness.say({
      kind: 'update',
      update: {
        vault_ask_resolved: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-0000000000cc',
          ending: 'approved',
        },
      },
    });
    harness.page.record = record();
    flushSync();
    expect(drawn(), 'the ending line is shown on its own seat').toContain(
      'The vault call was approved from another view.',
    );

    harness.page.slot = ELSEWHERE;
    harness.page.record = record({ slot: ELSEWHERE });
    flushSync();
    harness.page.slot = SLOT;
    harness.page.record = record({ slot: SLOT });
    flushSync();

    expect(drawn(), 'the line went with the seat it was left on').not.toContain(
      'approved from another view',
    );
  });

  it('keeps an ending line while the seat is quiet', () => {
    const harness = open({ record: record({ pending_asks: [vaultAsk()] }) });

    harness.say({
      kind: 'update',
      update: {
        vault_ask_resolved: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-0000000000cc',
          ending: 'approved',
        },
      },
    });
    harness.page.record = record();
    flushSync();
    expect(drawn(), 'the ending line is shown').toContain(
      'The vault call was approved from another view.',
    );

    // No move of the reader's: a repaint of the record and an unrelated frame
    // are state changes, not the reader doing something.
    harness.page.record = record({ header: { turn_in_flight: true } });
    flushSync();
    harness.say({ kind: 'update', update: { chat_appended: { key: SLOT, msg: openTurn() } } });
    harness.page.record = record({ header: { turn_in_flight: true } });
    flushSync();

    expect(drawn(), 'the line stays until the reader moves').toContain(
      'The vault call was approved from another view.',
    );
  });

  it('says why an answer did not land when the draft left under the click', () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Post').click();
    flushSync();
    expect(document.querySelector('.dock'), 'the dock stands down for the click').toBeNull();

    // The core resolved it elsewhere, so the click's answer is refused: the
    // dock is already gone, and the refusal names its own operation, so the
    // reason is drawn where it stood.
    harness.say({
      kind: 'error',
      what: 'respond_slack_post',
      why: 'that Slack draft is no longer waiting: it has been answered, or its asking session went away',
    });
    flushSync();

    expect(drawn(), 'the refusal lands where the dock stood').toContain('no longer waiting');
  });

  it("says nothing when the reader's own answer is the one that took the draft", () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Post').click();
    flushSync();

    harness.say({
      kind: 'update',
      update: {
        slack_draft_resolved: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-000000000000',
          ending: { answered: { approved: true } },
        },
      },
    });
    harness.page.record = record();
    flushSync();

    expect(document.querySelector('.dock'), 'the dock is gone with the answer').toBeNull();
    expect(drawn(), 'and nothing is said about a draft this reader answered').not.toContain(
      'another view',
    );
  });

  it('does not read a later refusal as the draft it answered', async () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Post').click();
    flushSync();
    harness.say({
      kind: 'update',
      update: {
        slack_draft_resolved: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-000000000000',
          ending: { answered: { approved: true } },
        },
      },
    });
    harness.page.record = record();
    flushSync();

    // The reader's next send is refused, and that refusal belongs to the
    // send: reading it as the answered draft would leave the send sending
    // forever and put its reason in a row nothing asked for.
    type('hello');
    sendBox();
    await crossed();
    harness.say({ kind: 'error', what: 'dispatch', why: 'the connector is not configured' });
    flushSync();

    expect(echoAt(SLOT)?.state, 'the send is the row that failed').toBe('not_sent');
    expect(drawn(), 'and the draft row says nothing of it').not.toContain('another view');
  });

  it('keeps the ending for a seat the reader has left', () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });
    harness.page.slot = ELSEWHERE;
    harness.page.record = record({ slot: ELSEWHERE });
    flushSync();

    harness.say({
      kind: 'update',
      update: {
        slack_draft_resolved: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-000000000000',
          ending: 'abandoned',
        },
      },
    });
    flushSync();
    expect(drawn(), 'nothing is drawn on the seat showing now').not.toContain(
      'asking session went away',
    );

    harness.page.slot = SLOT;
    harness.page.record = record();
    flushSync();

    expect(drawn(), 'and the seat it happened to meets the line on return').toContain(
      'asking session went away',
    );
  });

  it('draws the next held draft as its own body, not the one before it', () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    expect(drawn(), 'the first draft').toContain('Deploy finished on staging.');

    // The second draft, which is the next prompt the seat is parked on - with a
    // body of its own, which is what tells a fresh dock from a carried-over one.
    harness.page.record = record({
      pending_asks: [
        slackDraftAsk({
          id: '0192e1c0-0000-7000-8000-000000000001',
          text: 'The rollback finished; production is on the previous build.',
        }),
      ],
    });
    flushSync();

    expect(drawn(), 'the next draft draws its own body').toContain(
      'The rollback finished; production is on the previous build.',
    );
    expect(drawn(), 'and the one before it is gone').not.toContain('Deploy finished on staging.');
  });

  it('refuses the held draft from its own no-verb', () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Do not post').click();
    flushSync();

    expect(commands(harness)).toEqual([
      {
        respond_slack_post: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          id: '0192e1c0-0000-7000-8000-000000000000',
          answer: 'decline',
        },
      },
    ]);
  });

  it('refuses the held draft on Escape, which is the same refusal', () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    press('Escape');

    expect(commands(harness)).toEqual([
      {
        respond_slack_post: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          id: '0192e1c0-0000-7000-8000-000000000000',
          answer: 'decline',
        },
      },
    ]);
  });

  // The server sets `thread_ts` to the target MESSAGE's ts on every non-post
  // operation - the field is a reply thread only for a post or an upload - so
  // these rows carry the shape a real server sends, not a null.
  const OPERATION_CARDS: [string, string | null, string, string, string, string | null][] = [
    ['post', null, 'Post to Slack', 'Post', 'Do not post', 'root message'],
    ['post', STAMP, 'Reply in Slack', 'Post', 'Do not post', 'thread: a thread'],
    ['edit', STAMP, 'Edit in Slack', 'Apply edit', 'Do not apply', 'message: a message'],
    ['delete', STAMP, 'Delete in Slack', 'Delete', 'Keep it', 'message: a message'],
    ['react', STAMP, 'React in Slack', 'React', 'Do not react', 'message: a message'],
    ['unreact', STAMP, 'Unreact in Slack', 'Unreact', 'Do not unreact', 'message: a message'],
    ['upload', null, 'Upload to Slack', 'Upload', 'Do not upload', 'root message'],
    ['upload', STAMP, 'Upload to Slack', 'Upload', 'Do not upload', 'thread: a thread'],
    // A value from a newer server draws neutral words, never a post's, and a
    // null stamp on one never claims a root this client cannot name.
    ['unknown', STAMP, 'Slack draft', 'Approve', 'Do not send', 'message: a message'],
    ['unknown', null, 'Slack draft', 'Approve', 'Do not send', null],
  ];

  it.each(OPERATION_CARDS)(
    'draws a %s draft with its own words',
    (operation, thread, head, approve, decline, stamp) => {
      open({
        record: record({
          pending_asks: [slackDraftAsk({ operation, thread_ts: thread })],
        }),
      });

      expect(drawn(), 'the card leads with what it would do').toContain(head);
      const labels = [...document.querySelectorAll('.dock .acts .btn')].map((button) =>
        button.textContent?.trim(),
      );
      expect(labels, "and its verbs are the operation's, not post's").toEqual([
        approve,
        'Send back with feedback',
        decline,
      ]);
      // Read the destination itself: an operation's own body can repeat the
      // timestamp, so the whole drawn text cannot tell the stamp's noun.
      const dest = document.querySelector('.dock .dest')?.textContent ?? '';
      expect(
        dest.replace(/\s+/g, ' ').trim(),
        'a message stamp and a thread stamp are different facts',
      ).toBe(`Acme · #granite-staging-alerts${stamp === null ? '' : ` ${stamp}`}`);
    },
  );

  it('names the preview and the row chip for the act the draft would do', () => {
    open({ record: record({ pending_asks: [slackDraftAsk({ operation: 'delete' })] }) });

    expect(
      document.querySelector('.dock .preview')?.getAttribute('aria-label'),
      'the region is named for the act, not for a post',
    ).toBe('the delete held for approval');
    expect(drawn(), 'and the live row says which act is waiting').toContain('delete waiting');
  });

  it('opens the send-back field with the keyboard in it', () => {
    open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Send back with feedback').click();
    flushSync();

    expect(document.activeElement, 'the reader pressed a door, not a form').toBe(feedbackBox());
  });

  it('keeps the send-back action unavailable until the field has words', () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Send back with feedback').click();
    flushSync();
    expect(sendBackAction().hasAttribute('disabled'), 'no words, no answer').toBe(true);

    writeFeedback('   \n ');
    expect(
      sendBackAction().hasAttribute('disabled'),
      'whitespace is not feedback the agent can revise from',
    ).toBe(true);
    press('Enter');
    expect(commands(harness), 'and Enter with nothing sends nothing').toEqual([]);

    writeFeedback('say staging, not prod');
    expect(sendBackAction().hasAttribute('disabled'), 'words make it available').toBe(false);
  });

  it('sends the note back verbatim on Enter, and posts nothing', () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Send back with feedback').click();
    flushSync();
    writeFeedback('say staging, not prod');
    press('Enter');

    expect(commands(harness)).toEqual([
      {
        respond_slack_post: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-000000000000',
          answer: { send_back: { note: 'say staging, not prod' } },
        },
      },
    ]);
    expect(document.querySelector('.dock'), 'the card stands down with the answer').toBeNull();
  });

  it('leaves Shift+Enter to the editor instead of sending', () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Send back with feedback').click();
    flushSync();
    writeFeedback('first line');
    const event = pressWith('Enter', { shiftKey: true });

    expect(commands(harness), 'a newline is not an answer').toEqual([]);
    expect(event.defaultPrevented, 'the editor keeps the key so the newline survives').toBe(false);
    expect(document.querySelector('.dock .sendback'), 'and the field stays open').not.toBeNull();
  });

  it('closes the send-back field on Escape without sending', () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });
    const opener = action('Send back with feedback');

    opener.click();
    flushSync();
    writeFeedback('half a thought');
    press('Escape');

    expect(commands(harness), 'closing is not answering').toEqual([]);
    expect(document.querySelector('.dock .sendback'), 'the field closes').toBeNull();
    expect(document.activeElement, 'the keyboard goes back to the door it came through').toBe(
      opener,
    );

    // **Closing hides the field, it does not discard what was written.** The
    // words are the reader's and a reopen returns them; a cleanup that reset
    // the state here would lose them with nothing on screen to say so.
    opener.click();
    flushSync();
    expect(feedbackBox().value, 'the words survive the close').toBe('half a thought');
    expect(sendBackAction().disabled, 'and the action is still available').toBe(false);
  });

  it('closes the send-back field on Escape from its own verb rather than declining the draft', () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Send back with feedback').click();
    flushSync();
    writeFeedback('half a thought');
    // One Tab from the field lands on the row's verb. Escape there must not
    // take the reader's words and the whole draft with it.
    sendBackAction().focus();
    flushSync();
    press('Escape');

    expect(commands(harness), 'Escape on a verb closes the field, not the draft').toEqual([]);
    expect(document.querySelector('.dock .sendback'), 'the field closes').toBeNull();
    expect(document.querySelector('.dock'), 'the card stays').not.toBeNull();

    action('Send back with feedback').click();
    flushSync();
    expect(feedbackBox().value, 'and the words are still there').toBe('half a thought');
  });

  it('draws the send-back as it leaves, then names a refusal in its place', () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Send back with feedback').click();
    flushSync();
    writeFeedback('say staging, not prod');
    press('Enter');

    expect(drawn(), 'the press registered, and "sent" reads for every operation').toContain(
      'Sending your feedback to the agent. Nothing was sent.',
    );

    harness.say({
      kind: 'error',
      what: 'respond_slack_post',
      why: 'that Slack draft is no longer waiting',
    });
    flushSync();

    expect(drawn(), 'the failure is named where the card stood').toContain('no longer waiting');
    expect(drawn(), 'and the sending line goes with it').not.toContain('Sending your feedback');
  });

  it('brings the card back when the core keeps the draft after a refused answer', () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Post').click();
    flushSync();
    expect(document.querySelector('.dock'), 'the card stands down with the press').toBeNull();

    // The core kept the draft, so this refusal is not an ending: the reader
    // must get the card back to fix the answer rather than be left with a
    // line where it stood.
    harness.say({
      kind: 'error',
      what: 'empty_slack_feedback',
      why: 'the feedback was empty, so the draft is still waiting',
    });
    flushSync();

    expect(document.querySelector('.dock'), 'the card comes back').not.toBeNull();
    expect(drawn(), 'with the reason in it').toContain('the feedback was empty');
  });

  it('keeps the sending line while a record refresh re-hands the same draft', () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Send back with feedback').click();
    flushSync();
    writeFeedback('say staging, not prod');
    press('Enter');
    expect(drawn(), 'the press registered').toContain(
      'Sending your feedback to the agent. Nothing was sent.',
    );

    // The seat's read replaces the record while the answer is on its way. The
    // draft it carries is the same one, so the press is still the last thing
    // the reader did and its line stays until the answer really resolves.
    harness.page.record = record({ pending_asks: [slackDraftAsk()] });
    flushSync();

    expect(drawn(), 'a refresh does not erase the press').toContain(
      'Sending your feedback to the agent. Nothing was sent.',
    );
  });

  it("clears a send-back's sending line when the reader's own answer resolves", () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Send back with feedback').click();
    flushSync();
    writeFeedback('say staging, not prod');
    press('Enter');
    expect(drawn(), 'the press registered').toContain('Sending your feedback');

    harness.say({
      kind: 'update',
      update: {
        slack_draft_resolved: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-000000000000',
          ending: 'sent_back',
        },
      },
    });
    harness.page.record = record();
    flushSync();

    expect(drawn(), 'the line goes with the draft it was drawn for').not.toContain(
      'Sending your feedback',
    );
    expect(drawn(), "and the reader's own answer is not reported as another view's").not.toContain(
      'another view',
    );
  });

  it('draws the revised draft after a send-back as its own card', () => {
    const harness = open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Send back with feedback').click();
    flushSync();
    writeFeedback('say staging, not prod');
    press('Enter');

    // The agent revises and calls again; the core parks a new hold under its
    // own id, and nothing about the first answer approves it.
    harness.page.record = record({
      pending_asks: [
        slackDraftAsk({
          id: '0192e1c0-0000-7000-8000-000000000001',
          text: 'staging is down',
        }),
      ],
    });
    flushSync();

    expect(document.querySelector('.dock'), 'the revision parks its own card').not.toBeNull();
    expect(drawn(), 'and draws the revised words').toContain('staging is down');
    expect(drawn(), 'not the ones that were sent back').not.toContain(
      'Deploy finished on staging.',
    );
    expect(drawn(), 'and the previous press no longer reads as on its way').not.toContain(
      'Sending your feedback',
    );
  });

  it('draws the hand-off as the session asked it, with the verbs that reach its answer', () => {
    open({ record: record({ pending_asks: [browserHandOffAsk()] }) });

    expect(drawn()).toContain('needs you');
    expect(drawn()).toContain('browser hand-off · tab 2');
    expect(drawn(), "the reason is the session's own words, in full").toContain(
      'The sign-in page is showing a CAPTCHA.',
    );
    expect(drawn(), "Open is the client's own door").toContain('Open browser');
    expect(drawn(), 'and both answers are reachable').toContain('Done');
    expect(drawn()).toContain('Not now');
  });

  it('says why an answer did not land when the hand-off left under the click', async () => {
    const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) });

    action('Open browser').click();
    await raised();
    barAction('Done').click();
    await vi.waitFor(() => {
      flushSync();
      expect(document.querySelector('.dock'), 'the dock stands down for the click').toBeNull();
    });

    // The core resolved it elsewhere, so the click's answer is refused: the
    // reason rides the hand-off's own operation name and is drawn where the
    // dock stood.
    harness.say({
      kind: 'error',
      what: 'respond_browser_hand_off',
      why: 'that browser hand-off is no longer waiting: it has been answered, or its asking session went away',
    });
    flushSync();

    expect(drawn(), 'the reason is drawn where the dock stood').toContain('no longer waiting');
  });

  /** **The dock card's own door before the takeover is up.** The page writes
   *  this word by hand and nothing else ties it to the core's enum, so a
   *  rename here would compile, keep every suite green, and leave every
   *  answer given before Open undecodable - the exact failure the wire test
   *  exists for, and the one door no client test used to cover. */
  it('answers the dock card with its own door before Open', () => {
    const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) });

    action('Done').click();
    flushSync();

    expect(commands(harness)).toEqual([
      {
        respond_browser_hand_off: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          id: '0192e1c0-0000-7000-8000-0000000000aa',
          answer: { ending: { type: 'done' }, source: 'dock' },
        },
      },
    ]);
  });

  it('answers the hand-off as the verb says: Done settles it', async () => {
    const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) });

    action('Open browser').click();
    await raised();
    barAction('Done').click();
    await vi.waitFor(() =>
      expect(hideBrowser, 'the window comes down with the answer').toHaveBeenCalledTimes(1),
    );

    expect(commands(harness)).toEqual([
      {
        respond_browser_hand_off: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          id: '0192e1c0-0000-7000-8000-0000000000aa',
          answer: { ending: { type: 'done' }, source: 'takeover' },
        },
      },
    ]);
    // **Answering also lowers the window** (the maintainer live, 2026-10-07: "I said
    // done, but the browser tab is still open"): Open raised it, and the
    // answer is what takes it down. This line was the live bug's fix and
    // nothing pinned it.
    expect(hideBrowser, 'the window comes down with the answer').toHaveBeenCalledTimes(1);
    // **The attach this page holds is the one that comes down**: Done lowers
    // the tab Open raised, never another surface's.
    expect(hideBrowser, 'and it is that raise that comes down').toHaveBeenCalledWith(null, SLOT);
  });

  /** **A hand-off that named no profile still lowers the browser its Open
   *  raised.** The raise resolves it to the asking seat's own profile; Done
   *  passes that seat, so the shell resolves the lower the same way. Without
   *  the seat the page asked for the shared browser, the seat's surface
   *  stayed up, and Done left the takeover covering the chat. */
  it('lowers the seat-own browser of a hand-off with no readable tab', async () => {
    vi.mocked(showBrowser).mockResolvedValueOnce({ profile: 'forge-orchestrator', tab: 1 });
    open({ record: record({ pending_asks: [browserHandOffAsk({ tab: null, target: null })] }) });

    action('Open browser').click();
    await vi.waitFor(() =>
      expect(showBrowser, 'the raise names no tab and carries the seat').toHaveBeenCalledWith(
        null,
        SLOT,
        null,
        null,
      ),
    );
    await raised();
    barAction('Done').click();
    await vi.waitFor(() =>
      expect(
        hideBrowser,
        'Done carries the seat for the raise it is lowering',
      ).toHaveBeenCalledWith(null, SLOT),
    );
  });

  /**
   * **A surface raised for another seat is not this seat's, and does not stay
   * over it.** The page covers the chat, so the hand-off's card - and its
   * reason - was behind it: the person saw a browser they did not open over
   * the seat they moved to, and no ask. Leaving the seat that raised a page
   * lowers it, which puts the chat and this seat's card back.
   */
  it("lowers a takeover raised for another seat, so this seat's ask is on screen", async () => {
    await surfaceOn(ELSEWHERE, 2);
    open({ record: record({ pending_asks: [browserHandOffAsk()] }) });

    await vi.waitFor(() =>
      expect(surface.phase, "the other seat's page comes down").toBe('closed'),
    );
    flushSync();

    expect(hideBrowser, "and the lower is the shell's").toHaveBeenCalled();
    expect(document.querySelector('.takeover-region'), 'no bar stands over this seat').toBeNull();
    expect(drawn(), 'the ask is drawn where the person is looking').toContain(
      'The sign-in page is showing a CAPTCHA.',
    );
  });

  /** **A switch is not a mount.** The page hands this composer one seat's
   *  record after another and keeps it mounted, so the lower must follow the
   *  `slot` prop: the incident's path was a seat change, not a page load. */
  it("lowers this seat's page when the reader moves to another seat", async () => {
    await surfaceOn(SLOT, 2);
    const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) });
    expect(surface.phase, 'precondition: this seat opened its page').toBe('live');

    harness.page.slot = ELSEWHERE;
    harness.page.record = record({ slot: ELSEWHERE, pending_asks: [browserHandOffAsk()] });
    flushSync();

    await vi.waitFor(() =>
      expect(surface.phase, 'the page the seat left behind comes down').toBe('closed'),
    );
    flushSync();
    expect(
      document.querySelector('.takeover-region'),
      'and no bar stands over the seat moved to',
    ).toBeNull();
    expect(drawn(), 'the seat moved to draws its own ask').toContain(
      'The sign-in page is showing a CAPTCHA.',
    );
  });

  /** **A lower that cannot land leaves the other seat's page over this one**,
   *  failed and still owned by the seat that raised it. The bar must not
   *  answer this seat's ask from it: the seat check is what holds when the
   *  page cannot be taken down. */
  it("answers nothing from another seat's failed page", async () => {
    await surfaceOn(ELSEWHERE, 2);
    vi.mocked(hideBrowser).mockResolvedValue('the shell is not answering');
    open({ record: record({ pending_asks: [browserHandOffAsk()] }) });

    await vi.waitFor(() => expect(surface.phase, 'the lower was refused').toBe('failed'));
    flushSync();

    expect(surface.seat, "the page is still the other seat's").toEqual(ELSEWHERE);
    expect(barButtons(), "so this seat's ask is not answered from it").not.toContain('Done');
    expect(barText(), 'and its words do not ride it').not.toContain(
      'The sign-in page is showing a CAPTCHA.',
    );
  });

  /** **The press is not the page.** While the attach is in flight the ask
   *  already rides the bar, but nothing may answer it until the page the ask
   *  named is actually up. */
  it('offers the ask while the page opens, and no answers until it is up', async () => {
    let release: ((answer: { profile: string; tab: number }) => void) | null = null;
    vi.mocked(showBrowser).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          release = resolve;
        }),
    );
    open({ record: record({ pending_asks: [browserHandOffAsk()] }) });

    action('Open browser').click();
    flushSync();

    expect(surface.phase, 'the page is on its way').toBe('opening');
    expect(barText(), 'the ask rides the bar from the press').toContain(
      'The sign-in page is showing a CAPTCHA.',
    );
    expect(barButtons(), 'but its answers wait for the page').not.toContain('Done');

    (release as ((answer: { profile: string; tab: number }) => void) | null)?.({
      profile: 'example',
      tab: 2,
    });
    await raised();
    expect(barButtons(), 'and arrive with it').toContain('Done');
  });

  /**
   * **The tab is half of the ask.** A surface showing another tab is a page
   * the session did not prepare, so its Done and note line are not this
   * ask's answers - but the ask itself must still be named, with the tab it
   * wants, because the card carrying it is behind the page.
   */
  it('names the ask on a surface showing another tab, and offers no answer', async () => {
    await surfaceOn(SLOT, 3);
    open({ record: record({ pending_asks: [browserHandOffAsk()] }) });

    expect(barButtons(), 'the wrong tab does not answer').not.toContain('Done');
    expect(barButtons(), 'and the note line is not offered for it').not.toContain('send feedback');
    expect(barText(), 'and the ask is still named, with the tab it wants').toContain(
      'browser hand-off · tab 2',
    );
    expect(barText(), "with the session's own words").toContain(
      'The sign-in page is showing a CAPTCHA.',
    );
  });

  /**
   * **The bar carries the ask.** With the page covering the chat, the reason
   * exists only on the card behind it; the bar must say what is asked wherever
   * its answers are on screen.
   */
  it("carries the ask's words on the surface it stands for", async () => {
    await surfaceOn(SLOT, 2);
    open({ record: record({ pending_asks: [browserHandOffAsk()] }) });

    expect(barText(), "the session's own words, on the bar that answers").toContain(
      'The sign-in page is showing a CAPTCHA.',
    );
    expect(barButtons(), 'with the answers beside them').toContain('Done');
  });

  /**
   * **A window the ask's page opened keeps the answers.** The surface follows
   * a popup in front of its opener, and the ask stays parked on that opener -
   * so Done, Not now and the note line must stay available without the person
   * closing the window first. The bar still names the ask's tab, and its
   * label moves to the followed window.
   */
  it("keeps the answers on a window the ask's page opened", async () => {
    await surfaceOn(SLOT, 2);
    open({ record: record({ pending_asks: [browserHandOffAsk()] }) });
    surface.tabs = {
      profile: 'example',
      id: 1,
      up: true,
      connected: true,
      closing_at_ms: null,
      rows: [
        {
          number: 2,
          title: 'Vault sign-in',
          url: 'https://vault/',
          owner: SLOT,
          person: false,
          opener: null,
          state: 'idle',
          dialog: null,
        },
        {
          number: 5,
          title: 'Vault popup',
          url: 'https://vault/popup',
          owner: SLOT,
          person: true,
          opener: 2,
          state: 'idle',
          dialog: null,
        },
      ],
    };
    flushSync();

    const shown = (): string =>
      document.querySelector('.takeover-region .hf-sub')?.textContent?.trim() ?? '';
    expect(shown(), "the ask's own tab follows the title's `tab 2` alone").toBe('· Vault sign-in');
    expect(barButtons(), 'the ask tab itself answers').toContain('Done');

    // The person opens a popup under the ask's page: the surface follows it.
    surface.tab = 5;
    flushSync();
    expect(shown(), 'the label moves to the followed window').toBe('window 5 · Vault popup');
    expect(barText(), 'and the title still names the ask tab').toContain(
      'browser hand-off · tab 2',
    );
    expect(barButtons(), 'the followed window answers for the ask').toContain('Done');
    expect(barButtons(), 'and the deferral is offered').toContain('Not now');

    const field = barNote();
    field.value = 'the popup opened after I signed in';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    expect(
      [...document.querySelectorAll('.takeover-region .hf-acts-row button')].some(
        (button) => button.textContent?.trim() === 'send feedback',
      ),
      'the note can be sent from the followed window',
    ).toBe(true);
    expect(barButtons(), 'and the bar offers the feedback door').toContain('send feedback');

    // A page unrelated to the ask's tab answers nothing.
    surface.tab = 9;
    flushSync();
    expect(barButtons(), 'an unrelated page refuses the answers').not.toContain('Done');
    expect(barButtons(), 'and offers no send either').not.toContain('send feedback');
    expect(document.querySelector('.takeover-region .hf-acts-row'), 'nor the line send').toBeNull();
  });

  /** **A page that failed is still the ask's page.** The host dying under a
   *  parked hand-off is the one case the person most needs to report - "the
   *  browser exited" is a message to the session, not a decline - so the ask
   *  and the note line stay on the bar. */
  it('keeps the ask and its answers when the page fails under it', async () => {
    open({ record: record({ pending_asks: [browserHandOffAsk()] }) });
    vi.mocked(showBrowser).mockResolvedValueOnce('the browser host exited (signal 11)');

    action('Open browser').click();
    await vi.waitFor(() => expect(surface.phase, 'the page failed').toBe('failed'));
    flushSync();

    expect(barText(), 'the ask stays on the bar').toContain(
      'The sign-in page is showing a CAPTCHA.',
    );
    expect(barButtons(), 'and the person can still answer it').toContain('Done');
    const field = barNote();
    field.value = 'the browser host exited';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    expect(barButtons(), 'and can say the host died').toContain('send feedback');
  });

  /**
   * **A take begun at the bar belongs to the bar.** Its mic is the only door
   * a take has while the page owns the keyboard, and the words it brings are
   * the note line's - not the chat draft's, which is hidden behind the
   * page.
   */
  it("lands a take's words in the note line the bar stands for", async () => {
    await surfaceOn(SLOT, 2);
    const harness = open({
      dictation: true,
      record: record({ pending_asks: [browserHandOffAsk()] }),
    });
    flushSync();

    await beginBarTake(harness);
    harness.page.record = record({
      pending_asks: [browserHandOffAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'the words', truncated: false },
        machine: null,
      },
    });
    flushSync();

    const field = document.querySelector<HTMLTextAreaElement>('.takeover-region textarea');
    expect(field, 'the bar keeps its note line').not.toBeNull();
    expect(field?.value, "and the take's words land in it").toBe('the words');
  });

  it('draws the document hand-off with its reason, title and verbs', () => {
    open({
      record: record({
        pending_asks: [
          documentHandOffAsk({ reason: 'Read the plan and leave comments on the rollout.' }),
        ],
      }),
    });

    expect(drawn()).toContain('needs you');
    expect(drawn(), 'the title names the document by its last segment').toContain(
      'document hand-off · plan.md',
    );
    expect(drawn(), "the reason is the session's own words, in full").toContain(
      'Read the plan and leave comments on the rollout.',
    );
    expect(drawn(), 'the description says what Open and Approve do').toContain(
      'Approve answers without opening',
    );
    expect(drawn(), 'Open names the document').toContain('Open document');
    expect(drawn(), 'the approve is reachable').toContain('Approve');
    expect(drawn()).toContain('Not now');
  });

  it('answers the document hand-off with its decline, which is the release', () => {
    const harness = open({ record: record({ pending_asks: [documentHandOffAsk()] }) });

    action('Not now').click();
    flushSync();

    expect(commands(harness)).toEqual([
      {
        answer_document_hand_off: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          id: '0192e1c0-0000-7000-8000-0000000000dd',
          answer: 'not_now',
        },
      },
    ]);
  });

  it('keeps the document card standing with its sentence when the core refuses the answer', () => {
    const harness = open({ record: record({ pending_asks: [documentHandOffAsk()] }) });

    action('Approve').click();
    flushSync();
    harness.say({
      kind: 'error',
      what: 'respond_document_hand_off',
      why: 'that document hand-off is no longer waiting: it has been answered, or its asking session went away',
    });
    flushSync();

    expect(document.querySelector('.dock'), 'the card is still drawn').not.toBeNull();
    expect(drawn(), 'the reason is shown on the card').toContain('no longer waiting');
    expect(
      document.querySelector('.dock .refusal')?.getAttribute('role'),
      'the refusal is announced',
    ).toBe('alert');
    action('Approve').click();
    flushSync();
    expect(
      commands(harness).filter((command) => 'answer_document_hand_off' in command),
      'the card answers again after the refusal',
    ).toHaveLength(2);
  });

  it('says why a refused document answer did not land when the ask already left', () => {
    const harness = open({ record: record({ pending_asks: [documentHandOffAsk()] }) });

    action('Approve').click();
    flushSync();
    harness.page.record = record({ pending_asks: [] });
    flushSync();
    expect(document.querySelector('.dock'), 'the dock stands down').toBeNull();

    harness.say({
      kind: 'error',
      what: 'respond_document_hand_off',
      why: 'that document hand-off is no longer waiting: it has been answered, or its asking session went away',
    });
    flushSync();

    expect(drawn(), 'the reason is drawn where the dock stood').toContain('no longer waiting');
  });

  /** **Open answers nothing.** The parked call releases on the viewer's own
   *  done, so opening is the client's route and the session hears only what
   *  the reading produced. */
  it('opens the document without answering the parked call', () => {
    const harness = open({ record: record({ pending_asks: [documentHandOffAsk()] }) });

    action('Open document').click();
    flushSync();

    expect(commands(harness), 'opening is not the answer').toEqual([]);
    expect(location.pathname, 'the route is the document, under its seat').toContain('/doc/');
  });

  /** **An answer from another view lowers the window here.** The local Done
   *  takes its own window down; a Done from another view never touches this
   *  shell, and without this the browser stays headed for the next agent call
   *  to attach to while the answer says the person finished. */
  it('lowers the window when another view answers the hand-off', () => {
    const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) });
    expect(hideBrowser, 'nothing is lowered while the hand-off waits').not.toHaveBeenCalled();

    harness.say({
      kind: 'update',
      update: {
        browser_hand_off_resolved: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          id: '0192e1c0-0000-7000-8000-0000000000aa',
          answer: { ending: { type: 'done' }, source: 'takeover', client: 1 },
        },
      },
    });

    expect(hideBrowser, 'the attach this page holds comes down').toHaveBeenCalledWith(null, SLOT);
  });

  it('declines the hand-off with Not now, which is the same release', async () => {
    const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) });

    // Not now is the takeover bar's; Open puts the surface up.
    action('Open browser').click();
    await raised();
    barAction('Not now').click();
    flushSync();

    expect(commands(harness)).toEqual([
      {
        respond_browser_hand_off: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          id: '0192e1c0-0000-7000-8000-0000000000aa',
          answer: { ending: { type: 'not_now' }, source: 'takeover' },
        },
      },
    ]);
    // The answer lowers the page it was given on, which is also the door a
    // shell that refuses every lower would fail to close.
    await vi.waitFor(() => expect(surface.phase, 'the answer lowers the page').toBe('closed'));
  });

  it('offers a retry when the surface failed, without leaving the hand-off', async () => {
    open({ record: record({ pending_asks: [browserHandOffAsk()] }) });
    vi.mocked(showBrowser).mockResolvedValueOnce('the browser did not start in time - try again');

    action('Open browser').click();
    await Promise.resolve();
    await Promise.resolve();
    flushSync();
    expect(surface.phase, 'the surface failed').toBe('failed');
    expect(surface.reason).toContain('did not start in time');
    expect(drawn(), 'and the bar offers the door back').toContain('try again');

    vi.mocked(showBrowser).mockResolvedValueOnce({ profile: 'example', tab: 2 });
    barAction('try again').click();
    await Promise.resolve();
    await Promise.resolve();
    flushSync();

    expect(showBrowser).toHaveBeenCalledTimes(2);
    expect(
      showBrowser,
      'the retry asks for the page the hand-off named, not a tab number',
    ).toHaveBeenLastCalledWith(null, SLOT, null, 'page-2');
    expect(surface.phase, 'the second ask landed').toBe('live');
  });

  /** **A person reporting a problem is not a person declining.** The feedback
   *  line sends their words as a prompt and then ends the park, and the ending
   *  it sends must say they spoke - `not_now` here told the session "the person
   *  declined, decide what to do instead" while they were still working the
   *  page (live, 2026-10-26: two parks ended that way with the person's own
   *  words describing the page). Done and Not now send the note too, with
   *  their own ending. */
  it('sends the bar feedback to the agent and ends the park as spoken, not declined', async () => {
    const cases: Array<{
      name: string;
      verb: string;
      note: string;
      ending: { type: string };
      source: string;
    }> = [
      {
        name: 'sends the bar feedback to the agent and ends the park as spoken, not declined',
        verb: 'send',
        note: 'the submit button did nothing',
        ending: { type: 'feedback' },
        source: 'feedback',
      },
      {
        name: 'sends the note with Done and keeps the ending as approval',
        verb: 'Done',
        note: 'the page looks right now',
        ending: { type: 'done' },
        source: 'takeover',
      },
      {
        name: 'sends the note with Not now and keeps the ending as a deferral',
        verb: 'Not now',
        note: 'come back to this after the deploy',
        ending: { type: 'not_now' },
        source: 'takeover',
      },
    ];
    for (const { name, verb, note, ending, source } of cases) {
      const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) });

      action('Open browser').click();
      await raised();
      flushSync();

      const field = barNote();
      field.value = note;
      field.dispatchEvent(new Event('input', { bubbles: true }));
      flushSync();

      barAction(verb).click();
      // The ending answers only once the connection says the prompt crossed.
      await vi.waitFor(() => expect(commands(harness)).toHaveLength(2));
      flushSync();

      const [prompt, answer] = commands(harness);
      expect(
        (prompt?.['prompt_under'] as Record<string, unknown>)['text'],
        `${name}: the prompt carries the note`,
      ).toBe(note);
      expect(answer, `${name}: the ending is the verb's own`).toEqual({
        respond_browser_hand_off: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          id: '0192e1c0-0000-7000-8000-0000000000aa',
          answer: { ending, source },
        },
      });
      resetCase();
    }
  });

  /// **A second press while the first is crossing is not another send**: the
  /// door and `answering` stay live across the await, and the draft clears
  /// only after it, so two quick presses would send the same words twice.
  it('sends the note once when the answer is pressed twice while it crosses', async () => {
    const shared = wire();
    const original = shared.connection.dispatch;
    const heldGate = { release: (): void => undefined };
    const gate = new Promise<void>((resolve) => {
      heldGate.release = () => resolve();
    });
    let heldPrompt = false;
    shared.connection.dispatch = (command, slot) => {
      const isPrompt = typeof command === 'object' && command !== null && 'prompt_under' in command;
      if (!heldPrompt && isPrompt) {
        heldPrompt = true;
        return gate.then(() => original(command, slot));
      }
      return original(command, slot);
    };
    const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) }, shared);

    action('Open browser').click();
    await raised();
    flushSync();
    const field = barNote();
    field.value = 'the submit button did nothing';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    barAction('send').click();
    flushSync();
    barAction('send').click();
    flushSync();
    heldGate.release();
    await vi.waitFor(() => expect(commands(harness)).toHaveLength(2));

    expect(
      commands(harness).map((command) => Object.keys(command)[0]),
      'one prompt and one ending, not two of each',
    ).toEqual(['prompt_under', 'respond_browser_hand_off']);
  });

  /// **Closing the takeover while the prompt crosses does not leave its
  /// answer stuck.** The ending never went out, so reopening the same ask
  /// from the dock card must not see `sending...` and refuse every press.
  it('clears the sending state when the takeover closes while the prompt crosses', async () => {
    const shared = wire();
    const original = shared.connection.dispatch;
    let releasePrompt = (): void => {};
    let promptCrossed: () => void = () => {};
    const promptDone = new Promise<void>((resolve) => {
      promptCrossed = resolve;
    });
    let heldPrompt = false;
    shared.connection.dispatch = (command, slot) => {
      const isPrompt = typeof command === 'object' && command !== null && 'prompt_under' in command;
      if (!heldPrompt && isPrompt) {
        heldPrompt = true;
        return new Promise<void>((resolve) => {
          releasePrompt = () => {
            void original(command, slot).then(() => {
              resolve();
              promptCrossed();
            });
          };
        });
      }
      return original(command, slot);
    };
    const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) }, shared);
    action('Open browser').click();
    await raised();
    flushSync();
    const field = document.querySelector<HTMLTextAreaElement>('.takeover-region textarea');
    if (!(field instanceof HTMLTextAreaElement)) throw new Error('the bar drew no note line');
    field.value = 'the submit button did nothing';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    barAction('Done').click();
    flushSync();
    expect(
      document.querySelector('.takeover-region .hf-line')?.textContent,
      'precondition: the answer crosses',
    ).toContain('sending...');

    barAction('back to chat').click();
    await vi.waitFor(() =>
      expect(surface.phase, 'the takeover closed while the prompt crossed').toBe('closed'),
    );
    releasePrompt();
    await promptDone;
    await vi.waitFor(() =>
      expect(
        commands(harness).map((command) => Object.keys(command)[0]),
        'the prompt crossed and the ending was not sent',
      ).toEqual(['prompt_under']),
    );

    action('Open browser').click();
    await raised();
    flushSync();
    expect(
      document.querySelector('.takeover-region .hf-line')?.textContent ?? '',
      'the reopened deck does not think the old answer is still crossing',
    ).not.toContain('sending...');
    const done = barAction('Done');
    expect(done.disabled, 'and its doors are live again').toBe(false);
    done.click();
    await vi.waitFor(() =>
      expect(
        commands(harness).map((command) => Object.keys(command)[0]),
        'the reopened deck answers the ask',
      ).toEqual(['prompt_under', 'respond_browser_hand_off']),
    );
  });

  /// **A success that leaves the ask parked does not strand its deck.** The
  /// ending crossed after the takeover closed, so no answer mark was set and
  /// the ask stayed parked; reopening it must not see `sending...` and refuse
  /// every press.
  it('clears the sending state when a successful ending crosses a closed takeover', async () => {
    const shared = wire();
    const original = shared.connection.dispatch;
    let releaseEnding = (): void => {};
    let endingCrossed: () => void = () => {};
    const endingDone = new Promise<void>((resolve) => {
      endingCrossed = resolve;
    });
    let heldEnding = false;
    shared.connection.dispatch = (command, slot) => {
      const kind = typeof command === 'object' && command !== null ? Object.keys(command)[0] : null;
      if (!heldEnding && kind === 'respond_browser_hand_off') {
        heldEnding = true;
        return new Promise<void>((resolve) => {
          releaseEnding = () => {
            void original(command, slot).then(() => {
              resolve();
              endingCrossed();
            });
          };
        });
      }
      return original(command, slot);
    };
    const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) }, shared);
    action('Open browser').click();
    await raised();
    flushSync();
    barAction('Done').click();
    flushSync();
    expect(
      document.querySelector('.takeover-region .hf-line')?.textContent,
      'precondition: the answer crosses',
    ).toContain('sending...');

    barAction('back to chat').click();
    await vi.waitFor(() =>
      expect(surface.phase, 'the takeover closed while the ending crossed').toBe('closed'),
    );
    releaseEnding();
    await endingDone;
    await vi.waitFor(() =>
      expect(
        commands(harness).map((command) => Object.keys(command)[0]),
        'the ending crossed',
      ).toEqual(['respond_browser_hand_off']),
    );

    action('Open browser').click();
    await raised();
    flushSync();
    expect(
      document.querySelector('.takeover-region .hf-line')?.textContent ?? '',
      'the reopened deck does not think the old answer is still crossing',
    ).not.toContain('sending...');
    const done = barAction('Done');
    expect(done.disabled, 'and its doors are live again').toBe(false);
    done.click();
    await vi.waitFor(() =>
      expect(
        commands(harness).map((command) => Object.keys(command)[0]),
        'the reopened deck answers the ask',
      ).toEqual(['respond_browser_hand_off', 'respond_browser_hand_off']),
    );
  });

  /// **The press is drawn as working while the ending crosses.** The deck
  /// says `sending...` and holds its actions disabled in place, moving focus
  /// off the doomed door to its note field rather than letting it fall to the
  /// page body.
  it('draws sending and disables the deck actions while Done crosses', async () => {
    const shared = wire();
    const original = shared.connection.dispatch;
    let releasePrompt = (): void => undefined;
    let heldPrompt = false;
    shared.connection.dispatch = (command, slot) => {
      const isPrompt = typeof command === 'object' && command !== null && 'prompt_under' in command;
      if (!heldPrompt && isPrompt) {
        heldPrompt = true;
        return new Promise((resolve) => {
          releasePrompt = () => {
            void original(command, slot).then(resolve);
          };
        });
      }
      return original(command, slot);
    };
    const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) }, shared);
    action('Open browser').click();
    await raised();
    flushSync();
    const field = document.querySelector<HTMLTextAreaElement>('.takeover-region textarea');
    if (!(field instanceof HTMLTextAreaElement)) throw new Error('the bar drew no note line');
    field.value = 'the submit button did nothing';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    const done = barAction('Done');
    done.focus();
    done.click();
    flushSync();

    const line = document.querySelector('.takeover-region .hf-line');
    expect(line?.textContent, 'the press says it is working').toContain('sending...');
    expect(line?.classList.contains('muted'), 'in the working tone').toBe(true);
    expect(barAction('Done'), 'the pressed door stays mounted').toBe(done);
    expect(document.activeElement, 'focus moves off the disabled door to the note field').toBe(
      field,
    );
    expect(barAction('Done').disabled, 'Done is disabled in place').toBe(true);
    expect(barAction('Not now').disabled, 'and Not now with it').toBe(true);
    expect(barAction('send feedback').disabled, 'and the feedback door').toBe(true);

    releasePrompt();
    await vi.waitFor(() => expect(commands(harness)).toHaveLength(2));
    await vi.waitFor(() =>
      expect(surface.phase, 'the answer resolves and lowers the page').toBe('closed'),
    );
  });

  /// **A refused answer releases the deck's actions.** The sending state is
  /// cleared on failure, so the doors are live again for a retry.
  it('releases the deck actions when the answer is refused', async () => {
    const shared = wire();
    open({ record: record({ pending_asks: [browserHandOffAsk()] }) }, shared);
    action('Open browser').click();
    await raised();
    flushSync();
    shared.down = true;
    barAction('Done').click();
    await vi.waitFor(() =>
      expect(barText(), 'the refusal is drawn').toContain('Not sent - the connection is down.'),
    );
    flushSync();

    const line = document.querySelector('.takeover-region .hf-line');
    expect(line?.classList.contains('bad'), 'the refusal carries its tone').toBe(true);
    expect(barAction('Done').disabled, 'Done is live again').toBe(false);
    expect(barAction('Not now').disabled, 'and Not now with it').toBe(false);
  });

  /// **A note of spaces is no note**: the feedback ending is not offered and
  /// Enter sends nothing, so the session is never told to read an empty line.
  it('answers nothing when the note is only spaces', async () => {
    const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) });

    action('Open browser').click();
    await raised();
    flushSync();
    const field = barNote();
    field.value = '   ';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    field.focus();
    field.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    flushSync();
    expect(commands(harness), 'a whitespace-only note answers nothing').toEqual([]);
  });

  /// **A prompt that crossed is not an answer**: the ending's own dispatch
  /// failing leaves the park up and answerable, not closed on a lie.
  it('keeps the hand-off answerable when the ending never left', async () => {
    const shared = wire();
    const original = shared.connection.dispatch;
    shared.connection.dispatch = (command, slot) => {
      if (
        typeof command === 'object' &&
        command !== null &&
        'respond_browser_hand_off' in command
      ) {
        throw new Error('the socket is closed');
      }
      return original(command, slot);
    };
    const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) }, shared);

    action('Open browser').click();
    await raised();
    flushSync();
    const field = barNote();
    field.value = 'the submit button did nothing';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    barAction('send').click();
    // The bar's own line is what the failure leaves, so once it is drawn the
    // catch has run and the assertions below are safe to make.
    await vi.waitFor(() => expect(drawn()).toContain('Not sent - the connection is down.'));
    flushSync();

    expect(
      commands(harness).map((command) => Object.keys(command)[0]),
      'the words left, the answer did not',
    ).toEqual(['prompt_under']);
    expect(surface.phase, 'the takeover stays up for the retry').toBe('live');
    expect(barButtons(), 'and the answers are still there').toContain('Done');
  });

  /** **Words that never left are not a message to read.** A send the socket
   *  refused used to answer `feedback` anyway, telling the session to read a
   *  prompt nobody sent and ending the park on nothing; the dock stays live,
   *  so the reader can press send again when the socket is back. */
  it('keeps the hand-off parked when the feedback never left', async () => {
    const shared = wire();
    const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) }, shared);

    action('Open browser').click();
    await raised();
    flushSync();
    const field = barNote();
    field.value = 'the submit button did nothing';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    shared.down = true;
    barAction('send').click();
    flushSync();
    expect(commands(harness), 'the refused send answers nothing').toEqual([]);

    shared.down = false;
    barAction('send').click();
    await vi.waitFor(() =>
      expect(
        commands(harness).map((command) => Object.keys(command)[0]),
        'and the retry sends the words and then the ending',
      ).toEqual(['prompt_under', 'respond_browser_hand_off']),
    );
  });

  /**
   * **The window #2688 names**: the socket is gone but the page has not
   * processed the status, so the dispatch is taken and then refused rather
   * than throwing here. Answering `feedback` on that would tell the session
   * to read a prompt nobody sent; the bar keeps the words and the park.
   */
  it('keeps the words and the park when a send that looked open never crossed', async () => {
    const shared = wire();
    const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) }, shared);

    action('Open browser').click();
    await raised();
    flushSync();
    const field = barNote();
    field.value = 'the submit button did nothing';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    shared.dead = true;
    barAction('send').click();
    // The bar's own line is what the failure leaves, so once it is drawn the
    // catch has run and the assertions below are safe to make.
    await vi.waitFor(() => expect(drawn()).toContain('Not sent - the connection is down.'));
    flushSync();
    expect(commands(harness), 'the refused send answers nothing').toEqual([]);
    expect(surface.phase, 'the takeover stays up for the retry').toBe('live');
    expect(field.value, 'and the words stay where they were typed').toBe(
      'the submit button did nothing',
    );

    shared.dead = false;
    barAction('send').click();
    await vi.waitFor(() =>
      expect(
        commands(harness).map((command) => Object.keys(command)[0]),
        'the retry sends the words and then the ending',
      ).toEqual(['prompt_under', 'respond_browser_hand_off']),
    );
    const prompt = commands(harness)[0]?.['prompt_under'] as Record<string, unknown>;
    expect(prompt['text'], 'the retry carries the same words').toBe(
      'the submit button did nothing',
    );
  });

  /** **A key inside the raised takeover is the page's, not the dock's.** The
   *  raised takeover holds the keyboard while the surface is up, and a key the
   *  bar itself receives must not reach the dock's refusal - Escape in a
   *  raised takeover declining the hand-off was the first suspect in the live
   *  incident, and this is the property that rules it out. */
  it('does not answer the hand-off on Escape inside the raised takeover', async () => {
    const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) });

    action('Open browser').click();
    await raised();
    flushSync();

    const field = barNote();
    field.focus();
    press('Escape');

    expect(commands(harness), 'the hand-off is still parked, nothing answered it').toEqual([]);
  });

  /**
   * **A take begun at the bar stays the bar's while its takeover stands.**
   * A failed page keeps the note line (the person can say the host died),
   * and its retry puts the surface back into opening with the take still
   * recording. The words were spoken for that line, so they land there: the
   * composer's draft is behind the picture, where a press reads as dead.
   */
  it("keeps a bar take's words in the bar while a retry opens the page under it", async () => {
    const harness = await failedPageTaking();
    const { land } = retryHeld();
    expect(surface.phase, 'the retry is opening the page').toBe('opening');

    // The take ends while the page is opening, and its words come back.
    landBarTake(harness);
    expect(
      document.querySelector<HTMLTextAreaElement>('.takeover-region textarea')?.value,
      'the words are on the line while the retry opens the page',
    ).toBe('the words');
    expect(barButtons(), 'a line that cannot answer offers no ending').not.toContain(
      'send feedback',
    );

    // The retry asked for tab null; the shell answers with the ask's own tab,
    // so the page is answerable again and the line stays it.
    land({ profile: 'example', tab: 2 });
    await vi.waitFor(() => expect(surface.phase, 'the retried page is up').toBe('live'));
    flushSync();
    const line = barNote();
    expect(line.value, 'the words were held for the line the reader spoke them into').toBe(
      'the words',
    );
    expect(barButtons(), 'the page answers again, so the ending is back').toContain(
      'send feedback',
    );

    // The ask resolves: the line goes with it, so the words land in the
    // composer once - and no second copy stays behind.
    harness.page.record = record({ pending_asks: [] });
    flushSync();
    expect(field().value, 'the words land in the composer, once').toBe('the words');
  });

  /** A page that fails its first open, with the note line open and a take
   *  running at the bar's mic, which is where every carry case starts. */
  async function failedPageTaking(): Promise<ReturnType<typeof open>> {
    vi.mocked(showBrowser).mockResolvedValueOnce('the browser host exited');
    const harness = open({
      dictation: true,
      record: record({ pending_asks: [browserHandOffAsk()] }),
    });
    action('Open browser').click();
    await vi.waitFor(() => expect(surface.phase, 'the page failed').toBe('failed'));
    flushSync();
    flushSync();
    await startBarTake();
    return harness;
  }

  /**
   * **A failed page keeps the line, and the line keeps the words.** After the
   * first failed open the surface holds no tab list, so the retry asks for
   * none and the ask still names tab 2. A line that cannot answer still shows
   * what was spoken into it - showing the words is not answering - and offers
   * no send it could not honour.
   */
  it("keeps a bar take's words on the line when the retry fails again", async () => {
    const cases: Array<{ name: string; show: () => Promise<void>; words: string }> = [
      {
        name: "keeps a bar take's words on the line when the retry fails again",
        words: 'the words are still on the line',
        show: async () => {
          const harness = await failedPageTaking();
          const { land } = retryHeld();
          landBarTake(harness);

          land('the browser host exited again');
          await vi.waitFor(() => expect(surface.phase, 'the retry failed too').toBe('failed'));
          flushSync();
        },
      },
      {
        // The same when the retry lands on a page the ask did not name.
        name: "keeps a bar take's words on the line when the retry lands elsewhere",
        words: 'the words are still on the line',
        show: async () => {
          const harness = await failedPageTaking();
          const { land } = retryHeld();
          landBarTake(harness);

          land({ profile: 'example', tab: 3 });
          await vi.waitFor(() => expect(surface.phase, 'the retried page is up').toBe('live'));
          flushSync();
        },
      },
      {
        // **The line is the ask's, whatever tab is showing.** A reader on
        // another tab when the take lands still gets the words on the line,
        // with no send.
        name: "keeps a bar take's words on the line when the reader is on another tab as they land",
        words: 'the words are on the line',
        show: async () => {
          await surfaceOn(SLOT, 2);
          const harness = open({
            dictation: true,
            record: record({ pending_asks: [browserHandOffAsk()] }),
          });
          flushSync();
          await startBarTake();

          vi.mocked(showBrowser).mockResolvedValueOnce({ profile: 'example', tab: 3 });
          await selectTab(3);
          flushSync();
          expect(surface.tab, 'the reader left the ask its tab').toBe(3);

          landBarTake(harness);
        },
      },
    ];
    for (const { name, show, words } of cases) {
      await show();
      expect(barNote().value, `${name}: ${words}`).toBe('the words');
      expect(barButtons(), `${name}: and the line offers no ending it cannot honour`).not.toContain(
        'send feedback',
      );
      resetCase();
    }
  });

  /** **The line is the ask's, not the phase's.** Another view answering the
   *  ask mid-take must not leave the words in a line nothing draws. */
  it("carries a bar take's words when another view answers the ask mid-take", async () => {
    const harness = await failedPageTaking();
    const { land } = retryHeld();

    // The other view's answer lands as the record dropping the ask.
    harness.page.record = record({ pending_asks: [] });
    flushSync();
    landBarTake(harness, []);
    land({ profile: 'example', tab: 2 });
    await vi.waitFor(() => expect(surface.phase, 'the retried page is up').toBe('live'));
    flushSync();

    expect(field().value, 'the words go to the composer, not a line nothing draws').toBe(
      'the words',
    );
  });

  /**
   * **A lowered takeover hands its words to the chat, and the card says so.**
   * The line goes with the page, so the carry joins the words into the
   * composer's draft - and the composer is behind the hand-off's card until
   * the ask is answered, so the card is where the person reads what happened.
   * The line must not redraw them and send them a second time.
   */
  it("hands a lowered takeover's words to the chat, and the card says so", async () => {
    const harness = await failedPageTaking();
    landBarTake(harness);
    barAction('back to chat').click();
    await vi.waitFor(() => expect(surface.phase, 'the chat is back').toBe('closed'));
    flushSync();
    expect(drawn(), 'the card says where the words went').toContain(
      "What you said at the bar is in the chat's draft: the words",
    );

    // The line cannot redraw and re-send the same words.
    action('Open browser').click();
    await vi.waitFor(() => expect(surface.phase, 'the page is up again').toBe('live'));
    flushSync();
    flushSync();
    expect(
      document.querySelector<HTMLTextAreaElement>('.takeover-region textarea')?.value,
      'the line is empty: the words went to the chat',
    ).toBe('');

    // Answering settles it: the composer shows what the card said it held.
    barAction('Done').click();
    await vi.waitFor(() => expect(surface.phase, 'the answer lowered it').toBe('closed'));
    harness.page.record = record({ pending_asks: [] });
    flushSync();
    expect(field().value, 'the words are in the chat, visible').toBe('the words');
  });

  /** **An ask answered from elsewhere still hands the line's words over.**
   *  The record can drop the ask before the surface is lowered, so the words
   *  have to be in the seat's draft by then - and the composer draws them
   *  once the card is gone. */
  it("keeps a bar take's words when another view answers the ask", async () => {
    const harness = await failedPageTaking();
    landBarTake(harness);
    expect(
      document.querySelector<HTMLTextAreaElement>('.takeover-region textarea')?.value,
      'the words are on the line',
    ).toBe('the words');

    // Another view answered: the record drops the ask first.
    harness.page.record = record({ pending_asks: [] });
    flushSync();

    expect(field().value, 'the words are in the composer once the card is gone').toBe('the words');
  });

  /** **An emptied line hands nothing over.** The words land, the reader
   *  clears them, then lowers the takeover: the card must not claim words
   *  that are not there, and a draft already in the chat gains no stray
   *  space. */
  it('hands nothing over when the reader emptied the line', async () => {
    vi.mocked(showBrowser).mockResolvedValueOnce('the browser host exited');
    const harness = open({ dictation: true });
    type('hello');
    harness.page.record = record({ pending_asks: [browserHandOffAsk()] });
    flushSync();
    action('Open browser').click();
    await vi.waitFor(() => expect(surface.phase, 'the page failed').toBe('failed'));
    flushSync();
    flushSync();
    await startBarTake();
    landBarTake(harness);

    const line = barNote();
    line.value = '   ';
    line.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    barAction('back to chat').click();
    await vi.waitFor(() => expect(surface.phase, 'the chat is back').toBe('closed'));
    flushSync();
    expect(drawn(), 'the card claims no words').not.toContain('What you said at the bar');

    harness.page.record = record({ pending_asks: [] });
    flushSync();
    expect(field().value, 'the draft is the one the reader had, untouched').toBe('hello');
  });

  /** **The carry joins, it does not clobber.** A draft the reader already had
   *  keeps its words when the line's come in behind them. */
  it('joins a carried line to the draft the reader already had', async () => {
    vi.mocked(showBrowser).mockResolvedValueOnce('the browser host exited');
    const harness = open({ dictation: true });
    type('hello');
    harness.page.record = record({ pending_asks: [browserHandOffAsk()] });
    flushSync();
    action('Open browser').click();
    await vi.waitFor(() => expect(surface.phase, 'the page failed').toBe('failed'));
    flushSync();
    flushSync();
    await startBarTake();
    landBarTake(harness);
    barAction('back to chat').click();
    await vi.waitFor(() => expect(surface.phase, 'the chat is back').toBe('closed'));
    flushSync();

    harness.page.record = record({ pending_asks: [] });
    flushSync();
    expect(field().value, "the reader's own words come first").toBe('hello the words');
  });

  /** **A parked hand-off's words are the seat's.** A visit to another seat
   *  must not release them; coming back, they are still there to read. */
  it("keeps a parked hand-off's words across a visit to another seat", async () => {
    const harness = await failedPageTaking();
    landBarTake(harness);

    harness.page.slot = ELSEWHERE;
    flushSync();
    harness.page.record = record({ slot: ELSEWHERE });
    flushSync();
    // The page shows this seat again before its record arrives, which is the
    // frame the guard is for: the record in hand is still the other seat's.
    harness.page.slot = SLOT;
    flushSync();
    harness.page.record = record({ pending_asks: [browserHandOffAsk()] });
    flushSync();

    expect(
      document.querySelector<HTMLTextAreaElement>('.takeover-region textarea')?.value,
      "the words are still on the seat's line",
    ).toBe('the words');
  });

  it('declines the hand-off on Escape, which the dock row promises', () => {
    const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) });

    press('Escape');
    flushSync();

    expect(
      commands(harness),
      'Escape is the Not now door: without it the key would do nothing and the parked call - ' +
        'which has no timeout - would wait forever',
    ).toEqual([
      {
        respond_browser_hand_off: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          id: '0192e1c0-0000-7000-8000-0000000000aa',
          answer: { ending: { type: 'not_now' }, source: 'dock_escape' },
        },
      },
    ]);
  });

  it('says what became of a hand-off that left without this reader answering', () => {
    const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) });
    expect(document.querySelector('.dock'), 'the dock is up').not.toBeNull();

    // Another view answered it: the stand-down carries the ending, and the
    // record goes with it as the apply arm leaves it.
    harness.say({
      kind: 'update',
      update: {
        browser_hand_off_resolved: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-0000000000aa',
          answer: { ending: { type: 'done' }, source: 'takeover', client: 1 },
        },
      },
    });
    harness.page.record = record();
    flushSync();

    expect(document.querySelector('.dock'), 'the dock stands down').toBeNull();
    expect(drawn(), 'and the row says which ending took it').toContain('settled in another view');
  });

  /** The feedback ending is a new word on the wire, and a client that does
   *  not know it falls through to "no longer waiting" - which would tell a
   *  reader nothing about a hand-off the person settled with a message. */
  it('says a hand-off another view settled with a message', () => {
    const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) });

    harness.say({
      kind: 'update',
      update: {
        browser_hand_off_resolved: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-0000000000aa',
          answer: { ending: { type: 'feedback' }, source: 'feedback', client: 1 },
        },
      },
    });
    harness.page.record = record();
    flushSync();

    expect(drawn(), 'the news is the message, not a silence').toContain(
      'settled with a message in another view',
    );
  });

  it("does not narrate the reader's own answer to a hand-off", async () => {
    const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) });

    action('Open browser').click();
    await raised();
    barAction('Done').click();
    await vi.waitFor(() => {
      flushSync();
      expect(document.querySelector('.dock'), 'the dock stands down for the click').toBeNull();
    });

    // The stand-down for THIS answer lands: the record drops the ask, and the
    // ending must not be read as another view's - that sentence would be
    // false text about the reader's own act.
    harness.say({
      kind: 'update',
      update: {
        browser_hand_off_resolved: {
          key: SLOT,
          id: '0192e1c0-0000-7000-8000-0000000000aa',
          answer: { ending: { type: 'done' }, source: 'takeover', client: 1 },
        },
      },
    });
    harness.page.record = record();
    flushSync();

    expect(drawn(), "the reader's own click is not another view's").not.toContain('another view');
  });

  /** **The dock's terminal hand-off card draws the session's reason and not
   *  the removed secret hint.** The card used to draw "typing is hidden: the
   *  program is reading a secret" when the ask carried a secret flag; the flag
   *  is gone, and the reason is the card's only statement of the ask. */
  it('draws the terminal hand-off reason without the removed secret hint', () => {
    open({ record: record({ pending_asks: [terminalHandOffAsk()] }) });
    const text = drawn();
    expect(text, 'the reason is drawn verbatim').toContain(
      'sudo needs the account password before the reinstall can run.',
    );
    expect(text, 'the removed secret hint is absent').not.toContain('typing is hidden');
  });

  /** **A take's refusal is cleared when the terminal hand-off ends.** The ask
   *  can leave the record without this client pressing anything - another view
   *  answers it, or the core ends it - and a bar left carrying a refusal would
   *  name a state that is gone until a repaint happens to clear it. The
   *  sentence is the server's not-viewing refusal, set exactly as the bar
   *  would draw it; the clear itself does not read the sentence. */
  it('clears a take refusal when the terminal hand-off ends', () => {
    const harness = open({ record: record({ pending_asks: [terminalHandOffAsk()] }) });
    // The refusal the bar would be drawing beside a live take control.
    terminalSurface.control_reason = 'this connection is not viewing that terminal';
    flushSync();
    expect(terminalSurface.control_reason, 'precondition: the refusal is drawn').not.toBeNull();

    // The ask leaves the record, as an answer from another view leaves it.
    harness.page.record = record();
    flushSync();

    expect(terminalSurface.control_reason, 'the sentence goes with the hand-off ending').toBeNull();
  });

  /** **Only a terminal hand-off this page drew unlocks the clear.** A refusal
   *  raised while another ask was front is not that hand-off's, and an
   *  unrelated ask leaving must not wipe the sentence mid-draw. */
  it('leaves a take refusal alone when no terminal hand-off was drawn', () => {
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });
    terminalSurface.control_reason = 'this connection is not viewing that terminal';
    flushSync();
    expect(terminalSurface.control_reason, 'precondition: the refusal is drawn').not.toBeNull();

    harness.page.record = record();
    flushSync();

    expect(
      terminalSurface.control_reason,
      'an unrelated ask leaving does not clear a refusal it never drew',
    ).toBe('this connection is not viewing that terminal');
  });

  /** **The window, not an overlay** (the maintainer, 2026-10-07): Open raises the
   * person's own browser over the profile the agents drive - and the raise
   * carries the ASKING SEAT, which the shell checks against the profile's
   * record before it raises anything. */
  it('opens the browser window', async () => {
    vi.mocked(showBrowser).mockResolvedValueOnce({ profile: 'example', tab: 2 });
    open({ record: record({ pending_asks: [browserHandOffAsk()] }) });

    action('Open browser').click();
    await vi.waitFor(() =>
      expect(showBrowser, 'the raise the approval is for').toHaveBeenCalledWith(
        null,
        SLOT,
        2,
        'page-2',
      ),
    );
  });

  /** A window that will not open says why, in the shell's own words: the
   *  sentence a machine with no browser to drive carries names what to
   *  install, and a dock that replaced it with boilerplate would throw the
   *  one actionable line away. */
  it("says the raise failed in the shell's own words", async () => {
    const harness = open({ record: record({ pending_asks: [browserHandOffAsk()] }) });
    vi.mocked(showBrowser).mockResolvedValueOnce(
      'the client is missing its Chromium framework - reinstall forge',
    );

    action('Open browser').click();
    await vi.waitFor(() => expect(drawn()).toContain('reinstall forge'));

    expect(commands(harness), 'and no answer crossed: Open answers nothing').toEqual([]);
  });

  it("draws the question's own mark for its header, not a character-cell glyph", () => {
    open({ record: record({ pending_asks: [questionAsk()] }) });

    expect(document.querySelector('.dock .qm use')?.getAttribute('href')).toBe('#i-question');
    expect(drawn(), 'and the queue line carries no glyph').not.toContain('▼');
  });

  /**
   * A focused action keeps the keys that activate it.
   *
   * A button's activation is native - jsdom does not run it, and a real engine
   * does - so what a test can pin is the half that is this component's: the
   * dock must not preventDefault the key on its way to the button, which is how
   * a permission lost every keyboard path to its actions.
   */
  it('does not swallow the keys a focused action answers to', () => {
    open({ record: record({ pending_asks: [permissionAsk()] }) });

    const allow = action('Allow once');
    allow.focus();
    flushSync();

    for (const key of ['Enter', ' ']) {
      const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true });
      allow.dispatchEvent(event);
      flushSync();

      expect(event.defaultPrevented, `the dock swallowed ${key} on its way to the button`).toBe(
        false,
      );
    }
  });

  it('sends one answer, however many keys arrive after it', () => {
    const harness = open({
      record: record({ pending_asks: [questionAsk('tu-q', { multi_select: false })] }),
    });

    options()[1]?.click();
    flushSync();
    expect(commands(harness), 'the answer went').toHaveLength(1);

    press('Enter');
    press('Escape');
    flushSync();

    expect(commands(harness), 'and neither key sends a second one').toHaveLength(1);
  });

  /**
   * A refused take is not the answer's refusal.
   *
   * The wire's `dispatch` refusal cannot say which command it was about, and
   * taking it as the outstanding answer's own reason clears the stand-down -
   * which is the door the answer goes out of a second time. The door is tested
   * by a ROW CLICK rather than by Enter: the take's press puts the caret in the
   * words row, where Enter carries no words and answers nothing under either
   * shape, so a key there cannot tell a dock that has re-armed from one that
   * has not.
   *
   * The other direction is accepted rather than fixed: an answer's own refusal
   * arriving while a take is live draws on the take's line and does not clear
   * the stand-down, and the prompt clears both when it resolves.
   */
  it("does not take a refused take for the answer's own refusal", async () => {
    const harness = open({
      record: record({ pending_asks: [questionAsk('tu-q', { multi_select: false })] }),
      dictation: true,
    });

    /** The answers alone: the take's own commands are not what this counts. */
    const answers = () => commands(harness).filter((command) => 'respond_question' in command);

    options()[1]?.click();
    flushSync();
    expect(answers(), 'the answer went').toHaveLength(1);

    await micPress();
    harness.say({ kind: 'error', what: 'dispatch', why: 'dictation is not ready' });
    flushSync();

    options()[0]?.click();
    flushSync();

    expect(
      answers(),
      'and the refused take does not re-arm the row it was answered with',
    ).toHaveLength(1);
    expect(
      document.querySelector('.dock .answering'),
      'the stand-down is still standing while the answer is out',
    ).not.toBeNull();
  });

  /** Press the dock's mic and let the take it starts settle. */
  async function micPress(): Promise<void> {
    const button = document.querySelector('.dock .mic');
    if (!(button instanceof HTMLElement)) throw new Error('the dock drew no mic');
    button.click();
    for (let turn = 0; turn < 4; turn += 1) await Promise.resolve();
    flushSync();
  }

  /** Swap the dock drawn for another, which is one kind after another. */
  function again(held: unknown, dictation: boolean): void {
    if (app !== null) void unmount(app);
    app = null;
    document.body.innerHTML = '';
    open({ record: record({ pending_asks: [held] }), dictation });
  }

  /**
   * The mic, which is the spec's own AUQ case: this surface's door to a take,
   * and the words it produces land in the row it was pressed on.
   *
   * Both kinds with a words row, because the gate and the landing are each a
   * line of the same markup: a pin driving only a question says nothing about
   * the permission that draws the same mic.
   */
  it('draws the mic only where this install can dictate', () => {
    for (const held of [questionAsk(), permissionAsk()]) {
      again(held, false);
      expect(
        document.querySelector('.dock .mic'),
        'a control this install cannot honour is worse than none',
      ).toBeNull();

      again(held, true);
      expect(document.querySelector('.dock .mic'), 'and the door where it can').not.toBeNull();
    }
  });

  it('draws no mic on a held post, whose text is approved rather than composed', () => {
    open({ record: record({ pending_asks: [slackDraftAsk()] }), dictation: true });

    expect(
      document.querySelector('.dock .mic'),
      'the words are approved, not composed, and the box is where they are edited',
    ).toBeNull();
  });

  it('starts a take from the mic and ends it there', async () => {
    vi.useFakeTimers();
    try {
      const harness = open({ record: record({ pending_asks: [questionAsk()] }), dictation: true });

      await micPress();
      expect(
        harness.sent.map((entry) => entry.command),
        'the press opens the microphone',
      ).toMatchObject([
        { dictate_stream: { key: { org: 'Busytools', project: 'forge', label: 'orchestrator' } } },
      ]);

      await micPress();
      // The release drains the pipeline before its stop goes out.
      settle();
      expect(harness.sent.at(-1)?.command, 'and the second press submits it').toMatchObject({
        dictate_stop: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          submit: true,
        },
      });
    } finally {
      vi.useRealTimers();
    }
  });

  it("lands a take's words in the words row, whichever kind holds the slot", async () => {
    for (const held of [questionAsk(), permissionAsk()]) {
      const harness = open({ record: record({ pending_asks: [held] }), dictation: true });

      await micPress();
      await micPress();

      // The server says the take is running, then that it landed: the box has to
      // have watched it for the landing to be its own.
      harness.page.record = record({
        pending_asks: [held],
        composer: { take: take(), notice: null, machine: null },
      });
      flushSync();
      harness.page.record = record({
        pending_asks: [held],
        composer: {
          take: null,
          notice: { kind: 'landed', text: 'the dictated answer', truncated: false },
          machine: null,
        },
      });
      flushSync();

      const field = dockNotesInput();
      expect(
        field.value,
        'the words land in the row the mic started them from, not in a box this slot is not drawing',
      ).toBe('the dictated answer');

      if (app !== null) void unmount(app);
      app = null;
      document.body.innerHTML = '';
    }
  });

  /**
   * **The dock's words are marked taken, so a re-hand appends them once**
   * (#1360). The dock path was the one placement that never marked the
   * memory: a whole-record read re-handing the same notice appended the
   * words the dock already held, and submitting sent them doubled.
   */
  it('marks the words the dock took, so a carried re-hand appends nothing', async () => {
    const held = questionAsk();
    const harness = open({ record: record({ pending_asks: [held] }), dictation: true });
    await micPress();
    await micPress();
    harness.page.record = record({
      pending_asks: [held],
      composer: { take: take(), notice: null, machine: null },
    });
    flushSync();
    harness.page.record = record({
      pending_asks: [held],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'the dictated answer', truncated: false },
        machine: null,
      },
    });
    flushSync();
    const field = dockNotesInput('the dock drew no notes');
    expect(field.value, 'the live landing reached the dock').toBe('the dictated answer');

    // The seat re-hands the same words as carried ones on a whole-record read.
    harness.page.record = record({
      pending_asks: [held],
      composer: {
        take: null,
        notice: {
          kind: 'landed',
          text: 'the dictated answer',
          truncated: false,
          carried: true,
        },
        machine: null,
      },
    });
    flushSync();
    expect(field.value, 'and the re-hand appends nothing: the dock already took these words').toBe(
      'the dictated answer',
    );

    if (app !== null) void unmount(app);
    app = null;
    document.body.innerHTML = '';
  });

  it('refuses a mic press on a seat whose take belongs to another', async () => {
    const harness = open({ record: record({ pending_asks: [questionAsk()] }), dictation: true });
    await micPress();

    // The page moves to another seat, whose own prompt draws the same mic.
    harness.page.slot = ELSEWHERE;
    harness.page.record = record({ slot: ELSEWHERE, pending_asks: [questionAsk()] });
    flushSync();

    const sent = harness.sent.length;
    await micPress();

    expect(harness.sent.length, 'the press stops nothing it cannot see').toBe(sent);
    expect(drawn(), 'and it is refused by name, as the key path refuses it').toContain(
      'the microphone is in use',
    );
  });

  it('answers the row a number names, which is the number the row draws', () => {
    const harness = open({
      record: record({ pending_asks: [questionAsk('tu-q', { multi_select: false })] }),
    });

    expect(
      [...document.querySelectorAll('.dock .opt .n')].map((held) => held.textContent),
      'the rows carry their own numbers, the first row one, the words row last',
    ).toEqual(['1', '2', '3']);

    press('2');

    expect(commands(harness), 'and the key answers the row it names').toEqual([
      {
        respond_question: {
          key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
          tool_id: 'tu-q',
          outcome: { outcome: 'answered', selected_option_ids: ['q-prod'], annotation: null },
        },
      },
    ]);
  });

  it('draws the wait on the row that was answered, not under the list', () => {
    const harness = open({
      record: record({ pending_asks: [questionAsk('tu-q', { multi_select: false })] }),
    });

    options()[1]?.click();
    flushSync();
    expect(commands(harness), 'the answer went').toHaveLength(1);

    expect(
      document.querySelector('.dock .opt .answering'),
      'the wait rides the row it came from',
    ).not.toBeNull();
    expect(
      document.querySelector('.dock .keys .answering'),
      'and the line under the list stays for the answers with no row',
    ).toBeNull();
  });

  /**
   * A rejection's wait belongs to the rejection.
   *
   * The row a REFUSED answer named is not the row the next answer came from, so
   * the row the dock holds has to be cleared when the reader rejects instead -
   * otherwise the wait for the rejection draws on a row nobody answered with.
   */
  it("draws a rejected answer's wait under the list, not on the refused answer's row", () => {
    const harness = open({
      record: record({ pending_asks: [questionAsk('tu-q', { multi_select: false })] }),
    });

    options()[1]?.click();
    flushSync();

    // The core refuses it, so the dock comes back live with the reason.
    harness.say({ kind: 'error', what: 'dispatch', why: 'the prompt was already answered' });
    flushSync();

    press('Escape');
    flushSync();

    expect(commands(harness).at(-1), 'the rejection went').toMatchObject({
      respond_question: { outcome: { outcome: 'cancelled' } },
    });
    expect(
      document.querySelector('.dock .keys .answering'),
      'the wait draws under the list, where an answer with no row rides',
    ).not.toBeNull();
    expect(
      document.querySelector('.dock .opt .answering'),
      'and not on the row the refused answer named',
    ).toBeNull();
  });

  it('draws the wait under the list for an answer that came from the words', () => {
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });

    const field = dockNotesInput();
    field.focus();
    field.value = 'neither, wait for the release';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    press('Enter');

    expect(commands(harness), 'the words went').toHaveLength(1);
    expect(
      document.querySelector('.dock .keys .answering'),
      'an answer with no row has no row to ride',
    ).not.toBeNull();
    expect(document.querySelector('.dock .opt .answering')).toBeNull();
  });

  it('holds the mark and the toggles while an answer is on its way', () => {
    open({ record: record({ pending_asks: [questionAsk()] }) });

    const list = document.querySelector('.dock [role="listbox"]');
    if (!(list instanceof HTMLElement)) throw new Error('the dock drew no listbox');

    press(' ');
    flushSync();
    const boxes = () =>
      [...document.querySelectorAll('.dock .box2')].map((box) => box.classList.contains('on'));
    expect(boxes(), 'the first row is on').toEqual([true, false]);

    // The answer goes, and the dock stands down: the rows are a record of it
    // now, not a list to keep working.
    press('Enter');
    flushSync();

    list.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
    list.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', bubbles: true }));
    flushSync();

    expect(
      document.querySelector('.dock .opt.sel')?.textContent,
      'the mark does not move on an answered prompt',
    ).toContain('Staging');
    expect(boxes(), 'and space flips nothing behind it').toEqual([true, false]);
  });

  it('draws one primary action, the trusting last one', () => {
    // The wire's common prompt carries two allows: marking both is no
    // hierarchy, so the last one - the most trusting - is the primary.
    open({
      record: record({
        pending_asks: [
          {
            kind: 'permission',
            request: {
              tool_call: {
                tool_call_id: 'tu-2',
                title: 'Bash',
                kind: 'execute',
                status: 'pending',
                content: [],
                locations: [],
                raw_input: { command: 'git push origin main' },
              },
              display: {
                title: 'Bash',
                display_name: null,
                description: null,
                decision_reason: null,
              },
              options: [
                {
                  option_id: 'opt-once',
                  name: 'Allow once',
                  kind: 'allow',
                  action: { kind: 'allow' },
                },
                {
                  option_id: 'opt-always',
                  name: 'Allow always',
                  kind: 'allow',
                  action: { kind: 'allow' },
                },
                { option_id: 'opt-deny', name: 'Deny', kind: 'deny', action: { kind: 'deny' } },
              ],
            },
          },
        ],
      }),
    });

    const primaries = [...document.querySelectorAll('.dock .acts .btn.p')];
    expect(primaries, 'exactly one action is primary').toHaveLength(1);
    expect(primaries[0]?.textContent, 'and it is the trusting one').toContain('Allow always');
  });

  it('prefers the description over the command when the wire carries both', () => {
    open({
      record: record({
        pending_asks: [
          {
            kind: 'permission',
            request: {
              tool_call: {
                tool_call_id: 'tu-3',
                title: 'Bash',
                kind: 'execute',
                status: 'pending',
                content: [],
                locations: [],
                raw_input: {
                  description: 'Push the release tag once the wave lands',
                  command: 'git push origin v1.0.115',
                },
              },
              display: {
                title: 'Bash',
                display_name: null,
                description: null,
                decision_reason: null,
              },
              options: [
                {
                  option_id: 'opt-once',
                  name: 'Allow once',
                  kind: 'allow',
                  action: { kind: 'allow' },
                },
              ],
            },
          },
        ],
      }),
    });

    expect(
      document.querySelector('.dock .d-q')?.textContent,
      "the description is the server's own pick, and the command is its fallback",
    ).toBe('Push the release tag once the wave lands');
  });

  it('keeps a take visible behind a held post, which draws no words row', () => {
    open({
      record: record({
        pending_asks: [slackDraftAsk()],
        composer: { take: take(), notice: null, machine: null },
      }),
    });

    expect(
      document.querySelector('.dock .blip'),
      'a post cannot swallow a recording that is still going',
    ).not.toBeNull();
    expect(drawn()).toContain('dictating');
  });

  it('says on the submit key how many rows will go', () => {
    open({ record: record({ pending_asks: [questionAsk()] }) });

    options()[0]?.click();
    options()[1]?.click();
    flushSync();

    expect(drawn(), 'a set is never submitted unseen').toContain('submit 2');
  });

  it("draws a permission's subject as it arrives, prose or command", () => {
    const harness = open({ record: record({ pending_asks: [permissionAsk()] }) });
    expect(
      document.querySelector('.dock .d-q')?.textContent,
      'the command the fixture carries',
    ).toBe('git push origin main');

    // The same wire with Claude's own description instead of a command: the
    // server prefers the description, and this side reads the subject its way.
    harness.page.record = record({
      pending_asks: [
        {
          kind: 'permission',
          request: {
            tool_call: {
              tool_call_id: 'tu-2',
              title: 'Bash',
              kind: 'execute',
              status: 'pending',
              content: [],
              locations: [],
              raw_input: { description: 'Push the release tag once the wave lands' },
            },
            display: {
              title: 'Bash',
              display_name: null,
              description: null,
              decision_reason: null,
            },
            options: [
              {
                option_id: 'opt-once',
                name: 'Allow once',
                kind: 'allow',
                action: { kind: 'allow' },
              },
            ],
          },
        },
      ],
    });
    flushSync();

    expect(
      document.querySelector('.dock .d-q')?.textContent,
      'and prose is drawn as prose rather than dressed as a command',
    ).toBe('Push the release tag once the wave lands');
  });
});

/**
 * The takeover bar's note line: the one words row the bar owns, and the
 * only place a take pressed there can say what it is doing - the composer's
 * band and notice rows are behind the picture while the takeover is up.
 */
describe("the takeover bar's note line", () => {
  const commands = (harness: { sent: { command: Record<string, unknown> }[] }) =>
    harness.sent.map((entry) => entry.command);

  /** **The bar's mic is the composer's take, not a second one.** The feedback
   *  line draws the dock's own words row, take card and mic, so the press there
   *  has to open the microphone exactly as the box's mic does. The case passes
   *  on the tree before this cut too: what it pins is the contract the fix
   *  keeps, not the defect. */
  it('starts a take from the bar note line, and ends it there', async () => {
    vi.useFakeTimers();
    try {
      const harness = open({
        record: record({ pending_asks: [browserHandOffAsk()] }),
        dictation: true,
      });

      action('Open browser').click();
      await opened();
      flushSync();
      const micButton = barMic();

      micButton.click();
      await opened();
      expect(commands(harness), 'the press opens the microphone').toMatchObject([
        { dictate_stream: { key: SLOT } },
      ]);

      micButton.click();
      settle();
      expect(commands(harness).at(-1), 'and the second press submits it').toMatchObject({
        dictate_stop: { key: SLOT, submit: true },
      });
    } finally {
      vi.useRealTimers();
    }
  });

  /** **The key is the bar's second door.** The takeover owns the keyboard for
   *  the page under it, but the note line is this client's own box: with
   *  the caret in it a press of the push-to-talk key begins the take there
   *  exactly as the mic does - and its words land on that line, because the
   *  bar is the box the take began in. With the caret anywhere else the page
   *  keeps the keyboard (`push-to-talk.test.ts`). */
  it('starts a take from the bar line on the push-to-talk key, and its words land there', async () => {
    const harness = open({
      record: record({
        pending_asks: [browserHandOffAsk()],
        composer: { take: null, notice: null, machine: null, bind: 'right_cmd', mode: 'auto' },
      }),
      dictation: true,
    });

    action('Open browser').click();
    await opened();
    flushSync();
    const line = barNote();

    line.focus();
    key('ControlRight', 'keydown');
    await opened();
    expect(commands(harness), 'the key opens the microphone at the bar').toMatchObject([
      { dictate_stream: { key: SLOT } },
    ]);

    landBarTake(harness);
    expect(
      document.querySelector<HTMLTextAreaElement>('.takeover-region textarea')?.value,
      'the words land where the key was pressed',
    ).toBe('the words');
  });

  /** **The words left, so the chat gets nothing back.** A dictated line is a
   *  landed take, and the ask resolving runs the carry - so the words the
   *  agent just read were written into the composer's draft after the send.
   *  A send spends the line: it clears, and the resolution finds nothing to
   *  hand back. */
  it('sends a dictated line and leaves none of it in the chat', async () => {
    vi.mocked(showBrowser).mockResolvedValueOnce('the browser host exited');
    const harness = open({
      dictation: true,
      record: record({ pending_asks: [browserHandOffAsk()] }),
    });
    action('Open browser').click();
    await vi.waitFor(() => expect(surface.phase, 'the page failed').toBe('failed'));
    flushSync();
    flushSync();
    await startBarTake();
    landBarTake(harness);

    const before = commands(harness).length;
    barAction('send').click();
    // The ending answers only once the connection says the prompt crossed.
    await vi.waitFor(() =>
      expect(
        commands(harness)
          .slice(before)
          .map((command) => Object.keys(command)[0]),
        'the words go to the session, and the hand-off ends as feedback',
      ).toEqual(['prompt_under', 'respond_browser_hand_off']),
    );
    flushSync();
    const [prompt] = commands(harness).slice(before);
    expect(
      (prompt?.['prompt_under'] as Record<string, unknown> | undefined)?.['text'],
      'the dictated words are the words the agent reads',
    ).toBe('the words');
    await vi.waitFor(() => expect(surface.phase, 'the chat is back').toBe('closed'));
    flushSync();

    harness.page.record = record({ pending_asks: [] });
    flushSync();
    expect(field().value, 'the resolved hand-off hands nothing back').toBe('');
  });

  /** **Words that never left stay where they were.** A send the socket
   *  refused is a press with nothing behind it: the line keeps what was
   *  dictated so the reader can send it again, and no clear may run ahead of
   *  the dispatch's own refusal. */
  it('keeps a dictated line on the bar when the send never left', async () => {
    const shared = wire();
    vi.mocked(showBrowser).mockResolvedValueOnce('the browser host exited');
    const harness = open(
      { dictation: true, record: record({ pending_asks: [browserHandOffAsk()] }) },
      shared,
    );
    action('Open browser').click();
    await vi.waitFor(() => expect(surface.phase, 'the page failed').toBe('failed'));
    flushSync();
    flushSync();
    await startBarTake();
    landBarTake(harness);

    const before = commands(harness).length;
    shared.down = true;
    try {
      barAction('send').click();
      flushSync();
    } finally {
      shared.down = false;
    }

    expect(commands(harness).slice(before), 'a send the socket refused answers nothing').toEqual(
      [],
    );
    expect(
      document.querySelector<HTMLTextAreaElement>('.takeover-region textarea')?.value,
      'and the words stay on the line, to be sent again',
    ).toBe('the words');

    // The refused press spent nothing: lowering the bar still hands the words
    // to the chat, exactly as it does when no send was attempted.
    barAction('back to chat').click();
    await vi.waitFor(() => expect(surface.phase, 'the chat is back').toBe('closed'));
    flushSync();
    expect(drawn(), 'and lowering the bar hands them to the chat').toContain(
      "What you said at the bar is in the chat's draft: the words",
    );
  });

  /** **The card is this page's take, not the record's echo.** A take whose
   *  stream has not left yet - a socket still opening under the press - has no
   *  record to draw from, and the composer's own row draws it from `takePhase`
   *  anyway; a bar reading only the record drew the empty field for as long as
   *  the socket stayed down, which is the dead-looking press again. */
  it("draws the card from this page's own take before the record has it", async () => {
    const shared = wire();
    open({ record: record({ pending_asks: [browserHandOffAsk()] }), dictation: true }, shared);

    action('Open browser').click();
    await opened();
    flushSync();
    const button = barMic();

    shared.down = true;
    try {
      button.click();
      await opened();
    } finally {
      shared.down = false;
    }

    expect(
      document.querySelector('.hf-ask .tc'),
      'the page holds a take, so the bar draws its row',
    ).not.toBeNull();
    expect(document.querySelector('.hf-field'), 'and the field it replaces is gone').toBeNull();
  });

  /** **A take that will not open says so where it was pressed.** The bar's
   *  note row is the words row a take here belongs to, and the composer's
   *  own notice row is behind the picture while the takeover is up - so a
   *  refusal routed there was a press that looked dead, while the same press
   *  in the box drew its line. */
  it('says in the bar why a take pressed there did not open', async () => {
    open({ record: record({ pending_asks: [browserHandOffAsk()] }), dictation: true });

    action('Open browser').click();
    await opened();
    flushSync();
    const button = barMic();

    mic.held.refuse = true;
    try {
      button.click();
      await opened();
    } finally {
      mic.held.refuse = false;
    }

    expect(
      document.querySelector('.takeover-region')?.textContent,
      'the bar names the refusal where the press was made',
    ).toContain('the microphone was refused');
    // **The reader's own typing dismisses the line**, as it does the
    // composer's notice: the bar's field is where that typing lands.
    const field = barNote('the bar drew no field');
    field.value = 'the upload form rejected the file';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    expect(
      document.querySelector('.takeover-region')?.textContent,
      'and a line typed away does not keep drawing',
    ).not.toContain('the microphone was refused');
  });

  /// **A new take clears the bar's old answer refusal.** A refused answer's
  /// line must not outrank the take's own opening or failure line.
  it('clears an answer refusal when the bar take starts', async () => {
    const shared = wire();
    open({ record: record({ pending_asks: [browserHandOffAsk()] }), dictation: true }, shared);

    action('Open browser').click();
    await raised();
    flushSync();
    shared.down = true;
    barAction('Done').click();
    await vi.waitFor(() =>
      expect(barText(), 'precondition: the answer refusal is drawn').toContain(
        'Not sent - the connection is down.',
      ),
    );
    flushSync();
    shared.down = false;

    const button = document.querySelector('.takeover-region .mic');
    if (!(button instanceof HTMLElement)) throw new Error('the bar drew no mic');
    mic.held.refuse = true;
    try {
      button.click();
      await opened();
    } finally {
      mic.held.refuse = false;
    }
    flushSync();

    const line = document.querySelector('.takeover-region .hf-line');
    expect(line?.textContent, 'the take failure replaces the stale answer refusal').toContain(
      'the microphone was refused',
    );
    expect(line?.textContent, 'and the stale refusal is gone').not.toContain(
      'Not sent - the connection is down.',
    );
  });

  /** **The open itself is the bar's to say.** The card comes from this page's
   *  own take, which exists only once the capture has opened, and the
   *  composer's own band is behind the picture while the takeover is up - so
   *  an open that takes seconds drew nothing at all, and the press read as
   *  dead (measured live: a 4s open showed no card, no line and no status on
   *  this surface, while the composer's band said it within 200ms).
   *  **The wait is pinned at the 180ms `OPEN_DRAWN_MS` sets, not at whatever
   *  the constant holds today**: the band's delay is what stops a fast press
   *  flashing the state, and a "make it snappier" edit is the change it exists
   *  to refuse. */
  it('says in the bar that a take pressed there is still opening', async () => {
    vi.useFakeTimers();
    mic.held.gated = true;
    try {
      const harness = open({
        record: record({ pending_asks: [browserHandOffAsk()] }),
        dictation: true,
      });

      action('Open browser').click();
      await opened();
      flushSync();
      const button = barMic();

      button.click();
      flushSync();
      vi.advanceTimersByTime(179);
      flushSync();
      expect(
        document.querySelector('.takeover-region')?.textContent,
        'an open inside the 180ms wait is the press itself, not a state to flash',
      ).not.toContain('opening the microphone');

      vi.advanceTimersByTime(1);
      flushSync();
      expect(
        document.querySelector('.takeover-region')?.textContent,
        'the band the composer draws is behind the picture, so this row says it',
      ).toContain('opening the microphone');
      expect(
        document.querySelector('.hf-ask .tc'),
        'and no card claims a take that does not exist yet',
      ).toBeNull();

      mic.held.release?.();
      await opened();
      expect(commands(harness), 'the open lands, and the take goes out').toMatchObject([
        { dictate_stream: { key: SLOT } },
      ]);
      expect(
        document.querySelector('.takeover-region')?.textContent,
        'and the line goes with it',
      ).not.toContain('opening the microphone');
      expect(
        document.querySelector('.hf-ask .tc'),
        'the card replaces the line rather than leaving the row empty',
      ).not.toBeNull();
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
      vi.useRealTimers();
    }
  });

  /** **The bar's line is dictatable without a click.** A reader driving the
   *  page under the takeover leaves the caret on the page - the body, not one
   *  of this client's boxes - and the key presses there were dropped unless
   *  the reader had first clicked into the note field. The press has to
   *  begin the bar's take instead: its line opens if it was shut, and its
   *  field takes the keyboard so the words have a home and the release is the
   *  natural one. */
  it('begins the bar take from the key with the caret on the page, and takes the keyboard', async () => {
    mic.held.gated = true;
    try {
      const harness = open({
        record: record({ pending_asks: [browserHandOffAsk()] }),
        dictation: true,
      });
      action('Open browser').click();
      await opened();
      expect(
        document.querySelector('.takeover-region textarea'),
        'precondition: the note line is drawn',
      ).not.toBeNull();
      (document.activeElement as HTMLElement | null)?.blur();
      expect(document.activeElement, 'precondition: the caret sits on the page').toBe(
        document.body,
      );

      key('ControlRight', 'keydown');
      await opened();

      const line = document.querySelector<HTMLTextAreaElement>('.takeover-region textarea');
      expect(
        line,
        'the press opens the bar line, rather than landing where nothing types',
      ).not.toBeNull();
      expect(document.activeElement, 'and its field holds the keyboard').toBe(line);

      mic.held.release?.();
      await opened();
      expect(commands(harness), 'the take opens at the bar').toMatchObject([
        { dictate_stream: { key: SLOT } },
      ]);
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
    }
  });

  /** **A take in flight ends on the key wherever the caret is.** Beginning the
   *  take swaps the line's field for its card, and the swap is what swallowed
   *  the stop: the caret fell to the body, which is not a dictation box, so
   *  the press was dropped and the reader had to reach for the mic.
   *
   *  **What this is evidence for is the finish decision**: the bar's own take,
   *  before the record has echoed it, still counts as in flight. The takeover
   *  guard's live-take clause is `push-to-talk.test.ts`'s - here the bar line
   *  would let the press through on its own. */
  it('ends the bar take from the key with the caret on the page, while the card draws', async () => {
    vi.useFakeTimers();
    try {
      const harness = open({
        record: record({ pending_asks: [browserHandOffAsk()] }),
        dictation: true,
      });
      action('Open browser').click();
      await opened();
      flushSync();
      await startBarTake();
      expect(
        document.querySelector('.hf-ask .tc'),
        'precondition: the card replaces the line',
      ).not.toBeNull();
      expect(
        document.querySelector('.takeover-region textarea'),
        'precondition: no field holds the caret',
      ).toBeNull();
      (document.activeElement as HTMLElement | null)?.blur();
      expect(document.activeElement, 'precondition: the caret sits on the page').toBe(
        document.body,
      );

      key('ControlRight', 'keydown');
      key('ControlRight', 'keyup');
      settle();

      expect(
        commands(harness).at(-1),
        'the press ends the take rather than beginning one behind the page',
      ).toMatchObject({ dictate_stop: { key: SLOT, submit: true } });
      expect(
        commands(harness).filter((command) => 'dictate_stream' in command),
        'and no second take opens',
      ).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
  });

  /** **One press is one act.** The bar's line is a dictation box on the same
   *  page as the composer's, so a second registration hearing the same press
   *  would stop the take twice.
   *
   *  **The take here is the record's, which this page did not start**: each
   *  handler's finish goes to the socket rather than collapsing on one local
   *  capture's drain, so the stop count is the honest one a duplicate
   *  registration would move. */
  it('stops once from one press under the takeover', async () => {
    const harness = open({
      record: record({
        pending_asks: [browserHandOffAsk()],
        composer: { take: take(), notice: null, machine: null, bind: 'right_cmd', mode: 'toggle' },
      }),
      dictation: true,
    });
    action('Open browser').click();
    await opened();
    flushSync();

    key('ControlRight', 'keydown');
    key('ControlRight', 'keyup');

    expect(
      commands(harness).filter((command) => 'dictate_stop' in command),
      'the press stops the seat take exactly once',
    ).toHaveLength(1);
  });

  /** **A line the reader cannot close is not a door for the key.** While the
   *  page is still opening the bar draws no toggle, so a press that opened the
   *  note line there would leave words in a row with no way to shut it. */
  it('begins nothing while the page has no controls', async () => {
    let land: (answer: { profile: string; tab: number }) => void = () => {};
    vi.mocked(showBrowser).mockReturnValueOnce(
      new Promise((resolve) => {
        land = resolve;
      }),
    );
    const harness = open({
      record: record({ pending_asks: [browserHandOffAsk()] }),
      dictation: true,
    });
    action('Open browser').click();
    flushSync();
    expect(surface.phase, 'precondition: the page is still opening').toBe('opening');
    (document.activeElement as HTMLElement | null)?.blur();

    key('ControlRight', 'keydown');
    await opened();

    expect(commands(harness), 'the press opens no take under a page with no controls').toEqual([]);
    expect(
      document.querySelector('.takeover-region textarea'),
      'the note line stays drawn, but no take begins under a page with no controls',
    ).not.toBeNull();

    land({ profile: 'example', tab: 2 });
    await raised();
  });

  /** **The field comes back with the words and the keyboard with it.** A take
   *  lands its words in the line and the line's field returns; a reader who
   *  just dictated them is about to press Enter or type, and a keystroke on
   *  the body goes nowhere.
   *
   *  **The row is the record's phase, not this page's take.** A release leaves
   *  the record transcribing for a drain after the local capture has gone, so
   *  the field only returns when the record clears; the sequence below is the
   *  production one, a flush apart, because a focus keyed on the local take
   *  fired while the card was still drawn and never ran again. */
  it("gives the keyboard back to the bar's field when the take row clears", async () => {
    const harness = open({
      record: record({ pending_asks: [browserHandOffAsk()] }),
      dictation: true,
    });
    action('Open browser').click();
    await opened();
    flushSync();
    await startBarTake();

    // The release: the record shows the take transcribing while the local
    // capture is still ending.
    harness.page.record = record({
      pending_asks: [browserHandOffAsk()],
      composer: { take: take({ phase: 'transcribing' }), notice: null, machine: null },
    });
    flushSync();
    endTake(harness);
    flushSync();
    // **The record transcribes for a beat after the local end**, as a server
    // update does; the focus this page's own take queued has to have died
    // with the field by then, or the later clear finds nothing to drive it.
    await opened();
    expect(
      document.querySelector('.takeover-region textarea'),
      'the card still holds the line while the record transcribes',
    ).toBeNull();
    expect(
      document.activeElement,
      'and the keyboard is in the bar the takeover owns, not the field the card replaced',
    ).toBe(document.querySelector('.takeover-region'));

    // The record clears a flush later: the field returns with the words.
    harness.page.record = record({
      pending_asks: [browserHandOffAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'the words', truncated: false },
        machine: null,
      },
    });
    flushSync();

    const line = document.querySelector<HTMLTextAreaElement>('.takeover-region textarea');
    expect(line, "the line's field returns with the take's words").not.toBeNull();
    expect(line?.value, 'and it holds what was dictated').toBe('the words');
    await vi.waitFor(() =>
      expect(document.activeElement, 'the keyboard is in the field the words landed in').toBe(line),
    );
  });

  /** **A press whose release landed while the window was away is forgotten.**
   *  Without the reset the press stays on record, the next key is taken for a
   *  repeat, and the key looks dead. */
  it('begins again after a press whose release was lost', async () => {
    vi.useFakeTimers();
    try {
      const harness = open({
        record: record({
          pending_asks: [browserHandOffAsk()],
          composer: { take: null, notice: null, machine: null, bind: 'right_cmd', mode: 'toggle' },
        }),
        dictation: true,
      });
      action('Open browser').click();
      await opened();
      flushSync();

      key('ControlRight', 'keydown');
      await opened();
      expect(
        commands(harness).filter((command) => 'dictate_stream' in command),
        'the press began a take',
      ).toHaveLength(1);

      window.dispatchEvent(new Event('blur'));
      key('ControlRight', 'keydown');
      settle();

      expect(
        commands(harness).filter((command) => 'dictate_stop' in command),
        'the next press stops the take rather than being taken for a repeat',
      ).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
  });
});

/**
 * The list that opens over the box: five triggers, one popover shape.
 */
describe('the autocomplete', () => {
  it('opens over the box on the trigger the draft ends in, with the count it matched', () => {
    open({
      record: record({ slash_commands: [{ name: '/clear', description: 'Clear chat history' }] }),
    });
    type('/mod');

    expect(drawn(), 'the header names the list').toContain('commands');
    expect(
      [...document.querySelectorAll('.ac .it')].map((row) => row.textContent?.trim()),
      "forge's table is what it offers, matched on the description too",
    ).toEqual(['/mode Show / set session mode', '/model Show / set session model']);
    expect(document.querySelector('.ac .h .n')?.textContent, 'the header counts the matches').toBe(
      '2',
    );
  });

  it('marks the span the list matched on, and marks nothing when the query is empty', () => {
    open({ record: record({ subagents: [{ name: 'cli-version', description: 'settled 3m' }] }) });
    type('&cli');

    expect(
      document.querySelector('.ac .it .p em')?.textContent,
      'the match is the marked span',
    ).toBe('cli');
  });

  it('writes the picked row into the draft, replacing the token it opened on', () => {
    open({
      record: record({
        slash_commands: [{ name: '/clear', description: 'Clear chat history' }],
      }),
    });
    type('run /mo');
    expect(
      document.querySelector('.ac'),
      'a command is the whole draft while it is typed',
    ).toBeNull();

    type('/mo');
    const rows = [...document.querySelectorAll('.ac .it')];
    const model = rows.find((row) => row.textContent.includes('/model'));
    if (!(model instanceof HTMLElement)) throw new Error('the list offered no /model');
    model.click();
    flushSync();

    expect(field().value, 'the token is replaced and the caret is left to type on').toBe('/model ');
    expect(document.querySelector('.ac'), 'and the list closes behind the pick').toBeNull();
  });

  it('closes the list on escape, and leaves the typed token alone', () => {
    open({
      record: record({
        file_index: {
          entries: {
            'src/home.rs': {
              rel_path: 'src/home.rs',
              rel_path_lower: 'src/home.rs',
              basename_lower: 'home.rs',
              depth: 1,
            },
          },
        },
      }),
    });
    type('@hom');
    expect(document.querySelector('.ac'), 'the @ trigger opens the file list').not.toBeNull();

    press('Escape');

    expect(document.querySelector('.ac'), 'the list goes').toBeNull();
    expect(field().value, 'and what the reader typed stays').toBe('@hom');
  });

  it('wraps the mark to the last row of a long list from the field, and picks it', () => {
    // The acceptance case end to end through the keys a reader presses: more
    // than 200 candidates, ArrowUp from the first row wraps the mark over
    // `list.rows.length`, the popover points the field at the last row, and
    // Enter in the field writes it into the draft. The popover cases set the
    // mark as state; this one never reaches past the field.
    const catalogue = [
      ...Array.from({ length: 285 }, (_, n) => ({
        name: `/aaa-${String(n).padStart(3, '0')}`,
        description: '',
      })),
      { name: '/visualize', description: 'a self-contained visual explainer' },
    ];
    open({ record: record({ slash_commands: catalogue }) });
    type('/');

    // Forge's own eight rows lead; the catalogue's 286 follow, /visualize last.
    expect(
      document.querySelector('.ac .h .n')?.textContent,
      'the header counts the whole list, not a window',
    ).toBe('294');
    press('ArrowUp');

    const selected = document.querySelector('.ac .it.sel');
    expect(selected?.textContent, 'one key wraps the mark to the last-ranked row').toContain(
      '/visualize',
    );
    expect(
      field().getAttribute('aria-activedescendant'),
      'and the field itself names the row the key reached',
    ).toBe(selected?.id ?? 'none');

    press('Enter');
    expect(field().value, 'Enter in the field takes the last row into the draft').toBe(
      '/visualize ',
    );
  });
});

/**
 * Two clients on one seat, which is the phone and the desktop at once.
 *
 * The core arbitrates: a prompt is drawn from what the core reports and never
 * from a copy of the client's own, so an answer given anywhere is one the other
 * sees leave. Both halves are here - the dock closing on both, and the answer
 * carrying the option the core offered rather than one the client invented.
 */
describe('two clients on one seat', () => {
  /**
   * **A landing is this page's to place only when this page began a take, and
   * the arm it sets is spent by the landing it placed.** A take's landing is
   * the seat's, so it reaches every client reading that record: a client that
   * never began the take meets the words with no arm of its own, and one that
   * did begin a take must not ride a later landing with the spent arm (the maintainer,
   * live, 2026-10-15). Take news itself is unicast to its initiator, so these
   * guards are safety today rather than a live route - they are what the cases
   * here pin.
   */
  it('places a take on the client that began it, and never on the one that watched', async () => {
    const { one, other } = openBoth({ dictation: true });

    // The first client begins a take and abandons it: a cancelled take has no
    // notice coming, so the arm goes with it rather than standing for the next
    // landing - which, here, is another client's words.
    await beginTakeOn(0, one);
    const cancel = document.querySelectorAll('.tc button.x')[0];
    if (!(cancel instanceof HTMLElement)) throw new Error('the take card drew no cancel');
    cancel.click();
    flushSync();

    // The core's own end of an abandoned take: the record keeps nothing of it,
    // and no notice comes of a take nobody submitted.
    const gone = withNotice(null);
    one.page.record = gone;
    other.page.record = gone;
    flushSync();

    // The other client begins its own, and its landing reaches the seat.
    await beginTakeOn(1, other);
    const landed = withNotice(LANDED);
    one.page.record = landed;
    other.page.record = landed;
    flushSync();

    const [afterCancel, owned] = bothFields();
    expect(afterCancel?.value, "the cancelled take's client placed another client's words").toBe(
      '',
    );
    expect(owned?.value, 'the client that began the take places its own words').toBe(LANDED.text);

    // Round trip: the first client's own take lands, which spends its arm, and
    // then the other client's take lands - it must not ride the spent arm. The
    // fields are re-read at each landing: the box is remounted when a take
    // card takes its place, so a handle taken before one is a detached node.
    await beginTakeOn(0, one);
    const own = withNotice({ ...LANDED, text: 'and run the gate too' });
    one.page.record = own;
    other.page.record = own;
    flushSync();

    expect(bothFields()[0]?.value, 'the first client lands its own take').toBe(
      'and run the gate too',
    );

    await beginTakeOn(1, other);
    const theirs = withNotice({ ...LANDED, text: 'a third take' });
    one.page.record = theirs;
    other.page.record = theirs;
    flushSync();

    const [spent, third] = bothFields();
    expect(spent?.value, "a spent arm rode another client's take").toBe('and run the gate too');
    expect(third?.value, 'and the client that began that one places it').toBe(
      `${LANDED.text} a third take`,
    );
  });

  it('draws the same prompt on both, and the answer the core offered is what one sends', () => {
    const { shared, one, other } = openBoth();
    const asked = record({ pending_asks: [permissionAsk()] });
    one.page.record = asked;
    other.page.record = asked;
    flushSync();

    expect(document.querySelectorAll('.acts .btn'), 'both clients draw the prompt').toHaveLength(4);

    action('Allow once').click();
    flushSync();

    expect(shared.sent, "one answer went, and it is the core's own option").toEqual([
      {
        command: {
          respond_permission: {
            key: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
            tool_id: 'tu-1',
            outcome: {
              outcome: 'selected',
              option_id: 'opt-once',
              action: { kind: 'allow' },
            },
          },
        },
      },
    ]);
  });

  it('dismisses the dock on the other client when the core says the prompt is gone', () => {
    const { shared, one, other } = openBoth();
    const asked = record({ pending_asks: [permissionAsk()] });
    one.page.record = asked;
    other.page.record = asked;
    flushSync();

    action('Deny').click();
    flushSync();
    expect(shared.sent, 'the second client answered on its own').toHaveLength(1);

    // The core resolves once, and both pages re-read one prompt, so what the
    // other client draws is the read rather than anything this one told it.
    const gone = record();
    one.page.record = gone;
    other.page.record = gone;
    flushSync();

    expect(document.querySelectorAll('.opt'), 'the dock outlived the prompt').toHaveLength(0);
    expect(field(), 'and the box is back on both').toBeInstanceOf(HTMLTextAreaElement);
  });

  it('says why when the core refuses the answer', () => {
    const { shared, one } = openBoth();
    one.page.record = record({ pending_asks: [permissionAsk()] });
    flushSync();

    action('Allow once').click();
    flushSync();

    // The core dropped the answer - another device got there first - and the
    // prompt is still waiting, so the dock is still up and the refusal has to
    // be somewhere the reader can read it.
    shared.say({
      kind: 'error',
      what: 'dispatch',
      why: 'the prompt was already answered',
    });
    flushSync();

    expect(drawn(), 'the refusal was swallowed').toContain('the prompt was already answered');
  });
});

/**
 * The dictation panel, which the mic opens.
 *
 * The form follows the mockup rather than the view this client replaced: each
 * axis is a short exclusive set, so each is a row of chips. `dictation.test.ts`
 * pins what the axes and the hint ARE; this pins what the panel DOES with them.
 */
describe('the dictation panel', () => {
  /**
   * The axes and the input are the CLIENT's since capture moved here, so these
   * cases drive them through the storage a reload would read and through the
   * browser's own input list - never through the record, which carries the
   * core's set and nothing this page obeys.
   */
  const SEAT = subjectKey({ session: SLOT });

  /** What a previous session left for this seat, which the panel reads back. */
  function remember(axes: DictateAxes, device: string | null = null): void {
    rememberAxes(SEAT, axes);
    rememberDevice(SEAT, device);
  }

  afterEach(() => {
    // jsdom's storage outlives a test, and a stored axis would move the next
    // one's chips.
    rememberAxes(SEAT, null);
    rememberDevice(SEAT, null);
  });

  /** Let a walk of the inputs settle, which is a promise like the open. */
  async function settled(): Promise<void> {
    for (let turn = 0; turn < 4; turn += 1) await Promise.resolve();
    flushSync();
  }

  it('draws the dictation panel beside the body slot, outside the scroller', () => {
    opened();
    expect(document.querySelector('.pop'), 'the panel drew').not.toBeNull();
    expect(document.querySelector('.slot .pop'), 'the panel sits inside the body slot').toBeNull();
    expect(
      document.querySelector('.comp > .pop'),
      'the panel is the comp own child',
    ).not.toBeNull();
  });

  /** The panel, opened by holding the mic - a press is the trigger now. */
  function opened(over: Partial<ComposerProps> = {}, on?: Wire) {
    const harness = open({ dictation: true, ...over }, on);
    const mic = document.querySelector('.mic');
    if (!(mic instanceof HTMLElement)) throw new Error('the box drew no mic to open with');
    vi.useFakeTimers();
    try {
      mic.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
      vi.advanceTimersByTime(450);
      mic.dispatchEvent(new MouseEvent('pointerup', { bubbles: true }));
      // The click a browser sends after the release, which the swallow eats -
      // leaving it un-sent would linger the flag into a later case.
      mic.click();
    } finally {
      vi.useRealTimers();
    }
    flushSync();
    if (document.querySelector('.pop') === null) throw new Error('the hold drew no panel');
    return harness;
  }

  /** The words an element draws, with the markup's own whitespace collapsed. */
  function words(el: Element | null | undefined): string {
    return (el?.textContent ?? '').replace(/\s+/g, ' ').trim();
  }

  /**
   * Every chip a click can act on, with the axis it belongs to.
   *
   * Buttons only, and that is the assertion rather than an implementation
   * detail: the mode's chips are spans, because nothing in the core can set
   * one, and a mode drawn as a button would be a control nothing honours.
   */
  function chips(): { axis: string; label: string; on: boolean }[] {
    return [...document.querySelectorAll('.pop .ax')].flatMap((group) => {
      const axis = words(group.querySelector('.lbl'));
      return [...group.querySelectorAll('button.chip')].map((chip) => ({
        axis,
        label: words(chip),
        on: chip.classList.contains('on'),
      }));
    });
  }

  it('draws the value in force from what this client holds', () => {
    opened();
    expect(
      chips()
        .filter((chip) => chip.on)
        .map((chip) => chip.label),
      'with nothing stored the crate defaults stand, which is what the panel draws as unset',
    ).toEqual(['semi-formal', 'prose', 'plain text']);

    void unmount(app as Record<string, unknown>);
    app = null;
    document.body.innerHTML = '';
    remember({ ...DEFAULT_AXES, styling: 'casual', structure: 'lists' });
    opened();
    expect(
      chips()
        .filter((chip) => chip.on)
        .map((chip) => chip.label),
      'and a seat this client set is what it comes back to',
    ).toEqual(['casual', 'may bullet a list', 'plain text']);
  });

  /**
   * The greeting is where the defaults come from: `[dictate]`'s keys reach the
   * client beside mark, theme and font, and they are what the panel draws as
   * the unset state and what the reset row returns to.
   */
  it('draws the config defaults the greeting carried', () => {
    opened({}, wire({ ...DEFAULT_SETTINGS, dictate: { ...DEFAULT_AXES, styling: 'formal' } }));

    expect(
      chips()
        .filter((chip) => chip.on)
        .map((chip) => chip.label),
    ).toEqual(['formal', 'prose', 'plain text']);
    expect(
      [...document.querySelectorAll('.pop .lbl .src')].filter(
        (held) => held.textContent?.includes('this session') === true,
      ),
      'a value the config set is not a value this session moved',
    ).toHaveLength(0);
  });

  it('marks an axis this client moved off the config value, and only that one', () => {
    remember({ ...DEFAULT_AXES, styling: 'formal' });
    opened();

    // The mode and the input carry a source tag of their own - they come from
    // elsewhere than the axes - so the tag is read by its words rather than by
    // the class alone.
    const marked = [...document.querySelectorAll('.pop .lbl .src')]
      .filter((held) => held.textContent?.includes('this session') === true)
      .map((held) => words(held.parentElement));
    expect(marked, 'the source tag names the axis this client moved').toEqual([
      'VOICE · this session',
    ]);
  });

  it('sets one axis when a chip is clicked, and remembers it here', () => {
    const harness = opened();

    const chip = [...document.querySelectorAll('.pop .chip')].find(
      (held) => held.textContent?.trim() === 'casual',
    );
    if (!(chip instanceof HTMLElement)) throw new Error('the voice axis drew no casual chip');
    chip.click();
    flushSync();

    expect(
      chips()
        .filter((held) => held.on)
        .map((held) => held.label),
      'the chip is in force at once',
    ).toContain('casual');
    expect(axesFor(SEAT, DEFAULT_AXES).styling, 'and stored, so a reload comes back to it').toBe(
      'casual',
    );
    expect(harness.sent, "an axis is this client's: nothing crosses the socket for it").toEqual([]);
  });

  it('offers every voice option and stores semi-casual under its wire value', () => {
    const harness = opened();

    const voice = [...document.querySelectorAll('.pop .ax')].find(
      (group) => group.querySelector('.lbl')?.textContent?.includes('VOICE') === true,
    );
    if (voice === undefined) throw new Error('the panel drew no voice row');
    expect(
      [...voice.querySelectorAll('button.chip')].map((chip) => words(chip)),
      'every voice the axis carries is offered',
    ).toEqual(VOICE.map((option) => option.label));

    const semiCasual = VOICE.find((option) => option.value === 'semi_casual');
    if (semiCasual === undefined) throw new Error('the VOICE table carries no semi_casual option');
    const chip = [...voice.querySelectorAll('button.chip')].find(
      (held) => words(held) === semiCasual.label,
    );
    if (!(chip instanceof HTMLElement)) {
      throw new Error(`the voice axis drew no ${semiCasual.value} chip (${semiCasual.label})`);
    }
    chip.click();
    flushSync();
    expect(
      axesFor(SEAT, DEFAULT_AXES).styling,
      `${semiCasual.label} remembers its wire value`,
    ).toBe(semiCasual.value);
    expect(
      chips()
        .filter((held) => held.on)
        .map((held) => held.label),
      'the chosen chip draws in force',
    ).toContain(semiCasual.label);
    expect(harness.sent, "an axis is this client's: nothing crosses the socket for it").toEqual([]);

    const mode = [...document.querySelectorAll('.pop .ax')].find(
      (group) => group.querySelector('.lbl')?.textContent?.includes('MODE') === true,
    );
    if (mode === undefined) throw new Error('the panel drew no mode row');
    expect(
      [...mode.querySelectorAll('.chip')].map((chip) => words(chip)),
      'every mode is stated in the panel',
    ).toEqual(MODES.map((option) => option.label));
  });

  it('states the mode rather than offering it, because nothing can set it', () => {
    opened({
      record: record({
        composer: { take: null, notice: null, machine: null, mode: 'hold' },
      }),
    });

    const mode = [...document.querySelectorAll('.pop .ax')].find(
      (group) => group.querySelector('.lbl')?.textContent?.includes('MODE') === true,
    );
    if (mode === undefined) throw new Error('the panel drew no mode row');

    expect(
      mode.querySelectorAll('button'),
      'a mode chip would be a control nothing honours',
    ).toHaveLength(0);
    expect(mode.textContent, 'the value in force is stated').toContain('hold');
    expect(mode.textContent, 'with its rule under it').toContain('release transcribes');
    expect(mode.textContent, 'and where it comes from').toContain('forge.toml');
  });

  it('asks this machine for its inputs once, and picks one by its id', async () => {
    const walk = vi.mocked(inputs);
    walk.mockResolvedValueOnce([
      { id: 'mic-2', label: 'Shure SM7B' },
      { id: 'mic-9', label: 'MacBook Pro Microphone' },
    ]);
    const harness = opened();
    expect(document.querySelector('.pop .dev')?.textContent, 'nothing is picked yet').toContain(
      'System default',
    );

    const door = document.querySelector('.pop .dev');
    if (!(door instanceof HTMLElement)) throw new Error('the panel drew no device row');
    door.click();
    await settled();
    expect(walk, "one walk, which is the browser's own list").toHaveBeenCalledTimes(1);

    const row = [...document.querySelectorAll('.pop .drow')].find((held) =>
      held.textContent?.includes('MacBook Pro Microphone'),
    );
    if (!(row instanceof HTMLElement)) throw new Error('the list drew no second device');
    row.click();
    flushSync();

    expect(
      document.querySelector('.pop .dev')?.textContent,
      'the row names the input this seat records from',
    ).toContain('MacBook Pro Microphone');
    expect(deviceFor(SEAT), 'and the pick is remembered by its id, which is the identity').toBe(
      'mic-9',
    );
    expect(harness.sent, "the input is this machine's: nothing crosses the socket for it").toEqual(
      [],
    );
  });

  it('names the system default once a take has opened it, and keeps the list quiet', async () => {
    const walk = vi.mocked(inputs);
    walk.mockResolvedValueOnce([
      { id: 'mic-2', label: 'Shure SM7B' },
      { id: 'mic-9', label: 'MacBook Pro Microphone' },
    ]);
    localStorage.setItem(
      'forge.dictate.default',
      JSON.stringify({ id: 'mic-2', label: 'Shure SM7B' }),
    );
    try {
      opened();
      expect(
        document.querySelector('.pop .dev')?.textContent,
        'the row names what the default resolved to',
      ).toContain('Shure SM7B (system default)');

      const door = document.querySelector('.pop .dev');
      if (!(door instanceof HTMLElement)) throw new Error('the panel drew no device row');
      door.click();
      await settled();

      const device = [...document.querySelectorAll('.pop .ax')].find(
        (group) => group.querySelector('.lbl')?.textContent === 'INPUT DEVICE',
      );
      expect(device?.querySelector('.note'), 'a named list owes no explanation').toBeNull();
    } finally {
      localStorage.removeItem('forge.dictate.default');
    }
  });

  it('explains unnamed rows only while the list has any', async () => {
    const walk = vi.mocked(inputs);
    walk.mockResolvedValueOnce([{ id: 'mic-2', label: '' }]);
    opened();
    const door = document.querySelector('.pop .dev');
    if (!(door instanceof HTMLElement)) throw new Error('the panel drew no device row');
    door.click();
    await settled();

    const device = [...document.querySelectorAll('.pop .ax')].find(
      (group) => group.querySelector('.lbl')?.textContent === 'INPUT DEVICE',
    );
    expect(
      device?.querySelector('.note')?.textContent ?? '',
      'a list the browser would not name says why',
    ).toContain('names appear once this page has been allowed the microphone');
  });

  it('resets every axis and the input back to what the config set', () => {
    remember({ ...DEFAULT_AXES, styling: 'formal', context: 'email' }, 'mic-9');
    const harness = opened();
    expect(
      chips()
        .filter((chip) => chip.on)
        .map((chip) => chip.label),
      'the panel opens on what this client holds',
    ).toEqual(['formal', 'prose', 'email layout']);

    const reset = document.querySelector('.pop .rst');
    if (!(reset instanceof HTMLElement)) throw new Error('the panel drew no reset');
    reset.click();
    flushSync();

    expect(
      chips()
        .filter((chip) => chip.on)
        .map((chip) => chip.label),
      'the reset returns to the config defaults',
    ).toEqual(['semi-formal', 'prose', 'plain text']);
    expect(deviceFor(SEAT), 'and the input pick goes with them').toBeNull();
    expect(harness.sent, 'nothing crosses the socket for a reset either').toEqual([]);
  });

  it('advertises the bound key, and nothing when the binding is off', () => {
    opened({
      record: record({
        composer: { take: null, notice: null, machine: null, bind: 'left_cmd' },
      }),
    });
    expect(document.querySelector('.pop .hd')?.textContent).toContain('left to talk');

    void unmount(app as Record<string, unknown>);
    app = null;
    document.body.innerHTML = '';
    opened({
      record: record({
        composer: { take: null, notice: null, machine: null, bind: 'off' },
      }),
    });
    expect(
      document.querySelector('.pop .hd')?.textContent,
      'a hint naming a key that will never fire is worse than none',
    ).not.toContain('to talk');
  });

  it('closes on Escape, and gives the keyboard back to the field', () => {
    opened();
    expect(document.querySelector('.pop')).not.toBeNull();

    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    flushSync();

    expect(document.querySelector('.pop'), 'the panel takes the Escape it is open for').toBeNull();
    expect(document.activeElement, 'and the reader is typing again').toBe(field());
  });

  it('keeps the panel open when a modal dialog owns Escape', () => {
    opened();
    const modal = document.createElement('div');
    modal.setAttribute('role', 'dialog');
    modal.setAttribute('aria-modal', 'true');
    document.body.append(modal);
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    flushSync();
    expect(document.querySelector('.pop'), 'the panel closed behind the open modal').not.toBeNull();
  });

  it('hides on its own close, which is the way out a touch screen has', () => {
    opened();

    const x = document.querySelector('.pop .hd .x');
    if (!(x instanceof HTMLElement)) throw new Error('the panel drew no close');
    // The browser focuses what it activates: jsdom's click does not, and
    // without this the mount's own field focus answers the assertion below.
    x.focus();
    x.click();
    flushSync();

    expect(document.querySelector('.pop'), 'the close is the door out').toBeNull();
    expect(document.activeElement, 'the keyboard returns to the field').toBe(field());
  });

  /**
   * A walk that failed. The socket's own contract is explicit - the refusal is
   * rendered where the list would have been - so an empty list region and a
   * failed walk must not draw the same. This is the composer's own pattern for
   * a refused dispatch, one file over.
   */
  it('draws a failed walk in the list region rather than as an empty list', async () => {
    vi.mocked(inputs).mockRejectedValueOnce(new Error('nope'));
    opened();

    const door = document.querySelector('.pop .dev');
    if (!(door instanceof HTMLElement)) throw new Error('the panel drew no device row');
    door.click();
    await settled();

    const region = document.querySelector('.pop .list');
    expect(region?.textContent, 'the refusal is drawn where the list would be').toContain(
      'the inputs could not be listed',
    );
    expect(
      region?.textContent,
      'and a failed walk does not read as a walk that found nothing',
    ).not.toContain('No input devices found');
  });

  it('walks once however many times the row is clicked, and closes on the next', async () => {
    const walk = vi.mocked(inputs);
    walk.mockResolvedValue([{ id: 'mic-9', label: 'MacBook Pro Microphone' }]);
    opened();
    const door = document.querySelector('.pop .dev');
    if (!(door instanceof HTMLElement)) throw new Error('the panel drew no device row');

    // Three clicks before any answer: the walk asks the browser for its
    // devices, so only the first may leave the panel.
    door.click();
    door.click();
    door.click();
    await settled();
    expect(walk, 'the walk is the expensive part, so it is asked for once').toHaveBeenCalledTimes(
      1,
    );

    const again = document.querySelector('.pop .dev');
    if (!(again instanceof HTMLElement)) throw new Error('the row went with the list');
    again.click();
    flushSync();
    expect(document.querySelector('.pop .list'), 'a click collapses it again').toBeNull();

    again.click();
    await settled();
    expect(walk, 'and reopening asks for nothing a second time').toHaveBeenCalledTimes(1);
  });

  it('marks an input that is not there any more', async () => {
    remember(DEFAULT_AXES, 'walked-off-2');
    vi.mocked(inputs).mockResolvedValueOnce([{ id: 'mic-9', label: 'MacBook Pro Microphone' }]);
    opened();

    const door = document.querySelector('.pop .dev');
    if (!(door instanceof HTMLElement)) throw new Error('the panel drew no device row');
    door.click();
    await settled();

    const row = document.querySelector('.pop .dev');
    expect(row?.textContent, 'the absent input is named as absent').toContain('not present');
    expect(row?.classList.contains('missing'), 'and it is marked, not only worded').toBe(true);
  });

  /**
   * A measured rect on an element jsdom lays out nothing for.
   *
   * `clientTop`/`clientHeight` come with it because the panel hangs off the
   * host's padding box, which is what the CSS anchor measured against: a
   * borderless host, as every one of these is, has its border at zero and its
   * padding box the whole rect.
   */
  function rectAt(el: Element, top: number, bottom: number): void {
    Object.defineProperty(el, 'getBoundingClientRect', {
      configurable: true,
      value: () => ({
        top,
        bottom,
        height: bottom - top,
        left: 0,
        right: 0,
        width: 0,
        x: 0,
        y: top,
        toJSON: () => ({}),
      }),
    });
    Object.defineProperty(el, 'clientTop', { configurable: true, value: 0 });
    Object.defineProperty(el, 'clientHeight', { configurable: true, value: bottom - top });
  }

  /**
   * The cap follows the INPUT ROW, not the whole surface above it, and READS
   * what the row reports.
   *
   * A list opening above the field, or a take row landing above it, grows the
   * input row and lifts the panel with it - and a cap measured on mount would
   * stay where it was and cut the panel's own top off. jsdom has no
   * `ResizeObserver` and performs no layout, but it does not have to: the
   * rects are supplied as own properties on the composer's own elements, so
   * the component's calls answer what a browser would have measured, and the
   * callback a fake observer was handed is fired by hand.
   */
  it('caps the panel from the input row it hangs off', () => {
    const resize = watchResizes();
    try {
      opened();

      const pop = document.querySelector('.pop');
      const comp = document.querySelector('.comp');
      const box = document.querySelector('.comp .line');
      if (!(pop instanceof HTMLElement)) throw new Error('the panel drew nothing to cap');
      if (!(comp instanceof Element)) throw new Error('the composer drew no surface');
      if (!(box instanceof Element)) throw new Error('the composer drew no input row');

      rectAt(comp, 0, 500);
      rectAt(box, 380, 425);
      if (!resize.watches(box)) throw new Error('nothing watched the input row');
      resize.fire(box);
      flushSync();

      expect(pop.style.maxHeight, "the cap reads the row's top").toBe('368px');
      expect(pop.style.bottom, 'and the hang is held from the page foot').toBe('126px');
    } finally {
      resize.restore();
    }
  });

  /**
   * **A page update is not a new read.**
   *
   * The models subscription used to be made inside the effect that watches the
   * connection, and the page hands the panel its props again on every record
   * frame - so each one tore the subscription down and built it again. The
   * store goes with its last reader, so the subscribe that followed found no
   * snapshot, asked the server, and the panel drew "reading the models this
   * session runs..." for the round trip: measured in the dev client, a
   * one-frame flicker of the panel's model rows on every update (#2524). One
   * connection, one subscription.
   */
  it('reads the models once per connection, not once per page update', () => {
    const shared = wire();
    const asked: Subject[] = [];
    const subscribe = shared.connection.subscribe.bind(shared.connection);
    shared.connection.subscribe = (what) => {
      asked.push(what);
      return subscribe(what);
    };

    const harness = opened({}, shared);
    const models = (): number => asked.filter((what) => what === 'dictate_models').length;
    expect(models(), 'the panel asked for the models it draws').toBe(1);

    // The page hands the composer a new record, as a frame landing does.
    harness.page.record = record({ header: { turn_in_flight: true } });
    flushSync();

    expect(document.querySelector('.pop'), 'the panel closed on the page update').not.toBeNull();
    expect(models(), 'the page update tore the read down and asked again').toBe(1);

    // The read the panel kept is still LIVE: the record the subject is
    // answered with redraws its rows rather than leaving a subscription
    // nobody hears.
    harness.say({
      kind: 'snapshot',
      subject: 'dictate_models',
      ask: 1,
      version: 1,
      data: modelsWire,
    });
    flushSync();
    expect(document.body.textContent, 'the models record never reached the panel').toContain(
      'cohere-transcribe-03-2026-Q4_K_M.gguf',
    );
  });

  /**
   * **A turn's strip lane is above the input row, and the panel hangs off the
   * row, so the strip's comings and goings cannot reach it.**
   *
   * The surface carries the pinned strip, whose height moves with the turn: the
   * figures row appears at the start, the chips re-wrap, the row goes at the
   * end. Measured in the dev client (#2524), a panel anchored to the surface
   * jumped to a negative top - its header clipped - for one frame at every turn
   * start and dropped 25px for one at every turn end, and its cap shrank by the
   * strip's own height. Anchored to the input row, the strip growing 25px
   * upward moves the input row not at all, and the panel with it.
   */
  it("keeps its place while a turn's strip grows above the input row", () => {
    const resize = watchResizes();
    try {
      opened();

      const pop = document.querySelector('.pop');
      const comp = document.querySelector('.comp');
      const box = document.querySelector('.comp .line');
      if (!(pop instanceof HTMLElement)) throw new Error('the panel drew nothing to place');
      if (!(comp instanceof Element)) throw new Error('the composer drew no surface');
      if (!(box instanceof Element)) throw new Error('the composer drew no input row');

      // At rest on the page: the strip lane 74px deep, the input row 45px, the
      // page's foot at 608.
      rectAt(comp, 488, 608);
      rectAt(box, 562, 607);
      if (!resize.watches(box)) {
        throw new Error('nothing watched the panel');
      }
      resize.fire(box);
      flushSync();

      expect(pop.style.bottom, 'the panel hangs 6px above the input row').toBe('52px');
      expect(pop.style.maxHeight, 'capped by the room above the input row').toBe('550px');

      // A turn starts: the strip lane gains its figures row and the surface
      // grows 25px UPWARD. The input row and the page's foot hold still.
      rectAt(comp, 463, 608);
      resize.fire(box);
      flushSync();

      expect(document.querySelector('.pop'), 'the panel closed on the turn update').toBe(pop);
      expect(pop.style.bottom, 'the turn moved the panel off its row').toBe('52px');
      expect(pop.style.maxHeight, 'the turn re-capped the panel').toBe('550px');
    } finally {
      resize.restore();
    }
  });

  /**
   * **A prompt's dock taking the box is not the panel's row leaving for good.**
   *
   * The composer swaps `.box` for the dock when an ask lands, so the row the
   * panel hangs off is detached. A detached row's ResizeObserver fires once
   * more at 0x0, and measuring that wrote `bottom: hostBottom + 6;
   * max-height: 0`: the open panel collapsed under a prompt that had nothing
   * to do with it. The observation stops with the row and the place measured
   * last stands; the box that replaces the dock re-measures.
   */
  it('keeps its place when a dock takes the box', () => {
    const resize = watchResizes();
    try {
      const harness = opened();

      const pop = document.querySelector('.pop');
      const comp = document.querySelector('.comp');
      const box = document.querySelector('.comp .line');
      if (!(pop instanceof HTMLElement)) throw new Error('the panel drew nothing to place');
      if (!(comp instanceof Element)) throw new Error('the composer drew no surface');
      if (!(box instanceof Element)) throw new Error('the composer drew no input row');

      rectAt(comp, 488, 608);
      // A row that is detached measures 0x0, which is what the browser does.
      Object.defineProperty(box, 'getBoundingClientRect', {
        configurable: true,
        value: () =>
          box.isConnected
            ? {
                top: 562,
                bottom: 607,
                height: 45,
                left: 0,
                right: 0,
                width: 0,
                x: 0,
                y: 562,
                toJSON: () => ({}),
              }
            : {
                top: 0,
                bottom: 0,
                height: 0,
                left: 0,
                right: 0,
                width: 0,
                x: 0,
                y: 0,
                toJSON: () => ({}),
              },
      });
      if (!resize.watches(box)) {
        throw new Error('nothing watched the panel');
      }
      resize.fire(box);
      flushSync();
      expect(pop.style.bottom, 'the panel hangs 6px above the input row').toBe('52px');
      expect(pop.style.maxHeight, 'capped by the room above the input row').toBe('550px');

      // An ask lands: the dock takes the box's place and the row detaches.
      harness.page.record = record({ pending_asks: [permissionAsk()] });
      flushSync();
      expect(document.querySelector('.comp .line'), 'the dock did not take the box').toBeNull();
      expect(box.isConnected, 'the row is still attached').toBe(false);

      // The detached row's observer fires once more, as the browser does.
      resize.fireAll();
      flushSync();

      expect(document.querySelector('.pop'), 'the panel closed under the dock').not.toBeNull();
      expect(pop.style.bottom, 'the detached row re-placed the panel').toBe('52px');
      expect(pop.style.maxHeight, 'the detached row collapsed the panel').toBe('550px');

      // The ask clears and the composer's own box returns: a NEW row, which
      // must be measured rather than inheriting the place the old one left.
      harness.page.record = record();
      flushSync();
      const again = document.querySelector('.comp .line');
      if (!(again instanceof Element)) throw new Error('the box did not come back');
      rectAt(again, 550, 607);
      if (!resize.watches(again)) {
        throw new Error('nothing watched the row that returned');
      }
      resize.fire(again);
      flushSync();
      expect(pop.style.bottom, 'the row that returned did not re-measure the panel').toBe('64px');
      expect(pop.style.maxHeight, 'the room was never taken from the new row').toBe('538px');
    } finally {
      resize.restore();
    }
  });
});

/**
 * The dock's settled shape (2026-10-10): the queue leads, the last row is the
 * input, and the bar folds the question to itself.
 */
describe("the dock's settled shape", () => {
  /** Every command the composer sent, in order. */
  const commands = (harness: { sent: { command: Record<string, unknown> }[] }) =>
    harness.sent.map((entry) => entry.command);

  it('types through from an option: a printable character moves into the words and lands there', () => {
    // The ARIA practice's rule for a list beside an input, and the defect the
    // round was filed for: a reader who starts typing must not have to
    // discover the row first.
    const cases: Array<
      [
        string,
        unknown,
        string,
        string,
        (name: string, harness: ReturnType<typeof open>, notes: HTMLTextAreaElement) => void,
      ]
    > = [
      [
        'types through from an option: a printable character moves into the words and lands there',
        questionAsk(),
        'l',
        'the character did not take the caret into the words',
        (name, harness, notes) => {
          expect(notes.value, `${name}: and did not land there`).toBe('l');
          expect(commands(harness), `${name}: typing answers nothing`).toEqual([]);
        },
      ],
      [
        "lands the caret in a permission's words row on a typed character, riding the deny",
        permissionAsk(),
        'n',
        "typing did not land in the permission's words row",
        (name, _harness, notes) => {
          expect(notes.value, `${name}: and did not land there`).toBe('n');
          const deny = [...document.querySelectorAll('.dock .acts .btn')].find((button) =>
            button.textContent?.includes('Deny'),
          );
          expect(deny?.textContent, `${name}: the deny does not say the words ride it`).toContain(
            'with these words',
          );
        },
      ],
    ];
    for (const [name, ask, typed, caret, after] of cases) {
      const harness = open({ record: record({ pending_asks: [ask] }) });

      press(typed);

      const notes = dockNotes('no words row');
      expect(document.activeElement, `${name}: ${caret}`).toBe(notes);
      after(name, harness, notes);
      resetCase();
    }
  });

  it('leads the dock with the waiting count', () => {
    open({
      record: record({ pending_asks: [questionAsk()] }),
      seat: seatRead({ pendingDepth: 3 }),
    });

    const queue = document.querySelector('.dock .queue');
    expect(queue, 'the dock drew no queue line').not.toBeNull();
    const head = document.querySelector('.dock .d-head');
    if (!(queue instanceof HTMLElement) || head === null) return;
    expect(
      queue.compareDocumentPosition(head) & Node.DOCUMENT_POSITION_FOLLOWING,
      'the count does not lead the question',
    ).not.toBe(0);
    expect(queue.textContent, 'the count is not the one waiting behind').toContain(
      '2 more pending',
    );
  });

  it('folds the question to its bar, and the bar unwraps it', () => {
    open({
      record: record({ pending_asks: [questionAsk()] }),
      seat: seatRead({ pendingDepth: 2 }),
    });

    const chev = document.querySelector('.dock .chevb');
    if (!(chev instanceof HTMLElement)) throw new Error('the head drew no fold control');
    chev.click();
    flushSync();

    expect(document.querySelector('.dock .qbar'), 'no bar after folding').not.toBeNull();
    expect(document.querySelector('.dock .opts'), 'the options stayed under the bar').toBeNull();
    expect(document.querySelector('.dock .keys'), 'the keys stayed under the bar').toBeNull();
    expect(document.querySelector('.dock .qbar .cnt')?.textContent, 'the count left the bar').toBe(
      '+1',
    );
    expect(
      document.querySelector('.dock .qbar .chevc'),
      'the bar carries its own unfold glyph',
    ).not.toBeNull();
    expect(
      document.querySelector('.dock .queue'),
      'the pending line drew under the fold, where the bar carries the count instead',
    ).toBeNull();

    const bar = document.querySelector('.dock .qbar');
    if (!(bar instanceof HTMLElement)) throw new Error('no bar');
    bar.click();
    flushSync();

    expect(document.querySelector('.dock .qbar'), 'the bar did not unwrap').toBeNull();
    expect(document.querySelector('.dock .opts'), 'the options did not come back').not.toBeNull();
    expect(
      document.querySelector('.dock .queue'),
      'the pending line did not come back with the body',
    ).not.toBeNull();
  });

  it('folds every kind to its bar, and the bar unwraps it', () => {
    // **The body is one slot, so any ask gives it back.** A question, a
    // permission, a held post, a document hand-off and a browser hand-off all
    // fold to one line carrying the kind's mark and its subject.
    const cases = [
      ['question', questionAsk(), 'Pick the environments to deploy to.'],
      ['permission', permissionAsk(), 'Bash'],
      ['slack_draft', slackDraftAsk(), 'Acme'],
      ['document_hand_off', documentHandOffAsk(), '/proj/docs/plan.md'],
      ['browser_hand_off', browserHandOffAsk(), 'browser hand-off'],
      ['settings_write', settingsWriteAsk(), 'orgs.Default.projects.forge.max_threads'],
    ] as const;
    for (const [kind, ask, subject] of cases) {
      open({ record: record({ pending_asks: [ask] }) });
      const chev = document.querySelector<HTMLElement>('.dock .chevb');
      if (chev === null) throw new Error(`${kind} drew no fold control`);
      chev.click();
      flushSync();

      const bar = document.querySelector<HTMLElement>('.dock .qbar');
      expect(bar, `${kind} did not fold`).not.toBeNull();
      expect(bar?.querySelector('.ic'), `${kind}'s bar carries no mark`).not.toBeNull();
      expect(bar?.textContent, `${kind}'s bar lost its subject`).toContain(subject);

      bar?.click();
      flushSync();
      expect(document.querySelector('.dock .qbar'), `${kind} did not unwrap`).toBeNull();

      void unmount(app as Record<string, unknown>);
      app = null;
      document.body.innerHTML = '';
    }
  });

  it('keeps a refusal on the folded bar', () => {
    const harness = open({
      record: record({ pending_asks: [questionAsk('tu-q', { multi_select: false })] }),
    });
    options()[1]?.click();
    flushSync();
    harness.say({ kind: 'error', what: 'dispatch', why: 'the prompt was already answered' });
    flushSync();
    expect(
      document.querySelector('.dock .refusal'),
      'precondition: the refusal drew',
    ).not.toBeNull();

    const chev = document.querySelector<HTMLElement>('.dock .chevb');
    if (chev === null) throw new Error('the head drew no fold control');
    chev.click();
    flushSync();

    expect(document.querySelector('.dock .qbar'), 'precondition: folded').not.toBeNull();
    expect(
      document.querySelector('.dock .refusal')?.textContent,
      'the fold hid the reason the answer was refused',
    ).toContain('already answered');
  });

  it("swaps the ask for the reader's draft and back, keeping what they chose", () => {
    const harness = open();
    type('a draft');
    // The ask lands on a box that already holds words: the draft is the
    // reader's, and the ask takes the body.
    harness.page.record = record({ pending_asks: [questionAsk()] });
    flushSync();

    // A choice made in the ask before the swap: one row toggled, another marked.
    press(' ');
    press('ArrowDown');
    flushSync();
    const markedAt = () =>
      document.querySelector('.dock .opt[aria-selected="true"] .lbl')?.textContent;
    expect(
      document.querySelectorAll('.dock .box2.on'),
      'precondition: one row toggled',
    ).toHaveLength(1);
    expect(markedAt(), 'precondition: the second row is marked').toBe('Production');

    const chip = document.querySelector<HTMLElement>('[data-draft]');
    if (chip === null) throw new Error('the row drew no draft chip');
    expect(chip.textContent, 'the chip says how many lines').toContain('draft 1 line');
    chip.click();
    flushSync();

    expect(document.querySelector('.ask-body.covered'), 'the ask was not hidden').not.toBeNull();
    const field = document.querySelector<HTMLTextAreaElement>('.comp .line textarea');
    expect(field?.value, "the reader's draft did not come back").toBe('a draft');

    // **A frame is not a new prompt.** The record is replaced on every frame,
    // and the prompt with it; keyed on the object, the swap would clear under
    // the reader's caret on the next one.
    harness.page.record = record({ pending_asks: [questionAsk()] });
    flushSync();
    expect(
      document.querySelector('.ask-body.covered'),
      'a record frame cleared the swap',
    ).not.toBeNull();

    const back = document.querySelector<HTMLElement>('.live-row .live-door.att');
    if (back === null) throw new Error('the row drew no ask chip to go back with');
    back.click();
    flushSync();

    expect(document.querySelector('.ask-body.covered'), 'the ask did not come back').toBeNull();
    expect(
      document.querySelectorAll('.dock .box2.on'),
      'the toggled set was lost to the swap',
    ).toHaveLength(1);
    expect(markedAt(), 'the marked row was lost to the swap').toBe('Production');
  });

  it('lands a take begun in the draft under an ask in the draft, not the hidden dock', async () => {
    // **The draft has the body, so a take begun there is the draft's.** With
    // the ask parked and its chip showing the field, routing the words to the
    // dock would put them in a row the reader cannot see.
    const harness = open({ dictation: true });
    type('a draft');
    harness.page.record = record({ pending_asks: [questionAsk()] });
    flushSync();
    const chip = document.querySelector<HTMLElement>('[data-draft]');
    if (chip === null) throw new Error('the row drew no draft chip');
    chip.click();
    flushSync();
    expect(
      document.querySelector('.ask-body.covered'),
      'precondition: the draft has the body',
    ).not.toBeNull();
    expect(
      document.querySelector<HTMLTextAreaElement>('.comp .line textarea')?.value,
      'precondition: the field carries the draft',
    ).toBe('a draft');

    await beginTake(harness);
    harness.page.record = record({
      pending_asks: [questionAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'spoken words', truncated: false },
        machine: null,
      },
    });
    flushSync();

    expect(
      document.querySelector('.ask-body.covered'),
      'the swap cleared during the take',
    ).not.toBeNull();
    expect(
      document.querySelector('.comp .line'),
      'the field row is not the body after the landing',
    ).not.toBeNull();
    const field = document.querySelector<HTMLTextAreaElement>('.comp .line textarea');
    expect(field?.value ?? '', 'the words did not land in the draft').toContain('spoken words');
    const notes = document.querySelector<HTMLTextAreaElement>('.dock textarea.notes');
    expect(notes?.value ?? '', 'the words landed in the hidden dock').toBe('');
  });

  it('keeps the bar folded across a repaint of the same prompt', () => {
    // The record is replaced on every frame and on the session poll; the fold
    // is the reader's, keyed on the prompt, so a repaint must not re-expand it.
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });

    const chev = document.querySelector('.dock .chevb');
    if (!(chev instanceof HTMLElement)) throw new Error('the head drew no fold control');
    chev.click();
    flushSync();
    expect(document.querySelector('.dock .qbar'), 'precondition: folded').not.toBeNull();

    harness.page.record = record({ pending_asks: [questionAsk()] });
    flushSync();

    expect(document.querySelector('.dock .qbar'), 'a repaint re-expanded the bar').not.toBeNull();
  });

  it('swaps the keys line while the caret is in the words row', () => {
    open({ record: record({ pending_asks: [questionAsk()] }) });

    press('ArrowDown');
    press('ArrowDown');

    const keys = document.querySelector('.dock .keys')?.textContent ?? '';
    expect(keys, 'the keys line still reads as the list').toContain('send these words');
    expect(keys, 'and still promises submit').not.toContain('move');
  });

  it('hands the keyboard back when the prompt vanishes under the caret', () => {
    // Review Focus: answered from another view, refused, or replaced - the
    // caret must land somewhere real, never on the body.
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });

    press('ArrowDown');
    press('ArrowDown');
    const notes = document.querySelector('.dock .notes');
    expect(document.activeElement, 'precondition: the caret is in the words').toBe(notes);

    harness.page.record = record({ pending_asks: [] });
    flushSync();

    expect(document.querySelector('.dock'), 'the dock is gone').toBeNull();
    expect(document.activeElement, 'the caret fell to the body').not.toBe(document.body);
    expect(document.activeElement?.tagName, 'the caret did not land on the composer field').toBe(
      'TEXTAREA',
    );
  });

  it('draws no prompt for the seat being left', () => {
    // **The interregnum.** The page moves seats and hands over the new seat's
    // record only when its read lands; between the two, the record in hand is
    // the seat being LEFT's - and `owns` is the only thing stopping its prompt
    // drawing on the surface moved to.
    const other: SessionSlot = { org: 'Busytools', project: 'forge', label: 'thread' };
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });
    expect(document.querySelector('.dock'), 'precondition: the prompt draws').not.toBeNull();

    harness.page.slot = other;
    flushSync();
    expect(
      document.querySelector('.dock'),
      "the left seat's prompt drew on the seat moved to",
    ).toBeNull();

    harness.page.record = record({ slot: other, pending_asks: [questionAsk()] });
    flushSync();
    expect(
      document.querySelector('.dock'),
      "the moved-to seat's own prompt does not draw",
    ).not.toBeNull();
  });

  it('keeps the caret where the reader put it across a repaint', () => {
    // The docking effect is keyed on the prompt's identity, not the record
    // object, so a repaint of the SAME prompt must not hand the keyboard back
    // to the option list mid-sentence.
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });

    press('ArrowDown');
    press('ArrowDown');
    const notes = document.querySelector('.dock .notes');
    expect(document.activeElement, 'precondition: the caret is in the words row').toBe(notes);

    harness.page.record = record({ pending_asks: [questionAsk()] });
    flushSync();

    expect(document.activeElement, 'a repaint stole the caret back to the options').toBe(notes);
  });

  it('keeps a focused action across a repaint, which is what the keying is for', () => {
    // **The keying, discriminated.** The caret test above passes even if the
    // dock remounts and something re-focuses the list on arrival; an action
    // button has no re-focus to ride - a remount drops it to the body, so
    // this fails the moment the `{#key}` stops keying on the prompt's own
    // identity.
    const harness = open({ record: record({ pending_asks: [permissionAsk()] }) });

    const btn = document.querySelector('.dock .acts .btn');
    if (!(btn instanceof HTMLButtonElement)) throw new Error('the dock drew no actions');
    btn.focus();
    flushSync();
    expect(document.activeElement, 'precondition: an action holds the keyboard').toBe(btn);

    harness.page.record = record({ pending_asks: [permissionAsk()] });
    flushSync();

    expect(
      document.activeElement,
      'a repaint remounted the dock and dropped the focused action to the body',
    ).toBe(btn);
  });

  it('unfolds by keyboard without answering the marked row', () => {
    // **The accidental-answer defect**: the bar used to be a div with its own
    // key handler, so the Enter that unfolded ALSO reached the dock's handler
    // and answered the marked option. As a real button, the root's guard hands
    // it its keys.
    const harness = open({ record: record({ pending_asks: [questionAsk()] }) });

    const chev = document.querySelector('.dock .chevb');
    if (!(chev instanceof HTMLElement)) throw new Error('the head drew no fold control');
    chev.click();
    flushSync();
    const bar = document.querySelector('.dock .qbar');
    if (!(bar instanceof HTMLButtonElement)) throw new Error('the bar is not a button');
    expect(document.activeElement, 'the fold did not hand the keyboard to the bar').toBe(bar);

    bar.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    // Space is the browser's other activation key for a button, and it must
    // ride the same guard: reaching the dock's handler would toggle the marked
    // row on a question behind the fold, where nobody can see it.
    bar.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', bubbles: true }));
    flushSync();
    expect(commands(harness), 'Space answered the question').toEqual([]);
    expect(
      document.querySelector('.dock .qbar'),
      'Space unfolded behind the guard, or dropped the fold',
    ).not.toBeNull();

    bar.click();
    flushSync();

    expect(commands(harness), 'unfolding answered the question').toEqual([]);
    expect(document.querySelector('.dock .opts'), 'the body did not unfold').not.toBeNull();
    expect(
      [...document.querySelectorAll('.dock .box2')].map((box) => box.classList.contains('on')),
      'a Space rode the guard through and flipped a mark that was never seen',
    ).toEqual([false, false]);
  });
});

/**
 * One shape for every kind, approving first (the maintainer, 2026-10-10): a permission's
 * actions and a held post's verbs lead with the action that carries the
 * reader's intent forward, and the refusal sits last.
 */
describe('the approving action leads', () => {
  it("orders a permission's actions allow-always, allow-once, deny", () => {
    open({
      record: record({
        pending_asks: [
          permissionAsk('tu-1', {
            options: [
              {
                option_id: 'opt-once',
                name: 'Allow once',
                kind: 'allow',
                action: { kind: 'allow' },
              },
              { option_id: 'opt-deny', name: 'Deny', kind: 'deny', action: { kind: 'deny' } },
              {
                option_id: 'opt-always',
                name: 'Allow always',
                kind: 'allow',
                action: { kind: 'allow' },
              },
              {
                option_id: 'opt-notes',
                name: 'Tell the agent something else',
                kind: 'notes',
                action: { kind: 'deny' },
              },
            ],
          }),
        ],
      }),
    });

    const buttons = [...document.querySelectorAll('.dock .acts .btn')];
    const labels = buttons.map((button) => button.textContent?.trim());
    expect(labels, 'the approving action does not lead').toEqual([
      'Allow always',
      'Allow once',
      'Deny',
    ]);
    expect(
      buttons[0]?.classList.contains('p'),
      'the action that leads is not the one drawn primary',
    ).toBe(true);
  });

  it("orders a held post's verbs approve, send back, then do not post", () => {
    open({ record: record({ pending_asks: [slackDraftAsk()] }) });

    const labels = [...document.querySelectorAll('.dock .acts .btn')].map((button) =>
      button.textContent?.trim(),
    );
    expect(labels, 'the approved action leads and the refusal closes the row').toEqual([
      'Post',
      'Send back with feedback',
      'Do not post',
    ]);
  });
});

describe('the voice switch across a body swap', () => {
  it('does not send off while an ask holds the body', () => {
    const harness = open({ voice: true });
    const button = document.querySelector('.voice');
    if (!(button instanceof HTMLButtonElement)) throw new Error('the voice switch did not draw');
    button.click();
    flushSync();
    expect(harness.sent.some((sent) => 'voice_mode' in sent.command)).toBe(true);

    harness.page.record = record({ pending_asks: [permissionAsk()] });
    flushSync();

    expect(
      harness.sent.filter(
        (sent) =>
          'voice_mode' in sent.command && (sent.command.voice_mode as { on: boolean }).on === false,
      ),
      'no off is sent for the body swap',
    ).toEqual([]);
  });

  it('pauses the old seat when the seat changes, without telling the agent it stopped', () => {
    const harness = open({ voice: true });
    const button = document.querySelector('.voice');
    if (!(button instanceof HTMLButtonElement)) throw new Error('the voice switch did not draw');
    button.click();
    flushSync();

    harness.page.slot = { ...SLOT, project: 'other-project' };
    flushSync();

    const off = harness.sent.filter(
      (sent) =>
        'voice_mode' in sent.command && (sent.command.voice_mode as { on: boolean }).on === false,
    );
    expect(off, 'the old seat is told it is no longer heard').toHaveLength(1);
    expect(
      (off[0]?.command as { voice_mode: { explicit: boolean } }).voice_mode.explicit,
      'a seat change pauses; only the reader own off tells the agent it stopped',
    ).toBe(false);
  });
});

describe('dictation in the send-back box', () => {
  /**
   * **The send-back box is a dictation box.** Its words belong to the reader
   * who is correcting a held post, not to the composer behind the card: a take
   * begun there lands in the feedback field, and the words are copied so the
   * reader can carry them elsewhere.
   */
  it('lands a take in the send-back box and copies the words to the clipboard', async () => {
    const write = clipboard(() => Promise.resolve());
    const harness = open({ dictation: true, record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Send back with feedback').click();
    flushSync();

    const mic = sendBackMic();
    mic.click();
    flushSync();
    await opened();
    startTake(harness, 1);

    harness.say({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SLOT,
          outcome: { landed: { text: 'say staging, not prod', truncated: false } },
          generation: 1,
        },
      },
    });
    // The core's own word releases the take and the seat's record carries the
    // landing; the page is handed that record, as a re-render hands one over.
    harness.page.record = record({
      pending_asks: [slackDraftAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'say staging, not prod', truncated: false },
        machine: null,
      },
    });
    flushSync();

    expect(feedbackBox().value, 'the words land in the send-back box').toBe(
      'say staging, not prod',
    );
    expect(write, 'one write per landing').toHaveBeenCalledTimes(1);
    expect(write).toHaveBeenCalledWith('say staging, not prod');

    // The prompt is answered, so the composer's field returns. The words did
    // not go there: the send-back box was the target.
    harness.page.record = record({
      composer: { take: null, notice: null, machine: null },
    });
    flushSync();
    expect(field().value, 'the composer draft did not take the words').toBe('');
  });

  /**
   * **The key lands in the box holding the caret.** A take begun with the
   * push-to-talk key has no press on any box to name its destination, so the
   * box the reader's caret is in is the one it lands in: with the send-back
   * field open and holding the caret, the words are their feedback - not the
   * draft behind the card - exactly as a press on the box's own mic leaves
   * them.
   */
  it('lands a keyboard-started take in the open send-back box', async () => {
    const write = clipboard(() => Promise.resolve());
    const harness = open({ dictation: true, record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Send back with feedback').click();
    flushSync();
    expect(document.activeElement, 'the box holds the caret').toBe(feedbackBox());

    key('ControlRight', 'keydown');
    await opened();
    key('ControlRight', 'keyup');
    showTake(harness);
    endTake(harness);
    harness.page.record = record({
      pending_asks: [slackDraftAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'say staging, not prod', truncated: false },
        machine: null,
      },
    });
    flushSync();

    expect(feedbackBox().value, 'the words land in the send-back box').toBe(
      'say staging, not prod',
    );
    expect(write, 'and are copied once').toHaveBeenCalledTimes(1);
    expect(write).toHaveBeenCalledWith('say staging, not prod');
  });

  /**
   * **An open box claims a key take only while its field holds the caret.**
   * A reader who opened the box and then moved on to the card is not
   * dictating into it, so the words go to the composer's draft: the box being
   * open is not on its own enough to take them.
   */
  it('keeps a keyboard take in the composer when the open box does not hold the caret', async () => {
    const write = clipboard(() => Promise.resolve());
    const harness = open({ dictation: true, record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Send back with feedback').click();
    flushSync();
    const post = action('Post');
    post.focus();
    flushSync();
    expect(document.activeElement, 'the caret left the box').toBe(post);

    key('ControlRight', 'keydown');
    await opened();
    key('ControlRight', 'keyup');
    showTake(harness);
    endTake(harness);
    harness.page.record = record({
      pending_asks: [slackDraftAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'key words', truncated: false },
        machine: null,
      },
    });
    flushSync();

    // The prompt still holds the slot, so the composer's field is not drawn.
    expect(document.querySelector('[data-editor="composer"]')).toBeNull();
    harness.page.record = record({
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'key words', truncated: false },
        machine: null,
      },
    });
    flushSync();
    expect(field().value, 'the words were kept in the composer draft').toBe('key words');
    expect(write).toHaveBeenCalledWith('key words');
  });

  /**
   * A take begun in the send-back box whose field closes before the words land
   * keeps them in the composer's draft, which is the box the card leaves
   * behind. Nothing is lost.
   */
  it('falls back to the composer draft when the send-back box closes before landing', async () => {
    const write = clipboard(() => Promise.resolve());
    const harness = open({ dictation: true, record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Send back with feedback').click();
    flushSync();

    const mic = sendBackMic();
    mic.click();
    flushSync();
    await opened();
    startTake(harness, 1);

    // The prompt leaves the seat while the take still runs - the real way the
    // box closes under it, since Escape now belongs to the live take.
    harness.page.record = record();
    flushSync();
    expect(document.querySelector('.dock .sendback'), 'the field closed before landing').toBeNull();

    // The take still runs after its box closed - the core's own word ends it,
    // and the words land behind the card, in the composer's draft.
    harness.say({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SLOT,
          outcome: { landed: { text: 'kept words', truncated: false } },
          generation: 1,
        },
      },
    });
    flushSync();
    harness.page.record = record({
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'kept words', truncated: false },
        machine: null,
      },
    });
    flushSync();

    expect(field().value, 'the words were kept in the composer draft').toBe('kept words');
    expect(write).toHaveBeenCalledWith('kept words');
  });

  /**
   * **Escape belongs to the local take, not to the box it was pressed in.**
   * A send-back row draws its card from the page's own take before any
   * `dictate_started` record frame lands; Escape then cancels the take rather
   * than closing the box under it.
   */
  it('cancels a local take on Escape and leaves the send-back box open', async () => {
    const harness = open({ dictation: true, record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Send back with feedback').click();
    flushSync();
    const mic = sendBackMic();
    mic.click();
    flushSync();
    await opened();
    expect(
      document.querySelector('.dock .sendback .tc'),
      'precondition: the card holds the row from the local take',
    ).not.toBeNull();

    mic.focus();
    flushSync();
    (document.activeElement as HTMLElement | null)?.blur();
    flushSync();
    expect(document.activeElement, 'precondition: the caret sits on the page').toBe(document.body);
    press('Escape');

    expect(harness.sent.at(-1)?.command, 'Escape did not cancel the local take').toEqual({
      dictate_stop: { key: SLOT, submit: false },
    });
    expect(
      document.querySelector('.dock .sendback'),
      'Escape closed the send-back box under the running take',
    ).not.toBeNull();
    expect(
      document.querySelector('.dock .sendback .tc'),
      'the take card stayed after the cancel',
    ).toBeNull();
  });

  /**
   * **An answered draft takes the send-back box with it.** Posting or
   * declining while the take still runs unmounts the dock, so the words have
   * no box there to land in; they fall through to the composer's draft rather
   * than into state the next prompt clears.
   */
  it('falls back to the composer draft when the draft is answered while the take runs', async () => {
    const write = clipboard(() => Promise.resolve());
    const harness = open({ dictation: true, record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Send back with feedback').click();
    flushSync();

    const button = sendBackMic();
    button.click();
    flushSync();
    await opened();
    startTake(harness, 1);

    // The reader answers the draft before the take lands.
    action('Post').click();
    flushSync();
    expect(document.querySelector('.dock'), 'the dock went with the answer').toBeNull();

    // The core's own word ends the take, and the seat's record carries the
    // landing.
    harness.say({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SLOT,
          outcome: { landed: { text: 'answered mid-take', truncated: false } },
          generation: 1,
        },
      },
    });
    flushSync();
    // The landing arrives while the core still lists the answered draft, so
    // the prompt-key reset has not run yet and the send-back box's state is
    // still standing behind the unmounted dock.
    harness.page.record = record({
      pending_asks: [slackDraftAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'answered mid-take', truncated: false },
        machine: null,
      },
    });
    flushSync();
    // The answer settles and the ask leaves; the prompt-key reset clears the
    // send-back box's state.
    harness.page.record = record({
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'answered mid-take', truncated: false },
        machine: null,
      },
    });
    flushSync();

    expect(field().value, 'the words were kept in the composer draft').toBe('answered mid-take');
    expect(write).toHaveBeenCalledWith('answered mid-take');
  });

  /**
   * **The running take draws on the send-back row.** A reader who pressed its
   * mic sees the card where the words will land, the field stands down under
   * it, and the card's way out abandons the take.
   */
  it('draws the running take on the send-back row, and its cancel abandons it', async () => {
    const harness = open({ dictation: true, record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Send back with feedback').click();
    flushSync();
    expect(
      document.querySelector('.dock .sendback')?.classList.contains('on'),
      'the idle send-back row is not live',
    ).toBe(false);

    const button = sendBackMic();
    button.click();
    flushSync();
    await opened();
    showTake(harness);

    expect(
      document.querySelector('.dock .sendback .tc'),
      'the take draws where its words will land',
    ).not.toBeNull();
    expect(
      document.querySelector('.dock .sendback textarea'),
      'the card stands in the field while it runs',
    ).toBeNull();
    expect(
      document.querySelector('.dock .blip'),
      'the foot says nothing about the draft while the card holds the send-back row',
    ).toBeNull();

    // **The mic that started the take stays beside the card**, as it does on
    // every other row a take runs in; the card is not the whole row.
    const beside = document.querySelector('.dock .sendback .mic');
    expect(beside, 'the send-back row keeps the mic beside the card').not.toBeNull();
    expect(beside?.getAttribute('aria-label'), 'and says what its next press does').toBe(
      'stop dictating',
    );
    expect(
      document.querySelector('.dock .sendback')?.classList.contains('on'),
      'the row is live, which is what turns the mic orange',
    ).toBe(true);

    const stops = mic.held.stops;
    const close = document.querySelector('.dock .sendback .tc .x');
    if (!(close instanceof HTMLElement)) throw new Error('the take card drew no way out');
    close.click();
    flushSync();

    expect(harness.sent.at(-1)?.command, 'the stop goes out as an abandon').toEqual({
      dictate_stop: { key: SLOT, submit: false },
    });
    expect(mic.held.stops, 'and the microphone is let go of on this side too').toBe(stops + 1);
  });

  /**
   * **A cancelled take the record still draws does not re-claim the dock.**
   * The server's `dictate_ended` is the only frame that clears the record's
   * take, so between the cancel and that word the Slack draft's blip and
   * Escape hint must read the take as over: no blip, the hint falls back to
   * the decline, and a fresh take lights it again.
   */
  it('treats a cancelled send-back take as over until the record ends it', async () => {
    const harness = open({ dictation: true, record: record({ pending_asks: [slackDraftAsk()] }) });
    action('Send back with feedback').click();
    flushSync();
    const micButton = sendBackMic();
    micButton.click();
    flushSync();
    await opened();
    startTake(harness, 1);
    showTake(harness, { generation: 1 });
    expect(
      document.querySelector('.dock .sendback .tc'),
      'precondition: the send-back row draws the take card',
    ).not.toBeNull();
    expect(
      document.querySelector('.dock .blip'),
      'precondition: the open send-back row stands the blip down',
    ).toBeNull();
    const keys = () => document.querySelector('.dock .keys')?.textContent ?? '';

    const close = document.querySelector('.dock .sendback .tc .x');
    if (!(close instanceof HTMLElement)) throw new Error('the take card drew no way out');
    close.click();
    flushSync();
    expect(harness.sent.at(-1)?.command, 'precondition: the card abandons the take').toEqual({
      dictate_stop: { key: SLOT, submit: false },
    });
    expect(
      document.querySelector('.dock .blip'),
      'the dock drew its dictating blip for a cancelled take the record still shows',
    ).toBeNull();
    expect(keys(), 'the hint still promised Escape cancels a cancelled take').not.toContain(
      'cancels the take',
    );
    expect(keys(), 'the hint lost the decline after the cancel').toContain('Esc reject');

    harness.say({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SLOT,
          outcome: 'cancelled',
          generation: 1,
        },
      },
    });
    harness.page.record = record({
      pending_asks: [slackDraftAsk()],
      composer: { take: null, notice: null, machine: null },
    });
    flushSync();

    // A foreign record take drawn for another caller after the record cleared
    // is live again: the cancel reset with the take it belonged to.
    showTake(harness);
    expect(
      document.querySelector('.dock .blip'),
      'the dock did not take a foreign record take after ENDED_CANCELLED as live',
    ).not.toBeNull();
    expect(keys(), 'the hint did not offer cancelling the foreign take').toContain(
      'Esc cancels the take',
    );
    harness.page.record = record({
      pending_asks: [slackDraftAsk()],
      composer: { take: null, notice: null, machine: null },
    });
    flushSync();

    const again = sendBackMic();
    again.click();
    flushSync();
    await opened();
    expect(
      document.querySelector('.dock .sendback .tc'),
      'a fresh take did not draw its card after the cancel',
    ).not.toBeNull();
    expect(keys(), 'the fresh take did not restore the cancel hint').toContain(
      'Esc cancels the take',
    );
  });

  /**
   * **Escape abandons a send-back take once, and a cancelled take does not
   * claim the next Escape.** The first press cancels the local take; the
   * record's take outlives it until `dictate_ended`, and while it stands the
   * dock must not claim a second Escape or offer the cancel hint.
   */
  it('does not let a cancelled send-back take claim a second Escape', async () => {
    const harness = open({ dictation: true, record: record({ pending_asks: [slackDraftAsk()] }) });
    action('Send back with feedback').click();
    flushSync();
    sendBackMic().click();
    flushSync();
    await opened();
    showTake(harness, { generation: 1 });

    expect(document.activeElement, 'precondition: a control holds the keyboard').not.toBeNull();
    press('Escape');
    expect(harness.sent.at(-1)?.command, 'precondition: Escape abandons the take').toEqual({
      dictate_stop: { key: SLOT, submit: false },
    });
    expect(
      harness.sent.filter((entry) => 'dictate_stop' in entry.command),
      'one stop',
    ).toHaveLength(1);
    expect(
      document.querySelector('.dock .blip'),
      'the dock drew its blip for a cancelled take',
    ).toBeNull();
    const keys = () => document.querySelector('.dock .keys')?.textContent ?? '';
    expect(keys(), 'the hint still promised Escape cancels a cancelled take').not.toContain(
      'cancels the take',
    );

    const before = harness.sent.length;
    press('Escape');
    expect(
      harness.sent.filter((entry) => 'dictate_stop' in entry.command),
      'a second Escape sent the cancelled take another stop',
    ).toHaveLength(1);
    expect(
      harness.sent.filter((entry) => 'respond_slack_post' in entry.command),
      'a second Escape answered the parked draft',
    ).toHaveLength(0);
    expect(harness.sent.length, 'a second Escape sent something').toBe(before);
  });

  /**
   * **Only the send-back take lights the row.** A take begun from the
   * composer's own mic while the box is open must leave the send-back mic
   * dim: the origin is the guard, not the mere presence of a take. (A key
   * press with the caret in the send-back field is the box's own take, so it
   * does light the row - that path is the plan's.)
   */
  it('leaves the send-back row dark for a composer take', async () => {
    const harness = open({ dictation: true, record: record({ pending_asks: [slackDraftAsk()] }) });
    action('Send back with feedback').click();
    flushSync();
    const row = (): Element | null => document.querySelector('.dock .sendback');
    expect(row(), 'the send-back box is open').not.toBeNull();
    expect(row()?.classList.contains('on'), 'the idle row is not live').toBe(false);

    // The key with the caret nowhere in a box: this take's origin is the
    // composer, not the send-back field, so the send-back row stays dark.
    action('Post').focus();
    key('ControlRight', 'keydown');
    await opened();
    key('ControlRight', 'keyup');
    showTake(harness);
    flushSync();

    expect(row()?.classList.contains('on'), 'a composer take does not light it').toBe(false);
    endTake(harness, SLOT);
  });

  /** **The mic beside the card is the finish.** A press there submits the take
   *  exactly as the composer's own mic does; without it the card's x is the
   *  only way out and the words are lost. */
  it('finishes the take from the mic beside the send-back card', async () => {
    vi.useFakeTimers();
    try {
      const harness = open({
        dictation: true,
        record: record({ pending_asks: [slackDraftAsk()] }),
      });

      action('Send back with feedback').click();
      flushSync();
      const button = sendBackMic();
      button.click();
      await opened();
      showTake(harness);

      const beside = document.querySelector('.dock .sendback .mic');
      expect(beside, 'the take runs with the mic still on its row').not.toBeNull();
      expect(beside?.getAttribute('aria-label')).toBe('stop dictating');

      if (!(beside instanceof HTMLElement)) throw new Error('no mic to finish with');
      beside.click();
      settle();
      expect(harness.sent.at(-1)?.command, 'the second press submits the take').toMatchObject({
        dictate_stop: { key: SLOT, submit: true },
      });
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **The landing stands when the clipboard refuses the write.** A page over a
   * plain-http origin has no clipboard at all, and a live one can still refuse;
   * neither may cost the reader the words that just landed.
   */
  it('keeps the landing when the clipboard refuses the write', async () => {
    const write = clipboard(() => Promise.reject(new Error('refused')));
    const harness = open({ dictation: true });
    await beginTake(harness);
    harness.page.record = record({
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'still lands', truncated: false },
        machine: null,
      },
    });
    flushSync();

    expect(field().value, 'the words land').toBe('still lands');
    expect(write).toHaveBeenCalledWith('still lands');
  });

  /**
   * **The landing takes the shell's plugin, which is the path the desktop
   * needs and the one it did not have.** A Composer case that only stubs
   * `navigator.clipboard` stays green when the landing is reverted to the
   * browser's clipboard, because jsdom reports no shell and both the old code
   * and the helper then take the same stub.
   */
  it("copies the composer's landing through the shell's clipboard plugin", async () => {
    inShell(true);
    setPlatform(
      fakePlatform({
        copyText: (text) => tauriPlatform.copyText(text),
        openMic: async () => (await mic.open()) as MicSource,
      }),
    );
    const browserWrite = clipboard(() => Promise.resolve());
    const harness = open({ dictation: true });
    await beginTake(harness);
    harness.page.record = record({
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'fix the flaky test', truncated: false },
        machine: null,
      },
    });
    flushSync();

    await vi.waitFor(() => expect(pluginWrite).toHaveBeenCalledWith('fix the flaky test'));
    expect(
      browserWrite,
      'the shell path never touches the browser clipboard',
    ).not.toHaveBeenCalled();
  });

  /**
   * **The dock's words row still lands in its notes.** The send-back box is a
   * third destination, not a replacement for the dock's own row.
   */
  it("keeps the dock's words row landing in its notes", async () => {
    const write = clipboard(() => Promise.resolve());
    const harness = open({ dictation: true, record: record({ pending_asks: [questionAsk()] }) });
    await beginTake(harness);
    harness.page.record = record({
      pending_asks: [questionAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'the dock words', truncated: false },
        machine: null,
      },
    });
    flushSync();

    const dockBox = dockWordsRow();
    expect(dockBox.value, 'the words land in the dock').toBe('the dock words');
    expect(write).toHaveBeenCalledWith('the dock words');
  });

  /**
   * **A record hands the same landing over on every write.** The memory places
   * it once; a later read carrying the same words is the same landing, not a
   * second one, so the send-back box does not grow the words twice and the
   * clipboard is written once.
   */
  it('does not append or copy the same landing twice when the record hands it over again', async () => {
    const write = clipboard(() => Promise.resolve());
    const harness = open({ dictation: true, record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Send back with feedback').click();
    flushSync();

    const mic = sendBackMic();
    mic.click();
    flushSync();
    await opened();
    endTake(harness);

    const landed = { kind: 'landed', text: 'say staging, not prod', truncated: false };
    harness.page.record = record({
      pending_asks: [slackDraftAsk()],
      composer: { take: null, notice: landed, machine: null },
    });
    flushSync();

    expect(feedbackBox().value, 'the words land once').toBe('say staging, not prod');
    expect(write, 'and are copied once').toHaveBeenCalledTimes(1);

    // A later write re-hands the same landing. Its words are already here.
    harness.page.record = record({
      pending_asks: [slackDraftAsk()],
      composer: { take: null, notice: { ...landed }, machine: null },
    });
    flushSync();

    expect(feedbackBox().value, 'the words are not appended twice').toBe('say staging, not prod');
    expect(write, 'and not copied twice').toHaveBeenCalledTimes(1);
  });

  /**
   * **The send-back box belongs to the prompt.** A new held post is a new
   * prompt, so what was written for the last one does not come back in the box
   * that replaces it.
   */
  it('clears the send-back box when a new held post arrives', () => {
    const write = clipboard(() => Promise.resolve());
    const harness = open({ dictation: true, record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Send back with feedback').click();
    flushSync();
    writeFeedback('half a thought');

    expect(feedbackBox().value, 'the words are in the box').toBe('half a thought');

    // The next held post arrives, keyed by its own id, so the dock is a fresh
    // one and the send-back box must be shut and empty behind it.
    harness.page.record = record({
      pending_asks: [slackDraftAsk({ id: '0192e1c0-0000-7000-8000-000000000001' })],
    });
    flushSync();

    expect(
      document.querySelector('.dock .sendback'),
      'the send-back box did not survive the prompt it belonged to',
    ).toBeNull();

    action('Send back with feedback').click();
    flushSync();
    expect(feedbackBox().value, 'and it opens empty for the new post').toBe('');
    expect(write, 'no landing happened, so nothing was copied').not.toHaveBeenCalled();
  });

  /**
   * **A refused press leaves the box open, and the open box is what decides.**
   * The press never started a take, so it names no destination of its own; the
   * key take lands in the field the caret is in, which is the box the reader
   * was already writing in. Nothing the refused press left behind moves the
   * words, and the composer's draft keeps none of them.
   */
  it('routes a key take to the box a refused press left open', async () => {
    const write = clipboard(() => Promise.resolve());
    const harness = open({ dictation: true, record: record({ pending_asks: [slackDraftAsk()] }) });

    action('Send back with feedback').click();
    flushSync();

    const button = sendBackMic();
    mic.held.refuse = true;
    try {
      button.click();
      await opened();
      expect(drawn(), 'the refusal draws its line').toContain('the microphone was refused');
    } finally {
      mic.held.refuse = false;
    }
    expect(document.activeElement, 'the box still holds the caret').toBe(feedbackBox());

    // The reader tries the key instead.
    key('ControlRight', 'keydown');
    await opened();
    key('ControlRight', 'keyup');
    showTake(harness);
    endTake(harness);
    harness.page.record = record({
      pending_asks: [slackDraftAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'key words', truncated: false },
        machine: null,
      },
    });
    flushSync();

    expect(feedbackBox().value, 'the key took the words to the open box').toBe('key words');
    expect(write).toHaveBeenCalledWith('key words');
  });
});

/**
 * **Abandoning a take is a fact about that take, not the page.**
 *
 * A cancel ends a take at the core only when `dictate_ended` lands, so the
 * record keeps showing it until then. Every surface and every key path reads
 * the record through that take's identity: the cancelled take is masked, but
 * a different take (another seat's, or a fresh generation) is never suppressed.
 */
describe('abandoning a take the record still shows', () => {
  const composerMic = (): HTMLButtonElement => {
    const found = document.querySelector<HTMLButtonElement>('.comp .line .mic');
    if (found === null) throw new Error('the composer drew no mic');
    return found;
  };

  const streams = (harness: { sent: { command: Record<string, unknown> }[] }) =>
    harness.sent
      .filter((entry) => 'dictate_stream' in entry.command)
      .map((entry) => entry.command['dictate_stream'] as Record<string, unknown>);

  const stops = (harness: { sent: { command: Record<string, unknown> }[] }) =>
    harness.sent
      .filter((entry) => 'dictate_stop' in entry.command)
      .map((entry) => entry.command['dictate_stop'] as Record<string, unknown>);

  const band = (): HTMLElement => {
    const found = document.querySelector<HTMLElement>('.comp .surf');
    if (found === null) throw new Error('the composer drew no band');
    return found;
  };

  const cancelTurnStops = (harness: { sent: { command: Record<string, unknown> }[] }) =>
    harness.sent.filter((entry) => 'cancel' in entry.command);

  /**
   * **The card's way out masks the record take and frees the mic.** The field
   * comes back, the band stops saying rec or tr, the mic reads dictate again,
   * and pressing the mic starts a fresh take whose finish submits the NEW
   * take.
   */
  it('masks a cancelled composer take and lets the mic start a fresh one', async () => {
    vi.useFakeTimers();
    try {
      const harness = open({
        dictation: true,
        record: record({ header: { turn_in_flight: true } }),
      });
      composerMic().click();
      flushSync();
      await opened();
      harness.say({
        kind: 'update',
        update: { dictate_started: { key: SLOT, floor_db: -50, generation: 1 } },
      });
      flushSync();
      showTake(harness, { generation: 1 });
      flushSync();
      expect(document.querySelector('.comp .line .tc'), 'precondition: card draws').not.toBeNull();
      expect(band().classList.contains('rec'), 'precondition: band says rec').toBe(true);

      const close = document.querySelector<HTMLElement>('.comp .line .tc .x');
      if (close === null) throw new Error('the take card drew no way out');
      close.click();
      flushSync();

      expect(
        document.querySelector('.comp .line .tc'),
        'the card stayed after the cancel',
      ).toBeNull();
      expect(field(), 'the field did not come back').not.toBeNull();
      expect(band().classList.contains('rec'), 'the band still drew rec').toBe(false);
      expect(band().classList.contains('tr'), 'the band still drew tr').toBe(false);
      expect(composerMic().getAttribute('aria-label'), 'the mic still says stop').toBe('dictate');
      expect(stops(harness), 'one stop for the cancel').toEqual([{ key: SLOT, submit: false }]);

      // Pressing the mic starts a fresh take, not a finish of the abandoned one.
      composerMic().click();
      flushSync();
      await opened();
      expect(streams(harness), 'the press did not start a fresh take').toHaveLength(2);
      expect(streams(harness)[1], 'the second take named another seat').toMatchObject({
        key: SLOT,
      });

      // Finish the new take: its own submit goes out.
      composerMic().click();
      flushSync();
      settle();
      const submitted = stops(harness).filter((stop) => stop['submit'] === true);
      expect(submitted, 'the finish did not submit the new take').toHaveLength(1);
      expect(submitted[0], 'the finish did not submit the new take').toMatchObject({
        key: SLOT,
        submit: true,
      });
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **Escape cancels the take once, and a repeat does not fall through.** The
   * record take outlives the cancel until `dictate_ended`, so while it is
   * masked the key is consumed rather than stopping the running turn.
   */
  it('swallows a repeat Escape while a cancelled composer take is masked', async () => {
    const harness = open({
      dictation: true,
      record: record({ header: { turn_in_flight: true } }),
    });
    composerMic().click();
    flushSync();
    await opened();
    harness.say({
      kind: 'update',
      update: { dictate_started: { key: SLOT, floor_db: -50, generation: 1 } },
    });
    flushSync();
    showTake(harness, { generation: 1 });
    flushSync();
    (document.activeElement as HTMLElement | null)?.blur();
    flushSync();
    expect(document.activeElement, 'precondition: the caret sits on the page').toBe(document.body);

    press('Escape');
    expect(document.querySelector('.comp .line .tc'), 'Escape did not mask the card').toBeNull();
    expect(field(), 'the field did not come back').not.toBeNull();
    expect(composerMic().getAttribute('aria-label')).toBe('dictate');
    expect(stops(harness), 'Escape did not cancel the take once').toEqual([
      { key: SLOT, submit: false },
    ]);
    expect(cancelTurnStops(harness), 'Escape stopped the turn instead of the take').toHaveLength(0);

    press('Escape');
    expect(stops(harness), 'a repeat Escape sent a second stop').toHaveLength(1);
    expect(cancelTurnStops(harness), 'a repeat Escape fell through to the turn stop').toHaveLength(
      0,
    );
  });

  /**
   * **A cancelled local take keeps the generation its start frame named.**
   * A different generation on the same seat is a different take and draws,
   * rather than being read as the cancelled one for want of a number.
   */
  it('does not suppress a different generation after cancelling a local take', async () => {
    const harness = open({ dictation: true });
    composerMic().click();
    flushSync();
    await opened();
    harness.say({
      kind: 'update',
      update: { dictate_started: { key: SLOT, floor_db: -50, generation: 1 } },
    });
    flushSync();
    showTake(harness, { generation: 1 });
    flushSync();

    press('Escape');
    expect(document.querySelector('.comp .line .tc'), 'the cancelled take stayed drawn').toBeNull();

    harness.page.record = record({
      composer: { take: take({ generation: 2 }), notice: null, machine: null },
    });
    flushSync();
    expect(
      document.querySelector('.comp .line .tc'),
      'a different-generation take was suppressed as the cancelled one',
    ).not.toBeNull();
  });

  /**
   * **A cancel during opening keeps no older record generation.** The fresh
   * open starts over a masked record take, the reader cancels before its
   * start frame names a take, and the frame that names the cancelled take's
   * generation binds the mark to it: the cancelled take stays masked, and
   * its own cancelled end clears the mark for a later foreign take.
   */
  it('keeps a take cancelled during opening masked when its start frame arrives', async () => {
    const harness = open({
      dictation: true,
      record: record({
        header: { turn_in_flight: true },
        composer: { take: take({ generation: 1 }), notice: null, machine: null },
      }),
    });
    flushSync();
    expect(
      document.querySelector('.comp .line .tc'),
      'precondition: the record take draws',
    ).not.toBeNull();
    press('Escape');
    expect(
      document.querySelector('.comp .line .tc'),
      'precondition: the record take is masked',
    ).toBeNull();

    // A fresh press opens over the masked record take, and the reader cancels
    // it before its start frame names the take.
    composerMic().click();
    flushSync();
    await opened();
    press('Escape');

    // The cancelled open's own start frame names generation 2, and the record
    // draws that take: the cancelled take stays masked.
    harness.say({
      kind: 'update',
      update: { dictate_started: { key: SLOT, floor_db: -50, generation: 2 } },
    });
    showTake(harness, { generation: 2 });
    flushSync();
    expect(
      document.querySelector('.comp .line .tc'),
      'the cancelled take drew after its start frame named it',
    ).toBeNull();

    // Its matching cancelled end clears the mark, so a later foreign take
    // draws normally.
    harness.say({
      kind: 'update',
      update: {
        dictate_ended: { key: SLOT, outcome: 'cancelled', generation: 2, surface: 'composer' },
      },
    });
    flushSync();
    showTake(harness, { generation: 3 });
    flushSync();
    expect(
      document.querySelector('.comp .line .tc'),
      'a later foreign take was suppressed after the cancelled end',
    ).not.toBeNull();
  });

  /**
   * **A failed fresh capture leaves an older cancelled row masked.** The
   * reader cancels a record take, presses again, and the microphone refuses;
   * the known-generation mark keeps the old row suppressed, and Escape still
   * treats it as cancelled rather than stopping the running turn.
   */
  it('keeps an older cancelled row masked when a fresh capture fails', async () => {
    const harness = open({
      dictation: true,
      record: record({
        header: { turn_in_flight: true },
        composer: { take: take({ generation: 1 }), notice: null, machine: null },
      }),
    });
    flushSync();
    expect(
      document.querySelector('.comp .line .tc'),
      'precondition: the record take draws',
    ).not.toBeNull();
    press('Escape');
    expect(stops(harness), 'precondition: the record take was cancelled').toEqual([
      { key: SLOT, submit: false },
    ]);
    expect(document.querySelector('.comp .line .tc'), 'the cancelled take stayed drawn').toBeNull();

    mic.held.refuse = true;
    try {
      composerMic().click();
      await opened();
    } finally {
      mic.held.refuse = false;
    }
    expect(drawn(), 'the refused capture drew its line').toContain('the microphone was refused');
    expect(
      document.querySelector('.comp .line .tc'),
      'the failed fresh capture unmasked the older cancelled row',
    ).toBeNull();
    expect(composerMic().getAttribute('aria-label'), 'the mic reads the row as dictate').toBe(
      'dictate',
    );
    const before = stops(harness).length;
    press('Escape');
    expect(stops(harness), 'Escape treated the cancelled row as live').toHaveLength(before);
    expect(cancelTurnStops(harness), 'Escape stopped the turn instead').toHaveLength(0);

    // A different generation on the seat is a different take and draws.
    showTake(harness, { generation: 2 });
    flushSync();
    expect(
      document.querySelector('.comp .line .tc'),
      'a different-generation take was suppressed as the cancelled one',
    ).not.toBeNull();
  });

  /**
   * **A cancel during opening whose capture then fails leaves no mark.** The
   * later foreign record take on this connection draws normally and Escape
   * treats it as live again.
   */
  it('draws a foreign take after a cancel during opening whose capture failed', async () => {
    const harness = open({
      dictation: true,
      record: record({ header: { turn_in_flight: true } }),
    });
    mic.held.refuse = true;
    try {
      composerMic().click();
      flushSync();
      expect(streams(harness), 'precondition: the refused open sent no stream').toHaveLength(0);
      press('Escape');
      await opened();
    } finally {
      mic.held.refuse = false;
    }
    expect(drawn(), 'the refused capture drew its line').toContain('the microphone was refused');
    expect(stops(harness), 'a capture that never opened sent a stop').toHaveLength(0);

    harness.say({
      kind: 'update',
      update: { dictate_started: { key: SLOT, floor_db: -50, generation: 2 } },
    });
    flushSync();
    harness.page.record = record({
      header: { turn_in_flight: true },
      composer: { take: take({ generation: 2 }), notice: null, machine: null },
    });
    flushSync();
    expect(
      document.querySelector('.comp .line .tc'),
      'the foreign take was suppressed as the failed one',
    ).not.toBeNull();
    expect(
      composerMic().getAttribute('aria-label'),
      'the mic does not read the foreign take as live',
    ).toBe('stop dictating');
    expect(band().classList.contains('rec'), 'the band does not say rec for the foreign take').toBe(
      true,
    );

    press('Escape');
    expect(stops(harness), 'Escape did not cancel the foreign take').toEqual([
      { key: SLOT, submit: false },
    ]);
    expect(cancelTurnStops(harness), 'Escape stopped the turn instead').toHaveLength(0);
  });

  /**
   * **A fresh press clears an abandoned open's generation-less mark.** A
   * cancel during opening leaves a mark with no take number; the capture
   * releases before its start frame is heard, so the mark stays unnumbered
   * until the next press clears it and the fresh take draws.
   */
  it('clears a null-generation cancel mark on the next press', async () => {
    mic.held.gated = true;
    try {
      const harness = open({
        dictation: true,
        record: record({
          header: { turn_in_flight: true },
          composer: { take: take({ generation: 1 }), notice: null, machine: null },
        }),
      });
      flushSync();
      expect(
        document.querySelector('.comp .line .tc'),
        'precondition: the record take draws',
      ).not.toBeNull();
      // Cancel the record take so the next press opens a fresh capture.
      press('Escape');
      expect(
        document.querySelector('.comp .line .tc'),
        'precondition: the record take is masked',
      ).toBeNull();

      // The gated open is cancelled before its start frame names the take.
      composerMic().click();
      flushSync();
      expect(streams(harness), 'precondition: the gated open sent no stream').toHaveLength(0);
      press('Escape');

      // The capture opens and is cancelled at once; its own start frame is
      // never heard, so the mark stays unnumbered.
      mic.held.release?.();
      mic.held.release = null;
      await opened();
      harness.say({
        kind: 'update',
        update: { dictate_started: { key: SLOT, floor_db: -50, generation: 2 } },
      });
      flushSync();
      expect(
        document.querySelector('.comp .line .tc'),
        'the cancelled opening unmasked the record take',
      ).toBeNull();

      // A fresh press clears the unnumbered mark, and the new take draws.
      mic.held.gated = false;
      composerMic().click();
      flushSync();
      await opened();
      showTake(harness, { generation: 2 });
      flushSync();
      expect(
        document.querySelector('.comp .line .tc'),
        'the fresh take drew no card after the unnumbered mark was cleared',
      ).not.toBeNull();
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
    }
  });

  /**
   * **A record handed over from the seat being left is not this page's to
   * cancel.** The page moved to another seat while still holding the left
   * seat's record take sends no stop and sets no mark, so the record draws
   * normally on the return.
   */
  it("sends no stop and sets no mark when Escape lands on the seat being left's record", () => {
    const harness = open({
      dictation: true,
      record: record({
        header: { turn_in_flight: true },
        composer: { take: take({ generation: 1 }), notice: null, machine: null },
      }),
    });
    flushSync();
    harness.page.slot = ELSEWHERE;
    flushSync();

    press('Escape');
    expect(stops(harness), 'the left seat record was cancelled from another seat').toHaveLength(0);
    expect(cancelTurnStops(harness), 'Escape stopped the turn instead').toHaveLength(0);

    harness.page.slot = SLOT;
    flushSync();
    expect(
      document.querySelector('.comp .line .tc'),
      'the record take was masked after a cancel it never received',
    ).not.toBeNull();
  });

  /**
   * **The mark belongs to its seat and its generation.** A move to another
   * seat and back before `dictate_ended` keeps the cancelled take masked, and
   * a fresh generation on the same seat is not suppressed.
   */
  it('keeps a cancelled take suppressed across a seat switch until a new generation appears', () => {
    const harness = open({ dictation: true });
    harness.page.record = record({
      composer: { take: take({ generation: 1 }), notice: null, machine: null },
    });
    flushSync();
    expect(
      document.querySelector('.comp .line .tc'),
      'precondition: the record take draws',
    ).not.toBeNull();
    press('Escape');
    expect(stops(harness), 'precondition: the record take was cancelled').toEqual([
      { key: SLOT, submit: false },
    ]);
    expect(document.querySelector('.comp .line .tc'), 'the cancelled take stayed drawn').toBeNull();

    // Away to another seat and back before dictate_ended.
    harness.page.slot = ELSEWHERE;
    harness.page.record = record({
      slot: ELSEWHERE,
      composer: { take: null, notice: null, machine: null },
    });
    flushSync();
    harness.page.slot = SLOT;
    harness.page.record = record({
      slot: SLOT,
      composer: { take: take({ generation: 1 }), notice: null, machine: null },
    });
    flushSync();
    expect(
      document.querySelector('.comp .line .tc'),
      'returning to the seat let the cancelled take draw again',
    ).toBeNull();
    expect(field(), 'the field did not show on the return').not.toBeNull();

    // A fresh generation on this seat is a different take.
    harness.page.record = record({
      slot: SLOT,
      composer: { take: take({ generation: 2 }), notice: null, machine: null },
    });
    flushSync();
    expect(
      document.querySelector('.comp .line .tc'),
      'a different-generation take was suppressed as the cancelled one',
    ).not.toBeNull();
  });

  /**
   * **The dock agrees with the composer for a cancelled take behind a held
   * prompt**: no blip, and the key hint falls back to the prompt's own Escape.
   */
  it('keeps the dock quiet for a cancelled take behind a held prompt', () => {
    const harness = open({
      dictation: true,
      record: record({
        pending_asks: [slackDraftAsk()],
        header: { turn_in_flight: true },
        composer: { take: take({ generation: 1 }), notice: null, machine: null },
      }),
    });
    flushSync();
    const keys = () => document.querySelector('.dock .keys')?.textContent ?? '';
    expect(
      document.querySelector('.dock .blip'),
      'precondition: the dock says a take runs',
    ).not.toBeNull();
    expect(keys(), 'precondition: the hint names the take').toContain('cancels the take');

    press('Escape');
    expect(stops(harness), 'Escape did not cancel the record take').toEqual([
      { key: SLOT, submit: false },
    ]);
    expect(
      document.querySelector('.dock .blip'),
      'the dock blip stayed for a cancelled take',
    ).toBeNull();
    expect(keys(), 'the hint still promised a cancelled take cancels').not.toContain(
      'cancels the take',
    );
    expect(keys(), 'the hint lost its normal Escape').toContain('Esc reject');

    const before = harness.sent.length;
    press('Escape');
    expect(harness.sent.length, 'a repeat Escape sent something').toBe(before);
  });

  /**
   * **The core's cancelled end disarms the vault send-back destination and
   * its arm.** A foreign record take after it draws nothing there and a
   * foreign landing does not ride the arm the cancelled take left.
   */
  it('drops the vault send-back destination when the core cancels the take it armed', async () => {
    const harness = open({ dictation: true, record: record({ pending_asks: [vaultAsk()] }) });
    action('Send back with a note').click();
    flushSync();
    sendBackMic().click();
    flushSync();
    await opened();
    harness.say({
      kind: 'update',
      update: { dictate_started: { key: SLOT, floor_db: -50, generation: 1 } },
    });
    flushSync();
    showTake(harness, { generation: 1 });
    flushSync();
    expect(
      document.querySelector('.dock .sendback .tc'),
      'precondition: the vault card draws',
    ).not.toBeNull();

    harness.say({
      kind: 'update',
      update: {
        dictate_ended: { key: SLOT, outcome: 'cancelled', generation: 1, surface: 'composer' },
      },
    });
    flushSync();
    // **The destination goes the moment the cancelled end lands**, before the
    // record stops drawing the take: the vault card is gone at once and the
    // note field is back.
    expect(
      document.querySelector('.dock .sendback .tc'),
      'the cancelled card stayed until the record cleared the take',
    ).toBeNull();
    expect(
      document.querySelector('.dock .sendback textarea'),
      'the vault note field did not return when the take was cancelled',
    ).not.toBeNull();
    harness.page.record = record({
      pending_asks: [vaultAsk()],
      composer: { take: null, notice: null, machine: null },
    });
    flushSync();
    expect(
      document.querySelector('.dock .sendback .tc'),
      'the cancelled card stayed in the vault row',
    ).toBeNull();

    harness.page.record = record({
      pending_asks: [vaultAsk()],
      composer: { take: take({ generation: 2 }), notice: null, machine: null },
    });
    flushSync();
    const row = document.querySelector('.dock .sendback');
    expect(row?.classList.contains('on'), 'the foreign take lit the vault row').toBe(false);
    expect(row?.querySelector('.tc'), 'the foreign take drew in the vault row').toBeNull();
    expect(row?.querySelector('textarea'), 'the vault note field did not return').not.toBeNull();

    harness.page.record = record({
      pending_asks: [vaultAsk()],
      composer: {
        take: null,
        notice: {
          kind: 'landed',
          text: 'foreign words',
          truncated: false,
          generation: 2,
          surface: 'composer',
        },
        machine: null,
      },
    });
    flushSync();
    expect(
      document.querySelector<HTMLTextAreaElement>('.dock .sendback textarea')?.value ?? '',
      'a foreign landing rode the cancelled take arm',
    ).toBe('');
  });

  /**
   * **The dock's words row, send button and hint read the cancelled take as
   * gone**: the field returns with what the reader typed, the send button
   * appears for those notes, and the hint falls back to the prompt's own
   * Escape. A folded dock draws no words row with no take behind it.
   */
  it('returns the dock words row, send button and hint when a cancelled take leaves', async () => {
    const harness = open({
      dictation: true,
      record: record({ pending_asks: [questionAsk()] }),
    });
    const notes = dockNotesInput();
    notes.value = 'send these words';
    notes.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    const micButton = document.querySelector<HTMLElement>('.dock .qrow .mic');
    if (micButton === null) throw new Error('the dock words row drew no mic');
    micButton.click();
    flushSync();
    await opened();
    showTake(harness, { generation: 1 });
    flushSync();
    const keys = () => document.querySelector('.dock .keys')?.textContent ?? '';
    expect(
      document.querySelector('.dock .qrow .tc'),
      'precondition: the take draws on the words row',
    ).not.toBeNull();
    expect(
      document.querySelector('.dock .qrow textarea'),
      'precondition: the card stands in for the field',
    ).toBeNull();
    expect(
      document.querySelector('.dock .qrow .sendb'),
      'precondition: the send button stands down under the take',
    ).toBeNull();
    expect(keys(), 'precondition: the hint says Escape cancels the take').toContain(
      'cancels the take',
    );

    const close = document.querySelector<HTMLElement>('.dock .qrow .tc .x');
    if (close === null) throw new Error('the take card drew no way out');
    close.click();
    flushSync();

    expect(
      document.querySelector('.dock .qrow .tc'),
      'the card stayed after the cancel',
    ).toBeNull();
    const returned = dockNotesInput('the field did not return to the words row');
    expect(returned.value, 'the typed notes did not survive the cancel').toBe('send these words');
    expect(
      document.querySelector('.dock .qrow .sendb'),
      'the send button did not appear for the typed notes',
    ).not.toBeNull();
    expect(keys(), 'the hint still promised a cancelled take cancels').not.toContain(
      'cancels the take',
    );
    expect(keys(), 'the hint did not fall back to Esc reject').toContain('Esc reject');

    const chev = document.querySelector<HTMLElement>('.dock .chevb');
    if (chev === null) throw new Error('the question drew no fold control');
    chev.click();
    flushSync();
    expect(
      document.querySelector('.dock .qbar'),
      'precondition: the dock folded to its bar',
    ).not.toBeNull();
    expect(
      document.querySelector('.dock .qrow'),
      'the folded dock drew a words row with no take behind it',
    ).toBeNull();
  });

  /**
   * **A fresh dock take over the cancelled record take resets the cancel.**
   * The record still shows the abandoned take when the mic is pressed again;
   * the known-generation mark keeps the OLD card masked while the fresh
   * capture opens, and the new generation draws the new card.
   */
  it('draws a fresh dock take over a cancelled record take still shown', async () => {
    const harness = open({
      dictation: true,
      record: record({ pending_asks: [questionAsk()] }),
    });
    const micButton = (): HTMLElement => {
      const found = document.querySelector<HTMLElement>('.dock .qrow .mic');
      if (found === null) throw new Error('the dock words row drew no mic');
      return found;
    };
    micButton().click();
    flushSync();
    await opened();
    harness.say({
      kind: 'update',
      update: { dictate_started: { key: SLOT, floor_db: -50, generation: 1 } },
    });
    flushSync();
    showTake(harness, { generation: 1 });
    flushSync();
    expect(
      document.querySelector('.dock .qrow .tc'),
      'precondition: the record take draws on the words row',
    ).not.toBeNull();

    const close = document.querySelector<HTMLElement>('.dock .qrow .tc .x');
    if (close === null) throw new Error('the take card drew no way out');
    close.click();
    flushSync();
    expect(
      document.querySelector('.dock .qrow .tc'),
      'precondition: the cancel masked the record take',
    ).toBeNull();
    dockNotesInput('the field did not return after the cancel');

    // Press again while the record still shows the cancelled take.
    micButton().click();
    flushSync();
    await opened();

    expect(streams(harness), 'the press did not start a fresh take').toHaveLength(2);
    // The known-generation mark kept the OLD record card masked; the fresh
    // take's own generation has not arrived yet, so its card is not drawn.
    expect(
      document.querySelector('.dock .qrow .tc'),
      'the old cancelled record card drew under the fresh take',
    ).toBeNull();
    expect(
      document.querySelector('.dock .keys')?.textContent ?? '',
      'the hint claimed a masked old take while the fresh capture opened',
    ).not.toContain('cancels the take');

    // The fresh generation names itself; the record still shows the old take,
    // which stays masked.
    harness.say({
      kind: 'update',
      update: { dictate_started: { key: SLOT, floor_db: -50, generation: 2 } },
    });
    flushSync();
    expect(
      document.querySelector('.dock .qrow .tc'),
      'the fresh start frame let the old record card draw',
    ).toBeNull();

    // The record draws the fresh take: the new card and hint return.
    showTake(harness, { generation: 2 });
    flushSync();
    expect(
      document.querySelector('.dock .qrow .tc'),
      'the fresh take drew no card once its own generation arrived',
    ).not.toBeNull();
    expect(
      document.querySelector('.dock .keys')?.textContent ?? '',
      'the fresh take did not restore the cancel hint',
    ).toContain('cancels the take');
  });

  /**
   * **The cancelled identity resets when its take leaves the record.** A
   * cancelled end from another surface leaves the composer's mark standing;
   * the record clearing its take is what resets it, so a foreign record take
   * drawn afterwards is live.
   */
  it('draws a foreign record take after the record clears the cancelled take', () => {
    const harness = open({
      dictation: true,
      record: record({
        header: { turn_in_flight: true },
        composer: { take: take({ generation: 1 }), notice: null, machine: null },
      }),
    });
    flushSync();
    expect(
      document.querySelector('.comp .line .tc'),
      'precondition: the record take draws',
    ).not.toBeNull();
    press('Escape');
    expect(
      document.querySelector('.comp .line .tc'),
      'precondition: Escape cancels and masks the take',
    ).toBeNull();
    expect(stops(harness), 'precondition: the record take was cancelled').toEqual([
      { key: SLOT, submit: false },
    ]);

    harness.say({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SLOT,
          outcome: 'cancelled',
          generation: 1,
          surface: 'files',
        },
      },
    });
    harness.page.record = record({
      header: { turn_in_flight: true },
      composer: { take: null, notice: null, machine: null },
    });
    flushSync();
    expect(
      document.querySelector('.comp .line .tc'),
      'the cancelled take stayed masked after the record cleared',
    ).toBeNull();

    harness.page.record = record({
      header: { turn_in_flight: true },
      composer: { take: take(), notice: null, machine: null },
    });
    flushSync();
    expect(
      document.querySelector('.comp .line .tc'),
      'a foreign record take after the record cleared was suppressed as cancelled',
    ).not.toBeNull();
    expect(
      composerMic().getAttribute('aria-label'),
      'the mic does not read the foreign take as live',
    ).toBe('stop dictating');
    expect(band().classList.contains('rec'), 'the band does not say rec for the foreign take').toBe(
      true,
    );
  });

  /**
   * **Another seat's take never clears the cancelled mark.** A cancel on seat A
   * followed by a visit to seat B, whose record shows its own take, must keep
   * seat A's take masked on the return before `dictate_ended` lands.
   */
  it('keeps the cancelled mark across a visit to a seat showing a take', () => {
    const harness = open({
      dictation: true,
      record: record({
        composer: { take: take({ generation: 1 }), notice: null, machine: null },
      }),
    });
    flushSync();
    expect(
      document.querySelector('.comp .line .tc'),
      'precondition: the record take draws',
    ).not.toBeNull();
    press('Escape');
    expect(stops(harness), 'precondition: the record take was cancelled').toEqual([
      { key: SLOT, submit: false },
    ]);
    expect(document.querySelector('.comp .line .tc'), 'the cancelled take stayed drawn').toBeNull();

    // Away to another seat whose record shows a take of its own.
    harness.page.slot = ELSEWHERE;
    harness.page.record = record({
      slot: ELSEWHERE,
      composer: { take: take({ generation: 5 }), notice: null, machine: null },
    });
    flushSync();
    expect(
      document.querySelector('.comp .line .tc'),
      'another seat take was suppressed by seat A mark',
    ).not.toBeNull();

    // Back to the seat before its cancelled end.
    harness.page.slot = SLOT;
    harness.page.record = record({
      slot: SLOT,
      composer: { take: take({ generation: 1 }), notice: null, machine: null },
    });
    flushSync();
    expect(
      document.querySelector('.comp .line .tc'),
      'returning to the seat let the cancelled take draw again',
    ).toBeNull();
  });

  /**
   * **The older take's cancelled end is not the fresh take's.** A cancel
   * during a new vault take's opening that arrives before the record updates
   * leaves the fresh destination mark and its landing intact.
   */
  it('keeps a fresh vault take destination when an older cancelled end arrives', async () => {
    const harness = open({
      dictation: true,
      record: record({ pending_asks: [vaultAsk()] }),
    });
    action('Send back with a note').click();
    flushSync();
    sendBackMic().click();
    flushSync();
    await opened();
    harness.say({
      kind: 'update',
      update: { dictate_started: { key: SLOT, floor_db: -50, generation: 1 } },
    });
    flushSync();
    showTake(harness, { generation: 1 });
    flushSync();
    const firstClose = document.querySelector<HTMLElement>('.dock .sendback .tc .x');
    if (firstClose === null) throw new Error('the vault take card drew no way out');
    firstClose.click();
    flushSync();
    expect(stops(harness), 'precondition: the first take was cancelled').toHaveLength(1);

    // The reader presses the vault mic again while the record still shows the
    // cancelled take, and the fresh capture opens before any record update.
    sendBackMic().click();
    flushSync();
    await opened();
    expect(streams(harness), 'precondition: a fresh take opened').toHaveLength(2);

    // The first take's own cancelled end lands while the fresh take is live.
    harness.say({
      kind: 'update',
      update: {
        dictate_ended: { key: SLOT, outcome: 'cancelled', generation: 1, surface: 'composer' },
      },
    });
    flushSync();
    expect(
      document.querySelector('.dock .sendback .tc'),
      'the older cancelled end cancelled the fresh take destination',
    ).not.toBeNull();

    // The fresh take names itself, draws and lands in the pressed vault note.
    harness.say({
      kind: 'update',
      update: { dictate_started: { key: SLOT, floor_db: -50, generation: 2 } },
    });
    flushSync();
    showTake(harness, { generation: 2 });
    flushSync();
    expect(
      document.querySelector('.dock .sendback .tc'),
      'the fresh take did not draw its card after the stale end',
    ).not.toBeNull();

    harness.say({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SLOT,
          outcome: { landed: { text: 'the vault words', truncated: false } },
          generation: 2,
        },
      },
    });
    harness.page.record = record({
      pending_asks: [vaultAsk()],
      composer: {
        take: null,
        notice: {
          kind: 'landed',
          text: 'the vault words',
          truncated: false,
          generation: 2,
          surface: 'composer',
        },
        machine: null,
      },
    });
    flushSync();
    expect(
      document.querySelector<HTMLTextAreaElement>('.dock .sendback textarea')?.value ?? '',
      'the fresh take did not land in the pressed vault note',
    ).toBe('the vault words');
  });

  /**
   * **A stale end whose generation is known is not the fresh take's either.**
   * The fresh start frame has named its generation, and the older cancelled
   * frame differs, so the fresh destination mark survives it.
   */
  it('keeps a fresh vault take destination when a known older generation cancels', async () => {
    const harness = open({
      dictation: true,
      record: record({ pending_asks: [vaultAsk()] }),
    });
    action('Send back with a note').click();
    flushSync();
    sendBackMic().click();
    flushSync();
    await opened();
    harness.say({
      kind: 'update',
      update: { dictate_started: { key: SLOT, floor_db: -50, generation: 1 } },
    });
    flushSync();
    showTake(harness, { generation: 1 });
    flushSync();
    const firstClose = document.querySelector<HTMLElement>('.dock .sendback .tc .x');
    if (firstClose === null) throw new Error('the vault take card drew no way out');
    firstClose.click();
    flushSync();

    sendBackMic().click();
    flushSync();
    await opened();
    expect(streams(harness), 'precondition: a fresh take opened').toHaveLength(2);
    harness.say({
      kind: 'update',
      update: { dictate_started: { key: SLOT, floor_db: -50, generation: 2 } },
    });
    flushSync();

    harness.say({
      kind: 'update',
      update: {
        dictate_ended: { key: SLOT, outcome: 'cancelled', generation: 1, surface: 'composer' },
      },
    });
    flushSync();
    expect(
      document.querySelector('.dock .sendback .tc'),
      'the older generation cancelled the fresh take destination',
    ).not.toBeNull();

    showTake(harness, { generation: 2 });
    flushSync();
    expect(
      document.querySelector('.dock .sendback .tc'),
      'the fresh take did not draw its card after the stale known generation',
    ).not.toBeNull();
    harness.say({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SLOT,
          outcome: { landed: { text: 'the fresh words', truncated: false } },
          generation: 2,
        },
      },
    });
    harness.page.record = record({
      pending_asks: [vaultAsk()],
      composer: {
        take: null,
        notice: {
          kind: 'landed',
          text: 'the fresh words',
          truncated: false,
          generation: 2,
          surface: 'composer',
        },
        machine: null,
      },
    });
    flushSync();
    expect(
      document.querySelector<HTMLTextAreaElement>('.dock .sendback textarea')?.value ?? '',
      'the fresh take did not land in the pressed vault note',
    ).toBe('the fresh words');
  });

  /**
   * **A non-keyboard cancel callback over a masked take sends no second
   * stop.** The dock card's own cancel button, pressed again before the row
   * repaints, finds nothing left to end at the core - and the repeated
   * callback keeps the known-generation mark rather than downgrading it to a
   * mark that masks every generation on the seat.
   */
  it('sends no second stop when a dock cancel callback repeats over a masked take', async () => {
    const harness = open({
      dictation: true,
      record: record({ pending_asks: [questionAsk()] }),
    });
    const micButton = document.querySelector<HTMLElement>('.dock .qrow .mic');
    if (micButton === null) throw new Error('the dock words row drew no mic');
    micButton.click();
    flushSync();
    await opened();
    harness.say({
      kind: 'update',
      update: { dictate_started: { key: SLOT, floor_db: -50, generation: 1 } },
    });
    flushSync();
    showTake(harness, { generation: 1 });
    flushSync();
    const close = document.querySelector<HTMLElement>('.dock .qrow .tc .x');
    if (close === null) throw new Error('the take card drew no way out');
    close.click();
    close.click();
    flushSync();
    expect(stops(harness), 'a repeated card cancel sent a second stop').toHaveLength(1);
    expect(
      document.querySelector('.dock .qrow .tc'),
      'the cancelled take stayed drawn after the repeated cancel',
    ).toBeNull();

    // The repeated callback kept the mark's generation: a record take of
    // another generation is a different take and draws.
    showTake(harness, { generation: 2 });
    flushSync();
    expect(
      document.querySelector('.dock .qrow .tc'),
      'the repeated callback downgraded the mark and hid a foreign generation',
    ).not.toBeNull();
  });

  /**
   * **A kept cancel mark goes with the dropped fresh capture.** The fresh
   * take's capture is dropped by the socket, so the mark it carried is
   * cleared and the record's take - and a later foreign take - draw again.
   */
  it('clears a kept cancel mark when the fresh capture is dropped', async () => {
    const shared = wire();
    const harness = open(
      { dictation: true, record: record({ pending_asks: [questionAsk()] }) },
      shared,
    );
    const micButton = (): HTMLElement => {
      const found = document.querySelector<HTMLElement>('.dock .qrow .mic');
      if (found === null) throw new Error('the dock words row drew no mic');
      return found;
    };
    micButton().click();
    flushSync();
    await opened();
    harness.say({
      kind: 'update',
      update: { dictate_started: { key: SLOT, floor_db: -50, generation: 1 } },
    });
    flushSync();
    showTake(harness, { generation: 1 });
    flushSync();
    const close = document.querySelector<HTMLElement>('.dock .qrow .tc .x');
    if (close === null) throw new Error('the take card drew no way out');
    close.click();
    flushSync();
    expect(
      document.querySelector('.dock .qrow .tc'),
      'precondition: the cancel masked the record take',
    ).toBeNull();

    // A fresh take over the masked record keeps the known mark while the old
    // row stays suppressed.
    micButton().click();
    flushSync();
    await opened();
    expect(streams(harness), 'precondition: a fresh take opened').toHaveLength(2);
    expect(
      document.querySelector('.dock .qrow .tc'),
      'the old cancelled record card drew under the fresh open',
    ).toBeNull();

    // The socket drops the fresh capture: its mark goes with it, so the
    // record's take draws again and a later foreign take does too.
    shared.move('connecting');
    flushSync();
    expect(
      document.querySelector('.dock .qrow .tc'),
      'the kept mark outlived the dropped fresh capture',
    ).not.toBeNull();

    showTake(harness, { generation: 2 });
    expect(
      document.querySelector('.dock .qrow .tc'),
      'a foreign take drew no card after the drop',
    ).not.toBeNull();
  });
});

/**
 * **A send the transport could not carry is `not sent` on its own item.**
 *
 * The socket throws when nothing is open, and a transport whose write is
 * refused rejects instead: either way the words never left, and the pending
 * row the press posted is where they stay - with the reason and the retry -
 * rather than a line beside a box that held them.
 */
describe('a send the transport could not carry', () => {
  const WORDS = 'why are we not using ryot for games as well ?';
  const DOWN = 'the connection is down';

  it('keeps the words on their own row, refused, when the socket is not open', () => {
    const shared = wire();
    open({ record: record({ header: { turn_in_flight: true } }) }, shared);
    type(WORDS);
    shared.down = true;
    try {
      press('Enter');
    } finally {
      shared.down = false;
    }

    expect(echoAt(SLOT), 'the row carries the words that never left').toMatchObject({
      state: 'not_sent',
      words: WORDS,
      reason: DOWN,
    });
    expect(field().value, "and the box is the queue card's no longer").toBe('');
    expect(drawn(), 'the box draws no line of its own').not.toContain('Not sent');
  });

  it('marks the row refused when the crossing rejects', async () => {
    const shared = wire();
    open({ record: record({ header: { turn_in_flight: true } }) }, shared);
    type(WORDS);
    shared.dead = true;
    try {
      press('Enter');
      await vi.waitFor(() => expect(echoAt(SLOT)?.state).toBe('not_sent'));
    } finally {
      shared.dead = false;
    }

    // **The transport's own words, not the page's fallback.** A write the
    // shell refused on an open socket is not the closed-connection sentence
    // the throw path draws; the row names what actually happened.
    expect(echoAt(SLOT), 'the row keeps the words and names the reason').toMatchObject({
      words: WORDS,
      reason: 'the socket is closed',
    });
  });

  it('retires the refused row when the reader presses again', () => {
    const shared = wire();
    open({ record: record({ header: { turn_in_flight: true } }) }, shared);
    type(WORDS);
    shared.down = true;
    try {
      press('Enter');
    } finally {
      shared.down = false;
    }
    expect(echoAt(SLOT)?.state, 'precondition: the first press is refused').toBe('not_sent');

    type(`${WORDS} and one more thing`);
    press('Enter');

    expect(echoAt(SLOT), 'a new press is the one the pile draws').toMatchObject({
      state: 'sending',
      words: `${WORDS} and one more thing`,
    });
    expect(echoes.of(boxKey(SLOT)), 'and the refused row went with it').toHaveLength(1);
  });

  it('clears the words and posts the sending row once the crossing has answered', async () => {
    open();
    type(WORDS);
    press('Enter');
    await vi.waitFor(() => expect(echoAt(SLOT)?.state).toBe('sending'));
    expect(field().value, 'the words left the box').toBe('');
    expect(drawn(), 'and nothing claims they were not sent').not.toContain('Not sent');
  });

  it('posts the row only in the seat whose own send failed', () => {
    const down = wire();
    const up = wire();
    open({ record: record({ header: { turn_in_flight: true } }) }, down);
    second = mount(Harness, {
      target: document.body,
      props: {
        wire: up,
        initial: {
          slot: ELSEWHERE,
          record: record({ slot: ELSEWHERE, header: { turn_in_flight: true } }),
        },
        dictation: false,
      },
    });
    flushSync();

    const fields = Array.from(document.querySelectorAll('textarea'));
    if (fields[0] === undefined) throw new Error('both boxes must be drawn');
    fields[0].focus();
    type(WORDS);
    down.down = true;
    try {
      press('Enter');
    } finally {
      down.down = false;
    }

    expect(echoAt(SLOT)?.state, "the press's seat carries the refusal").toBe('not_sent');
    expect(echoAt(ELSEWHERE), "and the other seat's box has nothing").toBeUndefined();
  });

  it('lands the crossing on the seat it was pressed in', async () => {
    const shared = wire();
    const harness = open({ record: record({ header: { turn_in_flight: true } }) }, shared);
    type(WORDS);
    press('Enter');
    // The reader moves while the transport is still answering. On the shells
    // that answer through the IPC round trip, that is the whole window.
    harness.page.slot = ELSEWHERE;
    harness.page.record = record({ slot: ELSEWHERE, header: { turn_in_flight: true } });
    flushSync();
    await crossed();

    expect(echoAt(SLOT)?.words, "the row belongs to the press's seat").toBe(WORDS);
    expect(echoAt(ELSEWHERE), 'the seat moved to holds nothing').toBeUndefined();

    harness.page.slot = SLOT;
    harness.page.record = record({ header: { turn_in_flight: true } });
    flushSync();
    expect(field().value, "the press's own box is the one that cleared").toBe('');
  });

  it('draws a failed crossing on the item of the seat it was pressed in', async () => {
    const shared = wire();
    const harness = open({ record: record({ header: { turn_in_flight: true } }) }, shared);
    type(WORDS);
    shared.dead = true;
    press('Enter');
    harness.page.slot = ELSEWHERE;
    harness.page.record = record({ slot: ELSEWHERE, header: { turn_in_flight: true } });
    flushSync();
    shared.dead = false;
    await crossed();

    expect(echoAt(ELSEWHERE), 'the seat moved to has no item').toBeUndefined();
    expect(echoAt(SLOT), "the press's own item is the one refused").toMatchObject({
      state: 'not_sent',
      words: WORDS,
    });
  });

  it('skips a second press while the first is still crossing', async () => {
    const shared = wire();
    const harness = open({ record: record({ header: { turn_in_flight: true } }) }, shared);
    type(WORDS);
    press('Enter');
    press('Enter');
    await crossed();

    expect(harness.sent, 'one press is one prompt').toHaveLength(1);
    expect(field().value, 'and the box still clears once').toBe('');
  });

  it('keeps the words typed while the frame was crossing', async () => {
    open();
    type(WORDS);
    press('Enter');
    // The reader keeps writing while the transport answers: those words are
    // not the send's to take.
    type(`${WORDS} and one more thing`);
    await crossed();

    expect(field().value, 'the later typing survives the crossing').toBe(
      `${WORDS} and one more thing`,
    );
  });
});

/**
 * The images a draft carries.
 *
 * A pasted image is part of the draft: it draws as a chip on the body's own
 * row, every state named, and it rides the prompt's `attachments` when the
 * box sends. The bounds are the server's own - the mimes it validates, the
 * API's 5 MB an image, the server's 16 MiB inbound message the whole command
 * has to fit under, and a small count for one prompt - and every refusal is
 * named where the reader can see it.
 */
describe('the images a draft carries', () => {
  /** A pasted file, as the clipboard hands one over. */
  const fileOf = (type: string, bytes: Uint8Array, name = 'shot.png', size = bytes.length) => ({
    name,
    type,
    size,
    arrayBuffer: () => Promise.resolve(bytes.buffer.slice(0)),
  });

  /** A paste whose bytes the case settles itself, for the reading window. */
  const heldFile = (type: string, bytes: Uint8Array, name = 'slow.png') => {
    let release!: (buffer: ArrayBuffer) => void;
    const file = {
      name,
      type,
      size: bytes.length,
      arrayBuffer: () =>
        new Promise<ArrayBuffer>((resolve) => {
          release = resolve;
        }),
    };
    return { file, release: (buffer: ArrayBuffer) => release(buffer) };
  };

  /** Paste into the box, as the browser delivers the event. */
  function paste(...files: ReturnType<typeof fileOf>[]): Event {
    const event = new Event('paste', { bubbles: true, cancelable: true });
    Object.defineProperty(event, 'clipboardData', {
      value: {
        items: files.map((file) => ({ kind: 'file', type: file.type, getAsFile: () => file })),
      },
    });
    field().dispatchEvent(event);
    flushSync();
    return event;
  }

  /** Let a paste's read settle: the bytes come off the clipboard as a promise. */
  async function read(): Promise<void> {
    for (let turn = 0; turn < 6; turn += 1) await Promise.resolve();
    flushSync();
  }

  const chips = () => document.querySelectorAll('.comp .paste');

  it('pastes an image into a chip and sends it as the wire attachment', async () => {
    const harness = open();
    paste(fileOf('image/png', new Uint8Array([104, 105])));
    expect(drawn(), 'the chip reads while the bytes are coming').toContain('reading');
    await read();
    expect(chips(), 'one chip, once the image is ready').toHaveLength(1);
    const thumb = document.querySelector('.comp .paste img');
    expect(thumb?.getAttribute('src'), 'the thumbnail comes from the payload itself').toBe(
      'data:image/png;base64,aGk=',
    );
    expect(drawn(), 'the chip names the image').toContain('shot.png');
    expect(drawn(), 'and states its size').toContain('2 B');

    type('look at this');
    press('Enter');
    await crossed();

    const [sent] = harness.sent;
    const under = sent?.command['prompt_under'] ?? {};
    expect(under['text']).toBe('look at this');
    expect(under['attachments'], 'the image rides the prompt').toEqual([
      { data: 'aGk=', mime_type: 'image/png' },
    ]);
    expect(chips(), 'and the chip row clears with the send').toHaveLength(0);
  });

  it('stands the send down while an image is still being read', async () => {
    const harness = open();
    const { file, release } = heldFile('image/png', new Uint8Array([104, 105]));
    paste(file);
    type('look at this');

    expect(document.querySelector('.comp .send'), 'no send control over a read').toBeNull();
    press('Enter');
    await crossed();
    expect(harness.sent, 'and the press is not swallowed into a words-only send').toHaveLength(0);

    release(new Uint8Array([104, 105]).buffer);
    await read();
    expect(document.querySelector('.comp .send'), 'the send returns with the image').not.toBeNull();
    press('Enter');
    await crossed();
    const under = harness.sent[0]?.command['prompt_under'] ?? {};
    expect(under['attachments'], 'and now the image rides it').toEqual([
      { data: 'aGk=', mime_type: 'image/png' },
    ]);
  });

  it('sends an image with no words beside it', async () => {
    const harness = open();
    paste(fileOf('image/png', new Uint8Array([104, 105])));
    await read();
    press('Enter');
    await crossed();

    const under = harness.sent[0]?.command['prompt_under'] ?? {};
    expect(under['text'], 'an image alone is a prompt').toBe('');
    expect(under['attachments']).toEqual([{ data: 'aGk=', mime_type: 'image/png' }]);
  });

  it('keeps the words a clipboard carries beside an image', async () => {
    open();
    const event = new Event('paste', { bubbles: true, cancelable: true });
    Object.defineProperty(event, 'clipboardData', {
      value: {
        items: [
          { kind: 'string', type: 'text/plain', getAsFile: () => null },
          {
            kind: 'file',
            type: 'image/png',
            getAsFile: () => fileOf('image/png', new Uint8Array([104, 105])),
          },
        ],
      },
    });
    field().dispatchEvent(event);
    flushSync();

    expect(event.defaultPrevented, 'the field inserts the words itself').toBe(false);
    await read();
    expect(chips(), 'and the image still becomes a chip').toHaveLength(1);
  });

  it('leaves a plain text paste to the browser', () => {
    open();
    const event = new Event('paste', { bubbles: true, cancelable: true });
    Object.defineProperty(event, 'clipboardData', {
      value: { items: [{ kind: 'string', type: 'text/plain', getAsFile: () => null }] },
    });
    field().dispatchEvent(event);
    flushSync();

    expect(event.defaultPrevented, "a text paste is the field's own").toBe(false);
    expect(chips(), 'and adds no chip').toHaveLength(0);
  });

  it('refuses an oversize paste on its chip, and sends nothing of it', async () => {
    const harness = open();
    paste(fileOf('image/png', new Uint8Array([1]), 'huge.png', MAX_IMAGE_BYTES + 1));
    await read();

    expect(document.querySelector('.comp .paste img'), 'no thumbnail').toBeNull();
    expect(drawn(), 'the chip names the reason and the bound').toContain(
      'Weighs 5.1 MB; the most is 5 MB.',
    );
    type('words still go');
    press('Enter');
    await crossed();

    const under = harness.sent[0]?.command['prompt_under'] ?? {};
    expect(under['attachments'], 'the refused image never rides').toEqual([]);
    expect(chips(), 'and the prompt took the failed chip with it').toHaveLength(0);
  });

  it('refuses an unsupported type by name', async () => {
    open();
    paste(fileOf('image/bmp', new Uint8Array([1, 2, 3])));
    await read();

    expect(drawn()).toContain('Unsupported image type "image/bmp"');
  });

  it('bounds how many images one prompt carries', async () => {
    open();
    paste(...Array.from({ length: 5 }, (_, at) => fileOf('image/png', new Uint8Array([at + 1]))));
    await read();

    expect(chips(), 'four fit, and the fifth is refused').toHaveLength(4);
    expect(drawn(), 'and the refusal names the bound and the paste').toContain(
      'Only 4 images fit in one prompt; shot.png was not added.',
    );
    expect(
      document.querySelector('.comp .notice[role="status"]'),
      'the line is a live region, so it is announced and not only drawn',
    ).not.toBeNull();
  });

  it('returns the keyboard to the field when a chip is removed by keyboard', async () => {
    open();
    paste(fileOf('image/png', new Uint8Array([104, 105])));
    await read();
    const button = document.querySelector<HTMLButtonElement>('.comp .paste button');
    button?.focus();
    button?.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, detail: 0 }));
    flushSync();

    expect(chips(), 'the chip and its button are gone').toHaveLength(0);
    expect(document.activeElement, 'the field takes the keyboard back').toBe(field());
  });

  it('keeps the images when the send never crossed, and says the retry is words alone', async () => {
    const cases: Array<{ name: string; fail: 'down' | 'dead'; chips: string; line: string }> = [
      {
        name: 'keeps the images when the send never crossed, and says the retry is words alone',
        fail: 'down',
        chips: 'the images stay in the box for the next press',
        line: 'and the line says what the pile retry sends',
      },
      {
        // The desktop shell refuses a write on an open socket by rejecting, not
        // throwing: that arm carries the same line as a closed socket.
        name: 'keeps the images through a refused write, and says so',
        fail: 'dead',
        chips: 'the images stay in the box',
        line: 'and the refused write says what the retry sends',
      },
    ];
    for (const { name, fail, chips: chipMessage, line } of cases) {
      const shared = wire();
      open({}, shared);
      paste(fileOf('image/png', new Uint8Array([104, 105])));
      await read();
      type('look at this');
      shared[fail] = true;
      press('Enter');
      await crossed();

      expect(chips(), `${name}: ${chipMessage}`).toHaveLength(1);
      expect(drawn(), `${name}: ${line}`).toContain(
        'The images stay in the box; retrying from the pile sends the words alone.',
      );
      resetCase();
    }
  });

  it('retires the failed send line once a later press takes the images', async () => {
    const shared = wire();
    open({}, shared);
    paste(fileOf('image/png', new Uint8Array([104, 105])));
    await read();
    type('look at this');
    shared.down = true;
    press('Enter');
    await crossed();
    expect(drawn(), 'the refusal is up').toContain('The images stay in the box');

    shared.down = false;
    press('Enter');
    await crossed();
    expect(chips(), 'the images left with the prompt').toHaveLength(0);
    expect(drawn(), 'and the line that described them is gone').not.toContain(
      'The images stay in the box',
    );
  });

  it('retires the command line once the image it names is removed', async () => {
    open();
    paste(fileOf('image/png', new Uint8Array([104, 105])));
    await read();
    type('/model opus');
    press('Enter');
    await crossed();
    expect(drawn(), 'the command names what blocks it').toContain('That command takes no image');

    document.querySelector<HTMLButtonElement>('.comp .paste button')?.click();
    flushSync();
    expect(drawn(), 'the line goes with the image it named').not.toContain(
      'That command takes no image',
    );
  });

  it('returns the keyboard to the row when a take has replaced the field', async () => {
    vi.useFakeTimers();
    try {
      const harness = open({ dictation: true });
      paste(fileOf('image/png', new Uint8Array([104, 105])));
      await read();
      await beginTake(harness);

      const button = document.querySelector<HTMLButtonElement>('.comp .paste button');
      button?.focus();
      button?.dispatchEvent(
        new MouseEvent('click', { bubbles: true, cancelable: true, detail: 0 }),
      );
      flushSync();
      expect(chips(), 'the chip is gone').toHaveLength(0);
      expect(
        document.activeElement?.classList.contains('line'),
        'with no field mounted, the row takes the keyboard rather than the page top',
      ).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it('keeps an image off a command the core answers itself', async () => {
    const harness = open();
    paste(fileOf('image/png', new Uint8Array([104, 105])));
    await read();
    type('/model opus');
    press('Enter');
    await crossed();

    expect(harness.sent, 'the command never reached the socket').toHaveLength(0);
    expect(chips(), 'the image stays in the box').toHaveLength(1);
    expect(drawn(), 'and the line says the command cannot take it').toContain(
      'That command takes no image; remove it to run the command.',
    );
  });

  it('does not claim a loss when the only chip was a refused paste', async () => {
    const harness = open();
    paste(fileOf('image/bmp', new Uint8Array([1, 2, 3])));
    await read();
    type('look at this');
    press('Enter');
    await crossed();

    const dispatch = (harness.sent[0]?.command['prompt_under'] ?? {})['dispatch_id'];
    harness.say({
      kind: 'error',
      what: 'dispatch',
      why: 'the seat went away',
      dispatch_id: dispatch as number,
    });
    flushSync();

    expect(drawn(), 'no image rode, so no image is reported lost').not.toContain(
      'The images did not go with the refused prompt.',
    );
  });

  it('lands that disclosure on the box that sent it, not the seat on screen', async () => {
    const harness = open();
    paste(fileOf('image/png', new Uint8Array([104, 105])));
    await read();
    type('look at this');
    press('Enter');
    await crossed();
    const dispatch = (harness.sent[0]?.command['prompt_under'] ?? {})['dispatch_id'];

    harness.page.slot = ELSEWHERE;
    harness.page.record = record({ slot: ELSEWHERE });
    flushSync();
    harness.say({
      kind: 'error',
      what: 'dispatch',
      why: 'the seat went away',
      dispatch_id: dispatch as number,
    });
    flushSync();
    expect(drawn(), "another seat's refusal is not shown here").not.toContain(
      'The images did not go with the refused prompt.',
    );

    harness.page.slot = SLOT;
    harness.page.record = record();
    flushSync();
    expect(drawn(), 'the seat that sent it says what it lost').toContain(
      'The images did not go with the refused prompt.',
    );
  });

  it('says the images did not go when a crossed prompt is refused', async () => {
    const harness = open();
    paste(fileOf('image/png', new Uint8Array([104, 105])));
    await read();
    type('look at this');
    press('Enter');
    await crossed();
    expect(chips(), 'the crossing took the image').toHaveLength(0);

    const dispatch = (harness.sent[0]?.command['prompt_under'] ?? {})['dispatch_id'];
    expect(typeof dispatch, 'the press named itself').toBe('number');
    harness.say({
      kind: 'error',
      what: 'dispatch',
      why: 'the seat went away',
      dispatch_id: dispatch as number,
    });
    flushSync();

    expect(drawn(), 'the box says the images went with the refusal').toContain(
      'The images did not go with the refused prompt.',
    );
  });

  it('sends every ready image, in the order they were pasted', async () => {
    const harness = open();
    paste(fileOf('image/png', new Uint8Array([1]), 'one.png'));
    await read();
    paste(fileOf('image/png', new Uint8Array([2]), 'two.png'));
    await read();
    type('both');
    press('Enter');
    await crossed();

    const under = harness.sent[0]?.command['prompt_under'] ?? {};
    expect(under['attachments'], 'both ride, first pasted first').toEqual([
      { data: 'AQ==', mime_type: 'image/png' },
      { data: 'Ag==', mime_type: 'image/png' },
    ]);
  });

  it('keeps a refusal written while the send is crossing', async () => {
    const shared = wire();
    shared.deferred = true;
    open({}, shared);
    for (let at = 0; at < 4; at += 1) {
      paste(fileOf('image/png', new Uint8Array([at + 1])));
      await read();
    }
    type('four images');
    press('Enter');

    // The frame is still on its way; the fifth paste is refused for the count.
    paste(fileOf('image/png', new Uint8Array([9])));
    await read();
    expect(drawn()).toContain('Only 4 images fit in one prompt; shot.png was not added.');

    shared.releaseDispatches();
    await crossed();
    expect(drawn(), 'the answer does not erase a refusal it never made').toContain(
      'Only 4 images fit in one prompt',
    );
  });

  it('keeps a chip pasted while the send is crossing', async () => {
    const shared = wire();
    shared.deferred = true;
    open({}, shared);
    paste(fileOf('image/png', new Uint8Array([1]), 'first.png'));
    await read();
    type('first');
    press('Enter');

    // The frame is still on its way; a second paste belongs to the next prompt.
    paste(fileOf('image/png', new Uint8Array([2]), 'second.png'));
    await read();
    expect(chips(), 'the first still waits, and the second is drawn beside it').toHaveLength(2);

    shared.releaseDispatches();
    await crossed();
    expect(chips(), 'the crossed send took only the chip it carried').toHaveLength(1);
    expect(drawn(), 'the chip left is the one pasted while it crossed').toContain('second.png');
  });

  it("keeps each seat's draft images to that seat", async () => {
    const harness = open();
    paste(fileOf('image/png', new Uint8Array([1])));
    await read();
    expect(chips(), 'the chip is in this seat').toHaveLength(1);

    harness.page.slot = ELSEWHERE;
    harness.page.record = record({ slot: ELSEWHERE });
    flushSync();
    expect(chips(), 'the seat moved to carries none of them').toHaveLength(0);

    harness.page.slot = SLOT;
    harness.page.record = record();
    flushSync();
    expect(chips(), 'and the seat returned to still holds its image').toHaveLength(1);
  });

  it('words an image-only failure for the retry the pile does not have', async () => {
    const shared = wire();
    open({}, shared);
    paste(fileOf('image/png', new Uint8Array([104, 105])));
    await read();
    shared.down = true;
    press('Enter');
    await crossed();

    expect(chips(), 'the image stays in the box').toHaveLength(1);
    expect(drawn(), 'and the line promises no retry of words that do not exist').toContain(
      'The image stays in the box; there are no words for the pile to retry.',
    );
  });
});

/**
 * The terminal hand-off's answer path: the parked ask's deck sends its note
 * as a prompt before the ending, and a failure leaves the surface and ask up
 * with the refusal line above the note row.
 */
describe('the terminal hand-off answer', () => {
  const commands = (harness: { sent: { command: Record<string, unknown> }[] }) =>
    harness.sent.map((entry) => entry.command);

  it('sends the note as prompt_under before the feedback ending and closes the surface', async () => {
    const harness = open({ record: record({ pending_asks: [terminalHandOffAsk()] }) });
    const current = handOff.current;
    if (current === null) throw new Error('the composer parked no terminal hand-off');
    terminalSurface.phase = 'live';
    current.respond('feedback', '  the sudo prompt is waiting  ');

    await vi.waitFor(() => expect(commands(harness)).toHaveLength(2));
    const [prompt, answer] = commands(harness);
    const under = prompt?.['prompt_under'] as Record<string, unknown>;
    expect(under['key']).toEqual(SLOT);
    expect(under['text']).toBe('the sudo prompt is waiting');
    expect(under['attachments']).toEqual([]);
    expect(under['source']).toBe('you');
    expect(
      echoes.owns(boxKey(SLOT), under['uuid'] as string),
      'the note is a send this client made',
    ).toBe(true);
    expect(answer).toEqual({
      respond_terminal_hand_off: {
        key: SLOT,
        id: '0192e1c0-0000-7000-8000-0000000000ee',
        answer: { ending: { type: 'feedback' }, source: 'feedback' },
      },
    });
    await vi.waitFor(() =>
      expect(terminalSurface.phase, 'the surface closes with the answer').toBe('closed'),
    );
  });

  it('keeps the ask answerable after a failed dispatch and sends on retry', async () => {
    const shared = wire();
    const harness = open({ record: record({ pending_asks: [terminalHandOffAsk()] }) }, shared);
    const current = handOff.current;
    if (current === null) throw new Error('the composer parked no terminal hand-off');
    shared.down = true;
    current.respond('feedback', 'the sudo prompt is waiting');

    await vi.waitFor(() =>
      expect(handOff.current?.line, 'the refusal line is drawn').toEqual({
        tone: 'bad',
        text: 'Not sent - the connection is down.',
      }),
    );
    expect(handOff.current?.sending, 'the failed send is no longer in flight').toBe(false);
    expect(handOff.current?.id, 'the ask stays parked').toBe(
      '0192e1c0-0000-7000-8000-0000000000ee',
    );
    expect(commands(harness), 'nothing reached the wire').toEqual([]);

    shared.down = false;
    current.respond('feedback', 'the sudo prompt is waiting');
    await vi.waitFor(() =>
      expect(
        commands(harness).map((command) => Object.keys(command)[0]),
        'the retry sends the words and then the ending',
      ).toEqual(['prompt_under', 'respond_terminal_hand_off']),
    );
  });

  it('sends edited words as a fresh prompt on retry after a failed ending', async () => {
    const shared = wire();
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
    const harness = open({ record: record({ pending_asks: [terminalHandOffAsk()] }) }, shared);
    const current = handOff.current;
    if (current === null) throw new Error('the composer parked no terminal hand-off');
    current.respond('feedback', 'the sudo prompt is waiting');
    await vi.waitFor(() =>
      expect(handOff.current?.line?.text, 'the ending refusal is drawn').toBe(
        'Not sent - the connection is down.',
      ),
    );
    expect(
      commands(harness).map((command) => Object.keys(command)[0]),
      'the first prompt crossed before the ending failed',
    ).toEqual(['prompt_under']);

    current.respond('feedback', 'the sudo prompt is gone now');
    await vi.waitFor(() =>
      expect(
        commands(harness).map((command) => Object.keys(command)[0]),
        'the edited words cross as a fresh prompt before the ending',
      ).toEqual(['prompt_under', 'prompt_under', 'respond_terminal_hand_off']),
    );
    const prompts = commands(harness).filter((command) => 'prompt_under' in command);
    expect(
      (prompts[1]?.['prompt_under'] as Record<string, unknown>)['text'],
      'the second prompt carries the edited words',
    ).toBe('the sudo prompt is gone now');
  });

  it('sends one answer while the first crosses, across a record re-read', async () => {
    const shared = wire();
    const original = shared.connection.dispatch;
    const held = { release: (): void => {} };
    const gate = new Promise<void>((resolve) => {
      held.release = () => resolve();
    });
    let gated = false;
    let sent = 0;
    shared.connection.dispatch = (command, slot) => {
      sent += 1;
      const isPrompt = typeof command === 'object' && command !== null && 'prompt_under' in command;
      if (!gated && isPrompt) {
        gated = true;
        return gate.then(() => original(command, slot));
      }
      return original(command, slot);
    };
    const harness = open({ record: record({ pending_asks: [terminalHandOffAsk()] }) }, shared);
    const current = handOff.current;
    if (current === null) throw new Error('the composer parked no terminal hand-off');

    current.respond('feedback', 'the sudo prompt is waiting');
    current.respond('feedback', 'the sudo prompt is waiting');
    flushSync();
    expect(sent, 'a second press starts no second send').toBe(1);
    expect(handOff.current?.sending, 'the answer is crossing').toBe(true);

    // The record re-reads the same ask as a new object while the prompt crosses.
    harness.page.record = record({ pending_asks: [terminalHandOffAsk()] });
    flushSync();
    expect(handOff.current?.sending, 'the re-read keeps the crossing send').toBe(true);
    expect(sent, 'and starts nothing new').toBe(1);

    held.release();
    await vi.waitFor(() =>
      expect(
        commands(harness).map((command) => Object.keys(command)[0]),
        'one prompt and one ending, not two of each',
      ).toEqual(['prompt_under', 'respond_terminal_hand_off']),
    );
    expect(sent, 'exactly two dispatches: the prompt and the ending').toBe(2);
  });

  it('starts another ask clear and drops the store when the ask leaves', async () => {
    const shared = wire();
    const harness = open({ record: record({ pending_asks: [terminalHandOffAsk()] }) }, shared);
    const current = handOff.current;
    if (current === null) throw new Error('the composer parked no terminal hand-off');
    shared.down = true;
    current.respond('done');
    await vi.waitFor(() =>
      expect(handOff.current?.line?.text, 'precondition: the refusal is drawn').toBe(
        'Not sent - the connection is down.',
      ),
    );

    shared.down = false;
    harness.page.record = record({ pending_asks: [terminalHandOffAsk({ id: 'a-new-ask' })] });
    flushSync();
    expect(handOff.current?.id, 'the store follows the new ask').toBe('a-new-ask');
    expect(handOff.current?.line, 'whose line starts clear').toBeNull();
    expect(handOff.current?.sending, 'and whose send is idle').toBe(false);

    harness.page.record = record();
    flushSync();
    expect(handOff.current, 'the ask leaving clears the store').toBeNull();
  });
});

/**
 * The vault send-back note is a dictation box too, over the composer page's
 * one take. Its words belong to the reader correcting a held vault call, not
 * to the composer behind the card: a take begun there lands in the vault
 * note, and the note's own send is what spends the take's proof.
 */
describe('dictation in the vault send-back', () => {
  /** The verb inside the send-back row, which is not one of the card's acts. */
  function sendBackVerb(): HTMLElement {
    const found = [...document.querySelectorAll('.dock .sendback button')].find(
      (button) => button.textContent?.trim() === 'Send back',
    );
    if (!(found instanceof HTMLElement)) throw new Error('the send-back row drew no verb');
    return found;
  }

  /** The held vault call with its send-back note open. */
  function openVault(over: Partial<ComposerProps> = {}) {
    const harness = open({
      dictation: true,
      record: record({ pending_asks: [vaultAsk()] }),
      ...over,
    });
    action('Send back with a note').click();
    flushSync();
    return harness;
  }

  /**
   * **The vault row goes live from the page's own take**, not from a record
   * frame: the press claims the box and opens the capture, so the card and
   * the live class are drawn before any `dictate_started` lands.
   */
  it('draws the card and lights the vault row as soon as the mic opens', async () => {
    openVault();
    sendBackMic().click();
    flushSync();
    await opened();

    const row = document.querySelector('.dock .sendback');
    expect(row?.classList.contains('on'), 'the vault row is not live from the press').toBe(true);
    expect(
      row?.querySelector('.tc'),
      "the card did not take the field's place from the page's own take",
    ).not.toBeNull();
    expect(
      document.querySelector('.dock .sendback textarea'),
      'the field stayed under the card',
    ).toBeNull();
  });

  /**
   * **A server line outcome shows on the dock's take line**, where the vault
   * note is, rather than behind it in a composer notice that is not drawn.
   */
  it("draws a vault take's server line on the dock takeline", async () => {
    const harness = openVault();
    sendBackMic().click();
    flushSync();
    await opened();
    expect(
      document.querySelector('.dock .sendback .tc'),
      'precondition: the vault card draws',
    ).not.toBeNull();
    harness.say({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SLOT,
          outcome: { refused: { message: 'the server refused the vault take' } },
          generation: 0,
          surface: 'composer',
        },
      },
    });
    flushSync();
    expect(
      document.querySelector('.dock .sendback .tc'),
      'the vault take stayed open after its own refusal',
    ).toBeNull();
    harness.page.record = record({
      pending_asks: [vaultAsk()],
      composer: {
        take: null,
        notice: {
          kind: 'line',
          tone: 'bad',
          text: 'the server refused the vault take',
          generation: 0,
        },
        machine: null,
      },
    });
    flushSync();

    const line = document.querySelector<HTMLElement>('.dock .refusal');
    expect(line?.textContent, 'the dock drew no take line').toBe(
      'the server refused the vault take',
    );
    expect(line?.classList.contains('bad'), 'the refusal lost its bad tone').toBe(true);
    expect(line?.getAttribute('role'), 'the take line is not announced').toBe('status');
  });

  /**
   * **A second refused take still draws its line.** Every refused take is
   * stamped generation 0, so generation alone cannot tell two refusals apart:
   * the second refusal would read as the notice the arm was set under and the
   * dock would keep drawing the first take's line.
   */
  it("draws a second refused take's line after the first", async () => {
    const harness = openVault();
    sendBackMic().click();
    flushSync();
    await opened();
    expect(
      document.querySelector('.dock .sendback .tc'),
      'precondition: the vault card draws for the first refusal',
    ).not.toBeNull();
    harness.say({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SLOT,
          outcome: { refused: { message: 'the first refusal' } },
          generation: 0,
          surface: 'composer',
        },
      },
    });
    flushSync();
    expect(
      document.querySelector('.dock .sendback .tc'),
      'the vault take stayed open after its first refusal',
    ).toBeNull();
    harness.page.record = record({
      pending_asks: [vaultAsk()],
      composer: {
        take: null,
        notice: {
          kind: 'line',
          tone: 'bad',
          text: 'the first refusal',
          generation: 0,
        },
        machine: null,
      },
    });
    flushSync();
    let line = document.querySelector<HTMLElement>('.dock .refusal');
    expect(line?.textContent, 'the dock did not draw the first refusal').toBe('the first refusal');
    expect(line?.classList.contains('bad'), 'the first refusal lost its bad tone').toBe(true);

    sendBackMic().click();
    flushSync();
    await opened();
    expect(
      document.querySelector('.dock .sendback .tc'),
      'precondition: the vault card draws for the second refusal',
    ).not.toBeNull();
    harness.say({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SLOT,
          outcome: { refused: { message: 'the second refusal' } },
          generation: 0,
          surface: 'composer',
        },
      },
    });
    flushSync();
    expect(
      document.querySelector('.dock .sendback .tc'),
      'the vault take stayed open after its second refusal',
    ).toBeNull();
    harness.page.record = record({
      pending_asks: [vaultAsk()],
      composer: {
        take: null,
        notice: {
          kind: 'line',
          tone: 'bad',
          text: 'the second refusal',
          generation: 0,
        },
        machine: null,
      },
    });
    flushSync();
    line = document.querySelector<HTMLElement>('.dock .refusal');
    expect(line?.textContent, 'the dock did not draw the second refusal').toBe(
      'the second refusal',
    );
    expect(line?.classList.contains('bad'), 'the second refusal lost its bad tone').toBe(true);
  });

  /**
   * **A cut landing says so on the dock's take line** while the note takes
   * the partial words and comes back with the caret.
   */
  it('draws the warn line when a vault landing was truncated', async () => {
    const harness = openVault();
    sendBackMic().click();
    flushSync();
    await opened();
    startTake(harness, 1);
    harness.say({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SLOT,
          outcome: { landed: { text: 'cut words', truncated: true } },
          generation: 1,
          surface: 'composer',
        },
      },
    });
    harness.page.record = record({
      pending_asks: [vaultAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'cut words', truncated: true, generation: 1 },
        machine: null,
      },
    });
    flushSync();

    expect(sendBackBox().value, 'the partial words did not land in the vault note').toBe(
      'cut words',
    );
    const line = document.querySelector<HTMLElement>('.dock .refusal');
    expect(line, 'the dock drew no truncated line').not.toBeNull();
    expect(line?.textContent, 'the warn line does not say what was cut').toBe(TRUNCATED);
    expect(line?.classList.contains('warn'), 'the truncated line lost its warn tone').toBe(true);
    expect(line?.getAttribute('role'), 'the take line is not announced').toBe('status');
  });

  /**
   * **Landed vault words join what the reader already wrote in the note**,
   * the way every other box appends a take's words to its existing text.
   */
  it('joins a landed vault take onto text already in the note', async () => {
    const harness = openVault();
    writeFeedback('half a thought');
    expect(sendBackBox().value, 'precondition: the note holds the existing words').toBe(
      'half a thought',
    );

    sendBackMic().click();
    flushSync();
    await opened();
    startTake(harness, 1);
    harness.say({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SLOT,
          outcome: { landed: { text: 'the rest', truncated: false } },
          generation: 1,
          surface: 'composer',
        },
      },
    });
    harness.page.record = record({
      pending_asks: [vaultAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'the rest', truncated: false, generation: 1 },
        machine: null,
      },
    });
    flushSync();

    expect(sendBackBox().value, 'the landed words did not join the vault note').toBe(
      'half a thought the rest',
    );
  });

  /**
   * **The vault note belongs to the prompt too.** A new held call is a new
   * prompt, so what was written for the last one is closed and comes back
   * empty in the box that replaces it.
   */
  it('clears the vault note when a new held vault call arrives', () => {
    const harness = openVault();
    writeFeedback('half a thought');
    expect(sendBackBox().value, 'precondition: the note is open and written').toBe(
      'half a thought',
    );

    harness.page.record = record({
      pending_asks: [vaultAsk({ id: '0192e1c0-0000-7000-8000-0000000000cd' })],
    });
    flushSync();

    expect(
      document.querySelector('.dock .sendback'),
      'the vault note did not close with the call it belonged to',
    ).toBeNull();

    action('Send back with a note').click();
    flushSync();
    expect(sendBackBox().value, 'the note did not reopen empty for the new call').toBe('');
  });

  /** The vault's unlock fields take secrets, not dictation: no mic rides them. */
  it('draws no dictation mic inside the vault unlock fields', () => {
    open({
      dictation: true,
      record: record({ pending_asks: [vaultAsk({ needs_unlock: true })] }),
    });
    const unlock = document.querySelector('.dock .unlock');
    expect(unlock, 'the locked card drew no unlock block').not.toBeNull();
    expect(
      unlock?.querySelector('.mic'),
      'a dictation mic drew inside the master password / 2FA fields',
    ).toBeNull();
  });

  /**
   * **The vault note is a dictation box.** With dictation offered its row
   * draws the shared mic beside the field; with dictation off the row draws
   * none.
   */
  it('draws the vault send-back mic only when dictation is offered', () => {
    openVault();
    const mic = document.querySelector('.dock .sendback .mic');
    expect(mic, 'the vault send-back draws the shared mic').not.toBeNull();
    expect(mic?.getAttribute('aria-label'), 'the mic does not say what a press does').toBe(
      'dictate',
    );

    resetCase();
    openVault({ dictation: false });
    expect(
      document.querySelector('.dock .sendback .mic'),
      'with dictation off the vault send-back drew a mic',
    ).toBeNull();
  });

  /**
   * **The vault mic starts the composer page's one take**: one
   * `dictate_stream` for the press, naming the composer surface and this
   * seat; while it runs the shared card takes the field's place, the row
   * goes live and the mic beside it reads the stop.
   */
  it('starts one composer take from the vault mic and draws the card in the send-back row', async () => {
    const harness = openVault();

    const button = sendBackMic();
    button.click();
    flushSync();
    await opened();

    const starts = harness.sent.filter((entry) => 'dictate_stream' in entry.command);
    expect(starts, 'one press is one take').toHaveLength(1);
    expect(
      starts[0]?.command['dictate_stream'],
      'the vault box uses the composer page Dictation',
    ).toMatchObject({ key: SLOT, surface: 'composer' });

    showTake(harness);

    expect(
      document.querySelector('.dock .sendback .tc'),
      "the card did not take the field's place",
    ).not.toBeNull();
    expect(document.querySelector('.dock .sendback textarea'), 'the field stayed').toBeNull();
    expect(
      document.querySelector('.dock .sendback')?.classList.contains('on'),
      'the row is not live',
    ).toBe(true);
    expect(
      sendBackMic().getAttribute('aria-label'),
      'the mic beside the card does not say what its press does',
    ).toBe('stop dictating');
  });

  /** The card's way out abandons the vault take. */
  it('abandons the vault take from the card', async () => {
    const harness = openVault();
    sendBackMic().click();
    flushSync();
    await opened();
    showTake(harness);

    const close = document.querySelector('.dock .sendback .tc .x');
    if (!(close instanceof HTMLElement)) throw new Error('the take card drew no way out');
    close.click();
    flushSync();
    expect(harness.sent.at(-1)?.command, 'the card abandons the take').toEqual({
      dictate_stop: { key: SLOT, submit: false },
    });
  });

  /**
   * **A landed vault take lands in the note**: the words are appended, copied
   * once, the field returns with the caret and the composer's own draft
   * stays empty.
   */
  it('lands a vault take in the note, copies once and returns the caret', async () => {
    const write = clipboard(() => Promise.resolve());
    const harness = openVault();

    sendBackMic().click();
    flushSync();
    await opened();
    startTake(harness, 1);
    harness.say({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SLOT,
          outcome: { landed: { text: 'send the safer copy', truncated: false } },
          generation: 1,
        },
      },
    });
    harness.page.record = record({
      pending_asks: [vaultAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'send the safer copy', truncated: false, generation: 1 },
        machine: null,
      },
    });
    flushSync();

    expect(feedbackBox().value, 'the words did not land in the vault note').toBe(
      'send the safer copy',
    );
    expect(write, 'one write per landing').toHaveBeenCalledTimes(1);
    expect(write).toHaveBeenCalledWith('send the safer copy');
    expect(document.activeElement, 'the note did not take the caret back').toBe(feedbackBox());

    harness.page.record = record({ composer: { take: null, notice: null, machine: null } });
    flushSync();
    expect(field().value, 'the composer draft took the vault words').toBe('');
  });

  /**
   * **A record hands the same landing over on every write.** The memory
   * places it once, so the vault note does not grow the words twice and the
   * clipboard is written once.
   */
  it('does not append or copy a vault landing twice', async () => {
    const write = clipboard(() => Promise.resolve());
    const harness = openVault();

    sendBackMic().click();
    flushSync();
    await opened();
    endTake(harness);

    const landed = { kind: 'landed', text: 'say staging, not prod', truncated: false };
    harness.page.record = record({
      pending_asks: [vaultAsk()],
      composer: { take: null, notice: landed, machine: null },
    });
    flushSync();
    expect(feedbackBox().value, 'the words did not land once').toBe('say staging, not prod');
    expect(write, 'and not copied once').toHaveBeenCalledTimes(1);

    harness.page.record = record({
      pending_asks: [vaultAsk()],
      composer: { take: null, notice: { ...landed }, machine: null },
    });
    flushSync();
    expect(feedbackBox().value, 'the words were appended twice').toBe('say staging, not prod');
    expect(write, 'and copied twice').toHaveBeenCalledTimes(1);
  });

  /**
   * **The vault send-back spends the take's stored proof.** The note leaves
   * with the answer; the core never reads that note as the take's words, so
   * the box's own send is what spends the proof and a reload refuses the
   * carried re-hand.
   */
  it('sends the vault note back and spends its take proof', async () => {
    const key = `forge.dictate.take.${boxKey(SLOT)}`;
    try {
      const ask = vaultAsk();
      const harness = open({
        dictation: true,
        record: record({ pending_asks: [ask] }),
      });
      action('Send back with a note').click();
      flushSync();

      sendBackMic().click();
      flushSync();
      await opened();
      startTake(harness, 1);
      harness.say({
        kind: 'update',
        update: {
          dictate_ended: {
            key: SLOT,
            outcome: { landed: { text: 'send the safer copy', truncated: false } },
            generation: 1,
          },
        },
      });
      harness.page.record = record({
        pending_asks: [ask],
        composer: {
          take: null,
          notice: { kind: 'landed', text: 'send the safer copy', truncated: false, generation: 1 },
          machine: null,
        },
      });
      flushSync();
      expect(feedbackBox().value, 'precondition: the take landed in the vault note').toBe(
        'send the safer copy',
      );

      sendBackVerb().click();
      flushSync();
      await crossed();
      // The core takes the send-back, so the prompt leaves the record.
      harness.page.record = record({ pending_asks: [] });
      flushSync();
      expect(
        localStorage.getItem(key),
        'the vault send-back carried the take out, so its proof must go',
      ).toBeNull();

      // The observable: the page that comes back refuses the re-hand.
      if (app !== null) await unmount(app);
      app = null;
      open({
        record: withNotice({
          kind: 'landed',
          text: 'send the safer copy',
          truncated: false,
          generation: 1,
          carried: true,
          surface: 'composer',
        }),
      });
      expect(
        field().value,
        'the vault send-back sent the words before the restart, so the page took them again',
      ).toBe('');
    } finally {
      localStorage.removeItem(key);
    }
  });

  /** A key take with the caret in the open vault note lands in the note. */
  it('lands a keyboard-started take in the open vault note', async () => {
    const write = clipboard(() => Promise.resolve());
    const harness = openVault();
    expect(document.activeElement, 'the note holds the caret').toBe(feedbackBox());

    key('ControlRight', 'keydown');
    await opened();
    key('ControlRight', 'keyup');
    showTake(harness);
    endTake(harness);
    harness.page.record = record({
      pending_asks: [vaultAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'say staging, not prod', truncated: false },
        machine: null,
      },
    });
    flushSync();

    expect(feedbackBox().value, 'the words did not land in the vault note').toBe(
      'say staging, not prod',
    );
    expect(write, 'and were not copied once').toHaveBeenCalledTimes(1);
    expect(write).toHaveBeenCalledWith('say staging, not prod');
  });

  /**
   * **An open vault note claims a key take only while its field holds the
   * caret.** With the caret elsewhere on the card the words go to the
   * composer's draft.
   */
  it('keeps a keyboard take in the composer when the vault note does not hold the caret', async () => {
    const write = clipboard(() => Promise.resolve());
    const harness = openVault();
    const elsewhere = action('Decline');
    elsewhere.focus();
    flushSync();
    expect(document.activeElement, 'the caret left the note').toBe(elsewhere);

    key('ControlRight', 'keydown');
    await opened();
    key('ControlRight', 'keyup');
    showTake(harness);
    endTake(harness);
    harness.page.record = record({
      pending_asks: [vaultAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'key words', truncated: false },
        machine: null,
      },
    });
    flushSync();

    expect(document.querySelector('[data-editor="composer"]')).toBeNull();
    harness.page.record = record({
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'key words', truncated: false },
        machine: null,
      },
    });
    flushSync();
    expect(field().value, 'the words were not kept in the composer draft').toBe('key words');
    expect(write).toHaveBeenCalledWith('key words');
  });

  /** A vault note closed before landing falls back to the composer draft. */
  it('falls back to the composer draft when the vault note closes before landing', async () => {
    const write = clipboard(() => Promise.resolve());
    const harness = openVault();

    sendBackMic().click();
    flushSync();
    await opened();
    startTake(harness, 1);

    // The vault prompt leaves the seat while the take still runs - the real
    // way the note closes under it, since Escape now belongs to the live take.
    harness.page.record = record();
    flushSync();
    expect(
      document.querySelector('.dock .sendback'),
      'the vault note stayed open before landing',
    ).toBeNull();

    harness.say({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SLOT,
          outcome: { landed: { text: 'kept words', truncated: false } },
          generation: 1,
        },
      },
    });
    flushSync();
    harness.page.record = record({
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'kept words', truncated: false },
        machine: null,
      },
    });
    flushSync();
    expect(field().value, 'the words were not kept in the composer draft').toBe('kept words');
    expect(write).toHaveBeenCalledWith('kept words');
  });

  /**
   * **Escape belongs to the local vault take, not to the note it was pressed
   * in.** The note draws its card from the page's own take before any
   * `dictate_started` record frame; Escape cancels the take and leaves the
   * note open.
   */
  it('cancels a local vault take on Escape and leaves the note open', async () => {
    const harness = openVault();
    sendBackMic().click();
    flushSync();
    await opened();
    expect(
      document.querySelector('.dock .sendback .tc'),
      'precondition: the card holds the row from the local take',
    ).not.toBeNull();

    sendBackMic().focus();
    flushSync();
    press('Escape');

    expect(harness.sent.at(-1)?.command, 'Escape did not cancel the local vault take').toEqual({
      dictate_stop: { key: SLOT, submit: false },
    });
    expect(
      document.querySelector('.dock .sendback'),
      'Escape closed the vault note under the running take',
    ).not.toBeNull();
    expect(
      document.querySelector('.dock .sendback .tc'),
      'the take card stayed after the cancel',
    ).toBeNull();
  });

  /** A composer take leaves the vault row dark and its card out of it. */
  it('leaves the vault send-back row dark for a composer take', async () => {
    const harness = openVault();
    const row = (): Element | null => document.querySelector('.dock .sendback');
    expect(row(), 'the vault note is open').not.toBeNull();
    expect(row()?.classList.contains('on'), 'the idle row is live').toBe(false);

    action('Decline').focus();
    key('ControlRight', 'keydown');
    await opened();
    key('ControlRight', 'keyup');
    showTake(harness);
    flushSync();

    expect(row()?.classList.contains('on'), 'a composer take lit the vault row').toBe(false);
    expect(
      row()?.querySelector('.tc'),
      'a composer take drew its card in the vault row',
    ).toBeNull();
    endTake(harness, SLOT);
  });

  /**
   * **The press registers before the capture or the record does.** Once the
   * open has run past the drawn wait, the vault send-back row draws the take
   * card in its ready phase and goes live, with no `dictate_started` frame and
   * no `dictate_stream` sent yet.
   */
  it('draws the ready card in the vault send-back row while the capture is opening', async () => {
    vi.useFakeTimers();
    mic.held.gated = true;
    try {
      const harness = openVault();
      sendBackMic().click();
      flushSync();

      vi.advanceTimersByTime(179);
      flushSync();
      expect(
        document.querySelector('.dock .sendback .tc'),
        'a press inside the drawn wait is the press itself, not a card to flash',
      ).toBeNull();
      expect(
        document.querySelector('.dock .sendback')?.classList.contains('on'),
        'the row lit before the open had run to the drawn wait',
      ).toBe(false);

      vi.advanceTimersByTime(1);
      flushSync();
      const row = document.querySelector('.dock .sendback');
      expect(row?.classList.contains('on'), 'the vault row stayed dark while opening').toBe(true);
      expect(
        row?.querySelector('.tc'),
        'the press drew no card in the vault send-back row while opening',
      ).not.toBeNull();
      expect(
        row?.querySelector('.tc .count')?.textContent,
        'the opening card did not draw in its ready phase',
      ).toBe('ready');
      expect(
        document.querySelector('.dock .keys')?.textContent,
        'the hint during the slow open still promised a decline instead of cancelling the take',
      ).toContain('Esc cancels the take');
      expect(
        harness.sent.filter((entry) => 'dictate_stream' in entry.command),
        'the gated open has not started the take yet',
      ).toHaveLength(0);

      mic.held.release?.();
      await opened();
      expect(
        document.querySelector('.dock .sendback .tc'),
        'the card left when the capture opened',
      ).not.toBeNull();
      expect(
        harness.sent.filter((entry) => 'dictate_stream' in entry.command),
        'the released open did not start the take',
      ).toHaveLength(1);
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
      vi.useRealTimers();
    }
  });

  /**
   * **The Send back verb stands down while the take card holds the row**: the
   * typed note is hidden behind the card then, so sending it would answer with
   * pre-take words the reader cannot see. A press leaves nothing.
   */
  it('disables the Send back verb while the take card holds the vault row', async () => {
    const harness = openVault();
    writeFeedback('say staging, not prod');
    expect(
      sendBackVerb().hasAttribute('disabled'),
      'precondition: typed words offer the verb',
    ).toBe(false);

    sendBackMic().click();
    flushSync();
    await opened();
    showTake(harness);

    const verb = sendBackVerb();
    expect(verb.hasAttribute('disabled'), 'the verb stayed live over the hidden note').toBe(true);
    verb.click();
    flushSync();
    await crossed();
    expect(
      harness.sent.filter((sent) => 'respond_vault_ask' in sent.command),
      'an answer left with the hidden pre-take note',
    ).toEqual([]);
  });

  /**
   * **A vault take line belongs to the vault prompt.** A cut landing's warn
   * line must not stand over the composer or the next prompt's dock once the
   * vault call leaves the record.
   */
  it('clears the vault take line when the vault prompt leaves', async () => {
    const harness = openVault();
    sendBackMic().click();
    flushSync();
    await opened();
    startTake(harness, 1);
    harness.say({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SLOT,
          outcome: { landed: { text: 'cut words', truncated: true } },
          generation: 1,
          surface: 'composer',
        },
      },
    });
    harness.page.record = record({
      pending_asks: [vaultAsk()],
      composer: {
        take: null,
        notice: { kind: 'landed', text: 'cut words', truncated: true, generation: 1 },
        machine: null,
      },
    });
    flushSync();
    expect(
      document.querySelector('.dock .refusal')?.textContent,
      'precondition: the vault warn line drew',
    ).toBe(TRUNCATED);

    // The vault call leaves the seat, and nothing holds the box open.
    harness.page.record = record();
    flushSync();
    expect(
      document.querySelector('.comp .notice'),
      'the composer notice showed the stale vault line',
    ).toBeNull();

    // The next prompt's dock draws no stale vault line either.
    harness.page.record = record({ pending_asks: [questionAsk()] });
    flushSync();
    expect(document.querySelector('.dock'), 'precondition: the next prompt drew').not.toBeNull();
    expect(
      document.querySelector('.dock .refusal'),
      "the next prompt's dock drew the stale vault line",
    ).toBeNull();
  });

  /**
   * **A busy microphone at the vault note is the vault's own line**: a take
   * left running on the seat the reader moved away from refuses the note's
   * mic by name, drawn on the dock's take line rather than a composer notice
   * hidden behind the card, and cleared with the prompt the line belonged to.
   */
  it('draws a busy vault-note mic refusal on the dock take line and clears it with the prompt', async () => {
    const harness = open({ dictation: true, record: record({ pending_asks: [questionAsk()] }) });
    const dockMic = document.querySelector<HTMLButtonElement>('.dock .mic');
    if (dockMic === null) throw new Error('the dock drew no mic');
    dockMic.click();
    flushSync();
    await opened();
    harness.page.slot = ELSEWHERE;
    harness.page.record = record({ slot: ELSEWHERE, pending_asks: [vaultAsk()] });
    flushSync();
    action('Send back with a note').click();
    flushSync();

    sendBackMic().click();
    flushSync();
    await opened();

    const line = document.querySelector<HTMLElement>('.dock .refusal');
    expect(line, 'the vault dock drew no busy line').not.toBeNull();
    expect(line?.classList.contains('bad'), 'the busy refusal lost its bad tone').toBe(true);
    expect(line?.textContent, 'the line does not name the microphone as busy').toContain(
      'the microphone is in use',
    );
    expect(line?.getAttribute('role'), 'the busy line is not announced').toBe('status');

    harness.page.record = record({ slot: ELSEWHERE });
    flushSync();
    expect(document.querySelector('.dock'), 'precondition: the vault prompt left').toBeNull();
    expect(drawn(), 'the vault busy line outlived its prompt').not.toContain(
      'the microphone is in use',
    );
  });

  /**
   * **The push-to-talk key at the open vault note is the note's own take**:
   * with another seat's take live, the refusal lands on the dock's take line
   * and leaves when the note's prompt leaves.
   */
  it('draws a busy push-to-talk refusal on the open vault note and clears it with the prompt', async () => {
    const harness = open({ dictation: true, record: record({ pending_asks: [questionAsk()] }) });
    const dockMic = document.querySelector<HTMLButtonElement>('.dock .mic');
    if (dockMic === null) throw new Error('the dock drew no mic');
    dockMic.click();
    flushSync();
    await opened();
    harness.page.slot = ELSEWHERE;
    harness.page.record = record({ slot: ELSEWHERE, pending_asks: [vaultAsk()] });
    flushSync();
    action('Send back with a note').click();
    flushSync();
    const note = sendBackBox();
    note.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the vault note holds the caret').toBe(note);

    key('ControlRight', 'keydown');
    await opened();
    key('ControlRight', 'keyup');
    flushSync();

    const line = document.querySelector<HTMLElement>('.dock .refusal');
    expect(line, 'the vault dock drew no busy line for the key press').not.toBeNull();
    expect(line?.classList.contains('bad'), 'the busy refusal lost its bad tone').toBe(true);
    expect(line?.textContent, 'the line does not name the microphone as busy').toContain(
      'the microphone is in use',
    );

    harness.page.record = record({ slot: ELSEWHERE });
    flushSync();
    expect(document.querySelector('.dock'), 'precondition: the vault prompt left').toBeNull();
    expect(drawn(), 'the vault busy line outlived its prompt').not.toContain(
      'the microphone is in use',
    );
  });
});

/**
 * **A prompt answered from a takeover is the reader asking for the latest.**
 * The composer's own answer paths - the browser hand-off on the takeover bar
 * and the terminal hand-off on its deck - dispatch a respond_* command while
 * the chat column is drawn (under the surface). The seat's chat is armed the
 * same way the dock arms it, so the answer and the turn's new frames land at
 * the foot.
 */
describe('a prompt answered from a takeover arms the follow', () => {
  /** A stand-in chat behind the shared connection, watching its follow arm. */
  function watching(shared: Wire): ReturnType<typeof vi.fn> {
    const following = vi.fn();
    conversationsFor(shared.connection as unknown as Connection).live.set(boxKey(SLOT), {
      connection: shared.connection as unknown as Connection,
      chat: { following } as unknown as ChatStore,
      stop: () => {},
    });
    return following;
  }

  it('arms the seat chat follow when the takeover bar answers a browser hand-off', async () => {
    const shared = wire();
    const following = watching(shared);
    open({ record: record({ pending_asks: [browserHandOffAsk()] }) }, shared);

    action('Open browser').click();
    await raised();
    barAction('Done').click();

    await vi.waitFor(() => expect(following).toHaveBeenCalledWith(true, true));
  });

  it('arms the seat chat follow when the terminal deck answers a hand-off', async () => {
    const shared = wire();
    const following = watching(shared);
    open({ record: record({ pending_asks: [terminalHandOffAsk()] }) }, shared);
    const current = handOff.current;
    if (current === null) throw new Error('the composer parked no terminal hand-off');
    terminalSurface.phase = 'live';
    current.respond('done');

    await vi.waitFor(() => expect(following).toHaveBeenCalledWith(true, true));
  });

  it('leaves the seat chat alone when the takeover bar answer never crossed', async () => {
    const shared = wire();
    const following = watching(shared);
    shared.dead = true;
    open({ record: record({ pending_asks: [browserHandOffAsk()] }) }, shared);

    action('Open browser').click();
    await raised();
    barAction('Done').click();
    await vi.waitFor(() =>
      expect(barText(), 'the refusal is drawn').toContain('Not sent - the connection is down.'),
    );

    expect(following, 'an answer that never crossed asked for nothing').not.toHaveBeenCalled();
  });

  it('leaves the seat chat alone when the terminal deck answer never crossed', async () => {
    const shared = wire();
    const following = watching(shared);
    shared.down = true;
    open({ record: record({ pending_asks: [terminalHandOffAsk()] }) }, shared);
    const current = handOff.current;
    if (current === null) throw new Error('the composer parked no terminal hand-off');
    terminalSurface.phase = 'live';
    current.respond('done');

    await vi.waitFor(() =>
      expect(handOff.current?.line, 'the refusal line is drawn').toEqual({
        tone: 'bad',
        text: 'Not sent - the connection is down.',
      }),
    );

    expect(following, 'an answer that never crossed asked for nothing').not.toHaveBeenCalled();
  });
});
