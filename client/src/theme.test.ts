import { readFileSync } from 'node:fs';

import { describe, expect, it } from 'vitest';

import { applySettings, fontStack, rootTokens, type StyleTarget } from './theme';
import { DEFAULT_AXES } from './session/wire';
import type { ClientSettings } from './wire/types';

const sheet = readFileSync(new URL('./assets/web.css', import.meta.url), 'utf8');

/** Mirrors forge_primitives::client::THEME_NAMES and FONT_NAMES; test-only parity values. */
const THEME_NAMES = ['dark'] as const;
const FONT_NAMES = ['system'] as const;

/**
 * Every first capture group. `noUncheckedIndexedAccess` types an indexed
 * match as `string | undefined` because it cannot know the pattern has a
 * group; the loop says both that it does and that this code does not assume
 * it.
 */
function captures(text: string, pattern: RegExp): string[] {
  const found: string[] = [];
  for (const match of text.matchAll(pattern)) {
    const group = match[1];
    if (group !== undefined) found.push(group);
  }
  return found;
}

/**
 * Every rule body the sheet writes for this exact selector, whitespace-normalised
 * and with comments stripped: a commented-out declaration is not a declaration,
 * and the band checks below are `toContain`s a comment would satisfy.
 */
function rulesFor(selector: string): string[] {
  const uncommented = sheet.replace(/\/\*[\s\S]*?\*\//g, ' ');
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  return [...uncommented.matchAll(new RegExp(`^\\s*${escaped}\\s*\\{([^}]*)\\}`, 'gm'))].map(
    (match) => (match[1] ?? '').replace(/\s+/g, ' ').trim(),
  );
}

/** A root that records what was hung on it, so no DOM is needed. */
function stubRoot() {
  const set = new Map<string, string>();
  const root: StyleTarget = {
    style: {
      setProperty: (token, value) => void set.set(token, value),
      removeProperty: (token) => void set.delete(token),
    },
  };
  return { root, set };
}

describe('the palette', () => {
  /**
   * Every token the sheet reads resolves, read from the sheet rather than
   * from a list here: a list could only ever fail on a rename inside this
   * module, which is the inverse of what the test is for.
   */
  it('resolves every token the stylesheet reads', () => {
    // The sheet declares these for itself; the palette is not their home.
    const local = [
      '--r',
      '--cols',
      '--pad',
      '--fs-prose',
      '--fs-base',
      '--fs-group',
      '--fs-data',
      '--fs-label',
      '--fs-title',
      '--ins',
      // The window's own edges, declared at root with an `env()` fallback and
      // written by the Android shell where the platform reports none.
      '--safe-top',
      '--safe-right',
      '--safe-bottom',
      '--safe-left',
      '--d',
      // The band's open clock, declared on the load rule rather than at root.
      '--arrive',
      // The HTML document body's marker gutter, declared on the view's own
      // body rule and widened for coarse pointers.
      '--doc-marker-gutter',
      // The Markdown/text composer and comment-card inset the sheet declares
      // on `.doc-blocks` and widens at the phone and coarse-phone rules; the
      // HTML composer is positioned by composerBox instead.
      '--doc-text-inset',
    ];
    // The stacks arrive beside the palette rather than inside it, from
    // `[client] font` through `fontStack`.
    const stacks = new Set(['--ui', '--mono']);
    // The retired highlighter's, read by the sheet's `.k` / `.s` / `.f` /
    // `.dif` rules and deliberately NOT carried: colouring code and a
    // working tree is the client's work from a maintained module, and those
    // rules go with it. Named rather than pattern-matched, so a token the
    // sheet starts reading that is NOT one of these is still a failure.
    const retired = new Set([
      '--syn-key',
      '--syn-str',
      '--syn-fn',
      '--add-bg',
      '--del-bg',
      '--add-word',
      '--del-word',
    ]);

    const reads = new Set(
      captures(sheet, /var\((--[a-z0-9-]+)/g).filter(
        (token) => !local.includes(token) && !stacks.has(token) && !retired.has(token),
      ),
    );
    expect(reads.size, 'the sheet reads the palette somewhere').toBeGreaterThan(0);

    const tokens = rootTokens(null);
    for (const token of reads) {
      expect(tokens, `the palette must resolve ${token}, which the sheet reads`).toHaveProperty(
        token,
      );
    }
  });

  /**
   * The syntax and diff tokens colour code and a working tree, which the
   * server does not own. Carried here they would pin the client to a
   * renderer that is gone.
   */
  it('does not carry the retired highlighter tokens', () => {
    const tokens = rootTokens(THEME_NAMES[0]);
    for (const token of [
      '--syn-key',
      '--syn-str',
      '--syn-fn',
      '--add-bg',
      '--del-bg',
      '--add-word',
      '--del-word',
    ]) {
      expect(tokens, `${token} belongs to the server's renderer`).not.toHaveProperty(token);
    }
  });
});

describe('the system bars', () => {
  /**
   * **The window's own bands, spent where the page draws.** Android's window
   * is edge-to-edge and a tap in the status bar's band belongs to the system,
   * so every page root - and the overlay each of them opens - pads itself by
   * the four lengths the shell writes onto the root element. A `calc` that
   * loses one of them, while a padding is being edited for any other reason,
   * is invisible on the desktop and a dead control on the phone.
   */
  it('pads the page roots and every overlay by the bands the shell measures', () => {
    for (const [what, selector, bands] of [
      ['the session page', '.session-page', ['top', 'right', 'bottom', 'left']],
      ['the projects rail', '.session-page .rail.left', ['top', 'bottom', 'left']],
      ['the board drawer', '.dr', ['top', 'right', 'bottom', 'left']],
      ['the palette panel', '.pal .panel', ['top']],
    ] as const) {
      // Every rule for the selector, as one: a box's padding may be spelled
      // in a rule of its own, and the later ones here carry other properties.
      const rules = rulesFor(selector);
      expect(rules.length, `${what} spells no rule at all`).toBeGreaterThan(0);
      for (const band of bands) {
        expect(rules.join(' '), `${what} drops the ${band} band`).toContain(`var(--safe-${band})`);
      }
    }
    // The panel's own `top`: a LATER rule for the same selector draws over the
    // banded one (equal specificity), so the last rule declaring one must be
    // the rule carrying the band - the sheet's own habit is second rules.
    const panelTops = rulesFor('.pal .panel').filter((rule) => /(?:^|[;{\s])top:/.test(rule));
    const panelLast = panelTops[panelTops.length - 1] ?? '';
    expect(panelLast, 'the palette panel drops the top band in its last top').toContain(
      'var(--safe-top)',
    );
    // Every tier, not one: the phone's own `main.wrap` rule overrides the padding
    // below 760px, and a tier left short a term is the page under a bar.
    const wraps = rulesFor('main.wrap');
    expect(wraps.length, 'the sheet spells main.wrap at more than one width').toBeGreaterThan(1);
    for (const rule of wraps) {
      for (const band of ['top', 'right', 'bottom', 'left'] as const) {
        expect(rule, `a main.wrap tier drops the ${band} band`).toContain(`var(--safe-${band})`);
      }
    }
  });

  it('scopes the page inset to page roots so a component modifier cannot pick it up', () => {
    const code = sheet.replace(/\/\*[\s\S]*?\*\//g, ' ');
    const offendersIn = (source: string): string[] => {
      const found: string[] = [];
      for (const match of source.matchAll(/([^{}]+)\{/g)) {
        const selector = (match[1] ?? '').trim();
        if (selector === '' || selector.startsWith('@')) continue;
        for (const part of selector.split(',')) {
          const compound = part.trim();
          if (/\.wrap(?![\w-])/.test(compound) && compound !== 'main.wrap') found.push(compound);
        }
      }
      return found;
    };
    // The scan sees every shape that would reach a component modifier: a bare
    // class, an attached one, a descendant or a pseudo-class. At-rule heads
    // (`@media ... {`) are skipped; keyframe stops carry no `wrap` class.
    expect(
      offendersIn(
        '.wrap { padding: 0 } div.wrap { padding: 0 } .x.wrap { padding: 0 } ' +
          '.some .wrap { padding: 0 } main.wrap:hover { padding: 0 } main.wrap { padding: 0 } ' +
          '.wrap-foo { padding: 0 } @media (max-width: 760px) { main.wrap { padding: 0 } }',
      ),
      'the scan catches a non-page-root .wrap selector and spares lookalikes',
    ).toEqual(['.wrap', 'div.wrap', '.x.wrap', '.some .wrap', 'main.wrap:hover']);
    expect(offendersIn(code), 'a selector other than main.wrap reaches a .wrap class').toEqual([]);
    expect(rulesFor('main.wrap').length, 'main.wrap carries both tiers').toBeGreaterThan(1);
  });

  /**
   * **The fallback every host without the shell reads.** The four are declared
   * at root as `env(...)` and read as `calc(n + var(...))`, and only the
   * Android shell writes them inline; drop a declaration and every `calc`
   * reading it is invalid at computed-value time - the whole declaration
   * dies, not just the band - on the DESKTOP and the web half, while Android
   * stays green because the shell's inline values mask the hole.
   */
  it('declares every band at root with an env() fallback', () => {
    // The base sheet's own rule, not the media blocks': a fallback declared
    // only under 760px leaves every wider host without one.
    const root = rulesFor(':root')[0] ?? '';
    for (const band of ['top', 'right', 'bottom', 'left'] as const) {
      expect(root, `--safe-${band} has no root declaration`).toContain(
        `--safe-${band}: env(safe-area-inset-${band}`,
      );
    }
  });
});

describe('the type scale', () => {
  /** The prose step is the chat's reading size, and it is the scale's base
   * step rather than one above it: a row is data and a label sits on data,
   * but prose is read, so nothing in the chat is larger than it. */
  it("draws the chat's prose at the base step", () => {
    const declared = captures(sheet, /--fs-prose:\s*([^;]+);/g);

    expect(declared, 'the sheet declares the prose step once').toHaveLength(1);
    expect(declared[0], 'the prose is the base step, not a step above it').toBe('15.5px');
  });
});

/**
 * **A door's owner yields to its label on a narrow width.** The door is a
 * flex line: the label takes a content basis and the free space, while the
 * owner carries a near-total shrink factor and a minimum of zero, so the
 * owner ellipsizes first and the label truncates only once the owner has
 * collapsed.
 */
describe('the drawer doors', () => {
  it('lets a door owner shrink and ellipsize beside its label', () => {
    const label = rulesFor('.dr-kid .l');
    expect(label.length, '.dr-kid .l draws no rule').toBeGreaterThan(0);
    expect(label.join(' '), 'the label has no content basis to keep its width').toMatch(
      /flex:\s*1 1 auto/,
    );
    const rules = rulesFor('.dr-kid .who');
    expect(rules.length, '.dr-kid .who draws no rule').toBeGreaterThan(0);
    const rule = rules.join(' ');
    expect(rule, 'the owner has no minimum of zero to shrink below').toContain('min-width: 0');
    expect(rule, 'the owner cannot clip').toContain('overflow: hidden');
    expect(rule, 'the clipped owner has no ellipsis').toContain('text-overflow: ellipsis');
    expect(rule, 'the owner does not yield its width to the label first').toMatch(
      /flex:\s*0 100000 auto/,
    );
  });

  /**
   * **The owner clears AA on the hover ground too.** The door steps from
   * `--s2` to `--s3` on hover, where `--dim` measures 4.15:1; the owner lifts
   * to `--muted` (5.53:1) while the rest state keeps the drawing's `--dim`.
   */
  it('lifts a door owner to the muted tone on hover', () => {
    const rules = rulesFor('.dr-kid:hover .who');
    expect(rules.length, '.dr-kid:hover .who draws no rule').toBeGreaterThan(0);
    expect(rules.join(' '), 'the hover owner stays on the dim tone').toMatch(
      /color:\s*var\(--muted\)/,
    );
  });
});

describe('the typefaces', () => {
  /** By value: two distinct objects satisfy any "not equal" shape. */
  it('draws each name as its own stack', () => {
    expect(fontStack(null)).toEqual({
      ui: '"Fira Code",system-ui,-apple-system,"Segoe UI",sans-serif',
      mono: '"Fira Code",ui-monospace,Menlo,monospace',
    });
    expect(fontStack(FONT_NAMES[0])).toEqual({
      ui: 'system-ui,-apple-system,"Segoe UI",sans-serif',
      mono: 'ui-monospace,Menlo,monospace',
    });
  });

  it('draws no stack for a name outside the shipped set', () => {
    expect(fontStack('comic')).toBeNull();
  });

  /** The stack asks for the families the sheet declares faces for. */
  it('asks for the faces the sheet ships', () => {
    const declared = captures(sheet, /@font-face\s*{[^}]*font-family:\s*"([^"]+)"/g);
    expect(declared).toHaveLength(2);
    const builtIn = fontStack(null);
    for (const face of declared) {
      const asked =
        (builtIn?.ui ?? '').includes(`"${face}"`) || (builtIn?.mono ?? '').includes(`"${face}"`);
      expect(asked, `${face} is shipped and never asked for`).toBe(true);
    }
  });
});

describe('applying what the greeting carried', () => {
  const settings = (over: Partial<ClientSettings> = {}): ClientSettings => ({
    mark: null,
    theme: null,
    font: null,
    dictate: DEFAULT_AXES,
    ...over,
  });

  it('hangs the palette and the stacks on the root', () => {
    const { root, set } = stubRoot();
    applySettings(settings(), root);
    expect(set.size).toBe(Object.keys(rootTokens(null)).length + 2);
    expect(set.get('--bg')).toBe(rootTokens(null)['--bg']);
    expect(set.get('--ui')).toBe(fontStack(null)?.ui);
    expect(set.get('--mono')).toBe(fontStack(null)?.mono);
  });

  it('hangs the stacks under the name the server sent', () => {
    const { root, set } = stubRoot();
    applySettings(settings({ font: 'system' }), root);
    expect(set.get('--ui')).toBe(fontStack('system')?.ui);
    expect(set.get('--mono')).toBe(fontStack('system')?.mono);
  });

  /**
   * A name outside the shipped set contributes nothing, so a stack an
   * earlier greeting hung has to go rather than linger beside a palette that
   * no longer matches it.
   */
  it('takes back a stack when the name resolves to none', () => {
    const { root, set } = stubRoot();
    applySettings(settings({ font: 'system' }), root);
    expect(set.has('--ui')).toBe(true);
    applySettings(settings({ font: 'comic' }), root);
    expect(set.has('--ui'), 'a refused name left the previous stack behind').toBe(false);
    expect(set.has('--mono')).toBe(false);
  });
});
