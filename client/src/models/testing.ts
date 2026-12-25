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

/** What a forge with both roles enabled, three models loaded and the
 * speaking role carrying two voices answers. */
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
      from: { from: 'pin' },
    },
  ],
  speaking: {
    enabled: true,
    models_dir: '/Users/you/Library/Caches/forge-tts',
    voices: ['af_heart', 'bf_emma'],
    voice: 'af_heart',
  },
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
    dispatchPage: () => false,
    watchDispatch: () => false,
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
