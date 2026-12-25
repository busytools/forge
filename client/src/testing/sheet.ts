/**
 * The app's stylesheet and the selector lookups the client's sheet tests share.
 *
 * `web.css` and the book drawings are read once here, parsed with `testing/css.ts`,
 * and queried with the matching rules the per-file lookups used to copy:
 * line-start lookups for a rule written on its own line (`sheetRule`,
 * `baseRule`, `sheetRuleBodies`) and a slice lookup for the `indexOf` helpers.
 */

import { readFileSync } from 'node:fs';

import { repoPath } from '../repo';
import { cssRules, withoutCssComments, type CssRule } from './css';

/** `client/src/assets/web.css` as written. */
export const RAW_SHEET = readFileSync(repoPath('client/src/assets/web.css'), 'utf8');

/** The app's sheet with block comments removed. */
export const SHEET = withoutCssComments(RAW_SHEET);

/** Every style rule of the app's sheet, in source order. */
export const SHEET_RULES: readonly CssRule[] = cssRules(SHEET);

/**
 * The at-rule blocks a denominator control counts off the raw text,
 * independently of the parser: every block-opening at-rule the sheets write.
 * Statement at-rules (`@import ...;`) have no block and do not match.
 */
export const AT_RULE_BLOCK =
  /@(media|keyframes|supports|container|layer|scope|font-face)\b[^{;]*\{/g;

/** Every `<style>` block of a page, joined and comment-stripped. */
export function sheetOf(page: string): string {
  return withoutCssComments(
    [...page.matchAll(/<style>([\s\S]*?)<\/style>/g)].map(([, css = '']) => css).join('\n'),
  );
}

/** A book drawing's sheet: its `<style>` blocks, joined and comment-stripped. */
export function drawingSheet(name: string): string {
  return sheetOf(readFileSync(repoPath(`docs/book/src/ui/client/${name}`), 'utf8'));
}

/** Rules of `source` whose whole selector is `selector`. */
function exactRules(selector: string, source: string, lineStart: boolean): readonly CssRule[] {
  const rules: readonly CssRule[] = source === SHEET ? SHEET_RULES : cssRules(source);
  return rules.filter((rule) => rule.selector === selector && (!lineStart || rule.lineStart));
}

/**
 * The last rule body the sheet writes for this exact selector on a line of its
 * own; throws when the sheet writes none.
 */
export function sheetRule(selector: string, source: string = SHEET): string {
  const body = exactRules(selector, source, true).at(-1)?.body;
  if (body === undefined) throw new Error(`the sheet writes no rule for ${selector}`);
  return body;
}

/**
 * The first rule body the sheet writes for this exact selector on a line of its
 * own: the base rule, which a media block may override later (the last match
 * would read the override). Throws when the sheet writes none.
 */
export function baseRule(selector: string, source: string = SHEET): string {
  const body = exactRules(selector, source, true)[0]?.body;
  if (body === undefined) throw new Error(`the sheet writes no rule for ${selector}`);
  return body;
}

/** Every rule body the sheet writes for this exact selector on a line of its own. */
export function sheetRuleBodies(selector: string, source: string = SHEET): string[] {
  return exactRules(selector, source, true).map((rule) => rule.body);
}

/**
 * The first rule whose whole collapsed selector equals this one (parsed from the
 * comment-stripped source), as the text from its selector through its
 * declarations (no closing brace): the slice the old `indexOf(selector + ' {')`
 * helpers returned for the selectors those tests query. Throws when the sheet
 * writes none.
 */
export function sheetRuleSlice(selector: string, source: string = SHEET): string {
  const rule = exactRules(selector, source, false)[0];
  if (rule === undefined) throw new Error(`the sheet has no rule for ${selector}`);
  return `${rule.selector} {${rule.body}`;
}
