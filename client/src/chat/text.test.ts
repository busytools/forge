import { describe, expect, it } from 'vitest';

import { renderInlineProse } from './prose';
import {
  firstLine,
  headline,
  joinedLine,
  previewText,
  searchHits,
  stripEscapes,
  withoutLineNumbers,
  withoutMarks,
} from './text';

describe('the text a command produced, as a page draws it', () => {
  it('strips the colour a command wrote', () => {
    expect(stripEscapes('\u{1b}[31mred\u{1b}[0m and \u{1b}[1;32mgreen\u{1b}[m')).toBe(
      'red and green',
    );
  });

  it('strips a sequence that never terminated', () => {
    // A truncated sequence is the case the browser does not save you from:
    // what it leaves on screen is the parameters themselves, and the reader
    // gets `38;5;12m the rest of the line` where the tool meant to print text.
    expect(stripEscapes('running\u{1b}[38;5;12')).toBe('running');
    expect(stripEscapes('done\u{1b}[0m\u{1b}]8;;http://x')).toBe('done');
  });

  it('strips the notifications and hyperlinks a tool emitted', () => {
    expect(stripEscapes('\u{1b}]777;notify;forge;finished\u{7}after')).toBe('after');
    expect(stripEscapes('\u{1b}]8;;http://example.com\u{1b}\\a link\u{1b}]8;;\u{1b}\\')).toBe(
      'a link',
    );
  });

  it('#1293: strips a string control and its payload', () => {
    // Five introducers carry a payload rather than a formatting instruction:
    // OSC, DCS, SOS, PM and APC. The four beyond OSC are what a device
    // answers with, and each runs to a string terminator.
    expect(stripEscapes('before \u{1b}Pq~xyz\u{1b}\\ after')).toBe('before  after');
    expect(stripEscapes('\u{1b}Xhello\u{1b}\\after')).toBe('after');
    expect(stripEscapes('\u{1b}^meta\u{1b}\\after')).toBe('after');
    expect(stripEscapes('\u{1b}_app\u{1b}\\after')).toBe('after');
    // An unterminated payload takes the rest of the text with it, which is
    // what a terminal does and the case a pattern requiring a terminator
    // leaves on the page.
    expect(stripEscapes('text\u{1b}Pq~payload')).toBe('text');
  });

  it('#1296: only OSC ends at a bell', () => {
    // ECMA-48: DCS, SOS, PM and APC end at a string terminator alone, so a
    // bell inside one of their payloads is payload. Cutting the sequence
    // there prints its tail as ordinary text.
    expect(stripEscapes('before \u{1b}Ppay\u{7}load\u{1b}\\after')).toBe('before after');
    expect(stripEscapes('\u{1b}Xpay\u{7}load\u{1b}\\after')).toBe('after');
    expect(stripEscapes('\u{1b}^pay\u{7}load\u{1b}\\after')).toBe('after');
    expect(stripEscapes('\u{1b}_pay\u{7}load\u{1b}\\after')).toBe('after');
    // With no terminator behind the bell, the payload eats the rest of the
    // text rather than leaking its tail.
    expect(stripEscapes('text\u{1b}Ppay\u{7}tail')).toBe('text');
    expect(stripEscapes('text\u{1b}Xpay\u{7}tail')).toBe('text');
    expect(stripEscapes('text\u{1b}^pay\u{7}tail')).toBe('text');
    expect(stripEscapes('text\u{1b}_pay\u{7}tail')).toBe('text');
    // OSC keeps the bell: it ends there, and the rest is ordinary text.
    expect(stripEscapes('\u{1b}]0;title\u{7}after')).toBe('after');
    expect(stripEscapes('\u{1b}]pay\u{7}load\u{1b}\\after')).toBe('loadafter');
  });

  it('strips an escape that carries an intermediate byte', () => {
    // `sgr0` on this machine's terminfo is `\E(B\E[m`, so the two-byte reading
    // of a non-CSI escape leaves a bare `B` on the page where a terminal drew
    // nothing - which is what a tool emitting a reset produces.
    expect(stripEscapes('before \u{1b}(B\u{1b}[m after')).toBe('before  after');
    expect(stripEscapes('\u{1b})0plain')).toBe('plain');
    expect(stripEscapes('\u{1b}#8')).toBe('');
  });

  it('keeps the text a terminal would have kept', () => {
    // Line breaks and tabs survive; a carriage return does not, because it is
    // a redraw instruction rather than a character, and the page is not a
    // terminal to obey it.
    expect(stripEscapes('first\nsecond\tthird')).toBe('first\nsecond\tthird');
    expect(stripEscapes('progress\rfinished')).toBe('progressfinished');
    expect(stripEscapes('│ ├── \u{2713} done')).toBe('│ ├── \u{2713} done');
  });

  it('splits a search result into a location and the line it matched', () => {
    // Two parts, because the design's single string with a newline in it only
    // becomes two lines where something has already made the box
    // pre-formatted - and nothing has, so the newline collapses and the hit
    // draws as one line with its location run into its text.
    expect(
      searchHits('crates/forge-server/src/grouping.rs:142:  render_group_summary(unit, width)'),
    ).toEqual([
      {
        path: 'crates/forge-server/src/grouping.rs',
        line: '142',
        src: 'render_group_summary(unit, width)',
      },
    ]);

    expect(searchHits('a.rs:1:one\na.rs:2:two')).toHaveLength(2);
  });

  it('leaves a body that is not a set of hits as the text it is', () => {
    expect(searchHits('    Starting 42 tests across 3 binaries')).toBeNull();
    expect(searchHits('a.rs:1:one\nand a line that is not a hit')).toBeNull();
    expect(searchHits('   ')).toBeNull();
  });

  it('takes the first line that says anything', () => {
    expect(firstLine('\n\n  the real line  \nsecond')).toBe('the real line');
    expect(firstLine('   ')).toBe('');
  });

  it('joins a thought into one line, block marks off and inline marks kept', () => {
    // The row cannot draw a heading, a list or a fence - it is one line - so
    // those marks go; emphasis and code stay, because the row renders them the
    // way the body does.
    expect(joinedLine('## what I found\n\n- one\n- two\n\n`cargo check`')).toBe(
      'what I found one two `cargo check`',
    );
    expect(joinedLine('let me look at the **fold** again, see [handoff.md](x.md)')).toBe(
      'let me look at the **fold** again, see handoff.md',
    );
    expect(joinedLine('   ')).toBe('');
  });

  it('previews a table without its pipes (the wall, #3206)', () => {
    // A report's first line is a heading and its second a pipe table. Drawn
    // raw on a one-line row the marks were the wall: the heading's hashes and
    // every cell's pipes. The preview keeps the words and drops the marks.
    expect(
      joinedLine('## Findings\n\n| # | Severity | Defect |\n|---|---|---|\n| 1 | Important | x |'),
    ).toBe('Findings # \u{b7} Severity \u{b7} Defect 1 \u{b7} Important \u{b7} x');
    // A cell holding an escaped pipe is text, and the escape comes off.
    expect(joinedLine('| a | b \\| c |\n|---|---|')).toBe('a \u{b7} b | c');
    // A horizontal rule is a mark too.
    expect(joinedLine('above\n\n---\n\nbelow')).toBe('above below');
  });

  it('previews the table forms GFM allows beyond the outer-piped one (#3206)', () => {
    // Outer pipes are optional, and a table read only in that form left its
    // pipes on the row.
    expect(joinedLine('a | b | c\n--- | --- | ---\n1 | 2 | 3')).toBe(
      'a \u{b7} b \u{b7} c 1 \u{b7} 2 \u{b7} 3',
    );
    // Every quote level, not one: a nested quote left a `>` behind.
    expect(joinedLine('> > nested quote\n> one level')).toBe('nested quote one level');
    // A blockquoted table is still a table.
    expect(joinedLine('> | a | b |\n> |---|---|\n> | 1 | 2 |')).toBe('a \u{b7} b 1 \u{b7} 2');
  });

  it('draws a link in a preview as its words, never as a tab stop (#3206)', () => {
    // A link rendered by the preview is a focus stop nested inside a
    // summary, and takes the browser's default blue. The preview is a
    // pointer: its text is what it shows.
    expect(joinedLine('see <https://example.com/x> now')).toBe('see https://example.com/x now');
    expect(joinedLine('a [link](https://example.com) b')).toBe('a link b');
    expect(joinedLine('| [a](https://x) | b |\n|---|---|')).toBe('a \u{b7} b');
    // A CommonMark autolink's scheme is any `scheme:`, and a bare address is
    // an autolink too - both would render a real anchor in a preview.
    expect(joinedLine('ping <irc://example.com/x> now')).toBe('ping irc://example.com/x now');
    expect(joinedLine('mail <a@example.com> now')).toBe('mail a@example.com now');
    // A reference link and its definition: the words, not the plumbing.
    expect(joinedLine('see [the PR][pr] now\n\n[pr]: https://example.com/x')).toBe(
      'see the PR now',
    );
  });

  it('reads a setext heading with a pipe as prose, not a table (#3206)', () => {
    // A title with a pipe over its `-` underline is a setext heading, and the
    // rules row it resembles has ONE cell where the title has two.
    expect(joinedLine('Findings | verdict\n---\n\nbody words')).toBe(
      'Findings | verdict body words',
    );
    // A setext underline of `=` is a mark as well.
    expect(joinedLine('A title\n===\n\nbody')).toBe('A title body');
  });

  it('strips every block mark a one-line row cannot draw (#3206)', () => {
    // Thematic breaks in the marks that were not covered.
    expect(joinedLine('above\n\n***\n\nbelow')).toBe('above below');
    expect(joinedLine('above\n\n___\n\nbelow')).toBe('above below');
    // A task list's box, after its list marker.
    expect(joinedLine('- [ ] one\n- [x] two')).toBe('one two');
    // **A bracket is a box only after a list marker.** `[x](url)` is a link
    // and `[x] prose` is prose; neither loses its `[x]`.
    expect(joinedLine('[x](https://example.com) tail')).toBe('x tail');
    expect(joinedLine('[x] prose stays')).toBe('[x] prose stays');
  });

  it('keeps the words of a fence that never closes (#3206)', () => {
    // A message arriving a piece at a time ends inside its own fence; dropping
    // the body there lost everything after the opener.
    expect(joinedLine('before\n\n```\nconst x = 1;')).toContain('const x = 1;');
  });

  it("keeps a four-backtick fence's own backticks inside it (#3206)", () => {
    // The opening run's length is the rule: a triple-backtick line inside a
    // four-backtick fence is code, not the close. The content is wrapped in a
    // longer code span, so it reaches the row as code rather than as marks.
    const preview = joinedLine('````\n```\ninside\n````\nafter');
    expect(preview).toMatch(/^`{3,}.*inside.*`{3,}/);
    expect(preview, 'and the text after the fence still joins').toContain('after');
  });

  it('reads a tilde fence and an indented block as code, not marks (#3206)', () => {
    // A `~~~` fence is a fence: a link inside it is code, not an anchor.
    const tilde = joinedLine('~~~\n[x](https://example.com)\n~~~');
    expect(tilde).toMatch(/^`+.*\[x\]\(https:\/\/example\.com\).*`+$/);
    // An indented block is code too, and keeps its marks literally.
    const indented = joinedLine('    **bold** [x](https://example.com)');
    expect(indented).toMatch(/^`+.*\*\*bold\*\*.*`+$/);
  });

  it('ends a table at the next block, not at the next pipe (#3206)', () => {
    // A heading right after a table is not a row of it, mark included.
    expect(joinedLine('| a | b |\n|---|---|\n| 1 | 2 |\n## Next | section')).toBe(
      'a \u{b7} b 1 \u{b7} 2 Next | section',
    );
  });

  it('cuts a preview without splitting a mark or a code point (#3206)', () => {
    // A paired mark that crosses the cut is avoided, not half-drawn.
    const bold = `${'word '.repeat(40)}**bold words that cross the cut** more`;
    const boldCut = previewText(bold, 210);
    expect(boldCut, 'the words before the mark stay').toContain('word');
    expect(boldCut, 'and no half mark is left').not.toContain('**');

    // **A literal mark is not a pair, and a pair is what the renderer pairs.**
    // An intraword `_` stays literal even where a partner exists; a single
    // intraword `*` pairs where markdown-it pairs it (`2*3*4*5` draws
    // `2<em>3</em>4*5`), so the bare text loses that pair and the cut inside
    // it takes the pair out with the opener rather than leaving half a star.
    const filler = 'x'.repeat(120);
    expect(withoutMarks('snake_case_name'), 'intraword underscores never pair').toBe(
      'snake_case_name',
    );
    expect(withoutMarks('file_path stays'), 'even a lone one').toBe('file_path stays');
    expect(withoutMarks('2*3*4*5'), 'the star pair the renderer makes').toBe('234*5');
    expect(previewText(`2*3*4*5 ${filler}`, 3), 'a cut inside the pair leaves no half mark').toBe(
      '2…',
    );
    expect(withoutMarks('_em_ and a literal _ x'), 'a real pair goes and the literal stays').toBe(
      'em and a literal _ x',
    );

    // A surrogate pair is never halved: the cut steps back off it.
    const emoji = `${'x'.repeat(10)}\u{1F600}${'y'.repeat(10)}`;
    const cut = previewText(emoji, 11);
    expect(cut, 'the emoji is either whole or absent').toMatch(/^(?:x{10}\u{1F600}…|x{10}…)$/u);
    expect(cut, 'never a lone surrogate').not.toMatch(/[\uD800-\uDFFF](?![\uDC00-\uDFFF])/u);

    // **A mark that opens at the start cannot swallow the cap.** A fence or a
    // code span holding the first units gives a cut of 0; the preview falls
    // back to the plain words rather than a bare ellipsis.
    const fenced = joinedLine('```\n' + 'y'.repeat(300) + '\n```');
    const fencedCut = previewText(fenced, 240);
    expect(fencedCut, 'not a bare ellipsis').not.toBe('\u{2026}');
    expect(fencedCut, 'and the words are there').toContain('yyyy');

    // A cut inside `**bold**` keeps the pair whole or takes it out with the
    // opener - never half a mark. A complete pair renders as bold; the
    // acceptance is the rendered line, where no literal `**` remains.
    const inline = previewText(`${'a'.repeat(98)}**bold**x${'z'.repeat(60)}`, 105);
    expect(renderInlineProse(inline), 'no literal mark after rendering').not.toContain('**');
    expect(renderInlineProse(inline), 'the words stay').toContain('bold');
    expect(inline, 'and not a bare ellipsis').not.toBe('\u{2026}');
  });

  it('keeps a code slice literal when the cap falls inside the code (#3206)', () => {
    // The cap lands inside a leading code span, so the preview falls back to
    // the bare words - and `withoutMarks` leaves the marks that lived INSIDE
    // the code as themselves. They must not become live markdown: the slice is
    // wrapped back into a code span, so `**danger**` draws as the literal text
    // the code wrote, never as bold.
    const quoted = '`**danger**`' + ' y'.repeat(40);
    const cut = previewText(quoted, 10);
    expect(renderInlineProse(cut), 'the code marks stay literal').not.toContain('<strong>');
    expect(renderInlineProse(cut), 'the words are there').toContain('danger');
    expect(cut, 'the slice is code again').toMatch(/^`.*`…$/);
  });

  it('never halves a surrogate in a code-span fallback either (#3206)', () => {
    // The fallback wraps a code slice back into a code span, and its plain
    // cut had no surrogate step: an astral character split at the cap drew a
    // lone high half (U+FFFD). Both branches step off the pair now.
    const quoted = '`' + '\u{1F600}'.repeat(10) + '`' + ' y'.repeat(20);
    const cut = previewText(quoted, 5);
    expect(cut, 'no lone high half').not.toMatch(/[\uD800-\uDBFF](?![\uDC00-\uDFFF])/u);
    expect(cut, 'and the emoji is whole').toContain('\u{1F600}');
  });

  it('keeps crossing pairs nested, the way the renderer matches them (#3206)', () => {
    // `**a *b** c*` is fully matched by markdown-it - every star pairs, nested
    // - though pairing by character and length alone gave two spans that
    // crossed. A cut through a crossing set could land between a pair's halves
    // and leave a bare `*` on the row.
    expect(withoutMarks('**a *b** c*'), 'every star pairs, as the renderer draws it').toBe('a b c');
    const crossing = `xx **a *b** c* ${'y'.repeat(40)}`;
    const cut = previewText(crossing, 10);
    expect(cut, 'no half mark at the cut').not.toContain('*');
  });

  it('refuses a pair the rule of three refuses (#3206)', () => {
    // `a*a**`: the runs are 1 and 2, the 2-run can both open and close, and
    // 1+2 is a multiple of 3 with neither length a multiple of 3. The
    // renderer draws no emphasis at all, where pairing on flanking alone
    // stripped marks the page would have drawn (markdown-it: `a*a**`).
    expect(withoutMarks('a*a**')).toBe('a*a**');
    // And the rule does not reach a pair where neither run is both-ways:
    // `*a**b*` draws `<em>a**b</em>`, so its outer stars do pair.
    expect(withoutMarks('*a**b*')).toBe('a**b');
  });

  it('never refuses a strike pair the renderer draws (#3206)', () => {
    // **The rule of three is emphasis-only.** markdown-it's strikethrough has
    // no such rule: a `~~` pair it draws must never be refused (its marks
    // would stay literal on a plain line), and a cut through one must still
    // find the span. A lone tilde is never a delimiter at all.
    expect(withoutMarks('~~stale~~'), 'a strike pair comes off').toBe('stale');
    expect(withoutMarks('x~~y~~z'), 'intraword strikes pair like the renderer').toBe('xyz');
    expect(withoutMarks('~x~'), 'one tilde never pairs').toBe('~x~');
    expect(withoutMarks('~~~x~~~'), 'a run of three keeps one literal each side').toBe('~x~');

    const tildes = previewText(`${'a'.repeat(10)}~~stale~~~~${'b'.repeat(10)}`, 18);
    for (const run of tildes.matchAll(/~+/g)) {
      expect(run[0].length % 2, 'no half tilde run at the cut').toBe(0);
    }
    expect(tildes, 'and the pair survives whole').toContain('~~stale~~');
  });

  it('folds a long mixed-mark body in bounded time (#3206)', () => {
    // One opener list per character. With a single mixed list every `*`
    // closer walked every `_` opener before it, and this 360,000-character
    // body took seconds (measured ~5s against ~10ms here) - the whole of a
    // report's body runs through withoutMarks on every fold. The bound is
    // generous so a loaded machine cannot red it: it pins this one
    // regression (a shared opener list), not a performance budget.
    const mixed = ('_a ' + 'b* ').repeat(60_000);
    const started = performance.now();
    withoutMarks(mixed);
    expect(performance.now() - started, 'a fold, not a freeze').toBeLessThan(1000);
  });

  it('takes paired marks off a plain-text surface, literals untouched (#3206)', () => {
    expect(withoutMarks('***Verdict:*** done')).toBe('Verdict: done');
    expect(withoutMarks('the **fold** and `code`')).toBe('the fold and code');
    expect(withoutMarks('file_path stays')).toBe('file_path stays');
    // A code span's pad exists only to keep an edge backtick off its
    // delimiter, and the renderer takes one space back off each edge (of any
    // span that begins and ends with one); a plain surface must too, or the
    // pad draws as a double space on a pre-wrap line.
    expect(withoutMarks('`` x` ``'), 'the pad goes with the delimiter').toBe('x`');
    expect(withoutMarks('`` `x ``'), 'on either edge').toBe('`x');
    expect(withoutMarks('` code `'), 'as the renderer reads a spaced span').toBe('code');
    // **The all-space guard is markdown-it's /[^ ]/.** A tab is content, so
    // its edge spaces come off; a span of two spaces keeps both, as the
    // renderer draws it (a general trim would drop the tab's edge spaces and
    // treat the all-space span the same as a content span).
    expect(withoutMarks('` \t `'), 'a tab is content, so the edges go').toBe('\t');
    expect(withoutMarks('`  `'), 'an all-space span keeps both').toBe('  ');
    // **A line break is a space to the renderer.** markdown-it normalises a
    // newline before its edge test, so a newline at both edges reads as an
    // all-space span (the raw newline stays), and a word beside a newline
    // edge strips it.
    expect(withoutMarks('` \n `'), 'a newline at both edges reads as spaces').toBe(' \n ');
    expect(withoutMarks('`\nx `'), 'a newline edge beside a word comes off').toBe('x');
    // **A CRLF edge is two raw units and one normalised space**, so the strip
    // takes both units - one alone leaves half a line ending on the line.
    expect(withoutMarks('`\r\nx `'), 'a leading CRLF comes off whole').toBe('x');
    expect(withoutMarks('` x\r\n`'), 'and a trailing one').toBe('x');
  });

  it('names a call the way its row draws it', () => {
    expect(headline('Read', { file_path: '/Users/you/Projects/forge/src/lib.rs' })).toBe(
      '/Users/you/Projects/forge/src/lib.rs',
    );
    expect(headline('Bash', { command: 'just check', description: 'run the gate' })).toBe(
      'run the gate',
    );
    expect(headline('Grep', { pattern: 'render_group_summary', path: 'crates' })).toBe(
      'render_group_summary',
    );
    expect(headline('WebFetch', { url: 'https://docs.rs/virtua' })).toBe('https://docs.rs/virtua');
    expect(headline('mcp__forge__agents__list', {})).toBe('mcp__forge__agents__list');
  });

  it('names an LSP call by its operation and the file it ran on', () => {
    // `LSP` alone is the family word the glyph already carries, so two calls
    // on two files drew one indistinguishable row.
    expect(headline('LSP', { operation: 'hover', filePath: 'client/src/chat/families.ts' })).toBe(
      'hover \u{b7} client/src/chat/families.ts',
    );
    expect(
      headline('LSP', {
        operation: 'goToDefinition',
        filePath: '/Users/you/Projects/forge/client/src/chat/units.ts',
        line: 42,
        character: 7,
      }),
      'a position-bearing operation names the line it asked about',
    ).toBe('goToDefinition \u{b7} /Users/you/Projects/forge/client/src/chat/units.ts:42');
    expect(
      headline('LSP', {
        operation: 'workspaceSymbol',
        filePath: 'src/a.ts',
        line: 1,
        query: 'renderGroup',
      }),
      'a symbol search names the query it searched for, not the file its cursor sat in',
    ).toBe('workspaceSymbol \u{b7} renderGroup');
    // A call with no operation keeps the file; one with neither keeps its name.
    expect(headline('LSP', { filePath: 'a.rs' })).toBe('a.rs');
    expect(headline('LSP', {})).toBe('LSP');
  });

  it('names a skill call by the skill it invoked, which is the argument it carries', () => {
    // Without this arm the row reads `skill` then `Skill` - the family and the
    // tool's own name twice, saying nothing - so two invocations in a row are
    // indistinguishable from a rendering loop. The skill's name (+ its args,
    // which the view this client replaced nested under its own `skill` row) is
    // the argument the call carries and the thing the row has to show.
    expect(headline('Skill', { skill: 'unslop' })).toBe('unslop');
    expect(headline('Skill', { skill: 'review-loop', args: 'Retrospective gate' })).toBe(
      'review-loop Retrospective gate',
    );
    expect(headline('Skill', {})).toBe('Skill');
    // `advisor` shares the family but carries `query`, not `skill`: in this
    // arm it would return the bare tool name, which is the regression the arm
    // exists to remove - so it keeps the generic chain's own answer.
    expect(headline('advisor', { query: 'how to handle X' })).toBe('how to handle X');
  });

  it('names a tool search call by what it searched for, across all three wire names', () => {
    expect(
      headline('ToolSearch', { query: 'select:mcp__forge__vault__get,mcp__forge__vault__search' }),
      'a select list leads with the count and the short names',
    ).toBe('loaded 2 tools \u{b7} vault get, search');
    expect(
      headline('tool_search_tool_regex', { query: 'busymail' }),
      'the regex name uses the keyword wording',
    ).toBe("tool search \u{b7} 'busymail'");
    expect(
      headline('tool_search_tool_bm25', { query: '+forge vault fill vault search' }),
      'the bm25 name keeps a required term as typed',
    ).toBe("tool search \u{b7} '+forge vault fill vault search'");
    expect(headline('ToolSearch', {}), 'an empty query falls back to the tool name').toBe(
      'ToolSearch',
    );
    // `advisor` shares the skill family and carries `query`, but is not a tool search: the arm
    // must not swallow its query fallthrough, even when the query looks like a select list.
    expect(headline('advisor', { query: 'select:mcp__forge__vault__get' })).toBe(
      'select:mcp__forge__vault__get',
    );
  });

  /**
   * **A Read's result is the file behind the CLI's gutter.** Rendered as
   * it arrives, a markdown heading's `#` sits after a number and the page
   * draws a paragraph; rendered as the file, it is a heading. The second
   * half is the control: a text file that happens to open `1<TAB>` is not
   * numbered, and must lose nothing.
   */
  it("takes the CLI's line-number gutter off a Read's text, and only when the body is numbered", () => {
    expect(withoutLineNumbers('1\t# Placement\n2\t\n3\t- one\n')).toBe('# Placement\n\n- one\n');
    // A SINGLE line is the file, not a numbered body: `1<TAB>hello` is a
    // genuine line and must keep its words.
    expect(withoutLineNumbers('1\thello')).toBe('1\thello');
    expect(withoutLineNumbers('1\thello\n')).toBe('1\thello\n');
    expect(withoutLineNumbers('1\tthis file is not numbered\nthe rest is prose\n')).toBe(
      '1\tthis file is not numbered\nthe rest is prose\n',
    );
  });
});
