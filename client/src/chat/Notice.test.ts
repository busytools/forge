import { readFileSync } from 'node:fs';

import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';

import { repoPath } from '../repo';
import Notice from './Notice.svelte';
import type { NoticeSeverity } from './units';

const SHEET = readFileSync(new URL('../assets/web.css', import.meta.url), 'utf8');
const PAGE = readFileSync(repoPath('docs/book/src/ui/client/web-session.html'), 'utf8');

/** The book page's own copy of the rules it draws with. */
const BOOK = /<style>([\s\S]*?)<\/style>/.exec(PAGE)?.[1] ?? '';

/** The two sheets a page reads: the app's, and the book's own drawing of it. */
const SHEETS: Array<[string, string]> = [
  ['web.css', SHEET],
  ['the book drawing', BOOK],
];

interface Rule {
  selectors: string[];
  body: string;
  /** Whether an at-rule encloses the rule, where a wide read cannot see it. */
  nested: boolean;
  /** The heads of every at-rule that encloses it, outermost first. */
  at: string[];
}

/**
 * Split a selector list on its top-level commas.
 *
 * **A comma inside `:is()` or `:not()` is part of one member.** Splitting it
 * there leaves two fragments that each name half a selector, so a check
 * looking for one member naming both parts sees nothing: `:is(.tt, .tn)`
 * produced neither a `.nrow .tn` member nor a clamp it could read.
 */
function selectorMembers(head: string): string[] {
  const members: string[] = [];
  let depth = 0;
  let from = 0;
  for (let at = 0; at < head.length; at += 1) {
    const char = head[at];
    if (char === '(' || char === '[') depth += 1;
    else if (char === ')' || char === ']') depth -= 1;
    else if (char === ',' && depth === 0) {
      members.push(head.slice(from, at));
      from = at + 1;
    }
  }
  members.push(head.slice(from));
  return members.map((member) => member.trim().replace(/\s+/g, ' ')).filter((one) => one !== '');
}

/**
 * Every style rule in a sheet, at any nesting depth.
 *
 * **A walk, not a regex.** A rule smuggled into an at-rule is what a
 * wide-width read cannot see, and a line-wise scan misses it entirely; this
 * records the nesting instead. The body of a plain rule holds declarations
 * only, so the walk steps over it whole. A statement at-rule - `@import ...;`
 * - has no block, so the walk steps to its semicolon rather than reading the
 * next rule's brace as its body.
 */
function rulesIn(sheet: string): Rule[] {
  const code = sheet.replace(/\/\*[\s\S]*?\*\//g, '');
  const found: Rule[] = [];
  const walk = (from: number, to: number, at: string[]): void => {
    let cursor = from;
    while (cursor < to) {
      const open = code.indexOf('{', cursor);
      if (open === -1 || open >= to) return;
      const head = code.slice(cursor, open).trim();
      if (head.startsWith('@')) {
        const statement = code.indexOf(';', cursor);
        if (statement !== -1 && statement < open) {
          cursor = statement + 1;
          continue;
        }
      }
      let depth = 1;
      let end = open + 1;
      while (end < to && depth > 0) {
        const char = code[end];
        if (char === '{') depth += 1;
        else if (char === '}') depth -= 1;
        end += 1;
      }
      if (head.startsWith('@')) {
        // **The head is carried down**, so a pin can say the rule sits under
        // the breakpoint it means and not merely inside SOME at-rule: moving
        // a phone block to `min-width: 900px` reads identical by nesting
        // alone (#3206 round 3).
        walk(open + 1, end - 1, [...at, head.replace(/\s+/g, ' ')]);
      } else {
        found.push({
          selectors: selectorMembers(head),
          body: code.slice(open + 1, end - 1),
          nested: at.length > 0,
          at: [...at],
        });
      }
      cursor = end;
    }
  };
  walk(0, code.length, []);
  return found;
}

/** The declarations of the first top-level rule naming `selector`, or ''. */
function topLevelBody(sheet: string, selector: string): string {
  return (
    rulesIn(sheet).find((rule) => !rule.nested && rule.selectors.includes(selector))?.body ?? ''
  );
}

describe("the book page's own script", () => {
  /**
   * **Every id the page's script asks for is an element the page draws.**
   * `$('lv-mark').innerHTML` threw on load because no element carried the
   * mark: the script read an id the markup never wrote, and the replay died
   * before its first beat - the page's own drawing broken, not this cut's
   * subject, but the page is the cut's deliverable (the maintainer's ruling,
   * 2026-12-04).
   */
  it('finds every id it asks for in the markup', () => {
    // **Every block, both spellings.** The page carries more than one
    // `<script>`, and a lookup written as `document.getElementById` reads the
    // same markup: a scan of the first block alone, or of `$('...')` alone,
    // passes over an id the script asks for and no element carries - the
    // load error this pin exists to catch (the maintainer, 2026-12-04).
    const blocks = [...PAGE.matchAll(/<script>([\s\S]*?)<\/script>/g)].map((hit) => hit[1] ?? '');
    expect(blocks.length, 'the page carries its scripts').toBeGreaterThan(0);
    const asked = [
      ...new Set(
        blocks.flatMap((script) =>
          [...script.matchAll(/\$\('([a-z0-9-]+)'\)|getElementById\('([a-z0-9-]+)'\)/g)].map(
            (hit) => hit[1] ?? hit[2] ?? '',
          ),
        ),
      ),
    ].filter((id) => id !== '');
    expect(asked.length, 'the script asks for something').toBeGreaterThan(0);
    for (const id of asked) {
      expect(PAGE, `no element carries the id the script asks for: ${id}`).toContain(`id="${id}"`);
    }
  });
});

describe('the chat notice row', () => {
  /**
   * **The level is the glyph.** A notice sits among the calls as a tool row,
   * and a bold level word made a second system inside the group (the maintainer,
   * 2026-10-30). The three shapes differ, so colour is not the only carrier on
   * screen, and the glyph's own name says the level to a screen reader.
   */
  it('draws the level as a glyph on a tool row, not as a word', () => {
    const html = render(Notice, {
      props: {
        notice: {
          severity: 'warning',
          text: 'API retry after server_error HTTP 529',
          chip: 'attempt 2 / 4',
          sub: 'retrying in 1.5s',
        },
      },
    }).body;

    expect(html, 'the row is a tool row').toContain('class="leaf nrow"');
    expect(html, 'the warning glyph leads it').toContain('#i-warning');
    expect(html, 'the glyph says the level to a screen reader').toContain('aria-label="warning"');
    expect(html, 'the warning tone colours it').toContain('gl warn');
    expect(html, 'the text is the row title').toContain('class="tn"');
    expect(html, 'the glyph and text travel together').toMatch(
      /class="lead"[\s\S]*#i-warning[\s\S]*class="tn"/,
    );
    expect(html, 'the attempt rides the row as a chip').toContain('attempt 2 / 4');
    expect(html, 'and the delay is its tail').toContain('retrying in 1.5s');
    // The glyph's aria-label carries the level, so the check is on the words a
    // reader SEES: tags stripped, the level word must not appear in any case.
    const words = html.replace(/<[^>]*>/g, ' ');
    expect(words, 'the level word is gone').not.toMatch(/warning/i);
  });

  /** Every level names its own shape; the word that carried it is gone, so
   * `info` alone would leave a reader with an unnamed image. */
  it('names every level for a screen reader', () => {
    const levels: [NoticeSeverity, string, string][] = [
      ['info', 'info', ''],
      ['warning', 'warning', ' warn'],
      ['error', 'error', ' err'],
    ];
    for (const [severity, glyph, tone] of levels) {
      const html = render(Notice, { props: { notice: { severity, text: 'a line' } } }).body;
      expect(html, `${severity} draws its shape`).toContain(`#i-${glyph}`);
      expect(html, `${severity} is an image a reader hears`).toContain('role="img"');
      expect(html, `${severity} names it`).toContain(`aria-label="${severity}"`);
      expect(html, `${severity} takes its tone`).toContain(`class="ic gl${tone}"`);
    }
  });

  /**
   * **A plain line is not a disclosure.** It has nothing to open, so a
   * chevron would promise a body, and a `summary` would make static text a
   * focus stop, a hover target and a click that changes nothing (M3).
   */
  it('draws a plain notice as a static row, not a disclosure', () => {
    const html = render(Notice, {
      props: { notice: { severity: 'info', text: 'Goal cleared' } },
    }).body;

    expect(html, 'the row still draws').toContain('Goal cleared');
    expect(html, 'with the info glyph').toContain('#i-info');
    expect(html, 'and no disclosure').not.toContain('<details');
    expect(html, 'so no summary to focus').not.toContain('<summary');
    expect(html, 'and no chevron').not.toContain('arw');
    expect(html, 'and no body').not.toContain('nbody');
  });

  /**
   * **A notice's text IS the message, and both row shapes wrap it.** The
   * plain shape is the ordinary one (`raw` is only built by `provisional()`),
   * so a pin on the provisional member alone leaves the shape readers mostly
   * meet free to take the call title's clamp - which is the C1 defect, at the
   * width it is about. The rule must also be top-level: a clamp added inside
   * an at-rule lands at the narrow widths a wide read cannot see.
   *
   * **Line breaks live only where a raw body draws.** The provisional shape
   * opens onto the frame it came from and keeps the breaks the frame carried;
   * a plain notice is a one-line carrier (a task ending, an informational
   * line, a nudge) whose text the fold trims, and `normal` is what keeps a
   * stray newline from drawing an empty line box inside the row (the
   * maintainer, 2026-12-04).
   */
  it('wraps the notice text on both row shapes, in both sheets, at every width', () => {
    const shapes: Array<[string, string]> = [
      ['details.leaf.nrow > summary .tn', 'pre-line'],
      ['div.leaf.nrow > .rrow .tn', 'normal'],
    ];
    for (const [what, sheet] of SHEETS) {
      for (const [selector, space] of shapes) {
        const body = topLevelBody(sheet, selector);
        expect(body, `${what}: ${selector} is written at the top level`).not.toBe('');
        expect(body, `${what}: ${selector} keeps the right line behaviour`).toMatch(
          new RegExp(`white-space:\\s*${space}`),
        );
        expect(body, `${what}: ${selector} shows all of it`).toMatch(/overflow:\s*visible/);
        expect(body, `${what}: ${selector} does not ellipsize`).toMatch(/text-overflow:\s*clip/);
        expect(body, `${what}: ${selector} breaks a long token`).toMatch(
          /overflow-wrap:\s*anywhere/,
        );
      }

      // A clamp written for the notice's title at ANY depth is the same
      // defect, so the scan hoists it out of any at-rule rather than trusting
      // a wide-width cascade read.
      const titleRules = rulesIn(sheet).filter((rule) =>
        rule.selectors.some((member) => member.includes('.nrow') && member.includes('.tn')),
      );
      expect(titleRules.length, `${what}: the scan found the title rules`).toBeGreaterThan(0);
      for (const rule of titleRules) {
        expect(
          rule.body,
          `${what}: ${rule.selectors.join(', ')} clamps the notice title`,
        ).not.toMatch(/(white-space:\s*nowrap|text-overflow:\s*ellipsis|overflow:\s*hidden)/);
      }
    }
  });

  /**
   * **The run's bottom is one edge, in both sheets.** A run carried a bottom
   * padding AND a bottom margin, so the notice seated between two runs wore
   * the runs' outer spacing as a blank line above and below (the maintainer,
   * 2026-12-04). The left inset stays; the vertical space is the margin once.
   */
  it('gives a run one bottom edge in both sheets', () => {
    for (const [what, sheet] of SHEETS) {
      const body = topLevelBody(sheet, '.leaves');
      expect(body, `${what}: the run carries its left inset and no bottom padding`).toMatch(
        /padding:\s*0 0 0 4px/,
      );
      expect(body, `${what}: its vertical spacing is the margin, once`).toMatch(/margin:\s*4px 0/);
    }
  });

  /**
   * **The notice row carries the same one edge, and the seam pays once, in
   * both sheets.** The page's drawing seats each notice as its own `.unit`
   * under the work, so its rule must reach that shape, and the four first/last
   * rules zero the side each exists for. A page that carried the padding half
   * of the fix alone repeated the very seam the client fixed (the maintainer,
   * 2026-12-04).
   */
  it('carries the notice edge and the four seam rules in both sheets', () => {
    for (const [what, sheet] of SHEETS) {
      // **The folded ending is a notice row and takes the same edge** (#3206):
      // seated as its own unit without it, it sat flush against the prose and
      // four pixels left of every other row.
      for (const shape of ['.work > .unit > .leaf.nrow', '.work > .unit > .leaf.ending']) {
        const notice = topLevelBody(sheet, shape);
        expect(notice, `${what}: ${shape} takes the run's one edge`).toMatch(
          /margin:\s*4px 0 4px 4px/,
        );
        expect(notice, `${what}: ${shape} adds no padding of its own`).not.toMatch(/padding/);
      }
      const sides: Array<[string, RegExp]> = [
        ['.turn > .work > .unit:first-child > .leaves', /margin-top:\s*0/],
        ['.turn > .work > .unit:last-child > .leaves', /margin-bottom:\s*0/],
        ['.work > .unit:first-child > .leaf.nrow', /margin-top:\s*0/],
        ['.work > .unit:last-child > .leaf.nrow', /margin-bottom:\s*0/],
        ['.work > .unit:first-child > .leaf.ending', /margin-top:\s*0/],
        ['.work > .unit:last-child > .leaf.ending', /margin-bottom:\s*0/],
      ];
      for (const [selector, side] of sides) {
        const rule = topLevelBody(sheet, selector);
        expect(rule, `${what}: ${selector} zeroes the side it exists for`).toMatch(side);
        expect(rule, `${what}: ${selector} adds no padding of any kind`).not.toMatch(/padding/);
      }
    }
  });

  /**
   * **The orphan skill-body fallback is the one plain carrier allowed the
   * frame's breaks** (the maintainer, 2026-12-04): its marker class takes
   * `pre-line` in both sheets, while the plain shape stays `normal` and its
   * edges are trimmed at the fold.
   */
  it('keeps the breaks of the one plain body carrier, in both sheets', () => {
    for (const [what, sheet] of SHEETS) {
      const rule = topLevelBody(sheet, 'div.leaf.nrow.multiline > .rrow .tn');
      expect(rule, `${what}: the marker keeps the frame's breaks`).toMatch(
        /white-space:\s*pre-line/,
      );
    }
  });

  /**
   * **The running mark's ring keeps its 10px basis** (the maintainer,
   * 2026-12-04): `display: contents` on the wrapper promotes the ring to the
   * flex item, and the default `flex: 0 1 auto` with an automatic minimum
   * squashed it from 10x10 to 3.32x10.09 in the app's 430 layout, where the
   * `.live-fig` measured client 96 against scroll 494; `flex: none` pins the
   * basis the `.ic` marks keep. jsdom performs no layout, so this reads the
   * rule - the 10x10 and the 0.000 centre are the dev client's own measure.
   */
  it("keeps the running ring's 10px basis, in both sheets", () => {
    const rings: Record<string, string> = {
      'web.css': '.live-row .live-fig > span.st > .ring',
      'the book drawing': '.live-fig #lv-mark > .ring',
    };
    for (const [what, sheet] of SHEETS) {
      const selector = rings[what] ?? '';
      expect(topLevelBody(sheet, selector), `${what}: the promoted ring keeps its basis`).toMatch(
        /flex:\s*none/,
      );
    }
  });

  /** The row wraps so the tails fall after a wrapped text, and the glyph's
   * group can shrink to make room instead of squeezing the words to nothing. */
  it('lays the notice row out to wrap, with the glyph group able to shrink', () => {
    for (const [what, sheet] of SHEETS) {
      for (const selector of ['details.leaf.nrow > summary', 'div.leaf.nrow > .rrow']) {
        expect(topLevelBody(sheet, selector), `${what}: ${selector} wraps`).toMatch(
          /flex-wrap:\s*wrap/,
        );
      }
      for (const selector of ['details.leaf.nrow > summary .lead', 'div.leaf.nrow > .rrow .lead']) {
        expect(topLevelBody(sheet, selector), `${what}: ${selector} can shrink`).toMatch(
          /min-width:\s*0/,
        );
      }
    }
  });

  /** The published-change URL and a long chip must not push the row past the
   * column: each tail can shrink and break (I2). */
  it('keeps the tails able to shrink and break', () => {
    for (const [what, sheet] of SHEETS) {
      for (const shape of ['details.leaf.nrow > summary', 'div.leaf.nrow > .rrow']) {
        for (const tail of ['.sub2', '.chip']) {
          const selector = `${shape} ${tail}`;
          const body = topLevelBody(sheet, selector);
          expect(body, `${what}: ${selector} is written`).not.toBe('');
          expect(body, `${what}: ${selector} shrinks`).toMatch(/flex:\s*0 1 auto/);
          expect(body, `${what}: ${selector} can go below its content`).toMatch(/min-width:\s*0/);
          expect(body, `${what}: ${selector} can break a long word`).toMatch(
            /overflow-wrap:\s*anywhere/,
          );
        }
      }
    }
  });

  /** **The warning glyph has a tone of its own**, and the state-tone check can
   * only catch a wrong token while the rule exists. */
  it('gives the warning glyph its tone', () => {
    for (const [what, sheet] of SHEETS) {
      for (const selector of ['details.leaf > summary .gl.warn', 'div.leaf > .rrow .gl.warn']) {
        expect(topLevelBody(sheet, selector), `${what}: ${selector} is written`).toMatch(
          /color:\s*var\(--warn\)/,
        );
      }
    }
  });

  it('draws a provisional notice onto its facts, marked with its own wire type', () => {
    const html = render(Notice, {
      props: {
        notice: {
          severity: 'error',
          text: 'the model is overloaded, retrying HTTP 529',
          mark: 'api_error',
          fields: [{ label: 'retry token', value: 'rt_9f3c' }],
          raw: '{"type":"system","subtype":"api_error"}',
        },
      },
    }).body;

    expect(html, 'a provisional row is a disclosure').toContain('<details class="leaf nrow"');
    expect(html, 'the error glyph leads it').toContain('#i-error');
    expect(html, 'the wire subtype rides the summary as a chip').toContain('api_error');
    expect(html, 'the row carries a chevron because it opens').toContain('arw');
    expect(html, 'and a value only the facts carry proves the body drew').toContain('rt_9f3c');
  });

  /**
   * **A sub-agent's ending draws one row that names the agent** (#3206). A
   * sub-agent's ending is its final answer, and the report must not be the
   * row's line: drawn as a plain notice it was pages of headings, pipe tables
   * and fences mid-conversation, and a preview built out of it hid the one
   * fact the row exists to state. The line is which agent finished - the
   * transcript's label, or the card the agents strip reads - with its status
   * word as the chip; the report renders behind the fold.
   */
  it('draws a sub-agent ending as one row that names the agent', () => {
    const report =
      '## Findings\n\n| # | Severity | Defect |\n|---|---|---|\n' +
      '| 1 | Important | a window never exercised |\n\n## Verdict\n\nFix before merge.';
    const html = render(Notice, {
      props: {
        notice: {
          severity: 'info',
          text: 'Agent finished',
          body: report,
          label: 'Agent "Judge #3202 round 2" finished',
          status: 'completed',
          agent: 'toolu_judge',
        },
      },
    }).body;

    expect(html, 'the row is the folded ending shape').toContain('class="leaf ending"');
    expect(html, 'with the info glyph').toContain('#i-info');
    expect(html, 'and a chevron because it opens').toContain('arw');
    expect(html, 'the row line names the agent').toContain('Agent "Judge #3202 round 2" finished');
    expect(html, 'the status word is the chip').toContain('completed');
    expect(html, 'a closed row carries no rendered body').not.toContain('<table');
    expect(html, 'and no heading either').not.toContain('<h2>');

    const summary = html.slice(html.indexOf('<summary'), html.indexOf('</summary>'));
    expect(summary, 'the findings are not the row line').not.toContain('Findings');
    expect(summary, 'the glyph names the level inside the summary').toContain('aria-label="info"');
    expect(summary, 'no separate aria-label on the summary').not.toMatch(
      /<summary[^>]*aria-label=/,
    );
  });

  it('falls back to a bare agent line when neither label nor card names it', () => {
    const report = '## Findings\n\n| # | Severity |\n|---|---|\n| 1 | Important |';
    const html = render(Notice, {
      props: {
        notice: {
          severity: 'error',
          text: 'Agent finished',
          body: report,
          label: null,
          status: 'failed',
          agent: 'toolu_unknown',
        },
      },
    }).body;

    expect(html, 'the bare line draws').toContain('Agent finished');
    expect(html, 'the failure keeps the error glyph').toContain('#i-error');
    expect(html, 'and the status word').toContain('failed');
  });

  /**
   * **The ending row reads as one line.** Its line clamps and its group is a
   * flex row whose title can shrink; the status chip and the card's figures
   * ride as fixed, unwrapped tails bounded to a share of the row, so neither
   * can take the row's line and leave the name a vertical ribbon. The body
   * keeps the quiet block, because a report is read once the row is opened.
   */
  it('clamps the ending preview, pins the chip and quiets its body, in both sheets', () => {
    for (const [what, sheet] of SHEETS) {
      const lead = topLevelBody(sheet, 'details.leaf.ending > summary .lead');
      expect(lead, `${what}: the glyph and text group shrinks`).toMatch(/min-width:\s*0/);
      expect(lead, `${what}: and lays out as one flex row`).toMatch(/display:\s*flex/);
      expect(lead, `${what}: and takes the row's free space`).toMatch(/flex:\s*1 1 auto/);
      const title = topLevelBody(sheet, 'details.leaf.ending > summary .tn');
      expect(title, `${what}: the ending row states its own clamp`).not.toBe('');
      expect(title, `${what}: one line only`).toMatch(/white-space:\s*nowrap/);
      expect(title, `${what}: overflowing words clip`).toMatch(/overflow:\s*hidden/);
      expect(title, `${what}: and the cut is an ellipsis`).toMatch(/text-overflow:\s*ellipsis/);
      expect(title, `${what}: and the title can shrink`).toMatch(/min-width:\s*0/);

      const body = topLevelBody(sheet, 'details.leaf.ending > .body');
      expect(body, `${what}: the report sits off the column`).toMatch(
        /border-left:\s*1px solid var\(--line\)/,
      );
      const prose = topLevelBody(sheet, 'details.leaf.ending > .body .prose');
      expect(prose, `${what}: in the muted tone`).toMatch(/color:\s*var\(--muted\)/);
      const scrolls = rulesIn(sheet).filter(
        (rule) =>
          rule.selectors.includes('details.leaf.ending > .body .prose .tbl') &&
          /overflow-x:\s*auto/.test(rule.body),
      );
      expect(scrolls.length, `${what}: the table scrolls rather than clips`).toBeGreaterThan(0);

      // **The label must not take the row's line.** A shrinkable, wrapping
      // chip absorbed the shrink against the nowrap preview: three lines at
      // 1600 and a vertical ribbon at 800.
      // **The one scroller that runs sideways takes the sheet's skin.**
      const bar = topLevelBody(sheet, 'details.leaf.ending > .body .prose .tbl::-webkit-scrollbar');
      expect(bar, `${what}: the table door takes the scrollbar skin`).toMatch(/height:\s*8px/);

      const chip = topLevelBody(sheet, 'details.leaf.ending > summary .chip');
      expect(chip, `${what}: the label keeps its size`).toMatch(/flex:\s*none/);
      expect(chip, `${what}: on one line`).toMatch(/white-space:\s*nowrap/);
      expect(chip, `${what}: cut with an ellipsis past its share`).toMatch(
        /text-overflow:\s*ellipsis/,
      );
      expect(chip, `${what}: bounded to a share of the row`).toMatch(/max-width:\s*40%/);
      expect(chip, `${what}: and clipped, not wrapped`).toMatch(/overflow:\s*hidden/);

      const figures = topLevelBody(sheet, 'details.leaf.ending > summary .sub2');
      expect(figures, `${what}: the card figures keep their size`).toMatch(/flex:\s*none/);
      expect(figures, `${what}: in the quiet label tone`).toMatch(/color:\s*var\(--dim\)/);
      expect(figures, `${what}: bounded, not a free tail`).toMatch(/max-width:\s*50%/);
      expect(figures, `${what}: clipped to that bound`).toMatch(/overflow:\s*hidden/);
      expect(figures, `${what}: and cut with an ellipsis`).toMatch(/text-overflow:\s*ellipsis/);

      // **The phone wrap is a rule too, and it must survive in both sheets.**
      // A dropped media block restores the elided name with every other
      // assertion here green, and so does a block moved to another query: the
      // rule must sit under the phone breakpoint itself, not merely inside
      // SOME at-rule (#3206 rounds 2 and 3). The summary wraps, the lead
      // takes a zero basis (a wrapped line breaks on base sizes) so the chip
      // keeps its line, and the figures are ordered after the chevron onto a
      // line of their own.
      const phone = '@media (max-width: 560px)';
      const inAtRule = rulesIn(sheet).filter((rule) => rule.nested);
      const wrap = inAtRule.find(
        (rule) =>
          rule.selectors.includes('details.leaf.ending > summary') &&
          /flex-wrap:\s*wrap/.test(rule.body),
      );
      expect(wrap, `${what}: the phone breakpoint wraps the ending row`).toBeDefined();
      expect(wrap?.at, `${what}: and the rule sits under the phone query`).toContain(phone);
      const phoneLead = inAtRule.find(
        (rule) =>
          rule.selectors.includes('details.leaf.ending > summary .lead') &&
          /flex:\s*1 1 0(?:;|\s|$)/.test(rule.body),
      );
      expect(phoneLead, `${what}: with a zero-basis lead at that breakpoint`).toBeDefined();
      expect(phoneLead?.at, `${what}: under the phone query too`).toContain(phone);
      const phoneFigures = inAtRule.find(
        (rule) =>
          rule.selectors.includes('details.leaf.ending > summary .sub2') &&
          /order:\s*1(?:;|\s|$)/.test(rule.body) &&
          /flex:\s*1 1 100%/.test(rule.body),
      );
      expect(phoneFigures, `${what}: and the figures on their own line`).toBeDefined();
      expect(phoneFigures?.at, `${what}: under the phone query as well`).toContain(phone);

      // **A clamp moved into an at-rule escapes the top-level read.** The
      // `.nrow` title scan is extended to the ending's, so an override hidden
      // in a media query fails here rather than silently re-enabling a wall.
      const hoisted = rulesIn(sheet).filter((rule) =>
        rule.selectors.some((member) => member.includes('.ending') && member.includes('.tn')),
      );
      expect(hoisted.length, `${what}: the scan found the ending title rules`).toBeGreaterThan(0);
      for (const rule of hoisted) {
        expect(rule.nested, `${what}: ${rule.selectors.join(', ')} sits at the top level`).toBe(
          false,
        );
      }
    }
  });

  /** The banner went with the markup that drew it; a rule left behind is a
   * third surface picking the name up again. The control proves the scanner
   * reads the conversation's rules at all, so an empty result means absence
   * rather than a blind matcher. */
  it('leaves the banner chrome out of the sheet', () => {
    for (const [what, sheet] of SHEETS) {
      const members = rulesIn(sheet).flatMap((rule) => rule.selectors);
      const conversation = members.filter((selector) => selector.includes('.conv'));
      expect(conversation.length, `${what}: the scanner reads the conversation`).toBeGreaterThan(0);
      expect(
        conversation.filter((selector) => selector.includes('.notice')),
        `${what}: a banner rule survived the markup it drew`,
      ).toEqual([]);
    }
  });

  /** A bare `.notice` rule reaches the composer's own notice row, which wears
   * the name for its own chrome. The chat's rules are not the only ones that
   * can collide, so the guard is on the bare name, not on this PR's scope. */
  it('wears no notice name bare enough to reach another surface', () => {
    for (const [what, sheet] of SHEETS) {
      const bare = rulesIn(sheet)
        .flatMap((rule) => rule.selectors)
        .filter((selector) => (selector.split(/\s+|[>+~]/)[0] ?? '').includes('.notice'));
      expect(bare, `${what}: an unscoped .notice rule reaches another surface`).toEqual([]);
    }
  });
});
