import { readFileSync } from 'node:fs';

import { describe, expect, it } from 'vitest';

/**
 * The three hand-off surfaces and the dock draw the one shared component set.
 *
 * **Read off the sources**, because sharing the chrome is a component contract:
 * a surface that re-declares its own bar, deck or card, or keeps the old chrome
 * classes, has forked the set these components exist to keep one. Controls may
 * still use the shared `hf-btn`, `hf-kbd` and `hf-nav` classes; only the chrome
 * roots are forbidden here.
 */

const read = (path: string): string => readFileSync(new URL(path, import.meta.url), 'utf8');

const SURFACES: Record<string, string> = {
  'composer/TakeoverBar.svelte': read('../composer/TakeoverBar.svelte'),
  'terminal/Terminal.svelte': read('../terminal/Terminal.svelte'),
  'doc/Document.svelte': read('../doc/Document.svelte'),
};

const DOCK = read('../composer/Dock.svelte');
const SHEET = read('../assets/web.css');

/** The old chrome classes no surface draws any more. */
const OLD_CHROME = [
  'doc-html-badge',
  'doc-html-rail',
  'doc-html-comments',
  'doc-exit',
  'tb-row',
] as const;

describe('the hand-off surfaces', () => {
  for (const [name, source] of Object.entries(SURFACES)) {
    it(`${name} imports and renders the shared HandoffBar and HandoffAsk`, () => {
      expect(source, 'imports HandoffBar from the shared handoff directory').toMatch(
        /import\s+HandoffBar\s+from\s+['"][^'"]*\/handoff\/HandoffBar\.svelte['"]/,
      );
      expect(source, 'imports HandoffAsk from the shared handoff directory').toMatch(
        /import\s+HandoffAsk\s+from\s+['"][^'"]*\/handoff\/HandoffAsk\.svelte['"]/,
      );
      expect(source, 'renders HandoffBar').toContain('<HandoffBar');
      expect(source, 'renders HandoffAsk').toContain('<HandoffAsk');
    });

    it(`${name} declares no forked chrome or old chrome`, () => {
      for (const root of ['class="hf-bar"', 'class="hf-ask"']) {
        expect(source, `${name} declares its own ${root} root`).not.toContain(root);
      }
      for (const old of OLD_CHROME) {
        expect(source, `${name} still carries ${old}`).not.toContain(old);
      }
    });
  }

  it('draws the dock hand-off cards with the shared HandoffCard', () => {
    expect(DOCK, 'imports HandoffCard from the shared handoff directory').toMatch(
      /import\s+HandoffCard\s+from\s+['"][^'"]*\/handoff\/HandoffCard\.svelte['"]/,
    );
    expect(DOCK, 'renders HandoffCard').toContain('<HandoffCard');
  });

  it('has no dead .tb-* or removed document chrome rules left in the sheet', () => {
    expect(SHEET).not.toMatch(/\.tb-(row|title|hint|shown|acts|btn|nav|ask|feedback|line|field)\b/);
    for (const old of OLD_CHROME) {
      expect(SHEET, `the sheet still styles .${old}`).not.toMatch(new RegExp(`\\.${old}\\b`));
    }
  });
});
