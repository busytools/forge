// @vitest-environment jsdom
/**
 * Overlays push their own history entry over the current one, so they must
 * drop the file prompt's keys rather than carrying them forward.
 */

import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import Picker from '../components/Picker.svelte';

let app: Record<string, unknown> | null = null;

function mountPicker(): void {
  app = mount(Picker, {
    target: document.body,
    props: {
      label: 'to',
      options: [{ value: 'a', label: 'seat a' }],
      value: 'a',
      onchange: () => {},
    },
  });
  flushSync();
}

beforeEach(() => {
  history.replaceState({ base: true, forgeFilePrompt: true, forgeFilePromptToken: 4 }, '', '/');
});

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
  history.replaceState(null, '', '/');
});

describe('an overlay entry over a file prompt entry', () => {
  it('strips the file prompt keys while keeping the base state', () => {
    mountPicker();
    const trigger = document.querySelector<HTMLButtonElement>('.pick');
    if (trigger === null) throw new Error('the picker drew no trigger');

    trigger.click();
    flushSync();

    const state = history.state as Record<string, unknown>;
    expect(state['base'], 'the overlay lost the entry state beneath it').toBe(true);
    expect(
      Object.keys(state).some((key) => key.startsWith('forgePicker')),
      'the overlay did not push its own entry',
    ).toBe(true);
    expect(state, 'the overlay carried forgeFilePrompt forward').not.toHaveProperty(
      'forgeFilePrompt',
    );
    expect(state, 'the overlay carried forgeFilePromptToken forward').not.toHaveProperty(
      'forgeFilePromptToken',
    );
  });
});
