/**
 * What the command palette's search box reads off the composer's one dictation.
 *
 * One microphone and one take per page: the palette is a box on the session
 * page, so its mic drives the composer's Dictation and its words land back in
 * the palette's own search input; there is no second take.
 */

import type { Dictation, RowPhase, TakeLine } from './dictate.svelte';
import type { Take } from './wire';

/** The counts this page's own capture produced, read live while a take runs. */
export interface PaletteWire {
  frames: number;
  bytes: number;
  rate: number | null;
  dbfs: number[];
  elapsedMs: number;
}

/** One text box the palette draws, as a take's landing reaches it. */
export interface PaletteBox {
  /** Put landed words in the box, joining what is already there. */
  set: (words: string) => void;
  /** Put the caret in the box. */
  focus: () => void;
}

/** What the palette's search box reads off the composer's dictation. */
export interface PaletteVoice {
  dictate: Dictation;
  /** Whether the install offers dictation and the seat can take a take now. */
  offered: boolean;
  /** Whether the running take belongs to the palette's box. */
  active: boolean;
  /** The record's take, once the server has one. */
  take: Take | null;
  /** What this box's take row says, or null when the take is another box's. */
  phase: RowPhase | null;
  /** The counts this page produced for its take. */
  wire: PaletteWire | null;
  /** What the row says when the device is feeding this page's capture nothing. */
  silent: string | null;
  /** The line a failed attempt left for this box, or null. */
  line: TakeLine | null;
  /** The reader pressed the palette's mic: the next take belongs here. */
  press: () => void;
  /** Abandon the palette's live take. */
  cancel: () => void;
  /** The palette closed over its box: a live take goes, a submitted one lands. */
  closed: () => void;
  /** Put away the failure line the next typing moves past. */
  dismiss: () => void;
  /** Register the palette's landing target; answer the unregister. */
  register: (box: PaletteBox) => () => void;
}
