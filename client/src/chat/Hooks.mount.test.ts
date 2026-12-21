// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';

import Hooks from './Hooks.svelte';
import { opensOnToggle } from './testing/disclosure';
import type { HookInfo } from './units';

/**
 * The row's own open, as MOUNTED DOM.
 *
 * **A closed row carries its summary and nothing else, and only a mount can
 * show the reader's own open**: SSR pins neither `bind:open` nor the prop's
 * default, so the row is mounted closed (the production default) and then
 * opened the way a reader opens it.
 */
const ONE: HookInfo[] = [{ command: 'echo fixture-stop-hook-ok', durationMs: 3 }];

describe('the hook batch row, mounted', () => {
  it("draws its hooks onto the reader's open, and holds nothing while closed", () => {
    opensOnToggle(
      Hooks,
      {
        batch: {
          key: 'uuid_7#hookbatch',
          actions: 1,
          infos: ONE,
          errors: [],
          hasOutput: false,
          additionalContext: [],
          preventedContinuation: false,
        },
      },
      () => {
        expect(document.body.textContent ?? '', 'closed, nothing under the summary').not.toContain(
          'echo fixture-stop-hook-ok',
        );
      },
      () => {
        expect(document.querySelector('.term')?.textContent ?? '', 'the hooks draw').toContain(
          'echo fixture-stop-hook-ok',
        );
      },
    );
  });
});
