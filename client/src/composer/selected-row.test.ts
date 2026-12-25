/**
 * The autocomplete popover's selected row, and the token that grounds it.
 *
 * **The defect behind this file.** `.ac .it.sel` drew its ground as the accent
 * at 9% - `background: rgba(244,118,0,.09)` - under a row whose detail text is
 * `--dim`. Composited, that tint measured 4.41:1 against the 4.5 text floor,
 * and no token-level check can carry it: `contrast.test.ts` measures tokens
 * against each other, and an rgba layer over a ground is neither of the two.
 * The row draws `var(--sel)` now, the flat ground the theme names for a
 * selected option row, whose pair in that table is `--dim` at 4.65:1.
 *
 * **Why the pin is here rather than in `contrast.test.ts`.** That file can see
 * the pair and not the rule: a restyle that puts the tint back leaves the
 * `--dim` on `--sel` row green, because a rule naming an rgba layer reaches no
 * pair at all. Which token a rule NAMES is this file's claim, the same split
 * `connect/controls.test.ts` makes for the connect screen's two controls.
 *
 * It reads the app's own sheet and both drawings' copies of the rule - the
 * composer page names the marked row `.ac .it.sel`, the session page `.mai.sel`
 * in its own popover copy - because each drawing is what its page is held
 * against and the three are edited apart.
 */

import { describe, expect, it } from 'vitest';

import { cssRules } from '../testing/css';
import { AT_RULE_BLOCK, SHEET, drawingSheet } from '../testing/sheet';

/** The ground every copy of the marked row has to name. */
const GROUND = '--sel';

function rules(sheet: string): { selector: string; body: string }[] {
  return cssRules(sheet).map((rule) => ({ selector: rule.selector, body: rule.body }));
}

/**
 * The value a sheet's own rule for `selector` declares for `background`, or
 * why it declares none - so a renamed selector or a rule that lost the
 * declaration reports itself rather than comparing `undefined` quietly.
 */
function groundIn(sheet: string, selector: string): string {
  const rule = rules(sheet).find((found) => found.selector === selector);
  if (rule === undefined) return 'no rule draws this selector';
  const declared = /(?:^|;)\s*background\s*:\s*([^;]+)/.exec(rule.body)?.[1]?.trim();
  return declared ?? 'the rule declares no background';
}

const DRAWING = drawingSheet('web-composer.html');
const SESSION = drawingSheet('web-session.html');

/**
 * Every copy of the marked row: the sheet or drawing it is drawn in, and the
 * selector that copy names it by. The session page carries its own popover of
 * the same `/model` row under its own class names, so its copy drifted from
 * the app's the moment the tint moved anywhere but here.
 */
const SHEETS: [where: string, sheet: string, selector: string][] = [
  ['assets/web.css', SHEET, '.ac .it.sel'],
  ['the composer drawing', DRAWING, '.ac .it.sel'],
  ['the session drawing', SESSION, '.mai.sel'],
];

describe("the autocomplete's selected row", () => {
  /**
   * The denominator. The check below reads one selector out of each sheet, so
   * a parse that read a fraction of the file finds it and reports a clean,
   * plausible answer over everything it did not see. Every `{` in the sheet is
   * either a rule this parse read or the head of an at-rule block it named,
   * and the two counts are taken independently - one from the parse, one off
   * the raw text.
   */
  it('reads every block of each sheet', () => {
    for (const [where, sheet] of SHEETS) {
      expect(sheet.length, `${where} was read at all`).toBeGreaterThan(0);

      const blocks = [...sheet.matchAll(AT_RULE_BLOCK)].length;
      const parsed = rules(sheet).length;
      const opens = (sheet.match(/\{/g) ?? []).length;

      expect(parsed, `${where} carries rules to read`).toBeGreaterThan(0);
      expect(
        parsed + blocks,
        `${where}: the blocks this parse read and the blocks the sheet holds disagree, so the ` +
          'parse has stopped seeing a shape the sheet writes and read a smaller sheet than ' +
          'exists. Name it in AT_RULE_BLOCK if a nested at-rule was added; if none was, the ' +
          'rule pattern is what moved',
      ).toBe(opens);
    }
  });

  /**
   * One assertion per copy, because the three are edited apart: a rule
   * corrected in the app's sheet and left in a drawing is a page that drew the
   * defect after the app stopped.
   */
  it('grounds the row in the token its detail text is measured against', () => {
    for (const [where, sheet, selector] of SHEETS) {
      expect(groundIn(sheet, selector), `${where}: the marked row's ground`).toBe(`var(${GROUND})`);
    }
  });

  /**
   * The check's own control: run against the shape the defect had, it has to
   * report the literal rather than the token. Without this, a reader that
   * matched the wrong rule - or fell back to something constant - would leave
   * the assertion above green over a tint.
   */
  it('reports a row grounded in a literal', () => {
    expect(
      groundIn('.ac .it.sel { background: rgba(244,118,0,.09); }', '.ac .it.sel'),
      'the tint this row drew before the fix',
    ).toBe('rgba(244,118,0,.09)');
  });
});
