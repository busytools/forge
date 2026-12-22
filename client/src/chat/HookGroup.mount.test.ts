// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';

import HookGroup from './HookGroup.svelte';
import { opensOnToggle } from './testing/disclosure';
import type { HookGroupLeaf } from './units';

/**
 * The start's own open, as MOUNTED DOM.
 *
 * SSR pins neither `bind:open` nor the prop's default, so the row is mounted
 * closed - the production state a fresh session draws - and then opened the
 * way a reader opens it.
 */
const START: HookGroupLeaf = {
  key: 'hook-0',
  event: 'SessionStart',
  runs: [
    {
      key: 'hook-0',
      run: {
        name: 'SessionStart:startup',
        event: null,
        failed: false,
        settled: true,
        body: 'repository is clean\n',
      },
    },
    {
      key: 'hook-1',
      run: { name: 'SessionStart:startup', event: null, failed: false, settled: true, body: null },
    },
  ],
};

describe('the session start row, mounted', () => {
  it("draws its hooks onto the reader's open, and holds nothing while closed", () => {
    opensOnToggle(
      HookGroup,
      { group: START },
      () => {
        expect(document.body.textContent ?? '', 'closed, nothing under the summary').not.toContain(
          'repository is clean',
        );
      },
      () => {
        const hooks = [...document.querySelectorAll('details.hookrow')];
        expect(hooks, 'one row per hook that said something').toHaveLength(1);
        expect(hooks[0]?.textContent ?? '', "the hook's own words on its closed row").toContain(
          'repository is clean',
        );
      },
    );
  });
});
