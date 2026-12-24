import { describe, expect, it } from 'vitest';

import { anchorHash } from '../review/write';
import type { ReviewResolutionRecord, ReviewThreadRecord } from '../session/wire';
import {
  addDraft,
  clearDrafts,
  docScope,
  docThread,
  draftsFor,
  lineContext,
  linesOf,
  placeThreads,
  rowsOf,
  type DocDraft,
  type DocThreadPlacement,
} from './comments';

function thread(
  id: string,
  line = 2,
  resolution: ReviewResolutionRecord | null = null,
  context: string[] = ['^ # hi'],
): ReviewThreadRecord {
  return {
    id,
    anchor: {
      path: '/proj/docs/plan.md',
      side: 'new',
      line,
      content_hash: '42',
      context,
      base_ref: 'doc:/proj/docs/plan.md',
    },
    comments: [{ author: { kind: 'user' }, text: 'note', at: 'x', review_id: null }],
    status: 'open',
    created_at: 'x',
    updated_at: 'x',
    commit: null,
    resolution,
    excerpt: null,
  };
}

describe('the document comment helpers', () => {
  it('numbers the document lines from one, keeping the blank ones', () => {
    expect(linesOf('# hi\n\nbody\n')).toEqual([
      { number: 1, text: '# hi' },
      { number: 2, text: '' },
      { number: 3, text: 'body' },
    ]);
  });

  /**
   * **A markdown document's rows are its rendered blocks**, each carrying
   * the source lines it came from: the first line is the anchor, and the
   * whole span is the comment's captured context - what keeps a comment's
   * lines exact when the document changes.
   */
  /**
   * **A block owns the blank lines between it and the next block**, so every
   * source line has a gutter target: without them a document with a blank
   * line between every paragraph leaves half its lines uncommentable.
   */
  it('renders markdown as blocks with their source spans, gaps included', () => {
    const rows = rowsOf('# hi\n\nbody **bold**\n', 'markdown');

    expect(rows).toHaveLength(2);
    expect(rows[0]).toMatchObject({ line: 1, end: 2, context: ['# hi'] });
    expect(rows[0]?.html, 'a heading renders as a heading').toContain('<h1>');
    expect(rows[1]).toMatchObject({ line: 3, end: 3, context: ['body **bold**'] });
    expect(rows[1]?.html).toContain('<strong>bold</strong>');
  });

  it('keeps a multi-line block whole, with its lines captured', () => {
    const rows = rowsOf('one\ntwo\nthree\n', 'markdown');

    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({ line: 1, end: 3, context: ['one', 'two', 'three'] });
  });

  /** **The rows cover the whole document from line 1**, including the blank
   *  lines before the first block: a comment placed on one of those lines
   *  must have a row to draw under, or it vanishes from the page. */
  it('covers a document whose first block starts after a blank line', () => {
    const rows = rowsOf('\n# hi\n', 'markdown');
    const covered = rows.flatMap((row) =>
      Array.from({ length: row.end - row.line + 1 }, (_, at) => row.line + at),
    );

    expect(covered).toEqual([1, 2]);
    expect(rows[0]).toMatchObject({ line: 1, end: 1, html: null, text: '' });
    expect(rows[1]).toMatchObject({ line: 2, end: 2 });
  });

  /** **A document of blank lines is still commentable.** It renders no block
   *  at all, so one raw row carries every line rather than the page drawing
   *  no target. */
  it('makes a document of blank lines one raw row', () => {
    const rows = rowsOf('\n\n', 'markdown');

    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({ line: 1, end: 2, html: null });
  });

  /** A plain-text document has no blocks: its rows are its own lines, drawn
   *  as the text they are. */
  it('makes text documents a row per line', () => {
    const rows = rowsOf('alpha\n\nbeta', 'text');

    expect(rows).toHaveLength(3);
    expect(rows[1]).toMatchObject({ line: 2, end: 2, context: [''], html: null, text: '' });
    expect(rows[2]?.text).toBe('beta');
  });

  it('spells the scope the store keys the document under', () => {
    expect(docScope('/proj/docs/plan.md')).toBe('doc:/proj/docs/plan.md');
  });

  /**
   * **A line comment captures from its own line**, the anchor's line first:
   * that first captured line is the content a revision re-finds the thread
   * by, so it must be the line the reader pressed and not a neighbour.
   */
  it('captures a line comment from its own line, the line first', () => {
    const lines = linesOf('one\ntwo\nthree\nfour\n');

    expect(lineContext(lines, 2)).toEqual(['two', 'three', 'four']);
    expect(lineContext(lines, 4), 'the last line captures itself').toEqual(['four']);
  });

  /**
   * **The viewer re-anchors a thread onto the block its content now lives
   * in.** An agent's edit to the anchored block should keep the thread on
   * it rather than age it. The server's landing places first when it is in
   * range; otherwise the content score picks the unique best row, then the
   * row containing the recorded line, and only a tie or an anchor past the
   * last line stays outdated.
   */
  it('re-anchors markdown and text threads by content score, then position, and leaves ties outdated', () => {
    type Case = {
      name: string;
      document: string;
      kind?: 'markdown' | 'text';
      threads: ReviewThreadRecord[];
      expected: (Pick<DocThreadPlacement, 'line' | 'movedFrom' | 'stale' | 'why'> & {
        id: string;
      })[];
    };
    const longIdentity = Array.from({ length: 250 }, () => 'x').join(' ');
    const longParagraph = [longIdentity, ...Array.from({ length: 501 }, () => 'y')].join(' ');
    const cases: Case[] = [
      {
        name: 'server landing in place',
        document: '# hi\nline two\nline three',
        threads: [thread('in-place', 1, { state: 'placed', line: 1, moved_from: null }, ['# hi'])],
        expected: [{ id: 'in-place', line: 1, movedFrom: null, stale: false, why: null }],
      },
      {
        name: 'server landing moved',
        document: '# hi\nline two\nline three',
        threads: [thread('moved', 3, { state: 'placed', line: 2, moved_from: 3 }, ['line three'])],
        expected: [{ id: 'moved', line: 2, movedFrom: 3, stale: false, why: null }],
      },
      {
        name: 'server landing past the last line falls to content score',
        document: '# hi\nline two\nline three',
        threads: [
          thread('past-landing', 2, { state: 'placed', line: 42, moved_from: null }, ['line two']),
        ],
        expected: [{ id: 'past-landing', line: 2, movedFrom: null, stale: false, why: null }],
      },
      {
        name: 'server landing past the last line falls to position',
        document: '# hi\nline two\nline three',
        threads: [
          thread('past-landing-row', 2, { state: 'placed', line: 42, moved_from: null }, [
            '^ old line',
          ]),
        ],
        expected: [{ id: 'past-landing-row', line: 2, movedFrom: null, stale: false, why: null }],
      },
      {
        name: 'edited block keeping a captured line',
        document: '# hi\nline two\nline three\nline four',
        threads: [
          thread('edited', 2, { state: 'outdated', reason: 'gone' }, ['line two', 'changed line']),
        ],
        expected: [{ id: 'edited', line: 2, movedFrom: null, stale: false, why: null }],
      },
      {
        name: 'normalized match',
        document: '# hi\n  Line   Two\nline three',
        threads: [thread('normalized', 2, { state: 'outdated', reason: 'gone' }, ['line two'])],
        expected: [{ id: 'normalized', line: 2, movedFrom: null, stale: false, why: null }],
      },
      {
        name: 'Dice-only match at 0.5',
        document: '# hi\nalpha gamma',
        threads: [thread('dice', 1, { state: 'outdated', reason: 'gone' }, ['alpha beta'])],
        expected: [{ id: 'dice', line: 2, movedFrom: 1, stale: false, why: null }],
      },
      {
        name: 'below threshold falls to the containing row',
        document: '# hi\nline two\nline three',
        threads: [thread('below-floor', 2, { state: 'outdated', reason: 'gone' }, ['^ old line'])],
        expected: [{ id: 'below-floor', line: 2, movedFrom: null, stale: false, why: null }],
      },
      {
        name: 'fully rewritten block placed at the containing row line',
        document: '# hi\nline two\nline three',
        threads: [thread('rewritten', 3, { state: 'outdated', reason: 'gone' }, ['^ old line'])],
        expected: [{ id: 'rewritten', line: 2, movedFrom: 3, stale: false, why: null }],
      },
      {
        name: 'block moved later by content',
        document: '# hi\nintro paragraph\n\nline two\nline three',
        threads: [
          thread('later', 2, { state: 'outdated', reason: 'gone' }, ['line two', 'line three']),
        ],
        expected: [{ id: 'later', line: 4, movedFrom: 2, stale: false, why: null }],
      },
      {
        name: 'anchor past the last line whose content moved earlier',
        document: '# hi\nline two\nline three',
        threads: [thread('moved-earlier', 42, { state: 'outdated', reason: 'gone' }, ['line two'])],
        expected: [{ id: 'moved-earlier', line: 2, movedFrom: 42, stale: false, why: null }],
      },
      {
        name: 'top tie stays stale at the captured line',
        document: '# hi\nline two\nline three\n\nline two\nline three',
        threads: [thread('tied', 2, { state: 'outdated', reason: 'gone' }, ['line two'])],
        expected: [{ id: 'tied', line: 2, movedFrom: null, stale: true, why: null }],
      },
      {
        name: 'non-exact equal-dice top tie stays stale at the captured line',
        document: '# hi\nalpha gamma\n\nalpha delta',
        threads: [thread('dice-tied', 2, { state: 'outdated', reason: 'gone' }, ['alpha beta'])],
        expected: [{ id: 'dice-tied', line: 2, movedFrom: null, stale: true, why: null }],
      },
      {
        name: 'tie with anchor past the last line is unplaceable',
        document: '# hi\nline two\nline three\n\nline two\nline three',
        threads: [thread('tied-past', 42, { state: 'outdated', reason: 'gone' }, ['line two'])],
        expected: [
          {
            id: 'tied-past',
            line: null,
            movedFrom: null,
            stale: true,
            why: "line 42 is past this version's 6 lines",
          },
        ],
      },
      {
        name: 'text line edited placed at its line',
        kind: 'text',
        document: 'alpha\nbeta edited\ngamma',
        threads: [thread('text', 2, { state: 'outdated', reason: 'gone' }, ['beta'])],
        expected: [{ id: 'text', line: 2, movedFrom: null, stale: false, why: null }],
      },
      {
        name: 'anchor past the last line with no match stays unplaceable',
        document: '# hi\nline two\nline three',
        threads: [thread('gone', 42, { state: 'outdated', reason: 'gone' }, ['^ old line'])],
        expected: [
          {
            id: 'gone',
            line: null,
            movedFrom: null,
            stale: true,
            why: "line 42 is past this version's 3 lines",
          },
        ],
      },
      {
        name: 'dice just below 0.5 does not round up to qualify',
        document: `# hi\n\n${longParagraph}`,
        threads: [thread('below-round', 1, { state: 'outdated', reason: 'gone' }, [longIdentity])],
        expected: [{ id: 'below-round', line: 1, movedFrom: null, stale: false, why: null }],
      },
    ];
    for (const c of cases) {
      const lines = linesOf(c.document);
      const rows = rowsOf(c.document, c.kind ?? 'markdown');
      const got = placeThreads(c.threads, rows, lines, c.kind ?? 'markdown').map((spot) => ({
        id: spot.thread.id,
        line: spot.line,
        movedFrom: spot.movedFrom,
        stale: spot.stale,
        why: spot.why,
      }));
      expect(got, c.name).toEqual(c.expected);
    }
  });

  /**
   * **A line comment is re-anchored by its own line, not the lines captured
   * after it for display.** Trailing context can sit on another row, or
   * past a blank line in another block; scoring it would steal the thread
   * from the edited block the reader actually commented on.
   */
  it('keeps a line thread on its edited row when only trailing context matches another row', () => {
    type Case = {
      name: string;
      before: string;
      anchorLine: number;
      kind?: 'markdown' | 'text';
      after: string;
      expected: { line: number; movedFrom: number | null; stale: boolean };
    };
    const cases: Case[] = [
      {
        name: 'text line edited with real trailing context',
        before: 'alpha beta\ngamma delta',
        anchorLine: 1,
        kind: 'text',
        after: 'alpha beta revised\ngamma delta',
        expected: { line: 1, movedFrom: null, stale: false },
      },
      {
        name: 'markdown line edited with trailing context across a blank line',
        before: '# alpha\nline two\n\nbeta line',
        anchorLine: 2,
        after: '# alpha\nline two edited\n\nbeta line',
        expected: { line: 2, movedFrom: null, stale: false },
      },
      {
        name: 'empty first fence stays on its fence row without tying a later fence',
        before: '```ts\n```\n\nprose\n\n```py\nprint(1)\n```\n',
        anchorLine: 1,
        after: '```ts\n```\n\nprose\n\n```py\nprint(1)\n```\n',
        expected: { line: 1, movedFrom: null, stale: false },
      },
    ];
    for (const c of cases) {
      const before = linesOf(c.before);
      const captured = lineContext(before, c.anchorLine);
      const anchored = thread(
        'line-anchor',
        c.anchorLine,
        { state: 'outdated', reason: 'gone' },
        captured,
      );
      const placed = placeThreads(
        [anchored],
        rowsOf(c.after, c.kind ?? 'markdown'),
        linesOf(c.after),
        c.kind ?? 'markdown',
      );
      expect(placed[0], c.name).toMatchObject(c.expected);
    }
  });

  /**
   * **A code fence or a table header is a delimiter every block of that
   * shape shares, so the anchored identity is the block's first content
   * line.** Two fences of the same language or two tables of the same header
   * would otherwise tie on their opening line and let row length pick the
   * block. Identical content lines still tie and stay stale rather than
   * letting a shorter block win.
   */
  it('scores fence and table blocks on their first content line', () => {
    type Case = {
      name: string;
      before: string;
      anchorLine: number;
      after: string;
      expected: { line: number; movedFrom: number | null; stale: boolean };
    };
    const twoFencesBefore =
      '# alpha\n\n```ts\nconst a = 1;\nconst a2 = 2;\n```\n\nprose\n\n```ts\nlet b = 1;\n```\n';
    const twoFencesMoved =
      '# alpha\n\nnew intro line\nanother new line\n```ts\nconst a = 1;\nconst a2 = 2;\n```\n\nprose\n\n```ts\nlet b = 1;\n```\n';
    const sameFirstBefore =
      '# alpha\n\n```ts\nlet x = 1;\nconst first = 1;\n```\n\nprose\n\n```ts\nlet x = 1;\nconst second = 2; // longer trailing words\n```\n';
    const sameFirstMoved =
      '# alpha\n\nnew intro line\nanother new line\n```ts\nlet x = 1;\nconst first = 1;\n```\n\nprose\n\n```ts\nlet x = 1;\nconst second = 2; // longer trailing words\n```\n';
    const blankFirstBefore =
      '# alpha\n\n```ts\n\nconst a = 1;\n```\n\nprose\n\n```ts\nlet b = 1;\n```\n';
    const blankFirstMoved =
      '# alpha\n\nnew intro line\nanother new line\n```ts\n\nconst a = 1;\n```\n\nprose\n\n```ts\nlet b = 1;\n```\n';
    const twoTablesBefore =
      '| Field | Value |\n| --- | --- |\n| alpha | one |\n\ntext\n\n| Field | Value |\n| --- | --- |\n| beta | two |\n';
    const twoTablesMoved =
      'new intro line\nanother new line\n| Field | Value |\n| --- | --- |\n| alpha | one |\n\ntext\n\n| Field | Value |\n| --- | --- |\n| beta | two |\n';
    const quotedFencesBefore =
      '# alpha\n\n> ```ts\n> const a = 1;\n> const a2 = 2;\n> ```\n\nprose\n\n> ```ts\n> let b = 1;\n> ```\n';
    const quotedFencesMoved =
      '# alpha\n\nnew intro line\nanother new line\n> ```ts\n> const a = 1;\n> const a2 = 2;\n> ```\n\nprose\n\n> ```ts\n> let b = 1;\n> ```\n';
    const quotedTablesBefore =
      '> | Field | Value |\n> | --- | --- |\n> | alpha | one |\n\ntext\n\n> | Field | Value |\n> | --- | --- |\n> | beta | two |\n';
    const quotedTablesMoved =
      'new intro line\nanother new line\n> | Field | Value |\n> | --- | --- |\n> | alpha | one |\n\ntext\n\n> | Field | Value |\n> | --- | --- |\n> | beta | two |\n';
    const quotedNestedFenceBefore = '> ```text\n> >\n> alpha\n> ```\n\n> alpha\n\nprose\n';
    const quotedNestedFenceMoved =
      'new intro line\nanother new line\n> ```text\n> >\n> alpha\n> ```\n\n> alpha\n\nprose\n';
    const quotedFenceContentBefore =
      '> ```text\n> > ```\n> ```\n> next\n\n> ```text\n> other\n> ```\n';
    const quotedFenceContentMoved =
      'new intro line\nanother new line\n> ```text\n> > ```\n> ```\n> next\n\n> ```text\n> other\n> ```\n';
    const nestedQuotedFencesBefore =
      '# alpha\n\n> > ```ts\n> > const a = 1;\n> > const a2 = 2;\n> > ```\n\nprose\n\n> > ```ts\n> > let b = 1;\n> > ```\n';
    const nestedQuotedFencesMoved =
      '# alpha\n\nnew intro line\nanother new line\n> > ```ts\n> > const a = 1;\n> > const a2 = 2;\n> > ```\n\nprose\n\n> > ```ts\n> > let b = 1;\n> > ```\n';
    const cases: Case[] = [
      {
        name: 'the moved first same-language fence',
        before: twoFencesBefore,
        anchorLine: 3,
        after: twoFencesMoved,
        expected: { line: 5, movedFrom: 3, stale: false },
      },
      {
        name: 'the moved first table sharing its header',
        before: twoTablesBefore,
        anchorLine: 1,
        after: twoTablesMoved,
        expected: { line: 3, movedFrom: 1, stale: false },
      },
      {
        name: 'the moved first blockquote-quoted fence',
        before: quotedFencesBefore,
        anchorLine: 3,
        after: quotedFencesMoved,
        expected: { line: 5, movedFrom: 3, stale: false },
      },
      {
        name: 'the moved first blockquote-quoted table',
        before: quotedTablesBefore,
        anchorLine: 1,
        after: quotedTablesMoved,
        expected: { line: 3, movedFrom: 1, stale: false },
      },
      {
        name: 'a quoted fence whose first code line is a nested quote scores that line',
        before: quotedNestedFenceBefore,
        anchorLine: 1,
        after: quotedNestedFenceMoved,
        expected: { line: 3, movedFrom: 1, stale: false },
      },
      {
        name: 'a nested-quote fence line does not close the fence',
        before: quotedFenceContentBefore,
        anchorLine: 1,
        after: quotedFenceContentMoved,
        expected: { line: 3, movedFrom: 1, stale: false },
      },
      {
        name: 'the moved first nested blockquote-quoted fence',
        before: nestedQuotedFencesBefore,
        anchorLine: 3,
        after: nestedQuotedFencesMoved,
        expected: { line: 5, movedFrom: 3, stale: false },
      },
      {
        name: 'a fence with a blank first code line scores its first non-blank line',
        before: blankFirstBefore,
        anchorLine: 3,
        after: blankFirstMoved,
        expected: { line: 5, movedFrom: 3, stale: false },
      },
      {
        name: 'identical first fence content lines tie as stale',
        before: sameFirstBefore,
        anchorLine: 3,
        after: sameFirstMoved,
        expected: { line: 3, movedFrom: null, stale: true },
      },
      {
        name: 'an edited first fence content line keeps the block',
        before: twoFencesBefore,
        anchorLine: 3,
        after:
          '# alpha\n\n```ts\nconst a = 1; // kept\nconst a2 = 2;\n```\n\nprose\n\n```ts\nlet b = 1;\n```\n',
        expected: { line: 3, movedFrom: null, stale: false },
      },
    ];
    const got = cases.map((c) => {
      const beforeRows = rowsOf(c.before, 'markdown');
      const anchor = beforeRows.find((row) => row.line === c.anchorLine);
      if (anchor === undefined) {
        throw new Error(`${c.name}: no row at line ${c.anchorLine}`);
      }
      const anchored = thread(
        'delimiter-block',
        anchor.line,
        { state: 'outdated', reason: 'gone' },
        anchor.context,
      );
      const placed = placeThreads(
        [anchored],
        rowsOf(c.after, 'markdown'),
        linesOf(c.after),
        'markdown',
      )[0];
      return {
        name: c.name,
        line: placed?.line,
        movedFrom: placed?.movedFrom,
        stale: placed?.stale,
      };
    });
    expect(got).toEqual(cases.map((c) => ({ name: c.name, ...c.expected })));
  });

  it('drafts survive the viewer leaving the document and coming back', () => {
    const scope = docScope('/a.md');
    const draft: DocDraft = { id: 'x', line: 2, text: 'hi', context: ['one'] };

    addDraft(scope, draft);
    expect(draftsFor(scope).map((held) => held.id)).toEqual(['x']);

    // The finish clears only what it filed.
    clearDrafts(scope, ['x']);
    expect(draftsFor(scope)).toEqual([]);
  });

  it('builds the thread payload the store takes, anchored to the document', () => {
    const draft: DocDraft = { id: 'x', line: 2, text: 'hi', context: ['a', 'b'] };

    const built = docThread(draft, '/proj/docs/plan.md');

    expect(built.id, 'the stored thread keeps the draft id the echo pairs on').toBe('x');
    expect(built.anchor).toEqual({
      path: '/proj/docs/plan.md',
      side: 'New',
      line: 2,
      content_hash: anchorHash('a').toString(),
      context: ['a', 'b'],
      base_ref: 'doc:/proj/docs/plan.md',
    });
    expect(built.comments).toEqual([{ author: 'User', text: 'hi', at: '', review_id: null }]);
    expect(built.status).toBe('Open');
    expect(built.commit).toBeNull();
    expect(built.created_at).toBe('');
    expect('html' in built.anchor, 'a markdown draft carries no HTML anchor').toBe(false);
  });

  it('builds an HTML draft thread with its hybrid anchor and quoted context', () => {
    const html = {
      key: 'pricing-model',
      quote: 'The model bills per seat.',
      prefix: '',
      suffix: '',
      occurrence: 1,
      label: 'Pricing · p',
      path: 'article#pricing > p:nth-of-type(2)',
    };
    const draft: DocDraft = {
      id: 'h-1',
      line: 2,
      text: 'per workspace?',
      context: [html.quote],
      html,
    };

    const built = docThread(draft, '/proj/docs/spec.html');

    expect(built.anchor).toEqual({
      path: '/proj/docs/spec.html',
      side: 'New',
      line: 2,
      content_hash: anchorHash('pricing-model').toString(),
      context: ['The model bills per seat.'],
      base_ref: 'doc:/proj/docs/spec.html',
      html,
    });
  });

  it('keys an unkeyed HTML anchor by its quote, empty or whitespace included', () => {
    const quote = 'No key here.';
    const cases: { name: string; key: string | null }[] = [
      { name: 'keys an unkeyed HTML anchor by its quote', key: null },
      { name: 'hashes the quote when the HTML anchor key is empty or whitespace', key: '' },
      { name: 'hashes the quote when the HTML anchor key is empty or whitespace', key: '   ' },
    ];
    for (const c of cases) {
      const html = {
        key: c.key,
        quote,
        prefix: '',
        suffix: '',
        occurrence: 1,
        label: 'Document · p',
        path: 'p:nth-of-type(1)',
      };
      const built = docThread(
        { id: 'h-3', line: 1, text: 'hi', context: [quote], html },
        '/proj/docs/spec.html',
      );
      expect(built.anchor.content_hash, `${c.name}: ${JSON.stringify(c.key)}`).toBe(
        anchorHash(quote).toString(),
      );
      expect(built.anchor.html, c.name).toEqual(html);
    }
  });
});
