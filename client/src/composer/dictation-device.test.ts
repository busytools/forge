// @vitest-environment jsdom
/**
 * The page's own visibility rides the microphone hold: `rememberDevice` and
 * `holdDeviceFor` read `document.hidden` and state it on `platform().holdMic`.
 * `mic-shell.test.ts` exercises `holdShellMic` directly, so this composition
 * had no assertion.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { setPlatform } from '../platform';
import { fakePlatform, type FakePlatform } from '../platform/testing';
import { DEFAULT_AXES } from '../session/wire';
import type { SessionSlot } from '../wire/types';
import { openCapture } from './dictate.svelte';
import { holdDeviceFor, rememberDevice } from './dictation';
import { LocalTake, type MicSource, type TakeConnection } from './take';

/** Pin document.hidden to a value for one case. */
function setHidden(hidden: boolean): void {
  Object.defineProperty(document, 'hidden', { configurable: true, value: hidden });
}

let fake: FakePlatform = fakePlatform();

beforeEach(() => {
  fake = fakePlatform();
  setPlatform(fake);
  localStorage.clear();
});

afterEach(() => {
  setPlatform(null);
  Reflect.deleteProperty(document, 'hidden');
  localStorage.clear();
});

/** The holdMic calls the fake platform recorded. */
function holds(): unknown[][] {
  return fake.calls.filter((call) => call.method === 'holdMic').map((call) => call.args);
}

describe('the dictation hold visibility', () => {
  it('states hidden on the hold rememberDevice places', () => {
    setHidden(true);
    rememberDevice('seat-a', 'coreaudio:one');
    setHidden(false);
    rememberDevice('seat-a', 'coreaudio:two');

    expect(holds(), 'rememberDevice lost the page visibility').toEqual([
      ['coreaudio:one', true],
      ['coreaudio:two', false],
    ]);
  });

  it('states hidden on the hold holdDeviceFor takes up for the remembered input', () => {
    rememberDevice('seat-a', 'coreaudio:one');
    fake.calls.length = 0;

    setHidden(true);
    holdDeviceFor('seat-a');
    setHidden(false);
    holdDeviceFor('seat-a');

    expect(holds(), 'holdDeviceFor lost the page visibility').toEqual([
      ['coreaudio:one', true],
      ['coreaudio:one', false],
    ]);
  });

  it('states hidden on the hold holdDeviceFor takes up for the system default', () => {
    setHidden(true);
    holdDeviceFor('seat-unknown');

    expect(holds(), 'holdDeviceFor lost the page visibility').toEqual([[null, true]]);
  });
});

const SEAT: SessionSlot = { org: 'Busytools', project: 'forge', label: 'thread-1' };

function fakeMic(): MicSource {
  return {
    onFrame: null,
    flush: () => null,
    flushWorklet: () => {},
    stop: () => {},
  };
}

function openConnection(): TakeConnection {
  return {
    dispatch: () => Promise.resolve(null),
    frame: () => true,
    onMessage: () => () => {},
    onStatus: () => () => {},
    status: () => 'open',
  };
}

describe('the take seat', () => {
  it('passes the seat through openCapture to the platform openMic', async () => {
    await openCapture('coreaudio:one', SEAT);
    expect(
      fake.calls.filter((call) => call.method === 'openMic'),
      'openCapture dropped the seat on platform.openMic',
    ).toEqual([{ method: 'openMic', args: ['coreaudio:one', SEAT] }]);
  });

  it('records and forwards the seat through fakePlatform.openMic', async () => {
    const seen: unknown[][] = [];
    fake = fakePlatform({
      openMic: (device, seat) => {
        seen.push([device, seat]);
        return Promise.resolve(fakeMic());
      },
    });
    setPlatform(fake);
    await fake.openMic('coreaudio:two', SEAT);
    expect(fake.calls.filter((call) => call.method === 'openMic')).toEqual([
      { method: 'openMic', args: ['coreaudio:two', SEAT] },
    ]);
    expect(seen, 'fakePlatform did not forward the seat to its openMic override').toEqual([
      ['coreaudio:two', SEAT],
    ]);
  });

  it('hands the take wiring the same device and seat in LocalTake.begin', async () => {
    const capture = vi.fn((): Promise<MicSource> => Promise.resolve(fakeMic()));
    const started = await LocalTake.begin({
      connection: openConnection(),
      seat: SEAT,
      surface: 'composer',
      options: DEFAULT_AXES,
      device: 'coreaudio:one',
      capture,
      onLine: () => {},
      onEnded: () => {},
    });
    expect(
      capture,
      'LocalTake.begin did not pass the device and seat to capture',
    ).toHaveBeenCalledWith('coreaudio:one', SEAT);
    expect(started, 'LocalTake.begin did not open the capture').not.toBeNull();
    started?.release();
  });
});
