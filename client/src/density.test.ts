// @vitest-environment jsdom
import { readFileSync } from 'node:fs';

import { describe, expect, it } from 'vitest';

/**
 * The conversation's density, pinned to numbers.
 *
 * **Read off the sheet, not off the DOM.** Every property here is spacing -
 * leading, a margin, a padding - and a markup assertion cannot see any of
 * them; a rule that is present but never matches an element is invisible to a
 * layout assertion too. So these read the declarations, the way
 * `contrast.test.ts` reads the tokens and `Session.test.ts` reads a rule body.
 *
 * **The numbers come from the view this client replaced**, measured through
 * its render path and through a real browser against the same fixture before
 * that view was deleted: one blank row's worth
 * between blocks, a row that is a line plus a hairline rather than a line plus
 * a third, and a leading nearer a character cell than a book page. Each
 * assertion names the number it is protecting so a change to one is a
 * deliberate edit here rather than a silent drift.
 */

/**
 * A sheet, in the shape the two readers below parse.
 *
 * **Comments go first.** The patterns read everything between `}` and `{` as
 * a selector, and a comment may name another selector - the notice rules name
 * the conversation's, to say why they are scoped to `.comp` - which would then
 * read as a rule for the selector it mentions. `does not read a comment as a
 * selector` below is the pin: drop this stripping and it fails by its own
 * message.
 */
function readable(raw: string): string {
  return raw.replace(/\/\*[\s\S]*?\*\//g, '').replace(/\s*\{/g, ' {');
}

// A path rather than `new URL(..., import.meta.url)`: jsdom hands a test an
// http URL, which `readFileSync` refuses. The npm script runs from the client
// root, and a wrong directory fails this loudly rather than silently.
const SHEET = readable(readFileSync('src/assets/web.css', 'utf8'));

/**
 * Call.svelte's own style block, readable the same way: comments stripped and
 * Svelte's `:global(...)` wrappers unwrapped so an element can be matched
 * against the selectors the rules actually use.
 */
const CALL_SHEET = (() => {
  const source = readFileSync('src/chat/Call.svelte', 'utf8');
  const style = /<style>([\s\S]*?)<\/style>/.exec(source)?.[1] ?? '';
  return style.replace(/\/\*[\s\S]*?\*\//g, '').replace(/:global\(([^()]*)\)/g, '$1');
})();

/**
 * The declarations of the first rule whose selector contains `fragment`.
 *
 * A fragment rather than a whole selector, because the heading rule is a list
 * six selectors long and the table rule is a pair. Matching a fragment keeps
 * the test about the declaration rather than about the spelling of the list.
 */
function body(fragment: string): string {
  // Escaped: `.prose p + p` is a selector, and an unescaped `+` is a
  // quantifier that then matches nothing and reports the rule as missing.
  const escaped = fragment.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const pattern = new RegExp(`(^|\\})([^{}]*${escaped}[^{}]*)\\{([^{}]*)\\}`, 'm');
  const found = pattern.exec(SHEET)?.[3];
  expect(found, `the sheet has no rule for ${fragment}`).toBeDefined();
  return found ?? '';
}

/**
 * One property, as the sheet resolves it for a selector containing `fragment`.
 *
 * The LAST rule declaring it, not the first: equal specificity means the later
 * declaration is the one that draws, and `.prose th` is written across two
 * rules - the pair it shares with `.prose td`, and the header's own.
 */
function declared(fragment: string, property: string): string {
  const found = declaredIn(SHEET, fragment, property);
  expect(found, `${fragment} declares no ${property}`).toBeDefined();
  return found?.trim() ?? '';
}

/**
 * One whole selector's declarations, matched exactly.
 *
 * A fragment read is wrong where a selector is a prefix of another:
 * `.leaves` prefixes every `.turn.part ... .leaves` rule, and `.body` is a
 * prefix of `.bodytext`.
 */
function ruleOf(selector: string): string {
  const wanted = selector
    .split(',')
    .map((member) => member.trim().replace(/\s+/g, ' '))
    .filter((member) => member !== '');
  const code = SHEET.replace(/\/\*[\s\S]*?\*\//g, '');
  let found: string | undefined;
  for (const rule of code.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    // **A selector may be one member of a list.** The ending row shares the
    // notice's edge rules (#3206), so the list is split and the whole member
    // matched - the rule name is the member, not the first one written. A
    // caller that names several members needs a rule carrying all of them.
    const members = (rule[1] ?? '').split(',').map((member) => member.trim().replace(/\s+/g, ' '));
    const matches =
      wanted.length > 1
        ? wanted.every((member) => members.includes(member))
        : members.includes(wanted[0] ?? '');
    if (matches) {
      found = rule[2];
      break;
    }
  }
  // A control: an unmatched selector would let an assertion read green over
  // nothing.
  expect(found, `the sheet has no rule of its own for ${selector}`).toBeDefined();
  return found ?? '';
}

/** The same read over any sheet, so the reader itself can be pinned. */
function declaredIn(sheet: string, fragment: string, property: string): string | undefined {
  const escaped = fragment.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const rules = new RegExp(`(^|\\})([^{}]*${escaped}[^{}]*)\\{([^{}]*)\\}`, 'gm');
  return [...sheet.matchAll(rules)]
    .flatMap((hit) => {
      const value = new RegExp(`(?:^|;)\\s*${property}:\\s*([^;]+)`).exec(hit[3] ?? '')?.[1];
      return value === undefined ? [] : [value];
    })
    .at(-1);
}

/** Every weight the sheet's own `@font-face` blocks declare, ascending. */
function shippedCuts(): number[] {
  return [...SHEET.matchAll(/@font-face[^{]*\{([^{}]*)\}/g)]
    .flatMap(([, rule]) => {
      const weight = /font-weight:\s*(\d+)/.exec(rule ?? '')?.[1];
      return weight === undefined ? [] : [Number(weight)];
    })
    .sort((one, two) => one - two);
}

describe("the conversation draws at the terminal's density", () => {
  /**
   * **Nothing in the prose is synthesized.** Fira Code ships static cuts, so a
   * weight above the heaviest one declared has no face to draw with and the
   * browser fakes it by smearing the Medium cut - which is what made three
   * emphasised phrases read as three loud things. `strong` carries no rule of
   * its own before this, so it drew the browser's default 700.
   */
  it('asks only for weights the shipped face has a cut for', () => {
    const cuts = shippedCuts();
    // A control: with no faces read, every assertion below would hold
    // vacuously and the test would be green for the wrong reason.
    expect(cuts, 'the sheet declares no @font-face weight').not.toHaveLength(0);
    const heaviest = Math.max(...cuts);

    for (const mark of ['.prose strong', '.prose th', '.prose h1']) {
      expect(Number(declared(mark, 'font-weight')), `${mark} asks for a synthesized weight`).toBe(
        heaviest,
      );
    }
  });

  /**
   * The leading, in the unit the comparison was taken in: the view this client
   * replaced drew one row per line, which is 1.231em of its text size. 1.5em
   * is a book page; 1.35 is nearer that view's cell while staying off it, since
   * a browser still has to fit a descender under a line of monospace.
   */
  it('leads the conversation at 1.35', () => {
    expect(declared('.conv', 'line-height')).toBe('1.35');
    expect(declared('.code pre', 'line-height')).toBe('1.35');
  });

  /**
   * A code panel is a line plus a hairline of padding. It was a line plus a
   * third - 8px of padding top and bottom, which is 0.94em of air around one
   * line of 14px code, and 1.89x what the view this client replaced drew for
   * the same fence.
   */
  it('pads a code panel to less than a line', () => {
    expect(declared('.code pre', 'padding')).toBe('6px 10px');
    expect(declared('.code .lang', 'padding')).toBe('4px 10px');
  });

  /**
   * **A row is its line.** A tool row carried 3px above and below on top of
   * the run's own margins, which stood two consecutive rows 26.25px apart
   * against the 20.925px of the prose they sit among (the maintainer, 2026-11-08). The
   * ground a hovered or running row draws is now the line's own box; the
   * horizontal inset stays, because it keeps the glyph and the text off the
   * band's edge.
   *
   * **The body's top margin carries the 3px the row no longer spends**, so an
   * opened row's body keeps its distance from the line.
   */
  it('draws an information row as its line, with no air of its own', () => {
    // One whole selector's declarations, matched exactly: `declared` reads a
    // fragment, and `.body` is a prefix of `.bodytext` (whose `margin: 4px 0`
    // would answer for it) while the row's selector prefixes a dozen `.gl`
    // rules that declare padding of their own.
    expect(
      /padding:\s*0 9px 0 8px\b/.test(ruleOf('details.leaf > summary, div.leaf > .rrow')),
      'a row spends air above or below its line',
    ).toBe(true);
    // **The bottom is the row's margin's alone** (the maintainer,
    // 2026-12-04): a 6px body bottom escaped the leaf and overrode the row's
    // 4px margin, so an opened row sat 2px further from the row below than
    // from the row above - closed and open paying different edges. **One read
    // of the rule, both axes**: the shorthand's components and the longhand
    // alike, because re-running the same regex a second time passes an added
    // `margin-bottom: 6px`.
    const body = ruleOf('.body');
    const margin = (/(?:^|;)\s*margin:\s*([^;]+)/.exec(body)?.[1] ?? '').trim().split(/\s+/);
    expect(margin, "the body's margin carries the top only, nothing under").toEqual([
      '6px',
      '0',
      '0',
      '27px',
    ]);
    expect(body, 'and no longhand bottom rides the rule').not.toMatch(/(?:^|;)\s*margin-bottom:/);
  });

  /**
   * **A run's bottom is one edge, the way its top is.** The run carried a
   * bottom padding AND a bottom margin, so a notice seated between two runs
   * took the runs' outer spacing as a blank line above and below - the seam
   * the maintainer saw around every info, warning and error row (2026-12-04).
   * The left inset stays; the vertical space is the margin, once.
   */
  it('spends one edge under a run, not a padding on top of a margin', () => {
    expect(declared('.leaves', 'padding')).toBe('0 0 0 4px');
    expect(declared('.leaves', 'margin')).toBe('4px 0');
  });

  /**
   * **A split turn pays the same one edge a whole turn does.** The first and
   * last part restored a 4px margin over the seam zero, so a split turn's
   * head and foot paid margin plus both cushions (6px) where a whole turn
   * paid the cushion alone (2px) - the doubling the turn-seam fix removed
   * (the maintainer, 2026-12-04). Both are 0, and the selector carries no
   * padding of any kind.
   */
  it('gives a split turn the same one edge a whole turn draws', () => {
    const sides: Array<[string, RegExp]> = [
      ['.turn.part.first > .work > .unit > .leaves', /margin-top:\s*0/],
      ['.turn.part.last > .work > .unit > .leaves', /margin-bottom:\s*0/],
    ];
    for (const [selector, side] of sides) {
      const rule = ruleOf(selector);
      expect(rule, `${selector} keeps its edge in the cushion`).toMatch(side);
      expect(rule, `${selector} adds no padding of any kind`).not.toMatch(/padding/);
    }
    // The seams INSIDE a split are flush: the part boundary is not a block
    // edge, so both sides zero and the outer edge is the cushion's alone.
    const part = ruleOf('.turn.part > .work > .unit > .leaves');
    expect(part, 'the interior seam keeps its top flush').toMatch(/margin-top:\s*0/);
    expect(part, 'and its bottom flush').toMatch(/margin-bottom:\s*0/);
    expect(part, 'and adds no padding of any kind').not.toMatch(/padding/);
  });

  /**
   * **A notice row carries the run's one edge itself.** Four above and four
   * below, plus the run's left inset, so a notice beside a run, a notice
   * beside prose and two notices together all read at the same spacing - the
   * seam fix alone left a notice opening a turn at 8px and a stacked notice at
   * 0, and the maintainer saw both (2026-12-04).
   */
  it('draws a notice row with the run one edge, above and below', () => {
    const rule = ruleOf('.work > .unit > .leaf.nrow');
    expect(rule, "the notice takes the run's inset and its one edge").toMatch(
      /margin:\s*4px 0 4px 4px/,
    );
    expect(rule, 'and adds no padding of its own').not.toMatch(/padding/);
  });

  /**
   * **The turn seam pays once, on the side each selector exists for.** A
   * turn's work carries a 2px cushion top and bottom, and a block's margin
   * against that cushion doubled the edge at every turn boundary. The four
   * rules zero one side each - a pin that accepts either side on either rule
   * passes over a selector zeroing the wrong edge, which draws the seam
   * doubled on one side and gone on the other (the maintainer, 2026-12-04).
   * No padding of any kind rides the selector either.
   */
  it('pays the turn seam once, on the side each selector exists for', () => {
    const sides: Array<[string, RegExp]> = [
      ['.turn > .work > .unit:first-child > .leaves', /margin-top:\s*0/],
      ['.turn > .work > .unit:last-child > .leaves', /margin-bottom:\s*0/],
      ['.work > .unit:first-child > .leaf.nrow', /margin-top:\s*0/],
      ['.work > .unit:last-child > .leaf.nrow', /margin-bottom:\s*0/],
    ];
    for (const [selector, side] of sides) {
      const rule = ruleOf(selector);
      expect(rule, `${selector} zeroes the side it exists for`).toMatch(side);
      expect(rule, `${selector} adds no padding of any kind`).not.toMatch(/padding/);
    }
  });

  /**
   * **The disclosure is the one control in a run of rows, and a finger needs
   * 44px to reach it.** The tight line is right for a fine pointer; a coarse
   * one takes the target instead. The static `.rrow` is pressed by nothing, so
   * it keeps the line on every pointer.
   *
   * **Read as what reaches the element, not as a selector spelling.** The
   * target may come from a rule naming the leaf row or from the sheet's
   * blanket `details > summary`; a pin on the leaf's own spelling would keep
   * passing after the element lost the target, and would keep failing while
   * another rule gave it one.
   */
  it('gives the disclosure a 44px target under a coarse pointer', () => {
    // The block's body, braces and all: a rule inside a media query nests a
    // pair, and the flat readers above stop at the first `}`. Any spelling of
    // the condition counts - a list or an `and` still reaches the pointer.
    const bodies = [
      ...SHEET.matchAll(/@media \(([^{}]*pointer: coarse[^{}]*)\) \{((?:[^{}]|\{[^{}]*\})*)\}/g),
    ].map((hit) => hit[2] ?? '');
    // A control: no blocks read would let the assertion below pass over an
    // empty search.
    expect(bodies.length, 'the sheet carries no coarse-pointer block').toBeGreaterThan(0);

    // Each rule as its selector list and declarations, matched against a real
    // element rather than compared as text. A selector list splits on its own
    // commas only: `:is(a, b)` carries one inside its parentheses.
    const splitSelectors = (list: string): string[] => {
      const out: string[] = [];
      let depth = 0;
      let from = 0;
      for (let at = 0; at < list.length; at += 1) {
        const char = list[at];
        if (char === '(') depth += 1;
        else if (char === ')') depth -= 1;
        else if (char === ',' && depth === 0) {
          out.push(list.slice(from, at));
          from = at + 1;
        }
      }
      out.push(list.slice(from));
      return out.map((selector) => selector.trim()).filter((selector) => selector !== '');
    };
    const rules = bodies.flatMap((text) =>
      [...text.matchAll(/([^{}]+)\{([^{}]*)\}/g)].map((hit) => ({
        selectors: splitSelectors(hit[1] ?? ''),
        declarations: hit[2] ?? '',
      })),
    );
    const reaching = (element: Element) =>
      rules.filter((rule) => rule.selectors.some((selector) => element.matches(selector)));

    const leaf = document.createElement('div');
    leaf.className = 'leaf';
    const row = document.createElement('details');
    row.className = 'leaf';
    const disclosure = document.createElement('summary');
    row.appendChild(disclosure);
    leaf.appendChild(row);
    // A control: an element the sheet matches nothing of would make the
    // search below empty for the wrong reason.
    expect(disclosure.matches('details > summary'), 'the probe is not a disclosure').toBe(true);

    const target = reaching(disclosure).filter((rule) =>
      /min-height:\s*44px/.test(rule.declarations),
    );
    expect(
      target.length,
      'no coarse rule gives the disclosure a 44px target, so a finger cannot reach it',
    ).toBeGreaterThan(0);

    const still = document.createElement('div');
    still.className = 'rrow';
    leaf.appendChild(still);
    expect(
      reaching(still).map((rule) => rule.selectors.join(', ')),
      'a coarse rule reaches the static row, which is pressed by nothing and should keep the line',
    ).toHaveLength(0);
  });

  /**
   * A table row is a line, near enough. 4px top and bottom took a row to
   * 1.96em against the 1.25em the view this client replaced drew, which is the
   * airiness that made a six-row state table read as a page of its own.
   */
  it('pads a table row to a hairline', () => {
    expect(declared('.prose th', 'padding')).toBe('2px 12px 2px 0');
  });

  /**
   * **One blank line between blocks**, the whole of the spacing policy in the
   * view this client replaced: a streamed reply is cut at paragraph boundaries
   * and each block carries one trailing break. Ten pixels was 0.59em against
   * that view's 1.23em, and this is the half of the change that makes the
   * message taller.
   */
  it('separates two blocks by one line', () => {
    // Either spelling: a rule between siblings only owes a top, and one that
    // draws on both sides owes the pair.
    const gap = (selector: string) => {
      const found = /margin(?:-top)?:\s*([^;]+)/.exec(body(selector))?.[1];
      expect(found, `${selector} declares no margin`).toBeDefined();
      return found?.trim() ?? '';
    };

    for (const block of [
      '.prose p + p',
      '.prose ul',
      '.prose table',
      '.prose .code',
      '.prose blockquote',
      '.prose h1',
    ]) {
      expect(gap(block), `${block} does not carry the block gap`).toContain('20px');
    }
  });

  /**
   * A marker is drawn in the list's padding, not in the item's first block.
   * An inside marker joins the item's first block, and markdown-it wraps every
   * item of a loose list in a <p>, so the bullet takes a line above its text.
   * The number gutter is fixed in em and wide enough for three digits: a
   * marker box is 28.6px at one digit and 47.6px at three at this size, so a
   * px gutter wide enough for today's list clips the next digit.
   */
  it('hangs a list marker in the list padding', () => {
    expect(declared('.prose ul', 'list-style-position')).toBe('outside');
    expect(declared('.prose ul', 'padding-left')).toBe('22px');
    expect(declared('.prose ol', 'list-style-position')).toBe('outside');
    expect(declared('.prose ol', 'padding-left')).toBe('3.2em');
  });
});

describe('the models page targets', () => {
  /**
   * **A refused line under a held-update notice stacks 12px under the notice**
   * rather than taking the lone pending state's 12vh drop.
   */
  it('stacks a refused line under a held-update notice', () => {
    expect(declared('.models-page .pending.notice + .pending', 'margin-top')).toBe('0');
    // One whole selector's declarations, matched exactly: the fragment reader
    // takes the last match, which is the stacked rule below and declares a
    // `margin-top: 0` of its own, so the notice's could be dropped and read
    // green here.
    const notice = ruleOf('.models-page .pending.notice');
    expect(notice).toContain('margin-top: 0');
    expect(notice).toContain('margin-bottom: 12px');
  });

  /**
   * **The way back is the one target the shared coarse rule cannot reach.**
   * The page's own coarse block gives it the 44px target a finger needs; a
   * restyle that dropped the rule would leave it on the line height alone.
   */
  it('gives the models page way back a 44px target under a coarse pointer', () => {
    const bodies = [
      ...SHEET.matchAll(/@media \(([^{}]*pointer: coarse[^{}]*)\) \{((?:[^{}]|\{[^{}]*\})*)\}/g),
    ].map((hit) => hit[2] ?? '');
    expect(bodies.length, 'the sheet carries no coarse-pointer block').toBeGreaterThan(0);

    const rules = bodies.flatMap((text) =>
      [...text.matchAll(/([^{}]+)\{([^{}]*)\}/g)].map((hit) => ({
        selectors: (hit[1] ?? '')
          .split(',')
          .map((selector) => selector.trim())
          .filter((selector) => selector !== ''),
        declarations: hit[2] ?? '',
      })),
    );
    const back = rules.filter((rule) => rule.selectors.includes('.models-page .back'));
    expect(back.length, 'no coarse rule gives the models page way back a target').toBeGreaterThan(
      0,
    );
    for (const rule of back) {
      expect(rule.declarations, 'the way back keeps its 44px target').toContain('min-height: 44px');
    }
  });
});

describe('the dispatch row targets', () => {
  /**
   * **The two controls an expanded dispatch row adds are finger targets.** The
   * tight line is right for a fine pointer; a coarse one takes the 44px target
   * on both controls, matched against real elements rather than compared as
   * selector text so a renamed or split rule still has to reach them.
   */
  it('gives Load earlier and Retry a 44px target under a coarse pointer', () => {
    const bodies = [
      ...CALL_SHEET.matchAll(
        /@media \(([^{}]*pointer: coarse[^{}]*)\) \{((?:[^{}]|\{[^{}]*\})*)\}/g,
      ),
    ].map((hit) => hit[2] ?? '');
    expect(bodies.length, 'Call.svelte carries no coarse-pointer block').toBeGreaterThan(0);

    const rules = bodies.flatMap((text) =>
      [...text.matchAll(/([^{}]+)\{([^{}]*)\}/g)].map((hit) => ({
        selectors: (hit[1] ?? '')
          .split(',')
          .map((selector) => selector.trim())
          .filter((selector) => selector !== ''),
        declarations: hit[2] ?? '',
      })),
    );
    for (const name of ['sg-older', 'sg-retry']) {
      const element = document.createElement('button');
      element.className = name;
      const reaching = rules.filter((rule) =>
        rule.selectors.some((selector) => element.matches(selector)),
      );
      expect(reaching.length, `no coarse rule reaches .${name}`).toBeGreaterThan(0);
      expect(
        reaching.some(
          (rule) =>
            /min-height:\s*44px/.test(rule.declarations) &&
            /min-width:\s*44px/.test(rule.declarations),
        ),
        `no coarse rule gives .${name} a 44px target`,
      ).toBe(true);
    }
  });
});

describe("an icon's optical alignment", () => {
  it('carries the one-pixel lift in the shared .ic rule, so every site inherits it', () => {
    // An icon centered against a text line box reads low, because the box
    // carries the descender space the ink does not. The lift lives in the one
    // rule every icon wears, so a new site inherits the alignment - and a
    // restyle that drops it misaligns every glyph in the app at once.
    const rule = /(^|\})\.ic \{[^}]*\}/m.exec(SHEET)?.[0] ?? '';
    expect(rule, 'the base .ic rule').not.toBe('');
    expect(rule, 'carries the lift').toContain('top: -1px');
  });
});

describe('the sheet reader', () => {
  /**
   * **A comment is not a selector.** The defect shape: a comment naming
   * `.conv` sitting above a rule of its own. The readers here take everything
   * between `}` and `{` as a selector, so without the stripping that rule's
   * declarations are read as `.conv`'s - which is exactly how a new rule's
   * line-height became the conversation's. The fixture is that shape, so
   * dropping the strip fails this by its own message rather than silently
   * handing one selector's assertions to another rule.
   */
  it('does not read a comment as a selector', () => {
    const sheet = readable('/* scoped like `.conv` */\n.tc .sr { line-height: 1.5; }\n');

    expect(
      declaredIn(sheet, '.conv', 'line-height'),
      'a comment naming a selector is not a rule for it',
    ).toBeUndefined();
    expect(declaredIn(sheet, '.tc .sr', 'line-height'), 'and the rule keeps its own').toBe('1.5');
  });
});
