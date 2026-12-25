/**
 * One page's dictation: the take it owns, the presses that start and end it,
 * and the two cases where a press is not its own to act on.
 *
 * Lifted out of the composer so the same mic drives every surface that takes
 * typing. What a surface differs in is where a landed take's words go and
 * where a line about a take draws - both stay with the surface, because both
 * are its own box; what is shared is the microphone and the take's lifecycle.
 *
 * One per page, because the microphone is the client's own: a page that draws
 * a second mic - the composer's dock - drives this same take rather than
 * starting another.
 */

import { onDestroy, untrack } from 'svelte';

import { surface } from '../browser/surface.svelte';
import { platform } from '../platform';
import { DEFAULT_AXES, type DictateAxes } from '../session/wire';
import { report } from '../socket';
import type { SessionSlot } from '../wire/types';
import { boxKey } from './box.svelte';
import { caretTakesDictation } from './editors';
import {
  boundCode,
  down,
  isBareModifier,
  markChorded,
  up,
  type Action,
  type Bind,
  type Held,
  type Mode,
} from './dictate-key';
import {
  axesFor,
  deviceFor,
  rememberAxes,
  rememberDefaultDevice,
  rememberDevice,
} from './dictation';
import type { Surface } from './wire';
import { micSilence, silenceCause, type MicSilence } from './mic';
import { busyLine, LocalTake, type MicSource, type TakeConnection } from './take';
import type { Take } from './wire';

/**
 * How this client opens a microphone, on the platform it runs on.
 *
 * The desktop's shell captures natively and hands the frames back, so a press
 * captures from the press; in a browser it is the webview's own stream, cold
 * start and all. One definition, so every surface that takes typing opens the
 * device the same way; everything after the open is one path.
 */
export function openCapture(device: string | null, seat: SessionSlot): Promise<MicSource> {
  return platform().openMic(device, seat);
}

/** What registering the push-to-talk key needs of one surface. */
export interface PushToTalk {
  /** The take the key begins and ends, read where it is used: a surface's
   *  driver arrives as a prop, and a value taken once would be the one the
   *  page first drew with. */
  dictate: () => Dictation;
  /** Whether this install offers dictation at all. */
  offered: () => boolean;
  /** The push-to-talk key `forge.toml` configured. */
  bind: () => Bind;
  /** How a press of it maps onto a take, from the same section. */
  mode: () => Mode;
  /**
   * Whether a machine turn owns this surface's box right now.
   *
   * **A box standing down for a machine turn takes no keys, and that includes
   * this one.** Otherwise a press opens the microphone under the disabled box,
   * the only cue is the surface's own ring, and the words land in a draft
   * nobody can see.
   */
  machine: () => boolean;
  /**
   * Whether a live takeover's bar is this surface's dictation box right now.
   *
   * The bar's note line is the only text box above the page it stands
   * for, so a press belongs there whatever the caret is on - including the
   * page itself, which is where a reader driving it leaves the keyboard.
   *
   * **A bar whose line the reader cannot close is not one**: while the page
   * is opening, or showing a tab the hand-off did not name, the key begins
   * nothing, exactly as the line's own toggle is not offered.
   */
  barLine: () => boolean;
  /**
   * Where the keyboard goes when a press begins a take: the shortcut is how a
   * reader begins without the mouse, so the transcript lands where their keys
   * already are.
   */
  onBegin: () => void;
}

/**
 * **A surface that goes abandons its own take.**
 *
 * A take left recording by an unmounted surface streams until the server's
 * length cap, and its landed words are stranded for the next visit; every
 * surface that can begin a take registers this, whether or not it binds the
 * push-to-talk key (#3221 review).
 */
export function abandonOnDestroy(dictate: () => Dictation | null): void {
  onDestroy(() => dictate()?.abandon());
}

/**
 * The push-to-talk key, as one surface registers it.
 *
 * **Shared, so every surface that takes typing reads the key the same way**:
 * the configured binding, the mode's press-and-release rule, and the
 * install's own gate - a surface whose mic is not offered must not start
 * takes from the key either. Registered on the window, because the binding
 * is a bare modifier and arrives wherever the focus is; removed when the
 * surface goes.
 */
export function bindPushToTalk(wiring: PushToTalk): void {
  // **The handlers outlive the effect's re-runs**, so the press in flight
  // survives an `offered` that moves while the key is held: a new closure per
  // run would forget the press and its release would end nothing.
  const handlers = pushToTalkHandlers(wiring);

  $effect(() => {
    if (!wiring.offered()) return;
    // **A press whose release landed while the window was away is forgotten**,
    // or the next press would be taken for a repeat and silently ignored. The
    // release itself is not replayed: the gesture is over.
    const lost = (): void => handlers.reset();
    window.addEventListener('keydown', handlers.down, true);
    window.addEventListener('keyup', handlers.up);
    window.addEventListener('blur', lost);
    document.addEventListener('visibilitychange', lost);
    return () => {
      window.removeEventListener('keydown', handlers.down, true);
      window.removeEventListener('keyup', handlers.up);
      window.removeEventListener('blur', lost);
      document.removeEventListener('visibilitychange', lost);
    };
  });

  // **The press is forgotten when the surface goes, not when the effect
  // re-runs**: `offered` moves while a key is held (a box opens or closes
  // under it), and a reset there would drop the release that ends the take
  // the press began - the invariant the handlers are hoisted for.
  onDestroy(() => handlers.reset());

  // **A surface that goes stops its own take**, and only its own: the
  // microphone is the client's, so a take left recording by a surface that
  // unmounted - a route-name change, a teardown - is one no live surface can
  // stop. [`Dictation::abandon`] owns the whole rule, including the open in
  // flight and a submit already under way.
  abandonOnDestroy(wiring.dictate);
}

/** What the key's handlers read off an event, so a route with no DOM event
 *  can hand them the same shape. A `KeyboardEvent` already is one. */
export interface KeyEvent {
  code: string;
  key: string;
  repeat?: boolean;
}

/**
 * The key's two listeners, over one surface's wiring.
 *
 * **Split from the registration so the stand-down is testable**: the press is
 * a rule of the page it types into, not of the window it is heard on.
 */
export function pushToTalkHandlers(wiring: PushToTalk): {
  down: (event: KeyEvent) => void;
  up: (event: KeyEvent) => void;
  /** **Forget the press in flight**, which a window that lost focus and came
   *  back must: its release landed somewhere else, and a press kept on record
   *  would swallow the next one as a repeat. */
  reset: () => void;
} {
  /** Whether this platform delivers Cmd, which is what a binding names. */
  const mac = navigator.platform.toLowerCase().includes('mac');
  /** The key's press in flight, from its press to its release. */
  let pressed: Held | null = null;

  const onDown = (event: KeyEvent): void => {
    const dictate = wiring.dictate();
    // **A take is in flight from the press that opens it**, not only from
    // the moment the capture lands: the microphone's open is seconds long on
    // a permission prompt, and a reader pressing again there means the stop.
    // The open belongs to the seat it was made for, so one left behind on
    // another seat is not this press's to stop.
    const inFlight = dictate.held || dictate.openingHere;
    // **A live takeover owns the keyboard, except for the presses that are
    // this client's own**: the bar's note line, which is the only text
    // box above the page and so belongs to a take wherever the caret is, and
    // a take this page is capturing, which always ends on the key. Every
    // other press belongs to the page under the bar - on the web, a take
    // there would be a microphone opened under a page being driven.
    if (surface.phase !== 'closed' && !caretTakesDictation() && !wiring.barLine() && !inFlight)
      return;
    // A held key repeats, and a repeat carries no instruction - without
    // this a toggle take stops once per repeat.
    if (event.repeat) return;
    if (event.code !== boundCode(wiring.bind(), mac)) {
      // Any other KEY while the press is down makes it a chord, and the
      // chord's release discards what the press began. A bare modifier is
      // not a key: those go through unchorded.
      if (!isBareModifier(event.key)) pressed = markChorded(pressed);
      return;
    }
    if (pressed !== null) {
      // **A press already in flight is the truth**, and the press arriving now
      // changes nothing; said rather than dropped in silence, so a key that
      // keeps doing nothing has a line that explains it.
      report(
        'a key press was dropped while one was already in flight',
        'the first press has not been released',
      );
    }
    const step = down(pressed, inFlight, Date.now(), wiring.mode());
    // **A machine turn refuses a BEGIN, not the key.** In toggle mode the
    // press IS the stop and in auto mode a finish needs the press on record,
    // so a take already in flight must still end here: the box draws no row
    // to end it from, and the only other way out is Escape, which discards
    // the words. A refused begin leaves `pressed` untouched, so its release
    // finds nothing to finish.
    if (step.action === 'begin' && wiring.machine()) return;
    pressed = step.held;
    if (step.action === 'begin') wiring.onBegin();
    if (step.action !== null) wiring.dictate().act(step.action);
  };
  const onUp = (event: KeyEvent): void => {
    // **A release still lands while a takeover is up**: a press that began
    // before it opened has a capture waiting for this release.
    if (event.code !== boundCode(wiring.bind(), mac)) return;
    const step = up(pressed, Date.now(), wiring.mode());
    pressed = step.held;
    if (step.action !== null) wiring.dictate().act(step.action);
  };
  const reset = (): void => {
    pressed = null;
  };
  return { down: onDown, up: onUp, reset };
}

/**
 * How long a take may produce nothing before its row says so.
 *
 * Long enough that a reader pressing and drawing breath is not called silent,
 * short enough that a device feeding the capture nothing is named while it is
 * happening rather than only at the take's end.
 */
export const SILENT_NOTICE_MS = 3_000;

/**
 * How long an open may run before a surface draws it as a state.
 *
 * **The delay is the point.** An open that lands inside it is not a state, it
 * is the press itself: the desktop's native capture is tens of milliseconds, so
 * drawing its breath made the band flash between colours on every press (the maintainer,
 * in the look: "the color changes, and then goes back to orange in a glitch
 * like that", and "if we are running it on the Rust side ... I should not
 * rightly be seeing any at all"). The composer's band and the takeover bar's
 * line both wait it.
 */
export const OPEN_DRAWN_MS = 180;

/** What the row says a capture it is hearing nothing from is doing. */
const SILENT_HEAD = 'the capture is open and nothing is coming through it';

/** The check the row falls back to when the platform named no cause. */
const SILENT_HINT = 'check the microphone is not muted, or held by another app';

/** A line a surface draws about a take, in its own row. */
export interface TakeLine {
  tone: string;
  text: string;
}

/**
 * What a take's row says it is doing, or `null` when there is no row.
 *
 * `ready` is a capture that is open and has produced nothing yet - a device
 * waking, a graph starting - and `recording` begins at the first frame
 * carrying a real sample, which is the moment the take is actually keeping a
 * voice (#2159). The record's own `transcribing` is the release, and it wins
 * over this page's take: the server finalised it before the page let go.
 *
 * **Shared, so every box that draws a take row says the same thing**: the
 * composer's own take line, the dock's words row, and the boxes that take a
 * take of their own. Whatever is on screen, the reader sees one reading.
 */
export type RowPhase = 'ready' | 'recording' | 'transcribing';

export function takePhase(
  dictate: Dictation,
  shown: Take | null,
  seat: SessionSlot,
): RowPhase | null {
  if (shown?.phase === 'transcribing') return 'transcribing';
  const live = dictate.take;
  if (live !== null && boxKey(live.seat) === boxKey(seat)) {
    return live.wire.flowing ? 'recording' : 'ready';
  }
  return shown === null ? null : 'recording';
}

/**
 * The counts the row draws, for a take THIS page is capturing on this seat.
 *
 * `null` for a take the record shows but this page did not produce: the counts
 * belong to the side that made the frames, and over a seat this page is not
 * showing there is nothing of its own to read.
 */
export function takeCounts(dictate: Dictation, seat: SessionSlot): LocalTake['wire'] | null {
  const live = dictate.take;
  if (live === null || boxKey(live.seat) !== boxKey(seat)) return null;
  return live.wire;
}

/**
 * The line a take owes when the device is feeding it nothing, or `null`.
 *
 * A capture that is open and producing digital silence - a per-app mic mode,
 * a privacy toggle, another app on the microphone - reads `ready` for the
 * whole take and draws no graph, so the reader used to learn it only once the
 * take ended. This is the row saying so while it is happening, withdrawn the
 * moment a sample lands because the take's own `flowing` is what decides it.
 * Shared, so every box that draws a take row can say the same thing.
 */
export function takeSilenceLine(dictate: Dictation, seat: SessionSlot): TakeLine | null {
  const live = dictate.take;
  if (live === null || boxKey(live.seat) !== boxKey(seat)) return null;
  if (!dictate.nothingHeard || live.wire.flowing) return null;
  const cause = silenceCause(dictate.silence);
  return { tone: 'q', text: `${SILENT_HEAD} \u{b7} ${cause ?? SILENT_HINT}` };
}

/**
 * One seat's dictation settings: the axes and input in force, edited in
 * memory and remembered per seat on this machine.
 *
 * **One copy, because six surfaces hold the same pair.** Each page keeps its
 * own take wiring and panel - those differ per surface - and hands this only
 * the seat and what `forge.toml` set; a page holding the run's edits itself
 * (the composer's per-seat box) passes that as `held`, and a page that
 * remembers only for a picked seat (Share) passes `remember`.
 */
export interface SeatDictationOptions {
  /** The seat key the stored axes and input are read and written under. */
  seat: () => string;
  /** `[dictate]` from the greeting, or `undefined` before it arrives. */
  configured: () => DictateAxes | undefined;
  /** A surface's own edit store, instead of the helper's local state. */
  held?: () => { axes: DictateAxes | null; device: string | null };
  /** Whether an edit is written to storage; every edit is when omitted. */
  remember?: () => boolean;
}

/** One seat's axes and input in force, and the writes the settings panel makes. */
export interface SeatDictation {
  /** The axes in force: the run's edit, else the stored ones, else the greeting. */
  readonly axes: DictateAxes;
  /** The input in force, or `null` for the system default. */
  readonly device: string | null;
  /** What `forge.toml` set, which a take with no pick of its own records under. */
  readonly defaults: DictateAxes;
  /** Remember new axes for the seat (a reset writes the defaults). */
  setAxes: (next: DictateAxes) => void;
  /** Remember a new input for the seat, or forget it (system default). */
  setDevice: (next: string | null) => void;
}

export function seatDictation(options: SeatDictationOptions): SeatDictation {
  let axesEdit = $state<DictateAxes | null>(null);
  let deviceEdit = $state<string | null>(null);
  const key = $derived(options.seat());
  const defaults = $derived(options.configured() ?? DEFAULT_AXES);
  const held = $derived(options.held !== undefined ? options.held() : null);
  const axes = $derived((held !== null ? held.axes : axesEdit) ?? axesFor(key, defaults));
  const device = $derived((held !== null ? held.device : deviceEdit) ?? deviceFor(key));
  function remembers(): boolean {
    return options.remember === undefined || options.remember();
  }
  function setAxes(next: DictateAxes): void {
    if (held !== null) held.axes = next;
    else axesEdit = next;
    if (remembers()) rememberAxes(key, next);
  }
  function setDevice(next: string | null): void {
    if (held !== null) held.device = next;
    else deviceEdit = next;
    if (remembers()) rememberDevice(key, next);
  }
  return {
    get axes() {
      return axes;
    },
    get device() {
      return device;
    },
    get defaults() {
      return defaults;
    },
    setAxes,
    setDevice,
  };
}

/**
 * Whether a microphone open has lasted long enough to draw.
 *
 * **False for the first {@link OPEN_DRAWN_MS} and never true for an open that
 * lands inside it**, so a quick press flashes nothing; shared by the surfaces
 * that draw their own opening state. Which box or deck the open belongs to is
 * the surface's own guard and stays with it.
 */
export interface OpeningTimer {
  /** Whether the open passed the delay and draws as a state. */
  readonly shown: boolean;
}

export function openingTimer(opening: () => boolean): OpeningTimer {
  let shown = $state(false);
  $effect(() => {
    if (!opening()) {
      shown = false;
      return;
    }
    const at = setTimeout(() => {
      shown = true;
    }, OPEN_DRAWN_MS);
    return () => {
      clearTimeout(at);
    };
  });
  return {
    get shown() {
      return shown;
    },
  };
}

interface DictationWiring {
  /** The socket a take rides, read at the press as the surface reads it. */
  connection: () => TakeConnection;
  /** The seat showing, which is the one a take is addressed to. */
  seat: () => SessionSlot;
  /**
   * Which surface this page is - `composer`, `review`, `files`, `doc`,
   * `share`. The take names it, so the record's re-hand of the words reaches
   * the surface that began them and no other.
   */
  surface: Surface;
  /** Whether the seat's record already shows a take this page did not start. */
  shown: () => boolean;
  /** The axes in force, read at the press rather than at the open. */
  options: () => DictateAxes;
  /** The input in force, or `null` for the system default. */
  device: () => string | null;
  /**
   * How this client opens a microphone: the browser's own stream, or the
   * desktop shell's native capture. The surface states which, because the
   * choice is the platform's rather than the take's.
   */
  capture: (device: string | null, seat: SessionSlot) => Promise<MicSource>;
  /**
   * A take is being attempted: whatever line the last attempt left is stale,
   * so a retry does not open under it.
   */
  onStart: () => void;
  /**
   * A line the take itself owes, which belongs where the attempt was made: a
   * microphone that would not open, a release the socket never took.
   */
  onLine: (line: TakeLine) => void;
  /**
   * A line the press owes, which belongs where the reader is now: the
   * microphone is held by another take, or by one this page cannot see.
   */
  onRefused: (line: TakeLine) => void;
  /**
   * The take is over on this side: the counts it produced. A surface that
   * draws no counts of its own leaves this out.
   */
  onEnded?: (counts: { seat: string; frames: number; bytes: number; elapsedMs: number }) => void;
  /**
   * The take's own start frame named its generation: a surface that keeps a
   * landing arm records it, so the arm can prove a carried re-hand its own
   * take's even when the seat's record has not drawn the take.
   */
  onStarted?: ((seat: SessionSlot, generation: number) => void) | undefined;
  /**
   * The socket left while this take was still capturing, or before the stop
   * its release drained for went: the server dropped it and nothing lands.
   * Once the stop reaches the connection the take releases itself, and its
   * transcript is the seat's to re-hand. A stop the socket takes with it is
   * the one shape this cannot report: the take is released here and dropped
   * there, and nothing drops the arm. A surface that keeps a landing arm
   * drops it here.
   */
  onDropped?: (() => void) | undefined;
}

export class Dictation {
  /** The take this page started, if any. */
  take = $state<LocalTake | null>(null);
  /** Whether a start is waiting on the browser's permission round trip. */
  opening = $state(false);
  /** Whether the settings panel is showing, which the mic's hold opens. */
  panel = $state(false);
  /**
   * Whether the live take has run for {@link SILENT_NOTICE_MS} with no sample.
   *
   * What a device feeding the capture nothing looks like from here, and the
   * state the row's line is drawn from - read together with the take's own
   * `flowing`, so a sample landing after this was set withdraws the line
   * rather than this clearing a flag nobody sees.
   */
  nothingHeard = $state(false);
  /**
   * What the platform says is wrong with the capture, read when the row's
   * line needs a cause; `null` until a read answers, and on every platform
   * with no reader.
   */
  silence = $state<MicSilence | null>(null);
  /**
   * A release or a cancel that landed while the microphone was still
   * opening, applied the moment the take exists - the permission prompt is
   * the everyday case, and it is seconds long.
   */
  #pending: Action | null = null;
  /**
   * The seat the open in flight was made for.
   *
   * **An open outlives a seat switch**, and it belongs to the seat it was
   * pressed on: a press on the seat moved to must not queue the stop that
   * ends a capture the reader cannot see.
   */
  #openingSeat: SessionSlot | null = null;
  /** The bound's own timer, cleared with the take that set it. */
  #quiet: ReturnType<typeof setTimeout> | null = null;
  readonly #wiring: DictationWiring;

  constructor(wiring: DictationWiring) {
    this.#wiring = wiring;
  }

  /**
   * Whether a take is in flight on the seat this page shows: this page's own
   * capture there, or one the seat's record shows. What a bound key reads to
   * decide a press is the stop rather than a begin.
   *
   * **A take this page still holds on another seat is not this seat's**: the
   * key on the seat moved to must refuse the begin by name, as the mic's own
   * press does, rather than silently submitting a take the reader cannot see.
   */
  get held(): boolean {
    return (
      this.#wiring.shown() ||
      (this.take !== null && boxKey(this.take.seat) === boxKey(this.#wiring.seat()))
    );
  }

  /**
   * Whether the open in flight belongs to the seat this page shows.
   *
   * A press during a slow open is the stop; an open left behind on another
   * seat is not this seat's, and neither stopping nor queueing is its.
   */
  get openingHere(): boolean {
    return (
      this.opening &&
      this.#openingSeat !== null &&
      boxKey(this.#openingSeat) === boxKey(this.#wiring.seat())
    );
  }

  /**
   * Open the microphone and start a take this client captures.
   *
   * Async, because the browser's permission round trip is: the presses that
   * land while it is open are held rather than opening a second stream. A
   * microphone that will not open never reaches the server - it is this
   * side's failure, and it draws as one - and the take itself is registered
   * by the server the moment it receives `dictate_stream`, so the frames
   * that follow always find it.
   */
  async begin(): Promise<void> {
    if (this.opening) return;
    const live = untrack(() => this.take);
    if (live !== null) {
      // **A take this seat is still closing is absorbed, not refused.** Its
      // release is draining the capture for a moment - up to a fifth of a
      // second (#2159) - and a press inside that window has nothing to start
      // and nothing to stop: the take it would name is the one the reader
      // just let go of. A take on another seat is the one worth naming.
      if (live.closing && boxKey(live.seat) === boxKey(this.#wiring.seat())) return;
      this.#wiring.onRefused({ tone: 'bad', text: busyLine(live.seat) });
      return;
    }
    this.#wiring.onStart();
    // A gesture from an earlier attempt has nothing to stop.
    this.#pending = null;
    this.#openingSeat = this.#wiring.seat();
    this.opening = true;
    try {
      // The pick in force AT THE PRESS, read once: the panel stays live
      // under the permission prompt, so a pick changed while the open is in
      // flight must not turn the take the reader asked for into a learned
      // "default" - nor a default open into a pick's name.
      const picked = this.#wiring.device();
      const started = await LocalTake.begin({
        connection: this.#wiring.connection(),
        seat: this.#wiring.seat(),
        surface: this.#wiring.surface,
        options: this.#wiring.options(),
        device: picked,
        capture: this.#wiring.capture,
        onStarted: this.#wiring.onStarted,
        onDropped: this.#wiring.onDropped,
        onLine: (text) => this.#wiring.onLine({ tone: 'bad', text }),
        onEnded: () => {
          const finished = this.take;
          if (finished !== null) {
            this.#wiring.onEnded?.({
              seat: boxKey(finished.seat),
              frames: finished.wire.frames,
              bytes: finished.wire.bytes,
              // The clock freezes with the counts: the take is over, and a
              // duration that kept counting would be reading the wait instead.
              elapsedMs: finished.wire.elapsedMs,
            });
          }
          this.take = null;
          this.#clearQuiet();
        },
      });
      if (started === null) {
        this.#pending = null;
        return;
      }
      // A take with no pick records from the system default, and opening it
      // is the one moment the take names what that default IS - the list it
      // offers carries no default mark, on either leg.
      if (picked === null && started.resolved !== null && started.resolved.label !== '') {
        rememberDefaultDevice(started.resolved);
      }
      this.take = started;
      // The bound is a clock rather than a frame count: a capture the device
      // is feeding nothing is exactly the one whose frames do not arrive to
      // re-render anything, so the row would never learn.
      this.#clearQuiet();
      this.nothingHeard = false;
      this.silence = null;
      this.#quiet = setTimeout(() => {
        // Not a take that is already ending: a release drains the capture for
        // a moment with the take still live and no sample in it, and the bound
        // landing there would flash the sentence over a take that is over.
        if (this.take !== null && !this.take.closing && !this.take.wire.flowing) {
          this.nothingHeard = true;
          void this.#readSilence();
        }
      }, SILENT_NOTICE_MS);
      if (this.#pending !== null) {
        const held = this.#pending;
        this.#pending = null;
        started.stop(held === 'finish');
      }
    } finally {
      this.opening = false;
      this.#openingSeat = null;
    }
  }

  /** Drop the bound's timer, which belongs to the take that set it. */
  #clearQuiet(): void {
    if (this.#quiet !== null) clearTimeout(this.#quiet);
    this.#quiet = null;
  }

  /**
   * Ask the platform what is wrong with the capture, for the row's cause.
   * Fire and forget: the line draws without a cause if nothing answers, and
   * an answer landing after the take ended is dropped rather than kept.
   */
  async #readSilence(): Promise<void> {
    let state: MicSilence | null = null;
    try {
      state = await micSilence();
    } catch {
      // A reader that cannot answer names no cause: the line is owed anyway,
      // and the cause is the embellishment on it.
    }
    if (this.take !== null) this.silence = state;
  }

  /** What a bound key or an Escape asks for, the same three the view this client replaced had. */
  act(action: Action): void {
    if (action === 'begin') {
      void this.begin();
      return;
    }
    // **An open belongs to the seat it was made for.** A gesture is HELD for
    // that take; a finish on the seat moved to names the microphone as busy
    // rather than queueing a submit for a capture this reader cannot see. An
    // ABANDON still queues: Escape on the new seat discards the take this
    // page began, which is the arm-drop the surface has always owed.
    if (this.opening) {
      const open = this.#openingSeat;
      if (action === 'finish' && open !== null && boxKey(open) !== boxKey(this.#wiring.seat())) {
        this.#wiring.onRefused({ tone: 'bad', text: busyLine(open) });
        return;
      }
      this.#pending = action;
      return;
    }
    // A take this page is holding: the microphone is ours to let go of, and
    // the frames stop with it.
    const live = untrack(() => this.take);
    if (live !== null) {
      // **A take on ANOTHER seat is not this one's to SUBMIT.** The
      // microphone is this client's, but the take belongs to the seat it
      // started on - so a finish is refused by name rather than silently
      // submitting a take this reader cannot see. A cancel is the Escape
      // door's abandon, which reaches the take wherever the reader moved to.
      if (action === 'finish' && boxKey(live.seat) !== boxKey(this.#wiring.seat())) {
        this.#wiring.onRefused({ tone: 'bad', text: busyLine(live.seat) });
        return;
      }
      live.stop(action === 'finish');
      return;
    }
    // A take this page did NOT start, which the record still shows - a page
    // reloaded mid-take, or another view's own on the same seat. The row is
    // on this reader's screen, so the key means here what it means there.
    if (this.#wiring.shown()) {
      void this.#wiring.connection().dispatch({
        dictate_stop: { key: this.#wiring.seat(), submit: action === 'finish' },
      });
    }
  }

  /** What the mic's own press asks for: begin, or finish what is live. */
  toggle(): void {
    const live = untrack(() => this.take);
    if (this.opening || live !== null || this.#wiring.shown()) {
      this.act('finish');
      return;
    }
    void this.begin();
  }

  /**
   * The surface is going: end this page's own take, and nothing else.
   *
   * A take left recording by a surface that unmounted is one no live surface
   * can stop, so it is abandoned here. **An open in flight is the same orphan
   * one step earlier** - `take` is still null while `opening` is true - and
   * `act('cancel')` queues the abandon and applies it when the take exists. A
   * `finish` already queued is the reader's submit and is left to land: a
   * cancel there spends the words they chose to keep. A take already
   * submitting is left alone for the same reason.
   *
   * **A take this page did not start is not its to stop**, so nothing here
   * reaches `act`'s `shown()` path.
   */
  abandon(): void {
    if (this.opening) {
      if (this.#pending !== 'finish') this.act('cancel');
      return;
    }
    const live = untrack(() => this.take);
    if (live !== null && !live.submitted) live.stop(false);
  }
}
