import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';

import Thought from './Thought.svelte';

/**
 * The row one thinking block draws.
 *
 * **A closed row carries its summary and nothing else.** A thought's body is
 * markdown - headings, lists, code - and the summary already previews the
 * words, so the body is the rendering alone: on a long conversation the
 * thoughts are the biggest body source there is, and a closed row must not
 * carry their markup.
 */
const TEXT = '# Weighing it\n\nthe reasoning proper\n\n- one\n- two';

describe('a thought row', () => {
  it('carries summary markup only while it is closed', () => {
    const closed = render(Thought, { props: { text: TEXT } }).body;
    const under = closed.slice(closed.indexOf('</summary>'));
    expect(under, 'no heading under a closed row').not.toContain('<h1>');
    expect(under, 'no list either').not.toContain('<li>');

    const open = render(Thought, { props: { text: TEXT, open: true } }).body;
    expect(open, 'the heading is a heading once open').toContain('<h1>');
    expect(open, 'and the list is a list').toContain('<li>');
  });

  /**
   * **The wall #3206, at the row that was accused of it.** A model that
   * reasons in report shape writes headings, pipe tables and fences; the row
   * is still ONE folded row - a clamped preview with the block marks off, the
   * whole reasoning rendered as markdown behind the fold.
   */
  it('folds a long table-heavy thought into one row with no raw marks in the preview', () => {
    const report =
      '## Findings\n\n| # | Severity | Defect |\n|---|---|---|\n' +
      '| 1 | Important | a window never exercised |\n\n' +
      '### What I checked\n\n- every commit\n- the seam files\n\n## Verdict\n\nFix before merge.';
    const closed = render(Thought, { props: { text: report } }).body;

    expect((closed.match(/<details/g) ?? []).length, 'exactly one row').toBe(1);
    const summary = closed.slice(0, closed.indexOf('</summary>'));
    expect(summary, 'the preview keeps the words').toContain('Findings');
    expect(summary, 'with no raw heading marks').not.toContain('##');
    expect(summary, 'and no raw table pipes').not.toContain('|');
    expect(
      closed.slice(closed.indexOf('</summary>')),
      'nothing rendered while closed',
    ).not.toContain('<table');

    const open = render(Thought, { props: { text: report, open: true } }).body;
    expect(open, 'the report renders once open').toContain('<table>');
    expect(open, 'headings included').toContain('<h2>Findings</h2>');
    expect(open, 'and nothing is dropped').toContain('Fix before merge.');
  });

  /**
   * **The preview is bounded like an ending's.** A 16KB thought otherwise put
   * its whole text in the closed row's DOM text and accessible name, and a
   * slice inside a paired mark left the opener as itself. The cap and the cut
   * are shared with the ending row.
   */
  it('bounds a long thought preview and keeps the body whole', () => {
    const long = `${'word '.repeat(80)}TAIL-MARKER`;
    const closed = render(Thought, { props: { text: long } }).body;
    const summary = closed.slice(0, closed.indexOf('</summary>'));
    const line = (/<span class="tn">([\s\S]*?)<\/span>/.exec(summary)?.[1] ?? '').replace(
      /<!--[\s\S]*?-->/g,
      '',
    );
    expect(line.length, 'the preview stops itself').toBeLessThanOrEqual(241);
    expect(line, 'and never reaches the body tail').not.toContain('TAIL-MARKER');

    const open = render(Thought, { props: { text: long, open: true } }).body;
    expect(open, 'the body keeps every word').toContain('TAIL-MARKER');
  });
});
