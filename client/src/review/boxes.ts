/**
 * The shapes the review page's boxes share: the page holds their state, the
 * canvas and the two halves draw them, and `WordsBox` is the one component
 * behind every one of them.
 *
 * The state lives on the PAGE because a take's words and its own line have to
 * reach the box that began the take, and the canvas rebuilds a row whenever it
 * moves one - a draft a box held itself would go with the row.
 */

import type { Dictation, RowPhase, SeatDictation, TakeLine } from '../composer/dictate.svelte';
import type { Bind, Mode } from '../composer/dictate-key';
import type { ComposerConnection } from '../composer/view';
import type { Take } from '../composer/wire';
import type { DictateAxes } from '../session/wire';
import type { ReviewSpot } from './write';

/**
 * One box's words, and where its take is.
 *
 * **The take's own state rides here rather than as props of the box**, because
 * the canvas mounts its cards by hand and a mount reads its props once: the
 * proxy is what makes a take starting under the reader redraw the bar, exactly
 * as a write to `draft` redraws the words.
 */
export interface Words {
  draft: string;
  busy: boolean;
  line: TakeLine | null;
  /** What this box's take row says, or `null` when the take is another box's. */
  phase: RowPhase | null;
  /**
   * What the row says when the device is feeding this page's capture nothing,
   * read by the page like the phase beside it. `null` while the take speaks,
   * while another box's is showing, or once the take is over.
   */
  silent: string | null;
  /** Whether the settings panel was opened from this box's mic. */
  panel: boolean;
  /** The record's take, and the counts this page produced for it. */
  take: Take | null;
  wire: LiveWire | null;
}

/** The comment box on a diff line: the spot it was opened on, and the words. */
export interface CommentBox extends Words {
  spot: ReviewSpot | null;
}

/** The reply box under a thread: which thread it answers, and the words. */
export interface ReplyBox extends Words {
  thread: string | null;
  /** The turn it EDITS rather than answers - the same box does both, because
   *  a thread offers one or the other at a time and the dictation plumbing
   *  (the take, its landing, the mic's panel) is per box, not per verb. */
  index: number | null;
}

/**
 * What a thread card needs to draw the edit box on one of its turns: the
 * page's box when it targets that turn, and the verbs around it.
 */
export interface TurnEditor {
  box: ReplyBox;
  voice: Voice;
  /** Open the box on one turn, its words loaded. */
  begin: (thread: string, index: number, text: string) => void;
  /** File the edited words. */
  send: (thread: string, index: number, text: string) => void;
  /** Close the box without writing. */
  cancel: () => void;
  press: () => void;
  hold: () => void;
  field: (el: HTMLElement | null) => void;
}

/** The counts this page's own capture produced, read live while a take runs. */
export interface LiveWire {
  frames: number;
  bytes: number;
  rate: number | null;
  dbfs: number[];
  elapsedMs: number;
}

/**
 * What dictation means to this page, shared by every box it draws: the one
 * take, the seat's axes and input, and the settings the panel edits them with.
 */
export interface Voice {
  dictate: Dictation;
  offered: boolean;
  connection: ComposerConnection | null;
  bind: Bind;
  mode: Mode;
  axes: DictateAxes;
  device: string | null;
  defaults: DictateAxes;
  onaxes: (axes: DictateAxes) => void;
  ondevice: (device: string | null) => void;
  /**
   * Abandon the running take from a box's take card: drops the page's
   * landing arm and cancels the take, so the abandoned take's words never
   * land in the box. Surfaces whose takes keep no landing arm leave it
   * undefined and cancel through `dictate` alone.
   */
  abandon?: () => void;
}

/** What a page's stable Voice reads through getters: the page's fields, and the
 *  seat settings the panel edits. */
export interface VoiceReads {
  dictate: Dictation;
  /** Whether this install offers dictation at all. */
  offered: () => boolean;
  connection: () => ComposerConnection | null;
  bind: () => Bind;
  mode: () => Mode;
  /** The seat's axes, input, defaults and setters. */
  settings: SeatDictation;
  /** Abandon the running take from a box's take card; surfaces without a
   *  landing arm leave it out. */
  abandon?: () => void;
}

/**
 * One stable Voice whose fields are getters: the boxes mount by hand and a
 * mount reads its props once, so a `$derived` object would freeze the axes and
 * the device at the box's mount and a panel opened off that box would show
 * stale chips and merge each click onto the snapshot.
 */
export function dictationVoice(reads: VoiceReads): Voice {
  const voice: Voice = {
    dictate: reads.dictate,
    get offered() {
      return reads.offered();
    },
    get connection() {
      return reads.connection();
    },
    get bind() {
      return reads.bind();
    },
    get mode() {
      return reads.mode();
    },
    get axes() {
      return reads.settings.axes;
    },
    get device() {
      return reads.settings.device;
    },
    get defaults() {
      return reads.settings.defaults;
    },
    onaxes: reads.settings.setAxes,
    ondevice: reads.settings.setDevice,
  };
  if (reads.abandon !== undefined) voice.abandon = reads.abandon;
  return voice;
}
