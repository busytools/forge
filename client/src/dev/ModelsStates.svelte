<script lang="ts">
  /**
   * The models page drawn in every state it takes, so the page can be put
   * beside `docs/book/src/ui/client/web-models.html` without a running forge.
   *
   * The specimens carry the mock's own words: three rows in the ordinary
   * state, the empty box when nothing is enabled, the dictation-only shape,
   * the mid-load and failed chips, and the route's own reading, refused and
   * catching-up states.
   *
   * Reached only from the development route, and only through `fixture.ts`'s
   * deferred import, so neither it nor its specimens reach the shipped bundle.
   */
  import Models from '../models/Models.svelte';
  import ModelsBody from '../models/ModelsBody.svelte';
  import type { DictateModelsWire, InUseModel } from '../wire/models';
  import type { Connection } from '../socket';
  import type { Store } from '../stores';
  import { Stores } from '../stores';
  import type { Subject } from '../protocol';

  const DICTATE_DIR = '/Users/you/Library/Caches/forge-dictate';
  const TTS_DIR = '/Users/you/Library/Caches/forge-tts';

  const transcribing: InUseModel = {
    role: 'transcribing',
    file: 'cohere-transcribe-03-2026-Q4_K_M.gguf',
    size: 1_558_162_944,
    sha256: '0ea56826d8bd5d74b7143a4a04e022dc1bb75452cfae49d98b6acb0c1d16a1fb',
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
      languages: ['en', 'fr', 'de', 'es'],
      speed: { machine: 'm4-max', backend: 'metal', quant: 'Q8_0', xrt_wall: 72.9 },
    },
    from: { from: 'pin' },
  };

  const cleanup: InUseModel = {
    role: 'normalization',
    file: 's1-mini-f16.gguf',
    size: 1_509_347_232,
    sha256: '0370da4f1bae19e3150bcafa33c5d396c15f97bf25519540a3e013db5cc00af4',
    state: 'ready',
    facts: {
      quant: 'F16',
      params: 596_000_000,
      license: 'Apache-2.0 + naming clause',
      runtime: 'llama.cpp',
    },
    catalogue: null,
    from: { from: 'pin' },
  };

  const speaking: InUseModel = {
    role: 'speaking',
    file: 'model_quantized.onnx',
    size: 92_361_116,
    sha256: 'fbae9257e1e05ffc727e951ef9b9c98418e6d79f1c9b6b13bd59f5c9028a1478',
    state: 'ready',
    facts: {
      quant: 'int8',
      params: 82_000_000,
      license: 'Apache-2.0',
      runtime: 'onnx',
    },
    catalogue: null,
    from: { from: 'pin' },
  };

  /** The ordinary page: both roles on, three models loaded. */
  function ordinary(): DictateModelsWire {
    return {
      enabled: true,
      models_dir: DICTATE_DIR,
      in_use: [transcribing, cleanup, speaking],
      speaking: {
        enabled: true,
        models_dir: TTS_DIR,
        voices: ['af_heart', 'bf_emma'],
        voice: 'af_heart',
      },
    };
  }

  /** `[tts]` off with `[dictate]` on: two rows and the dictation note. */
  function dictationOnly(): DictateModelsWire {
    return {
      enabled: true,
      models_dir: DICTATE_DIR,
      in_use: [transcribing, cleanup],
      speaking: { enabled: false, models_dir: null, voices: [], voice: '' },
    };
  }

  /** Neither role on, and nothing in use. */
  function nothingEnabled(): DictateModelsWire {
    return {
      enabled: false,
      models_dir: null,
      in_use: [],
      speaking: { enabled: false, models_dir: null, voices: [], voice: '' },
    };
  }

  /** The chips mid-load: verifying, fetching with its percent, loading, and
   * a configured reply voice. */
  function midLoad(): DictateModelsWire {
    return {
      ...ordinary(),
      speaking: { ...ordinary().speaking, voice: 'bf_emma' },
      in_use: [
        { ...transcribing, state: 'verifying' },
        {
          ...cleanup,
          state: { downloading: { downloaded: 42, total: 100, resumed_from: null } },
        },
        {
          ...speaking,
          state: 'loading',
          from: { from: 'config', key: 'speaking_model', variant: 'kokoro-82m-int8' },
        },
      ],
    };
  }

  /** The failed chip, beside a row still loading. */
  function failed(): DictateModelsWire {
    return {
      ...ordinary(),
      in_use: [
        { ...transcribing, state: { failed: { other: { message: 'the file is missing' } } } },
        { ...cleanup, state: 'fetched' },
        {
          ...speaking,
          state: { failed: { other: { message: 'the file is missing' } } },
          from: { from: 'config', key: 'speaking_model', variant: 'kokoro-82m-int8' },
        },
      ],
    };
  }

  /**
   * A connection that answers one models subscribe with a store seeded the
   * way each route state needs: loading, refused, or catching up with held
   * updates.
   */
  function connectionFor(seed: (store: Store) => void): Connection {
    const stores = new Stores();
    return {
      subscribe: (subject: Subject) => {
        const store = stores.open(subject);
        seed(store);
        return store;
      },
      unsubscribe: (subject: Subject) => stores.close(subject),
      onStatus: () => () => {},
    } as unknown as Connection;
  }

  const reading = connectionFor(() => {});
  const refused = connectionFor((store) => store.refuse('no models on this forge'));
  const catchingUp = connectionFor((store) => {
    store.set(ordinary(), 1);
    store.gap('version 3 over 1');
    store.unplaced({ in_use: [transcribing] });
    store.unplaced({ in_use: [cleanup] });
  });
</script>

<div class="models-states">
  <section data-state="ordinary">
    <h3>ordinary - three models in use, both roles on</h3>
    <ModelsBody wire={ordinary()} />
  </section>

  <section data-state="nothing-enabled">
    <h3>nothing enabled - the empty box, naming the key</h3>
    <ModelsBody wire={nothingEnabled()} />
  </section>

  <section data-state="dictation-only">
    <h3>dictation only - [tts] off: two rows and the dictation note</h3>
    <ModelsBody wire={dictationOnly()} />
  </section>

  <section data-state="mid-load">
    <h3>mid-load - verifying, fetching 42%, loading</h3>
    <ModelsBody wire={midLoad()} />
  </section>

  <section data-state="failed">
    <h3>failed chip - a row that failed, and a fetched one beside it</h3>
    <ModelsBody wire={failed()} />
  </section>

  <section data-state="reading">
    <h3>reading - connected, the snapshot has not landed</h3>
    <Models connection={reading} />
  </section>

  <section data-state="refused">
    <h3>refused - the server turned the subscription down</h3>
    <Models connection={refused} />
  </section>

  <section data-state="catching-up">
    <h3>catching up - a skipped version and held updates over the record drawn</h3>
    <Models connection={catchingUp} />
  </section>
</div>

<style>
  .models-states {
    display: flex;
    flex-direction: column;
    gap: 26px;
    padding: 20px 0 60px;
  }
  h3 {
    margin: 0;
    padding: 0 40px 8px;
    color: var(--dim);
    font-family: var(--mono);
    font-size: var(--fs-label);
    font-weight: 400;
    letter-spacing: 0.06em;
  }
  @media (max-width: 760px) {
    h3 {
      padding: 0 16px 8px;
    }
  }
</style>
