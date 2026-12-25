import { describe, expect, it } from 'vitest';

import { modelsFrom, type DictateModelsWire, type InUseModel } from './models';

/**
 * A payload of the shape `crates/forge-workspace/src/catalogue.rs` writes,
 * with the members a narrowing test cares about left overridable.
 */
function payload(over: Partial<Record<string, unknown>> = {}): DictateModelsWire {
  return {
    enabled: true,
    models_dir: '/tmp/models',
    in_use: [
      {
        role: 'transcribing',
        file: 'cohere-transcribe-03-2026-Q4_K_M.gguf',
        size: 1_558_162_944,
        sha256: '0ea56826',
        state: 'ready',
        facts: {
          quant: 'Q4_K_M',
          params: 2_049_026_832,
          license: 'Apache-2.0',
          runtime: 'transcribe.cpp',
        },
        catalogue: null,
        from: { from: 'pin' },
      },
      {
        role: 'normalization',
        file: 's1-mini-f16.gguf',
        size: 1_509_347_232,
        sha256: '0370da4f',
        state: 'loading',
        facts: { quant: 'F16', params: 596_000_000, license: 'Apache-2.0', runtime: 'llama.cpp' },
        catalogue: null,
        from: { from: 'pin' },
      },
    ],
    speaking: {
      enabled: true,
      models_dir: '/tmp/tts-models',
      voices: ['af_heart'],
      voice: 'af_heart',
    },
    ...over,
  } as unknown as DictateModelsWire;
}

describe("the models page's snapshot, narrowed once where it enters", () => {
  /**
   * The trimmed read carries exactly its four fields, and nothing a removed
   * field might still send crosses into the page.
   */
  it('carries the four trimmed fields and nothing a removed field sends', () => {
    const wire = modelsFrom(
      payload({
        check: { state: 'fresh', at: '2026-10-06T06:12:00Z' },
        updates: [],
        installed: [],
        bench: { state: 'idle' },
        at: '2026-01-01T00:00:00Z',
      }),
    );

    expect(Object.keys(wire).sort()).toEqual(['enabled', 'in_use', 'models_dir', 'speaking']);
    expect(wire.enabled).toBe(true);
    expect(wire.models_dir).toBe('/tmp/models');
    expect(wire.speaking).toEqual({
      enabled: true,
      models_dir: '/tmp/tts-models',
      voices: ['af_heart'],
      voice: 'af_heart',
    });
    expect(wire.in_use[0]).toEqual({
      role: 'transcribing',
      file: 'cohere-transcribe-03-2026-Q4_K_M.gguf',
      size: 1_558_162_944,
      sha256: '0ea56826',
      state: 'ready',
      facts: {
        quant: 'Q4_K_M',
        params: 2_049_026_832,
        license: 'Apache-2.0',
        runtime: 'transcribe.cpp',
      },
      catalogue: null,
      from: { from: 'pin' },
    });
  });

  /**
   * An older server sends neither directory and no speaking read: the page
   * draws the role as off rather than as a model that is not there.
   */
  it('defaults a missing speaking read to off, with no directory', () => {
    const wire = modelsFrom(payload({ models_dir: undefined, speaking: undefined }));

    expect(wire.models_dir).toBeNull();
    expect(wire.speaking).toEqual({
      enabled: false,
      models_dir: null,
      voices: [],
      voice: '',
    });
  });

  /** The speaking read narrows its own values: a non-list voices, a non-string
   * voice and a non-boolean enabled are drawn as absent, not passed through. */
  it('narrows the speaking read at the boundary', () => {
    const wire = modelsFrom(
      payload({
        speaking: {
          enabled: 'yes',
          models_dir: undefined,
          voices: ['af_heart', 7, null],
          voice: 42,
        },
      }),
    );

    expect(wire.speaking).toEqual({
      enabled: false,
      models_dir: null,
      voices: ['af_heart'],
      voice: '',
    });
    const withoutVoice = modelsFrom(
      payload({ speaking: { enabled: true, voices: 'many', voice: null } }),
    ).speaking;
    expect(withoutVoice.voices).toEqual([]);
    expect(withoutVoice.voice).toBe('');
  });

  /**
   * A role outside the three the core names is a model all the same, and a
   * row that dropped it would hide a model. `other` is what the row's role
   * cell words, so the row is still drawn.
   */
  it('narrows a role outside the shipped set', () => {
    const wire = modelsFrom(
      payload({
        in_use: [{ ...(payload().in_use[0] as InUseModel), role: 'summarizing' }],
      }),
    );

    expect(wire.in_use[0]?.role).toBe('other');
  });

  /**
   * A model's own state is the same union the home's dictate card narrows, and
   * the same fallback the home chose: `pending` is drawn without claiming a
   * load the machine may not be doing.
   */
  it('narrows a model state outside the shipped set to pending', () => {
    const wire = modelsFrom(
      payload({ in_use: [{ ...(payload().in_use[0] as InUseModel), state: 'warming' }] }),
    );

    expect(wire.in_use[0]?.state).toBe('pending');
    const downloading = modelsFrom(
      payload({
        in_use: [
          {
            ...(payload().in_use[0] as InUseModel),
            state: { downloading: { downloaded: 10, total: 100, resumed_from: null } },
          },
        ],
      }),
    );
    expect(downloading.in_use[0]?.state).toEqual({
      downloading: { downloaded: 10, total: 100, resumed_from: null },
    });
  });

  /**
   * **A failed row keeps its failure and its own arm.** Narrowing a `failed`
   * state to `pending` would draw a model as not yet loaded when the server
   * reported why it failed; each failure arm crosses whole.
   */
  it('narrows a failed model state through the models boundary', () => {
    const stateOf = (state: unknown) =>
      modelsFrom(payload({ in_use: [{ ...(payload().in_use[0] as InUseModel), state }] })).in_use[0]
        ?.state;

    expect(stateOf({ failed: { other: { message: 'boom' } } })).toEqual({
      failed: { other: { message: 'boom' } },
    });
    expect(stateOf({ failed: { cancelled: { kept: 1, total: 2 } } })).toEqual({
      failed: { cancelled: { kept: 1, total: 2 } },
    });
    expect(
      stateOf({
        failed: { hash_mismatch: { path: 'a.gguf', expected: 'x', actual: 'y', size: 3 } },
      }),
    ).toEqual({
      failed: { hash_mismatch: { path: 'a.gguf', expected: 'x', actual: 'y', size: 3 } },
    });
  });

  /**
   * Where a role's model came from narrows to config, pin or unknown. A
   * source outside the shipped set keeps the row - the model is still in
   * use - and says only that this client cannot place it. `installed` left
   * the server with the runtime pick, so a v1.2.40 server's pick narrows to
   * `unknown`.
   */
  it('narrows an active-model source outside the shipped set, keeping its own', () => {
    const sourced = (from: unknown) =>
      modelsFrom(payload({ in_use: [{ ...(payload().in_use[0] as InUseModel), from }] })).in_use[0]
        ?.from;

    expect(sourced({ from: 'borrowed' })).toEqual({ from: 'unknown' });
    expect(sourced({ from: 'installed', variant: 'granite' })).toEqual({ from: 'unknown' });
    expect(sourced({ from: 'installed' })).toEqual({ from: 'unknown' });
    expect(sourced({ from: 'pin' })).toEqual({ from: 'pin' });
    expect(sourced({ from: 'config', key: 'transcribe_model', variant: 'granite' })).toEqual({
      from: 'config',
      key: 'transcribe_model',
      variant: 'granite',
    });
    expect(sourced({ from: 'config' })).toEqual({ from: 'unknown' });
    expect(sourced({ from: 'config', key: 'transcribe_model' })).toEqual({ from: 'unknown' });
    expect(sourced({ from: 'config', variant: 'granite' })).toEqual({ from: 'unknown' });
    expect(sourced({ from: 'config', key: 7, variant: 'granite' })).toEqual({ from: 'unknown' });
  });

  /** A row that carries no facts at all narrows to null facts, so the
   * renderer reads the declared shape rather than throwing on undefined. */
  it('narrows a row without facts to null facts', () => {
    const row = modelsFrom(
      payload({ in_use: [{ ...(payload().in_use[0] as InUseModel), facts: undefined }] }),
    ).in_use[0];

    expect(row?.facts).toEqual({ quant: null, params: null, license: null, runtime: null });
  });

  /** A row's scalars and feed join narrow at the boundary too: a non-string
   * file reads empty, a malformed join is absent, and the renderer never
   * meets a value its declared type does not cover. */
  it("narrows a row's scalars at the boundary", () => {
    const row = modelsFrom(
      payload({
        in_use: [
          {
            ...(payload().in_use[0] as InUseModel),
            file: 42,
            size: 'big',
            sha256: 7,
            state: 'warming',
            catalogue: { variant: 'x', languages: ['en', 7], speed: 'fast' },
          },
        ],
      }),
    ).in_use[0];

    expect(row?.file).toBe('');
    expect(row?.size).toBe(0);
    expect(row?.sha256).toBeNull();
    expect(row?.state).toBe('pending');
    expect(row?.catalogue).toBeNull();
  });

  /**
   * A well-formed row's facts and feed join cross whole: a narrowing that
   * dropped one would empty a row.
   */
  it('carries the facts and the catalogue join whole', () => {
    const wire = modelsFrom(payload());

    expect(wire.in_use[0]?.facts).toEqual({
      quant: 'Q4_K_M',
      params: 2_049_026_832,
      license: 'Apache-2.0',
      runtime: 'transcribe.cpp',
    });
    const joined = modelsFrom(
      payload({
        in_use: [
          {
            ...(payload().in_use[0] as InUseModel),
            catalogue: {
              variant: 'cohere-transcribe-03-2026',
              display_name: 'Cohere Transcribe',
              size_bytes: 1_558_162_944,
              streaming: false,
              languages: ['en'],
              speed: { machine: 'm4-max', backend: 'metal', quant: 'Q8_0', xrt_wall: 72.9 },
            },
          },
        ],
      }),
    );
    expect(joined.in_use[0]?.catalogue?.speed?.xrt_wall).toBe(72.9);
    expect(joined.in_use[0]?.catalogue?.languages).toEqual(['en']);
  });

  /** A row whose optional values are absent narrows them to `null` rather than
   * leaving `undefined` for the renderer to print. */
  it('narrows absent optional row values to null', () => {
    const wire = modelsFrom(
      payload({
        in_use: [
          {
            ...(payload().in_use[0] as InUseModel),
            sha256: undefined,
            catalogue: undefined,
          },
        ],
      }),
    );

    expect(wire.in_use[0]?.sha256).toBeNull();
    expect(wire.in_use[0]?.catalogue).toBeNull();
  });
});
