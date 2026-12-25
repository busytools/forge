/**
 * The models page's snapshot, as `crates/forge-workspace/src/catalogue.rs`
 * writes it and `Subject::DictateModels` answers with.
 *
 * The read is the status view: the models forge runs, and the speaking
 * role's own read. Nothing here drives the models' lifecycle - the client
 * only draws what the server resolved.
 */

import { modelStateFrom, narrow, type DictateFailure, type DictateModelState } from './types';

/** What a model is for, as this page words it. `other` is a role this client is older than. */
export type ModelRole = 'transcribing' | 'normalization' | 'speaking' | 'other';

/** Facts the pin declares about its checkpoint. */
export interface ModelFacts {
  quant: string | null;
  params: number | null;
  license: string | null;
  runtime: string | null;
}

/** One measured speed row, as the speed line draws it. */
export interface SpeedFact {
  machine: string;
  backend: string;
  quant: string;
  xrt_wall: number;
}

/** What the feed says about a file the pin names. */
export interface CatalogueJoin {
  variant: string;
  display_name: string;
  /** The feed's own byte length for the file, against the resolved spec's size. */
  size_bytes: number;
  streaming: boolean;
  languages: string[];
  speed: SpeedFact | null;
}

/**
 * Where a role's model came from.
 *
 * `config` is `forge.toml` naming the model; `pin` is the compiled default.
 * `unknown` is a source outside config and pin: a skew in either direction,
 * including the retired `installed` runtime pick a v1.2.40 server still sends.
 */
export type ActiveFrom =
  { from: 'config'; key: string; variant: string } | { from: 'pin' } | { from: 'unknown' };

/** One model forge runs: its declaration, its live state, and the feed's join. */
export interface InUseModel {
  role: ModelRole;
  file: string;
  size: number;
  /** The digest the spec declares, or `None` for a dictation role resolved
   * from its installed record (which keeps no digest even where the feed
   * publishes one) or for a feed-resolved file with no published digest:
   * nothing may print a digest for one. */
  sha256: string | null;
  state: DictateModelState;
  facts: ModelFacts;
  catalogue: CatalogueJoin | null;
  /** Where this role's model came from. */
  from: ActiveFrom;
}

/** The speaking role's own read: whether `[tts]` is on, where its files
 * land, the voices the model carries and the reply voice it renders in. */
export interface SpeakingStatus {
  enabled: boolean;
  models_dir: string | null;
  /** The installed voice ids. */
  voices: string[];
  /** The reply voice id: the configured `[tts] voice`, else the engine
   * default. A skewed server's missing or non-string value narrows to `''`. */
  voice: string;
}

/** Everything the models page draws, in one read. */
export interface DictateModelsWire {
  enabled: boolean;
  models_dir: string | null;
  speaking: SpeakingStatus;
  in_use: InUseModel[];
}

/** The roles the core names. */
const ROLES: Exclude<ModelRole, 'other'>[] = ['transcribing', 'normalization', 'speaking'];

/**
 * A boundary value's fields, read one by one: a non-object becomes an empty
 * record, so no key it lacks throws on the way to a helper.
 */
function record(value: unknown): Record<string, unknown> {
  // A cast after the typeof guard: every field is read as unknown and narrowed
  // by the helpers below.
  return typeof value === 'object' && value !== null ? (value as Record<string, unknown>) : {};
}

function textOr(value: unknown, fallback: string): string {
  return typeof value === 'string' ? value : fallback;
}

function numberOr(value: unknown, fallback: number): number {
  return typeof value === 'number' ? value : fallback;
}

function textOrNull(value: unknown): string | null {
  return typeof value === 'string' ? value : null;
}

function numberOrNull(value: unknown): number | null {
  return typeof value === 'number' ? value : null;
}

/**
 * The snapshot as the types above describe it, with every union member and
 * row value narrowed HERE and not in a renderer.
 */
export function modelsFrom(data: DictateModelsWire): DictateModelsWire {
  const held = record(data);
  return {
    enabled: held['enabled'] === true,
    // An older server sends neither directory: `null` is the page's own
    // "not configured", where `undefined` would render as the word.
    models_dir: textOrNull(held['models_dir']),
    speaking: speakingFrom(held['speaking']),
    in_use: (Array.isArray(held['in_use']) ? held['in_use'] : []).map(rowFrom),
  };
}

/**
 * The speaking role's read, with every union narrowed here.
 *
 * A missing value is a server that predates the field: the page draws the
 * role as off rather than as a model that is not there.
 */
function speakingFrom(raw: unknown): SpeakingStatus {
  if (typeof raw !== 'object' || raw === null) {
    return { enabled: false, models_dir: null, voices: [], voice: '' };
  }
  const speaking = record(raw);
  const voices = speaking['voices'];
  const voice = speaking['voice'];
  return {
    enabled: speaking['enabled'] === true,
    models_dir: textOrNull(speaking['models_dir']),
    voices: Array.isArray(voices)
      ? voices.filter((entry): entry is string => typeof entry === 'string')
      : [],
    voice: typeof voice === 'string' ? voice : '',
  };
}

/** One in-use row with every declared field narrowed or defaulted. */
function rowFrom(raw: unknown): InUseModel {
  const model = record(raw);
  return {
    role: narrow(textOr(model['role'], ''), ROLES, 'other'),
    file: textOr(model['file'], ''),
    size: numberOr(model['size'], 0),
    sha256: textOrNull(model['sha256']),
    state: stateFrom(model['state']),
    facts: factsFrom(model['facts']),
    catalogue: catalogueFrom(model['catalogue']),
    from: fromFrom(model['from']),
  };
}

function factsFrom(raw: unknown): ModelFacts {
  const facts = record(raw);
  return {
    quant: textOrNull(facts['quant']),
    params: numberOrNull(facts['params']),
    license: textOrNull(facts['license']),
    runtime: textOrNull(facts['runtime']),
  };
}

function speedFrom(raw: unknown): SpeedFact | null {
  if (typeof raw !== 'object' || raw === null) return null;
  const speed = record(raw);
  const machine = speed['machine'];
  const backend = speed['backend'];
  const quant = speed['quant'];
  const xrtWall = speed['xrt_wall'];
  if (
    typeof machine !== 'string' ||
    typeof backend !== 'string' ||
    typeof quant !== 'string' ||
    typeof xrtWall !== 'number'
  ) {
    return null;
  }
  return { machine, backend, quant, xrt_wall: xrtWall };
}

function catalogueFrom(raw: unknown): CatalogueJoin | null {
  if (typeof raw !== 'object' || raw === null) return null;
  const join = record(raw);
  const variant = join['variant'];
  const displayName = join['display_name'];
  const sizeBytes = join['size_bytes'];
  const streaming = join['streaming'];
  const languages = join['languages'];
  if (
    typeof variant !== 'string' ||
    typeof displayName !== 'string' ||
    typeof sizeBytes !== 'number' ||
    typeof streaming !== 'boolean' ||
    !Array.isArray(languages)
  ) {
    return null;
  }
  return {
    variant,
    display_name: displayName,
    size_bytes: sizeBytes,
    streaming,
    languages: languages.filter((entry): entry is string => typeof entry === 'string'),
    speed: speedFrom(join['speed']),
  };
}

function failureFrom(raw: unknown): DictateFailure {
  const failure = record(raw);
  const mismatch = failure['hash_mismatch'];
  if (typeof mismatch === 'object' && mismatch !== null) {
    const held = record(mismatch);
    return {
      hash_mismatch: {
        path: textOr(held['path'], ''),
        expected: textOr(held['expected'], ''),
        actual: textOr(held['actual'], ''),
        size: numberOr(held['size'], 0),
      },
    };
  }
  const cancelled = failure['cancelled'];
  if (typeof cancelled === 'object' && cancelled !== null) {
    const held = record(cancelled);
    return { cancelled: { kept: numberOr(held['kept'], 0), total: numberOr(held['total'], 0) } };
  }
  return { other: { message: textOr(record(failure['other'])['message'], '') } };
}

function stateFrom(raw: unknown): DictateModelState {
  if (typeof raw === 'string') {
    // The string arm is checked against the shipped list inside modelStateFrom.
    return modelStateFrom(raw as DictateModelState);
  }
  const held = record(raw);
  const downloading = held['downloading'];
  if (typeof downloading === 'object' && downloading !== null) {
    const progress = record(downloading);
    return {
      downloading: {
        downloaded: numberOr(progress['downloaded'], 0),
        total: numberOr(progress['total'], 0),
        resumed_from: numberOrNull(progress['resumed_from']),
      },
    };
  }
  const failed = held['failed'];
  if (typeof failed === 'object' && failed !== null) return { failed: failureFrom(failed) };
  return 'pending';
}

/**
 * Where a role's model came from. `installed` left with the runtime pick, so
 * any tag outside config and pin narrows to `unknown`; a `config` arm must
 * carry its string key and variant or it cannot name a pin.
 */
function fromFrom(raw: unknown): ActiveFrom {
  const from = record(raw);
  const source = from['from'];
  if (source === 'pin') return { from: 'pin' };
  if (source !== 'config') return { from: 'unknown' };
  const key = from['key'];
  const variant = from['variant'];
  if (typeof key !== 'string' || typeof variant !== 'string') return { from: 'unknown' };
  return { from: 'config', key, variant };
}
