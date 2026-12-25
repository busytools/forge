/**
 * The models page's reads gathered into the shape its markup wants: the
 * numbers the rows print, the mark each state carries, and the voices line.
 *
 * Pure, so a test builds a feed by hand. Everything here comes off the
 * snapshot; nothing is recomputed from anything else the client holds.
 */

import { modelState } from '../home/view';
import type { ActiveFrom, InUseModel, ModelRole, SpeakingStatus } from '../wire/models';
import type { DictateModelState } from '../wire/types';

/**
 * A size in the units the number is read in: the feed quotes models in
 * megabytes, and a byte count below a megabyte rounds down to `0 MB`.
 */
export function sizeLabel(bytes: number): string {
  if (bytes >= 1_000_000_000) return `${(bytes / 1_000_000_000).toFixed(2)} GB`;
  if (bytes < 1_000_000) return `${Math.round(bytes / 1_000)} KB`;
  return `${Math.round(bytes / 1_000_000)} MB`;
}

/**
 * A parameter count by its unit, which is how the model names spell it.
 *
 * Millions round to a whole number: the feed's figures are counts, not
 * measurements, and `473.01M` is a precision nobody reads for.
 */
export function paramsLabel(params: number): string {
  if (params >= 1_000_000_000) return `${trim(params / 1_000_000_000)}B`;
  return `${Math.round(params / 1_000_000)}M`;
}

/** A number with at most two decimals and no trailing zeros. */
function trim(value: number): string {
  return value.toFixed(2).replace(/\.?0+$/, '');
}

/** A speed: the wall-clock realtime factor the feed measures, which is an `x`. */
export function speedLabel(x: number): string {
  return `${x.toFixed(1)}\u{d7}`;
}

/** What a language list means, as the two rows have room for. */
export function languagesLabel(languages: string[]): string | null {
  const [first] = languages;
  if (first === undefined) return null;
  if (languages.length === 1) return first === 'en' ? 'English only' : first;
  return `${languages.length} languages`;
}

/** The role cell's word. */
export function roleWord(role: ModelRole): string {
  switch (role) {
    case 'transcribing':
      return 'transcribing';
    case 'normalization':
      return 'cleanup';
    case 'speaking':
      return 'speaking';
    // A role the core added after this client: the row is still a model, and
    // saying so keeps it drawn rather than hidden.
    case 'other':
      return 'model';
  }
}

/**
 * A model's live state as the chip draws it: the word the home's dictate card
 * already uses for the same state, and the shape that carries it without
 * colour.
 */
export function modelChip(state: DictateModelState): { mark: string; text: string } {
  const text = modelState(state);
  if (typeof state === 'object' && 'downloading' in state) {
    const { downloaded, total } = state.downloading;
    const percent = total > 0 ? ` ${Math.floor((downloaded / total) * 100)}%` : '';
    return { mark: 'live', text: `${text}${percent}` };
  }
  return { mark: markForState(state), text };
}

function markForState(state: DictateModelState): string {
  if (typeof state === 'object') return 'failed';
  switch (state) {
    case 'ready':
      return 'ok';
    case 'pending':
      return 'off';
    case 'verifying':
    case 'fetched':
    case 'loading':
      return 'live';
  }
}

/**
 * One part of a facts line: the text, and whether the line highlights it -
 * the number a reader compares down the list. A part may be a code span, and
 * one may continue the previous part with no separator: the voices line
 * bolds its reply voice mid-phrase and spells its key as code.
 */
export interface FactPart {
  text: string;
  hl?: boolean;
  code?: boolean;
  glue?: boolean;
}

/**
 * Where an in-use row's model came from, in the row's own words. A config
 * pin names its key, because that key is what sets the role.
 */
export function activeSource(from: ActiveFrom): string {
  switch (from.from) {
    case 'config':
      // The speaking role's key lives in the other table.
      return `pinned by ${from.key === 'speaking_model' ? '[tts]' : '[dictate]'} ${from.key}`;
    case 'pin':
      return 'compiled default';
    case 'unknown':
      return 'set by another forge build';
  }
}

/** Where an in-use row's model came from, in the row's own words. */
export function sourceLine(model: InUseModel): string {
  return activeSource(model.from);
}

/**
 * The notice drawn while the stream skipped a version: the record stays on
 * screen and this says it may be a beat behind while one whole read lands.
 */
export const catchingUpLine = 'Catching up with the server...';

/**
 * Rule 25's notice for unread model updates: the count and the verb agree
 * with it, and no held frame is dropped in silence.
 */
export function heldUpdatesLine(count: number): string {
  return `${String(count)} server update${count === 1 ? '' : 's'} for the models could not be read and ${count === 1 ? 'was' : 'were'} kept`;
}

/**
 * The speaking row's voices line, in the mock's own words: the reply voice
 * the engine renders in, the key that sets it, and - so no count is claimed
 * from a list this line does not print - nothing about how many voices come
 * with the model. The wire carries the effective reply voice id (the
 * configured `[tts] voice`, else the engine default); an empty one is drawn
 * as the engine default in words.
 */
export function voicesLine(speaking: SpeakingStatus): FactPart[] {
  const reply: FactPart[] =
    speaking.voice === ''
      ? [{ text: 'reply voice the engine default' }]
      : [{ text: 'reply voice ' }, { text: speaking.voice, hl: true, glue: true }];
  return [
    { text: 'voices the model carries' },
    ...reply,
    { text: '[tts] voice', code: true },
    { text: ' sets it', glue: true },
  ];
}

/** An in-use row's two fact lines. */
interface InUseFacts {
  pinned: FactPart[];
  measured: FactPart[];
}

/**
 * The pinned facts, and what the feed says about the file.
 *
 * The pin's own declaration is what the first line states - size, quant,
 * parameters, digest, licence - because that is what forge verifies before a
 * load. The second is the feed's: how the runtime measured the file, and what
 * it transcribes. A file the feed does not carry still draws the pin, with
 * the runtime the pin declares standing where the measurement would be.
 */
export function inUseRowFacts(model: InUseModel): InUseFacts {
  const pinned: FactPart[] = [{ text: sizeLabel(model.size), hl: true }];
  if (model.facts.quant !== null) pinned.push({ text: model.facts.quant });
  if (model.facts.params !== null) {
    pinned.push({ text: `${paramsLabel(model.facts.params)} params` });
  }
  // A model downloaded from the feed's docs has no published digest, and a
  // row that printed a placeholder would claim bytes nobody checked.
  if (model.sha256 !== null) pinned.push({ text: `sha ${model.sha256.slice(0, 8)}` });
  if (model.facts.license !== null) pinned.push({ text: model.facts.license });

  const join = model.catalogue;
  if (join === null) {
    const runtime: FactPart[] = [];
    if (model.facts.runtime !== null) runtime.push({ text: model.facts.runtime });
    runtime.push({ text: 'not in the feed' });
    return { pinned, measured: runtime };
  }

  const measured: FactPart[] = [];
  if (join.speed !== null) {
    measured.push({ text: join.speed.backend });
    measured.push({
      text: `${speedLabel(join.speed.xrt_wall)} realtime on ${join.speed.machine}`,
      hl: true,
    });
  }
  const languages = languagesLabel(join.languages);
  if (languages !== null) measured.push({ text: languages });

  return { pinned, measured };
}
