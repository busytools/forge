import { readFileSync } from 'node:fs';

import { describe, expect, it } from 'vitest';

/**
 * The shared hand-off shell's rules in the sheet, read back as declarations.
 *
 * **Read off the sheet, because jsdom performs no layout.** Each pin names a
 * production rule change that would break the thing it guards: the takeover
 * region's stacking layer, the title's truncation, the small bar button's
 * finger floor, the accent button's ink, the reason row's wrap, the comment
 * card actions' height, and the narrow bar's row.
 */

const SHEET = readFileSync(new URL('./web.css', import.meta.url), 'utf8');

interface Rule {
  /** The selector as written, whitespace collapsed. */
  selector: string;
  /** The declarations between the braces. */
  body: string;
  /** The enclosing at-rule head, or null for a top-level rule. */
  media: string | null;
}

/** Every rule in the sheet, with its enclosing at-rule, comments stripped. */
function rules(source: string): Rule[] {
  const code = source.replace(/\/\*[\s\S]*?\*\//g, '');
  const found: Rule[] = [];
  const stack: string[] = [];
  let start = 0;
  for (let at = 0; at < code.length; at += 1) {
    const ch = code[at];
    if (ch === '{') {
      const head = code.slice(start, at).trim().replace(/\s+/g, ' ');
      if (head.startsWith('@')) {
        stack.push(head);
        start = at + 1;
        continue;
      }
      const close = code.indexOf('}', at);
      if (close === -1) break;
      found.push({
        selector: head,
        body: code.slice(at + 1, close),
        media: stack.at(-1) ?? null,
      });
      at = close;
      start = close + 1;
    } else if (ch === '}') {
      stack.pop();
      start = at + 1;
    }
  }
  return found;
}

const RULES = rules(SHEET);

/** The top-level rules for one selector, in sheet order. */
function base(selector: string): Rule[] {
  return RULES.filter((rule) => rule.selector === selector && rule.media === null);
}

/**
 * One top-level rule for a selector: the last one, since a later rule of the
 * same specificity wins on equal footing.
 */
function baseRule(selector: string): Rule {
  const matches = base(selector);
  expect(matches.length, `the sheet has no top-level rule for ${selector}`).toBeGreaterThan(0);
  const rule = matches.at(-1);
  if (rule === undefined) throw new Error(`no rule for ${selector}`);
  return rule;
}

/** Rules for a selector inside an at-rule whose head contains `needle`. */
function within(needle: string, selector: string): Rule[] {
  return RULES.filter(
    (rule) => rule.selector === selector && rule.media !== null && rule.media.includes(needle),
  );
}

/** The flex-grow factor a rule declares, through the shorthand or the longhand. */
function flexGrow(body: string): number {
  const shorthand = /(?:^|[;{])\s*flex:\s*(\d+)/.exec(body);
  if (shorthand) return Number(shorthand[1]);
  const longhand = /(?:^|[;{])\s*flex-grow:\s*(\d+)\s*;/.exec(body);
  return longhand ? Number(longhand[1]) : 0;
}

describe('the shared hand-off shell', () => {
  it('keeps the takeover region above the composer surface it is painted on', () => {
    const rule = baseRule('.takeover-region');
    expect(rule.body, 'the region is fixed to the viewport').toMatch(
      /(?:^|[;{])\s*position:\s*fixed\s*;/,
    );
    const zIndexOf = (selector: string): number => {
      const match = /(?:^|[;{])\s*z-index:\s*(\d+)\s*;/.exec(baseRule(selector).body);
      expect(match, `${selector} declares no stacking layer`).not.toBeNull();
      return Number(match?.[1]);
    };
    expect(
      zIndexOf('.takeover-region'),
      'the region sits below the composer surface it must paint over',
    ).toBeGreaterThan(zIndexOf('.session-page .composer'));
  });

  it('truncates the long title on a fine pointer rather than overflowing the bar', () => {
    const body = baseRule('.hf-title').body;
    expect(body, 'the title cannot shrink below its content').toMatch(
      /(?:^|[;{])\s*min-width:\s*0\s*;/,
    );
    expect(body, 'the title does not clip what does not fit').toMatch(
      /(?:^|[;{])\s*overflow:\s*hidden\s*;/,
    );
    expect(body, 'the title has no ellipsis for the clipped tail').toMatch(
      /(?:^|[;{])\s*text-overflow:\s*ellipsis\s*;/,
    );
    expect(flexGrow(body), 'the title grows into the space of its neighbours').toBe(0);
  });

  it('gives the small bar buttons the finger floor under a coarse pointer', () => {
    const baseSmall = baseRule('.hf-btn.sm');
    expect(baseSmall.body, 'the fine-pointer small button lost its compact height').toMatch(
      /(?:^|[;{])\s*min-height:\s*24px\s*;/,
    );

    const coarseSmall = within('(pointer: coarse)', '.hf-btn.sm');
    expect(
      coarseSmall.length,
      'no coarse rule lifts .hf-btn.sm off its 24px height',
    ).toBeGreaterThan(0);
    const lifted = coarseSmall.at(-1);
    expect(lifted?.body, 'the coarse small button lost its 44px height').toMatch(
      /(?:^|[;{])\s*min-height:\s*44px\s*;/,
    );
    expect(lifted?.body, 'the coarse small button lost its 44px width').toMatch(
      /(?:^|[;{])\s*min-width:\s*44px\s*;/,
    );
    const baseIndex = RULES.indexOf(baseSmall);
    const coarseIndex = RULES.indexOf(lifted ?? baseSmall);
    expect(
      coarseIndex,
      'the coarse small-button rule sits before the base rule it must override',
    ).toBeGreaterThan(baseIndex);
  });

  it('inks the primary bar button with the background token', () => {
    expect(SHEET, 'a hardcoded accent-button ink survives in the sheet').not.toContain('#180c02');
    expect(baseRule('.hf-btn.p').body, 'the primary bar button lost its token ink').toMatch(
      /(?:^|[;{])\s*color:\s*var\(--bg\)\s*;/,
    );
  });

  it('lets the ask reason wrap inside its flex row', () => {
    const rule = baseRule('.hf-reason > span:not(.tag)');
    expect(rule.body, 'the reason text cannot shrink below its content').toMatch(
      /(?:^|[;{])\s*min-width:\s*0\s*;/,
    );
    expect(rule.body, 'the reason text overflows the row instead of wrapping').toMatch(
      /(?:^|[;{])\s*overflow-wrap:\s*anywhere\s*;/,
    );
  });

  it('holds the comment card actions to a 24px height on a fine pointer and 44px under a finger', () => {
    expect(baseRule('.rv-a').body, 'the comment action lost its 24px height').toMatch(
      /(?:^|[;{])\s*min-height:\s*24px\s*;/,
    );
    const coarseActions = within('(pointer: coarse)', '.rv-a');
    expect(
      coarseActions.length,
      'no coarse rule lifts the comment actions to the finger floor',
    ).toBeGreaterThan(0);
    const lifted = coarseActions.at(-1);
    expect(lifted?.body, 'the coarse comment action lost its 44px height').toMatch(
      /(?:^|[;{])\s*min-height:\s*44px\s*;/,
    );
    expect(
      RULES.indexOf(lifted ?? baseRule('.rv-a')),
      'the coarse comment-action rule sits before the base rule it must override',
    ).toBeGreaterThan(RULES.indexOf(baseRule('.rv-a')));
  });

  it('keeps the mark and title on one row in the narrow parked document bar', () => {
    const narrow = '@media (pointer: coarse), (max-width: 560px)';
    const titles = RULES.filter((rule) => rule.selector === '.hf-title' && rule.media === narrow);
    expect(titles.length, 'the narrow bar has no title rule').toBe(1);
    const title = titles[0]?.body ?? '';
    expect(title, 'the narrow title cannot shrink to share its row').toMatch(
      /(?:^|[;{])\s*min-width:\s*0\s*;/,
    );
    expect(
      flexGrow(title),
      'the narrow title does not grow to fill the row beside the mark',
    ).toBeGreaterThan(flexGrow(baseRule('.hf-title').body));

    const narrowRule = (selector: string): string => {
      const found = RULES.filter((rule) => rule.selector === selector && rule.media === narrow);
      expect(found.length, `the narrow bar has no rule for ${selector}`).toBe(1);
      return found[0]?.body ?? '';
    };
    const orderOf = (body: string): number => {
      const match = /(?:^|[;{])\s*order:\s*(-?\d+)\s*;/.exec(body);
      return match ? Number(match[1]) : 0;
    };
    const titleOrder = orderOf(title);
    for (const selector of ['.hf-sub', '.hf-state', '.hf-acts']) {
      const body = narrowRule(selector);
      expect(body, `${selector} lost its full row`).toMatch(/(?:^|[;{])\s*flex-basis:\s*100%\s*;/);
      expect(orderOf(body), `${selector} does not wrap below the title's row`).toBeGreaterThan(
        titleOrder,
      );
    }
  });
});
