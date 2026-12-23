import { get } from 'svelte/store';
import { describe, expect, it } from 'vitest';

import type { DictateModelsWire } from '../wire/models';
import { watchModels } from './live';
import { fakeConnection, MODELS } from './testing';

/** A payload as `Subject::DictateModels` is answered with. */
const SNAPSHOT = {
  enabled: true,
  models_dir: '/tmp/models',
  in_use: [],
  speaking: { enabled: false, models_dir: null, voices: [], voice: '' },
} as unknown as DictateModelsWire;

describe('the models page over a connection', () => {
  it('subscribes the models subject for as long as it is watched', () => {
    const forge = fakeConnection();
    watchModels(forge.connection).subscribe(() => {});

    expect(forge.subscribed).toEqual([MODELS]);
  });

  /**
   * The subscription's own answer is the first read, and it is narrowed at the
   * boundary before any page sees it.
   */
  it('takes the snapshot the subscription is answered with', () => {
    const forge = fakeConnection();
    const view = watchModels(forge.connection);
    const stop = view.subscribe(() => {});

    forge.arrive({ kind: 'snapshot', subject: MODELS, ask: 1, data: SNAPSHOT });

    const held = get(view);
    expect(held.wire?.enabled).toBe(true);
    expect(held.wire?.in_use).toEqual([]);
    expect(held.wire?.speaking).toEqual({
      enabled: false,
      models_dir: null,
      voices: [],
      voice: '',
    });
    expect(held.refused).toBeNull();
    stop();
  });

  /**
   * **The load's own signal carries no payload**, and the record moved when
   * the models loaded - so the page draws that move from the patch and asks
   * nothing.
   */
  it('draws a load from the patch, asking nothing', () => {
    const forge = fakeConnection();
    const view = watchModels(forge.connection);
    view.subscribe(() => {});
    forge.arrive({
      kind: 'snapshot',
      subject: MODELS,
      ask: 1,
      version: 1,
      data: { ...SNAPSHOT, in_use: [{ role: 'transcribing', state: 'pending' }] },
    });
    forge.arrive({
      kind: 'patch',
      subject: MODELS,
      version: 2,
      data: { in_use: [{ role: 'transcribing', state: 'ready' }] },
    });
    expect(get(view).wire?.in_use?.[0]?.state).toBe('ready');
    forge.arrive({
      kind: 'patch',
      subject: MODELS,
      version: 3,
      data: { in_use: [{ role: 'normalization', state: 'loading' }] },
    });
    expect(get(view).wire?.in_use?.[0]?.state).toBe('loading');
    expect(forge.refreshed, 'a landed patch asked for a whole read').toEqual([]);
  });

  /** A refusal is the server's own words, and the page draws them. */
  it("keeps the server's reason for turning the subscription down", () => {
    const forge = fakeConnection();
    const view = watchModels(forge.connection);
    view.subscribe(() => {});

    forge.arrive({ kind: 'error', what: 'subscribe', why: 'no models on this forge' });

    expect(get(view).refused).toBe('no models on this forge');
  });

  /**
   * The last subscriber leaving releases the subscription and the listeners:
   * a page gone must not leave a forge holding a subscription nothing draws,
   * nor a listener that answers the next flip with a read.
   */
  it('stops asking once the last subscriber goes', () => {
    const forge = fakeConnection();
    const view = watchModels(forge.connection);
    const stop = view.subscribe(() => {});

    stop();
    expect(forge.unsubscribed).toEqual([MODELS]);

    forge.arrive({ kind: 'update', update: 'dictate_availability' });
    expect(forge.refreshed, 'a frame still reached a released subscription').toEqual([]);
    expect(forge.listening(), 'the release left a listener on the connection').toBe(0);
  });
});
