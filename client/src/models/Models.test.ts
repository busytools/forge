// @vitest-environment jsdom
import { mount, tick, unmount } from 'svelte';
import { afterEach, describe, expect, it } from 'vitest';

import type { DictateModelsWire } from '../wire/models';
import type { DictateModelState } from '../wire/types';
import Models from './Models.svelte';
import ModelsBody from './ModelsBody.svelte';
import { fakeConnection, MODELS, modelsWire } from './testing';

const drawn: ReturnType<typeof mount>[] = [];
const hosts: HTMLElement[] = [];

afterEach(() => {
  for (const component of drawn.splice(0)) void unmount(component);
  for (const host of hosts.splice(0)) host.remove();
});

/** The page as it draws, mounted so a row can be reached. */
function open(wire: DictateModelsWire = modelsWire): HTMLElement {
  const host = document.createElement('div');
  document.body.append(host);
  hosts.push(host);
  const component = mount(ModelsBody, { target: host, props: { wire } });
  drawn.push(component);
  return host;
}

/** One in-use row, by the role word it draws. */
function rowFor(host: HTMLElement, role: string): HTMLElement {
  const row = [...host.querySelectorAll<HTMLElement>('.model')].find(
    (entry) => entry.querySelector('.role')?.textContent?.trim() === role,
  );
  if (row === undefined) throw new Error(`the page drew no ${role} row`);
  return row;
}

/** One in-use row with the state overridden, for the chip cases. */
function withState(state: DictateModelState, role: 'transcribing' | 'normalization' | 'speaking') {
  return {
    ...modelsWire,
    in_use: modelsWire.in_use.map((model) => (model.role === role ? { ...model, state } : model)),
  };
}

describe('the models page as it draws', () => {
  /**
   * The three rows, each with the facts its side is read from: the pin's own
   * declaration on the first line, the feed's measurement on the second when
   * the feed carries the file, the source line, and the live state chip.
   */
  it('draws the three models in use with their own facts', () => {
    const host = open();

    const transcribing = rowFor(host, 'transcribing');
    expect(transcribing.textContent).toContain('cohere-transcribe-03-2026-Q4_K_M.gguf');
    expect(transcribing.textContent).toContain('1.56 GB');
    expect(transcribing.textContent).toContain('metal');
    expect(
      transcribing.querySelector('.chip .dot.ok'),
      'a ready row draws the disc',
    ).not.toBeNull();
    expect(transcribing.textContent).toContain('loaded');

    // The normalizer is in no feed and still draws: its own runtime stands
    // where the measurement would be.
    const cleanup = rowFor(host, 'cleanup');
    expect(cleanup.textContent).toContain('s1-mini-f16.gguf');
    expect(cleanup.textContent).toContain('not in the feed');

    const speaking = rowFor(host, 'speaking');
    expect(speaking.textContent).toContain('model_quantized.onnx');
    expect(speaking.textContent).toContain('92 MB');
  });

  /**
   * **The speaking row carries the voices line in the mock's own words.**
   * The wire sends the effective reply voice (`af_heart`, the engine default
   * in the fixture); no count is claimed off a list the line does not print.
   */
  it('draws the speaking voices line with the reply voice the wire sends', () => {
    const host = open();

    const speaking = rowFor(host, 'speaking');
    expect(speaking.textContent).toContain(
      'voices the model carries \u{b7} reply voice af_heart \u{b7} [tts] voice sets it',
    );
    const voices = [...speaking.querySelectorAll('.meta')].find((meta) =>
      meta.textContent?.includes('voices the model carries'),
    );
    expect(voices?.querySelector('b')?.textContent).toBe('af_heart');
    expect(voices?.querySelector('code')?.textContent).toBe('[tts] voice');
    expect(rowFor(host, 'transcribing').textContent).not.toContain('voices the model carries');
    expect(rowFor(host, 'cleanup').textContent).not.toContain('voices the model carries');
  });

  /** A configured reply voice replaces the engine default in the same place. */
  it('names the configured reply voice when one is set', () => {
    const host = open({
      ...modelsWire,
      speaking: { ...modelsWire.speaking, voice: 'bf_emma' },
    });

    expect(rowFor(host, 'speaking').textContent).toContain(
      'voices the model carries \u{b7} reply voice bf_emma \u{b7} [tts] voice sets it',
    );
  });

  /** A wire that carries no reply voice id draws the engine default words. */
  it('names the engine default when the wire carries no reply voice', () => {
    const host = open({
      ...modelsWire,
      speaking: { ...modelsWire.speaking, voice: '' },
    });

    expect(rowFor(host, 'speaking').textContent).toContain(
      'voices the model carries \u{b7} reply voice the engine default \u{b7} [tts] voice sets it',
    );
  });

  /** `[tts]` off: no voices line, whatever the speaking row's own state. */
  it('keeps the voices line out when speaking is off', () => {
    const host = open({
      ...modelsWire,
      speaking: { ...modelsWire.speaking, enabled: false },
    });

    expect(rowFor(host, 'speaking').textContent).not.toContain('voices the model carries');
  });

  /** Where a role's model came from is each row's own source line. */
  it('names where each role came from', () => {
    const host = open({
      ...modelsWire,
      in_use: modelsWire.in_use.map((model) => {
        if (model.role === 'transcribing') {
          return {
            ...model,
            from: { from: 'config' as const, key: 'transcribe_model', variant: 'cohere' },
          };
        }
        if (model.role === 'speaking') {
          return {
            ...model,
            from: { from: 'config' as const, key: 'speaking_model', variant: 'kokoro' },
          };
        }
        return model;
      }),
    });

    expect(rowFor(host, 'transcribing').textContent).toContain(
      'pinned by [dictate] transcribe_model',
    );
    expect(rowFor(host, 'speaking').textContent).toContain('pinned by [tts] speaking_model');
  });

  /**
   * The two notes are each gated: the dictation note on `[dictate] enabled`
   * and a directory, the speaking note on `[tts] enabled` and its own.
   */
  it('draws the dictation note only when dictation is enabled with a directory', () => {
    const host = open();
    expect(host.textContent).toContain(
      'dictation files live in /Users/you/Library/Caches/forge-dictate',
    );

    const noDir = open({ ...modelsWire, models_dir: null });
    expect(noDir.textContent).not.toContain('dictation files live in');

    const off = open({ ...modelsWire, enabled: false });
    expect(off.textContent).not.toContain('dictation files live in');
  });

  it('draws the speaking note only when speaking is enabled with a directory', () => {
    const host = open();
    expect(host.textContent).toContain(
      'speaking files live in /Users/you/Library/Caches/forge-tts',
    );

    const noDir = open({
      ...modelsWire,
      speaking: { ...modelsWire.speaking, models_dir: null },
    });
    expect(noDir.textContent).not.toContain('speaking files live in');

    const off = open({
      ...modelsWire,
      speaking: { ...modelsWire.speaking, enabled: false },
    });
    expect(off.textContent).not.toContain('speaking files live in');
  });

  /**
   * **Nothing in use is its own state**, and it draws the empty box naming
   * the key rather than an empty list or the notes beside it.
   */
  it('draws the empty box with no notes when no model is in use', () => {
    const host = open({
      ...modelsWire,
      enabled: false,
      in_use: [],
      speaking: { ...modelsWire.speaking, enabled: false },
    });

    expect(host.textContent).toContain('no model is in use');
    expect(host.textContent).toContain('[dictate] enabled');
    expect(host.querySelectorAll('.model').length).toBe(0);
    expect(host.querySelectorAll('.note').length).toBe(0);
  });

  /** An empty list draws the box alone even when both roles have a
   * directory: the notes describe the files in use, and there are none. */
  it('draws no notes beside the empty box even with both directories set', () => {
    const host = open({ ...modelsWire, in_use: [] });

    expect(host.textContent).toContain('no model is in use');
    expect(host.querySelectorAll('.note').length).toBe(0);
  });

  /** The mid-load chips and the failed chip, on the rows in use. */
  it('draws the mid-load chips and the failed chip', () => {
    const verifying = open(withState('verifying', 'transcribing'));
    expect(rowFor(verifying, 'transcribing').textContent).toContain('verifying');
    expect(rowFor(verifying, 'transcribing').querySelector('.dot.live')).not.toBeNull();

    const fetching = open(
      withState(
        { downloading: { downloaded: 42, total: 100, resumed_from: null } },
        'normalization',
      ),
    );
    expect(rowFor(fetching, 'cleanup').textContent).toContain('fetching 42%');
    expect(rowFor(fetching, 'cleanup').querySelector('.dot.live')).not.toBeNull();

    const failed = open(withState({ failed: { other: { message: 'boom' } } }, 'speaking'));
    expect(rowFor(failed, 'speaking').textContent).toContain('failed');
    expect(rowFor(failed, 'speaking').querySelector('.dot.failed')).not.toBeNull();
  });

  /**
   * **The page has nothing to press but the way back to the home.** Every
   * lifecycle control left with the status view, and a page that still drew
   * one would offer an action the wire no longer carries.
   */
  it('draws no lifecycle control and only the home link', () => {
    for (const wire of [
      modelsWire,
      { ...modelsWire, in_use: [], enabled: false },
      withState('loading', 'transcribing'),
      withState(
        { downloading: { downloaded: 42, total: 100, resumed_from: null } },
        'normalization',
      ),
    ]) {
      const host = open(wire);
      expect(host.querySelectorAll('button, input, select, textarea').length).toBe(0);
      const links = [...host.querySelectorAll('a')];
      expect(links.length).toBe(1);
      expect(links[0]?.getAttribute('href')).toBe('/');
      expect(links[0]?.textContent).toContain('home');
    }
  });

  /** The header names the page and the three roles only; the page's root is
   * the route's own `models-page`. */
  it('draws the header with the three role words', () => {
    const host = open();
    expect(host.querySelector('main.models-page')).not.toBeNull();
    expect(host.querySelector('h1')?.textContent).toBe('Models');
    expect(host.querySelector('header .s')?.textContent).toBe(
      'transcribing \u{b7} cleanup \u{b7} speaking',
    );
  });
});

describe('the models route as it draws', () => {
  /** Mount the route on a connection a test drives, over a fresh host. */
  function route(forge: ReturnType<typeof fakeConnection>): HTMLElement {
    const host = document.createElement('div');
    document.body.append(host);
    hosts.push(host);
    const component = mount(Models, { target: host, props: { connection: forge.connection } });
    drawn.push(component);
    return host;
  }

  /** No connection, no read: the page says it is reading rather than drawing
   * an empty page. */
  it('draws the loading line before the first read lands', () => {
    const host = document.createElement('div');
    document.body.append(host);
    hosts.push(host);
    const component = mount(Models, { target: host, props: { connection: null } });
    drawn.push(component);

    expect(host.textContent).toContain('Reading the models...');
    expect(host.querySelector('.models-page .block')).toBeNull();
    expect(host.querySelectorAll('main.models-page').length, 'one page root').toBe(1);
  });

  /**
   * **The route's live wiring.** It subscribes the models subject itself,
   * hands the snapshot to the body, and releases the subscription when the
   * route is left.
   */
  it('subscribes the models subject, draws what it answers, and releases it when left', async () => {
    const forge = fakeConnection();
    const host = route(forge);
    await tick();

    expect(forge.subscribed, 'the route did not subscribe the models subject').toEqual([MODELS]);
    expect(host.textContent).toContain('Reading the models...');

    forge.arrive({ kind: 'snapshot', subject: MODELS, ask: 1, data: modelsWire });
    await tick();
    expect(host.textContent, 'the snapshot never reached the page').toContain(
      'cohere-transcribe-03-2026-Q4_K_M.gguf',
    );
    expect(host.querySelectorAll('main.models-page').length, 'one page root').toBe(1);
    expect(host.querySelectorAll('.model').length, 'three rows').toBe(3);

    const component = drawn.pop();
    if (component === undefined) throw new Error('the route was not mounted');
    void unmount(component);

    expect(forge.unsubscribed, 'leaving the page left the models subscribed').toEqual([MODELS]);
    expect(forge.listening(), 'the release left a listener on the connection').toBe(0);
  });

  /**
   * A pushed patch after a model state moves patches only `in_use` and leaves
   * the rest of the record whole; the page draws the move without a re-read.
   */
  it('draws the state move a pushed patch carries without asking for a read', async () => {
    const forge = fakeConnection();
    const host = route(forge);
    await tick();
    forge.arrive({
      kind: 'snapshot',
      subject: MODELS,
      ask: 1,
      version: 1,
      data: withState('pending', 'transcribing'),
    });
    await tick();

    forge.arrive({
      kind: 'patch',
      subject: MODELS,
      version: 2,
      data: {
        in_use: modelsWire.in_use.map((model) =>
          model.role === 'transcribing' ? { ...model, state: 'ready' } : model,
        ),
      },
    });
    await tick();

    expect(rowFor(host, 'transcribing').textContent).toContain('loaded');
    expect(forge.refreshed, 'the patch asked for a whole read').toEqual([]);
  });

  /**
   * A refused subscription is the server's own words on the page. Without the
   * branch, the store's refusal never turns into a drawing and the page reads
   * `Reading the models...` for the life of the connection.
   */
  it('draws the refusal in the server words', async () => {
    const forge = fakeConnection();
    const host = route(forge);
    await tick();

    forge.arrive({ kind: 'error', what: 'subscribe', why: 'no models on this forge' });
    await tick();

    expect(host.textContent).toContain(
      'This forge would not answer for the models: no models on this forge',
    );
    expect(host.textContent, 'a refusal drew the loading line').not.toContain('Reading the models');
    expect(host.querySelectorAll('main.models-page').length, 'one page root').toBe(1);
  });

  /**
   * A refused read still reports the unread updates it carried: the held
   * line is drawn above the refusal rather than dropped with the wire.
   */
  it('draws the held updates line beside a refused read', async () => {
    const forge = fakeConnection();
    const host = route(forge);
    await tick();
    forge.arrive({ kind: 'snapshot', subject: MODELS, ask: 1, version: 1, data: modelsWire });
    await tick();
    forge.arrive({
      kind: 'patch',
      subject: MODELS,
      version: 3,
      data: { in_use: modelsWire.in_use },
    });
    await tick();
    forge.arrive({ kind: 'error', what: 'subscribe', why: 'no models on this forge' });
    await tick();

    expect(host.textContent).toContain(
      'This forge would not answer for the models: no models on this forge',
    );
    expect(host.textContent).toContain(
      '1 server update for the models could not be read and was kept',
    );
    expect(host.querySelectorAll('main.models-page').length, 'one page root').toBe(1);
    const notice = host.querySelector('p.pending.notice');
    expect(notice, 'the held line carries the notice treatment').not.toBeNull();
    const refusal = host.querySelector('p.pending:not(.notice)');
    expect(refusal, 'the refusal draws as a plain pending line').not.toBeNull();
    expect(notice?.nextElementSibling, 'the refusal sits directly under the held line').toBe(
      refusal,
    );
  });

  /**
   * **Catching up and held updates are drawn over the record that stands.**
   * A version gap marks the store resyncing and keeps the unread patch; the
   * page says both while the last record stays on screen, and a fresh whole
   * read clears them.
   */
  it('draws the catching-up line and held updates while the record stays drawn', async () => {
    const forge = fakeConnection();
    const host = route(forge);
    await tick();
    forge.arrive({ kind: 'snapshot', subject: MODELS, ask: 1, version: 1, data: modelsWire });
    await tick();

    // A patch that skips a version: the stream skipped one, the record stays.
    forge.arrive({
      kind: 'patch',
      subject: MODELS,
      version: 3,
      data: { in_use: modelsWire.in_use },
    });
    await tick();

    expect(host.textContent).toContain('Catching up with the server...');
    expect(host.textContent).toContain(
      '1 server update for the models could not be read and was kept',
    );
    expect(host.querySelectorAll('main.models-page').length, 'one page root').toBe(1);
    expect(host.textContent, 'the record stayed drawn through the gap').toContain(
      'model_quantized.onnx',
    );
    expect(host.querySelectorAll('.model').length, 'the three rows, once').toBe(3);

    // A second unread patch while the read is in flight is held too, in the
    // plural.
    forge.arrive({
      kind: 'patch',
      subject: MODELS,
      version: 4,
      data: { in_use: modelsWire.in_use },
    });
    await tick();
    expect(host.textContent).toContain(
      '2 server updates for the models could not be read and were kept',
    );

    // The whole read answers: the gap and its held updates are gone.
    forge.arrive({ kind: 'snapshot', subject: MODELS, ask: 2, version: 5, data: modelsWire });
    await tick();
    expect(host.textContent).not.toContain('Catching up with the server...');
    expect(host.textContent).not.toContain('could not be read and was kept');
    expect(host.textContent).toContain('model_quantized.onnx');
  });
});
