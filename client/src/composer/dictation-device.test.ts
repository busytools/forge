// @vitest-environment jsdom
/**
 * The page's own visibility rides the microphone hold: `rememberDevice` and
 * `holdDeviceFor` read `document.hidden` and state it on `platform().holdMic`.
 * `mic-shell.test.ts` exercises `holdShellMic` directly, so this composition
 * had no assertion.
 */
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { setPlatform } from '../platform';
import { fakePlatform, type FakePlatform } from '../platform/testing';
import { holdDeviceFor, rememberDevice } from './dictation';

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
