/**
 * The models page's wire and a connection that drives it, both for tests.
 *
 * **Nothing the shipped app imports may import this file.** It is mock data
 * and a fake server standing where real ones stand, and the app's only input
 * is the server URL. `fixture.test.ts` builds the bundle and fails on a
 * fixture reaching it - by a marker string, and this file carries none (the
 * models wire names no org). So the rule here is checked directly instead:
 * `testing.test.ts` sweeps the tree and fails if anything outside a test
 * imports this module.
 */

import type { Command, ServerMessage, Subject } from '../protocol';
import { PROTOCOL_VERSION } from '../protocol';
import type { Connection, ConnectionStatus } from '../socket';
import { Stores } from '../stores';
import { modelsFrom, type DictateModelsWire } from '../wire/models';
import { SubjectStreams } from '../wire/apply';

/** One catalogue row, from the feed's own published figures. */
function row(
  variant: string,
  display: string,
  family: string,
  params: number,
  license: string,
  size: number,
  speed: number,
  wer: number,
  languages: string[],
  streaming: boolean,
) {
  return {
    variant,
    display_name: display,
    family,
    params,
    license,
    languages,
    streaming,
    download: { quant: 'Q4_K_M', size_bytes: size },
    speed: { machine: 'm4-max', backend: 'metal', quant: 'Q8_0', xrt_wall: speed },
    wer: { dataset: 'fleurs', split: 'test', language: 'en', err_pct: wer },
  };
}

/** What a forge with both pins ready, a fresh feed and one proposal answers. */
export const modelsWire: DictateModelsWire = modelsFrom({
  enabled: true,
  models_dir: '/Users/you/Library/Caches/forge-dictate',
  in_use: [
    {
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
      at: null,
    },
    {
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
      at: null,
    },
    {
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
      from: { from: 'installed', variant: 'kokoro-82m-int8' },
      at: '2026-11-02T10:00:00Z',
    },
  ],
  // The recommended candidate is already on this machine, so the update row
  // draws the activation control rather than a download.
  installed: [
    {
      variant: 'granite-speech-5.0-470m-turboctc-nc',
      file: 'granite-speech-5.0-470m-turboctc-nc-Q4_K_M.gguf',
      url: 'https://huggingface.co/handy-computer/granite-speech-5.0-470m-turboctc-nc-gguf/resolve/main/granite-speech-5.0-470m-turboctc-nc-Q4_K_M.gguf',
      size: 279_000_000,
      facts: {
        quant: 'Q4_K_M',
        params: 473_014_752,
        license: 'CC-BY-NC-SA-4.0',
        runtime: 'transcribe.cpp',
      },
      at: '2026-10-07T09:00:00Z',
    },
    {
      variant: 'granite-speech-5.0-470m-turboctc',
      file: 'granite-speech-5.0-470m-turboctc-Q4_K_M.gguf',
      url: 'https://huggingface.co/handy-computer/granite-speech-5.0-470m-turboctc-gguf/resolve/main/granite-speech-5.0-470m-turboctc-Q4_K_M.gguf',
      size: 279_000_000,
      facts: {
        quant: 'Q4_K_M',
        params: 470_000_000,
        license: 'Apache-2.0',
        runtime: 'transcribe.cpp',
      },
      at: '2026-10-06T09:00:00Z',
    },
  ],
  install: { state: 'idle' },
  activate: { state: 'idle' },
  bench: { state: 'idle' },
  results: [],
  speaking_bench: { state: 'idle' },
  speaking_results: [],
  read_aloud: {
    recordings: [],
    recording: false,
    error: null,
    passage: 'I want the forge session to pick up where it left off.',
  },
  speaking: {
    enabled: true,
    models_dir: '/Users/you/Library/Caches/forge-tts',
    speaking_model: 'hexgrad/Kokoro-82M',
    active: {
      variant: 'kokoro-82m-int8',
      file: 'model_quantized.onnx',
      quant: 'int8',
      size: 92_361_116,
      installed: true,
      active: true,
    },
    from: 'installed',
    variants: [
      {
        variant: 'kokoro-82m-fp32',
        file: 'model.onnx',
        quant: 'fp32',
        size: 325_532_232,
        installed: false,
        active: false,
      },
      {
        variant: 'kokoro-82m-fp16',
        file: 'model_fp16.onnx',
        quant: 'fp16',
        size: 163_234_740,
        installed: false,
        active: false,
      },
      {
        variant: 'kokoro-82m-int8',
        file: 'model_quantized.onnx',
        quant: 'int8',
        size: 92_361_116,
        installed: true,
        active: true,
      },
    ],
    voices: ['af_heart', 'bf_emma'],
    voice: 'bf_emma',
  },
  check: { state: 'fresh', at: '2026-10-06T06:12:00Z', release: 'v0.3.1', skipped: 0 },
  updates: [
    {
      role: 'transcribing',
      file: 'cohere-transcribe-03-2026-Q4_K_M.gguf',
      current: { speed_x: 72.9, fleurs_en_wer: 5.08 },
      candidates: [
        {
          row: row(
            'granite-speech-5.0-470m-turboctc-nc',
            'Granite Speech 5.0 470M TurboCTC NC',
            'granite',
            473_014_752,
            'CC-BY-NC-SA-4.0',
            279_000_000,
            401.6,
            4.3,
            ['en'],
            false,
          ),
          verdict: 'recommended',
        },
        {
          row: row(
            'granite-speech-5.0-470m-turboctc',
            'Granite Speech 5.0 470M TurboCTC',
            'granite',
            470_000_000,
            'Apache-2.0',
            279_000_000,
            388.8,
            4.61,
            ['en'],
            false,
          ),
          verdict: 'beats_both',
        },
        {
          row: row(
            'qwen3-asr-1.7b',
            'Qwen3 ASR',
            'qwen',
            1_700_000_000,
            'Apache-2.0',
            1_320_000_000,
            51.3,
            3.23,
            ['en', 'zh', 'fr'],
            false,
          ),
          verdict: 'slower',
        },
      ],
    },
  ],
  rows: [
    row(
      'granite-speech-5.0-470m-turboctc',
      'Granite Speech 5.0 470M TurboCTC',
      'granite',
      470_000_000,
      'Apache-2.0',
      279_000_000,
      388.8,
      4.61,
      ['en'],
      false,
    ),
    // The feed carries the non-commercial twin too, and the page lists it:
    // only a PROPOSAL excludes one, which is the server's rule.
    row(
      'granite-speech-5.0-470m-turboctc-nc',
      'Granite Speech 5.0 470M TurboCTC NC',
      'granite',
      473_014_752,
      'CC-BY-NC-SA-4.0',
      279_000_000,
      401.6,
      4.3,
      ['en'],
      false,
    ),
    row(
      'parakeet-unified-en-0.6b',
      'Parakeet Unified EN',
      'parakeet',
      600_000_000,
      'CC-BY-4.0',
      477_000_000,
      218.8,
      3.99,
      ['en'],
      true,
    ),
    row(
      'qwen3-asr-1.7b',
      'Qwen3 ASR',
      'qwen',
      1_700_000_000,
      'Apache-2.0',
      1_320_000_000,
      51.3,
      3.23,
      ['en', 'zh', 'fr'],
      false,
    ),
  ],
} as unknown as DictateModelsWire);

/**
 * A connection a test drives by hand: what the page asked it to do, and a way
 * to hand it a frame.
 *
 * The stores are the real ones, because a subscription's lifecycle is what
 * this fakes around rather than anything about a store - and `arrive` writes
 * a snapshot into its store the way the socket does, so a read through the
 * store is the answer the server gave.
 */
export function fakeConnection() {
  const stores = new Stores();
  const streams = new SubjectStreams({
    store: (subject) => stores.get(subject),
    refresh: () => true,
    report: () => {},
  });
  const subscribed: Subject[] = [];
  const unsubscribed: Subject[] = [];
  const refreshed: Subject[] = [];
  const dispatched: Command[] = [];
  const messages = new Set<(message: ServerMessage) => void>();
  const statuses = new Set<(status: ConnectionStatus) => void>();

  const connection: Connection = {
    subscribe(what) {
      subscribed.push(what);
      return stores.open(what);
    },
    unsubscribe(what) {
      unsubscribed.push(what);
      return stores.close(what);
    },
    holds: (what) => stores.get(what) !== undefined,
    refresh(what) {
      refreshed.push(what);
      return true;
    },
    showing() {},
    claimVaultEnrolment() {},
    relist() {},
    declare() {},
    release() {},
    dispatch(command: Command) {
      dispatched.push(command);
      return Promise.resolve(null);
    },
    onMessage(fn) {
      messages.add(fn);
      return () => {
        messages.delete(fn);
      };
    },
    onStatus(fn) {
      statuses.add(fn);
      return () => {
        statuses.delete(fn);
      };
    },
    onAsk: () => () => {},
    more: () => false,
    commitDiff: () => false,
    fileContent: () => false,
    readDocument: () => false,
    seatRange: () => false,
    frame: () => false,
    sendChunk: () => Promise.resolve(false),
    watchCallOutput: () => {},
    store: () => undefined,
    settings: () => null,
    skew: () => null,
    serverProtocol: () => PROTOCOL_VERSION,
    status: () => 'open',
    lastHeard: () => null,
    onHeard: () => () => {},
    probe: () => {},
    close: () => {},
    browserInput: () => false,
    browserFileAnswer: () => false,
    onBrowserFrame: () => () => {},
  };

  return {
    connection,
    subscribed,
    unsubscribed,
    refreshed,
    dispatched,
    /** Everything still attached to the connection. */
    listening: () => messages.size + statuses.size,
    /**
     * One frame as the server sent it: the store is written the way the
     * socket writes it first, so a read of it is the answer the server gave,
     * and then every listener hears it.
     */
    arrive(message: ServerMessage) {
      // **A record lands through the transport's own rule**, version and gap
      // included, so a test drives the page through the same placement a live
      // socket does.
      if (message.kind === 'snapshot') {
        streams.snapshot(message.subject, message.version, message.data);
      }
      if (message.kind === 'patch') {
        streams.patch(message.subject, message.version, message.data);
      }
      if (message.kind === 'error' && message.what === 'subscribe') {
        stores.get(MODELS)?.refuse(message.why);
      }
      for (const fn of [...messages]) fn(message);
    },
  };
}

/** The models page's subject, which this page watches for its whole life. */
export const MODELS: Subject = 'dictate_models';
