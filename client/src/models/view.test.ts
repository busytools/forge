import { describe, expect, it } from 'vitest';

import type { InUseModel, SpeakingStatus } from '../wire/models';
import { modelsFrom, type DictateModelsWire } from '../wire/models';
import {
  activeSource,
  inUseRowFacts,
  languagesLabel,
  modelChip,
  paramsLabel,
  roleWord,
  sizeLabel,
  sourceLine,
  speedLabel,
  voicesLine,
  type FactPart,
} from './view';

/** One in-use row, for the fact lines. */
function inUse(over: Partial<InUseModel> = {}): InUseModel {
  return {
    role: 'transcribing',
    file: 'cohere-transcribe-03-2026-Q4_K_M.gguf',
    size: 1_558_162_944,
    sha256: '0ea56826d8bd5d74',
    state: 'ready',
    facts: {
      quant: 'Q4_K_M',
      params: 2_049_026_832,
      license: 'Apache-2.0',
      runtime: 'transcribe.cpp',
    },
    catalogue: {
      variant: 'cohere-transcribe-03-2026',
      display_name: 'Cohere Transcribe',
      size_bytes: 1_558_162_944,
      streaming: false,
      languages: ['en'],
      speed: { machine: 'm4-max', backend: 'metal', quant: 'Q8_0', xrt_wall: 72.9 },
    },
    from: { from: 'pin' },
    ...over,
  };
}

/** A facts line as the page renders it, joining with the separator except on
 * a glued part. */
function lineText(parts: FactPart[]): string {
  return parts
    .map((part, i) => (i > 0 && part.glue !== true ? ` \u{b7} ${part.text}` : part.text))
    .join('');
}

describe('the numbers the rows draw', () => {
  /**
   * Decimal units with the mock's own precision: a machine that read these as
   * binary (GiB) would draw 1.45 GB for the same file, and a reader comparing
   * the row against the catalogue it came from would find no such number.
   */
  it('sizes a download in decimal units, two decimals at the gigabyte', () => {
    expect(sizeLabel(1_558_162_944)).toBe('1.56 GB');
    expect(sizeLabel(1_509_347_232)).toBe('1.51 GB');
    expect(sizeLabel(279_000_000)).toBe('279 MB');
    expect(sizeLabel(64_044)).toBe('64 KB');
    expect(sizeLabel(1_004_800)).toBe('1 MB');
  });

  /**
   * A parameter count in the unit a reader scans for, not ten digits - and
   * the millions rounded, because the feed's own figure for the speaking
   * model is 82,000,000 and `82.00M` is a precision nobody reads for.
   */
  it('names a parameter count by its unit', () => {
    expect(paramsLabel(2_049_026_832)).toBe('2.05B');
    expect(paramsLabel(596_000_000)).toBe('596M');
    expect(paramsLabel(82_000_000)).toBe('82M');
  });

  it('keeps one decimal on a speed, which is the number the feed measures', () => {
    expect(speedLabel(72.9)).toBe('72.9\u{d7}');
    expect(speedLabel(214)).toBe('214.0\u{d7}');
  });

  it('says what a language list means to the pin', () => {
    expect(languagesLabel(['en'])).toBe('English only');
    expect(languagesLabel(['en', 'fr'])).toBe('2 languages');
    expect(languagesLabel(['de', 'fr'])).toBe('2 languages');
    // Nothing measured draws nothing, here as everywhere: an empty list is
    // not the same claim as "unknown".
    expect(languagesLabel([])).toBeNull();
  });
});

describe('the marks and words the page draws', () => {
  /**
   * The role cell: the pin's own words, and `other` for a role this client is
   * older than - a row that dropped the model instead would hide a pin.
   */
  it('words a role, and keeps an unknown one as a row', () => {
    expect(roleWord('transcribing')).toBe('transcribing');
    expect(roleWord('normalization')).toBe('cleanup');
    expect(roleWord('speaking')).toBe('speaking');
    expect(roleWord('other')).toBe('model');
  });

  /**
   * A model's chip: the state's own word with the mark that carries it by
   * shape. The load in flight is the ring, a failure is the cross, and ready
   * is the disc - never colour alone.
   */
  it('draws a model state as a word and a shape', () => {
    expect(modelChip('ready')).toEqual({ mark: 'ok', text: 'loaded' });
    expect(modelChip('pending')).toEqual({ mark: 'off', text: 'waiting' });
    expect(modelChip('verifying')).toEqual({ mark: 'live', text: 'verifying' });
    expect(modelChip('fetched')).toEqual({ mark: 'live', text: 'fetched' });
    expect(modelChip('loading')).toEqual({ mark: 'live', text: 'loading' });
    expect(modelChip({ failed: { other: { message: 'x' } } }).mark).toBe('failed');
  });

  /**
   * A download in flight carries how far it has got: the wire sends both
   * numbers, and a chip that dropped the fraction would leave a reader with
   * "fetching" for the minutes a 1.5 GB file takes.
   */
  it("carries a download's progress in its chip", () => {
    expect(modelChip({ downloading: { downloaded: 38, total: 100, resumed_from: null } })).toEqual({
      mark: 'live',
      text: 'fetching 38%',
    });
  });
});

describe('the in-use rows', () => {
  it("states the pinned facts and the feed's measurement", () => {
    expect(inUseRowFacts(inUse())).toEqual({
      pinned: [
        { text: '1.56 GB', hl: true },
        { text: 'Q4_K_M' },
        { text: '2.05B params' },
        { text: 'sha 0ea56826' },
        { text: 'Apache-2.0' },
      ],
      measured: [
        { text: 'metal' },
        { text: '72.9\u{d7} realtime on m4-max', hl: true },
        { text: 'English only' },
      ],
    });
  });

  /**
   * **A model with no published digest draws no digest.** Every pin carries
   * one; a model downloaded from the feed's docs has none, and a row that
   * printed a placeholder would be claiming bytes nobody checked.
   */
  it('draws no digest for a model that has none', () => {
    const facts = inUseRowFacts(inUse({ sha256: null }));

    expect(facts.pinned.some((part) => part.text.startsWith('sha '))).toBe(false);
    expect(facts.pinned[0]).toEqual({ text: '1.56 GB', hl: true });
  });

  /**
   * A pin the feed does not carry still draws its own facts: the file, its
   * quant and its digest are the pin's, and a row that hid them because the
   * feed had no entry would hide the model in use. The runtime stands where
   * the measurement would be.
   */
  it('draws a pin the feed has no entry for', () => {
    const facts = inUseRowFacts(inUse({ catalogue: null }));

    expect(facts.pinned[0]).toEqual({ text: '1.56 GB', hl: true });
    expect(facts.measured).toEqual([{ text: 'transcribe.cpp' }, { text: 'not in the feed' }]);
  });

  /** A model that declares no runtime draws only the feed's absence, never a
   * stand-in measurement. */
  it('draws only the feed absence when nothing declares a runtime', () => {
    const facts = inUseRowFacts(
      inUse({
        catalogue: null,
        facts: { quant: 'F16', params: null, license: null, runtime: null },
      }),
    );

    expect(facts.measured).toEqual([{ text: 'not in the feed' }]);
  });
});

describe("where a role's model came from", () => {
  /** The config pin names its key, because that key is what sets the role. */
  it('names the [dictate] key a config pin holds the role with', () => {
    expect(activeSource({ from: 'config', key: 'transcribe_model', variant: 'granite' })).toBe(
      'pinned by [dictate] transcribe_model',
    );
  });

  it('says the compiled default for a pin, and names a source it cannot read', () => {
    expect(activeSource({ from: 'pin' })).toBe('compiled default');
    expect(activeSource({ from: 'unknown' })).toBe('set by another forge build');
  });

  /**
   * A source outside config and pin is named without a direction: a v1.2.40
   * server's retired runtime pick and a newer server's unknown tag both draw
   * the same neutral label, while config and pin keep their own.
   */
  it('draws the same neutral label for both skew directions', () => {
    const label = (from: unknown): string | null => {
      const wire = modelsFrom({
        enabled: true,
        models_dir: null,
        speaking: { enabled: false, models_dir: null, voices: [], voice: '' },
        in_use: [{ ...inUse(), from }],
      } as unknown as DictateModelsWire);
      const row = wire.in_use[0];
      return row === undefined ? null : sourceLine(row);
    };

    expect(label({ from: 'installed', variant: 'granite-speech-5.0-470m-turboctc' })).toBe(
      'set by another forge build',
    );
    expect(label({ from: 'next-build-source', variant: 'granite' })).toBe(
      'set by another forge build',
    );
    expect(label({ from: 'config', key: 'transcribe_model', variant: 'granite' })).toBe(
      'pinned by [dictate] transcribe_model',
    );
    expect(label({ from: 'pin' })).toBe('compiled default');
  });

  /** **A pinned speaking model names `[tts]`, not `[dictate]`.** Both roles
   * read their pin off the same source shape, so the section word comes from
   * the key rather than from a second field the wire would have to carry. */
  it('names the table a speaking model is pinned in', () => {
    const speaking: InUseModel = {
      role: 'speaking',
      file: 'model_quantized.onnx',
      size: 92_361_116,
      sha256: 'fbae9257',
      state: 'ready',
      facts: { quant: 'int8', params: 82_000_000, license: 'Apache-2.0', runtime: 'onnx' },
      catalogue: null,
      from: { from: 'config', key: 'speaking_model', variant: 'kokoro-82m-int8' },
    };
    expect(sourceLine(speaking)).toBe('pinned by [tts] speaking_model');
    expect(sourceLine({ ...speaking, from: { from: 'pin' } })).toBe('compiled default');
  });
});

describe('the speaking voices line', () => {
  function speaking(over: Partial<SpeakingStatus> = {}): SpeakingStatus {
    return {
      enabled: true,
      models_dir: '/tmp/tts',
      voices: ['af_heart', 'bf_emma'],
      voice: 'af_heart',
      ...over,
    };
  }

  /**
   * The mock's own words, visual truth: the reply voice the wire sends, the
   * key that sets it, and no count off a list the line does not print.
   */
  it("renders the mock's words with the reply voice the wire sends", () => {
    const parts = voicesLine(speaking());

    expect(lineText(parts)).toBe(
      'voices the model carries \u{b7} reply voice af_heart \u{b7} [tts] voice sets it',
    );
    expect(parts.find((part) => part.hl === true)).toEqual({
      text: 'af_heart',
      hl: true,
      glue: true,
    });
    expect(parts.find((part) => part.code === true)?.text).toBe('[tts] voice');
  });

  /** A configured voice replaces the engine default in the same place. */
  it('names the configured voice when one is set', () => {
    expect(lineText(voicesLine(speaking({ voice: 'bf_emma' })))).toBe(
      'voices the model carries \u{b7} reply voice bf_emma \u{b7} [tts] voice sets it',
    );
  });

  /** A wire that carries no reply voice id is drawn as the engine default in
   * words, not as a fabricated voice name. */
  it('falls back to the engine default words when the wire carries no voice id', () => {
    const parts = voicesLine(speaking({ voice: '' }));

    expect(lineText(parts)).toBe(
      'voices the model carries \u{b7} reply voice the engine default \u{b7} [tts] voice sets it',
    );
    expect(parts.some((part) => part.hl === true)).toBe(false);
  });
});
