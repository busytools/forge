import { readFileSync } from 'node:fs';

import { describe, expect, it } from 'vitest';

import { fenceLanguage, renderCode } from './code';
import { doorTakesFocus, renderInlineProse, renderProse, renderReport } from './prose';

const SHEET = readFileSync(new URL('../assets/web.css', import.meta.url), 'utf8');

/**
 * Whether any rule the sheet writes for `unit` carries `said`.
 *
 * Scoped on `.prose` alone: prose draws in the work a turn did and in what the
 * reader typed, which the view this client replaced folded as a document too.
 */
function declares(unit: string, said: string): boolean {
  const rules = SHEET.matchAll(new RegExp(`\\.prose [^{}]*\\b${unit}\\b[^{}]*\\{([^}]*)\\}`, 'g'));
  return [...rules].some((rule) => rule[1]?.includes(said) ?? false);
}

/** One style rule of a sheet, with the at-rules wrapping it. */
interface SheetRule {
  selector: string;
  body: string;
  guards: string[];
}

/**
 * Every style rule of `sheet`, each with the `@`-rule preludes around it.
 *
 * **The guard is the question**, and a regex over the raw text cannot answer
 * it: whether a rule sits inside a container query is a fact about nesting,
 * not about the rule's own text. The scan tracks the block stack, so a rule
 * carries the at-rules it is written inside and the test can refuse an
 * unguarded copy.
 */
function rulesOf(sheet: string): SheetRule[] {
  const rules: SheetRule[] = [];
  type Open = { kind: 'at'; text: string } | { kind: 'rule'; rule: SheetRule };
  const stack: Open[] = [];
  let text = '';
  for (const char of sheet) {
    const current = stack[stack.length - 1];
    if (current?.kind === 'rule') {
      if (char === '}') {
        current.rule.body = text;
        stack.pop();
        text = '';
      } else text += char;
      continue;
    }
    if (char === '{') {
      const selector = text.trim();
      text = '';
      if (selector.startsWith('@')) {
        stack.push({ kind: 'at', text: selector.replace(/\s+/g, ' ') });
      } else {
        const guards = stack.flatMap((entry) => (entry.kind === 'at' ? [entry.text] : []));
        const rule: SheetRule = { selector, body: '', guards };
        rules.push(rule);
        stack.push({ kind: 'rule', rule });
      }
    } else if (char === '}') {
      if (current?.kind === 'at') stack.pop();
      text = '';
    } else text += char;
  }
  return rules;
}

describe('the markdown a message carries, as the sheet draws it', () => {
  it('configures the two renderers as one, apart from soft breaks', () => {
    // The two differ by their options and nothing else. A rule attached to one
    // instance and not the other is the hand-kept mirror this shape exists to
    // avoid - a fence drawn as the page's panel in prose and as the module's own
    // `<pre><code>` in a prompt is what that costs - so the pair is compared by
    // what they render rather than by how they were built: every markdown shape
    // the page draws, through both, byte for byte.
    const document = [
      '# a heading',
      '',
      'a paragraph with `code` and a [link](https://example.test).',
      '',
      '![a picture](https://example.test/x.png)',
      '',
      '- one',
      '- two',
      '',
      '> a quote',
      '',
      '```sh',
      'just check',
      '```',
      '',
      '    an indented block',
      '',
      '| a | b |',
      '| - | - |',
      '| 1 | 2 |',
      '',
      '---',
      '',
      'first line',
      'second line',
    ].join('\n');

    const prose = renderProse(document);
    const prompt = renderProse(document, true);

    expect(prompt).toContain('<br>');
    // The tag alone is the difference: the newline it replaces is still there,
    // so what is left of the prompt's render is the prose render verbatim.
    expect(prompt.replace(/<br>/g, ''), 'the split is the only difference').toBe(prose);
  });

  it('keeps a prompt newline as a break, where the same text joins for prose', () => {
    // The split the view this client replaced kept: its user path preserved
    // newlines and its assistant path did not - so a prompt's newlines survive
    // and an assistant's wrapped line joins back into one. A prompt is usually
    // several lines, so this is the shape a person meets first.
    const typed = 'first line\nsecond line';

    expect(renderProse(typed), 'assistant prose joins its soft break').not.toContain('<br>');
    expect(renderProse(typed, true), 'and a prompt keeps it').toContain('<br>');
  });

  it('draws every heading level as one bold line at the prose size', () => {
    // A sheet edit that drops a level is silent: it keeps drawing, only as the
    // browser's default against a reset that zeroes margins, which is an h1 at
    // twice the prose size and an h4 at two thirds of it.
    //
    // 500 rather than 700 because the vendored face ships Regular and Medium
    // only, so 700 was synthesized rather than drawn - see `density.test.ts`,
    // which holds every prose mark to a weight the face can render.
    for (const level of ['h1', 'h2', 'h3', 'h4', 'h5', 'h6']) {
      expect(declares(level, 'font-size: var(--fs-prose)'), `${level}: one size`).toBe(true);
      expect(declares(level, 'font-weight: 500'), `${level}: bold`).toBe(true);
    }
  });

  it('rules a table header and no body row', () => {
    expect(declares('th', 'border-bottom'), 'the header is ruled').toBe(true);
    expect(declares('td', 'border-bottom'), 'a body row is not ruled').toBe(false);
  });

  it('draws the cell heading in the stacked layout', () => {
    expect(SHEET, 'the stacked cell draws the label its token carries').toContain(
      'content: attr(data-label)',
    );
  });

  /**
   * **The stacking is guarded by the COLUMN's width, and only there.** The
   * window is not the column: a folded or static projects rail narrows the
   * conversation at a wide window too, so a viewport breakpoint leaves the
   * filed overflow in the bands between. And a header-only table must keep
   * its heading row: the body-row guard is what a table still streaming on a
   * phone draws its headings from.
   */
  /**
   * **The guarded surfaces must actually be containers.** A `@container` rule
   * whose ancestor declares no `container-type` matches nothing, and the
   * guard test above would still be green - so the declaration is pinned on
   * the conversation wrapper and on the document body. The chat pane is
   * pinned the other way: layout containment there would capture the browser
   * takeover's fixed rect.
   */
  it('declares the container on the guarded surfaces and not on the chat pane', () => {
    const rules = rulesOf(SHEET.replace(/\/\*[\s\S]*?\*\//g, ''));
    const isContainer = (fragment: string): boolean =>
      rules.some(
        (rule) =>
          rule.selector.includes(fragment) && /container-type:\s*inline-size/.test(rule.body),
      );
    expect(isContainer('.conv-body'), 'the conversation wrapper is a container').toBe(true);
    expect(isContainer('.doc-body'), 'the document body is a container').toBe(true);

    const pane = rules.filter((rule) => rule.selector.trim() === 'main.chat');
    expect(pane.length, 'the chat pane has a rule of its own').toBeGreaterThan(0);
    expect(
      pane.every((rule) => !/container-type/.test(rule.body)),
      'the chat pane must not be a container: the browser takeover is fixed inside it',
    ).toBe(true);
  });

  it('stacks a table only inside a container-width guard, and keeps a header-only one', () => {
    const rules = rulesOf(SHEET.replace(/\/\*[\s\S]*?\*\//g, ''));
    // **Any table part set to a block**, not just the selector this change
    // wrote: a bare `table { display: block }` outside the guard would stack
    // a table at every width and pass a filter keyed on this branch's own
    // spelling.
    const stacking = rules.filter(
      (rule) =>
        /display:\s*block/.test(rule.body) &&
        /\b(table|thead|tbody|tr|th|td)\b/.test(rule.selector),
    );
    expect(stacking.length, 'the sheet stacks a table at all').toBeGreaterThan(0);
    for (const rule of stacking) {
      expect(
        rule.guards.join(' '),
        `a table rule stacked outside a column-width container: ${rule.selector}`,
      ).toMatch(/^@container .*max-width: 760px/);
    }

    const headings = rules.find((rule) => rule.selector.includes('table:has(tbody tr) thead'));
    expect(headings, 'a header row is hidden only while a body row follows').toBeDefined();
    expect(headings?.body, 'and hiding it is the header-only guard').toMatch(/display:\s*none/);
    expect(
      headings?.guards.join(' '),
      'the header-only guard is inside the same column query',
    ).toMatch(/^@container .*max-width: 760px/);
  });

  /**
   * **A table too wide for the column is stacked, as the terminal stacks it.**
   * A header keeps its own word, so a grid of multi-word headings cannot fit a
   * phone's conversation column - and the only thing left that scrolls the
   * conversation sideways. Each cell carries its column's heading for the
   * stacked rule to draw above it.
   */
  it('names each data cell with its column heading, so a wide table can stack', () => {
    const table = ['| Exit code | Elapsed time |', '| - | - |', '| 0 | 1m |', '| 1 | 2m |'].join(
      '\n',
    );
    const html = renderProse(table);

    expect(html, 'a cell names the heading above it').toContain(
      '<td data-label="Exit code">0</td>',
    );
    expect(html, 'and its own column, not the first').toContain(
      '<td data-label="Elapsed time">1m</td>',
    );
    expect(html, 'every data cell carries one').toContain('<td data-label="Exit code">1</td>');

    // **The prompt renderer is the surface a pasted table draws on**
    // (`Turn.svelte` renders the reader's own message through
    // `preserveLines`), so its labels are pinned separately - dropping the
    // rule from `PROMPT` would leave a user's table unstyled at narrow
    // widths with every reader-side test green.
    expect(
      renderProse(table, true),
      'a table pasted into a prompt carries its headings too',
    ).toContain('<td data-label="Exit code">0</td>');
  });

  it("gives each remaining unit a mark, on a token rather than the browser's", () => {
    // The quote and the break are the sheet's marks rather than ones carried
    // over from the view this client replaced, so this pins that each has one
    // at all - unmarked, a quote reads as a paragraph and a link takes the
    // browser's own blue.
    const marks: Array<[string, string, string]> = [
      ['blockquote', 'border-left', 'a quote is marked by the rule this sheet insets with'],
      ['table', 'border-collapse: collapse', 'cells share one grid'],
      ['hr', 'background: var(--line)', 'a break is a hairline'],
      ['code', 'border-radius: 5px', "the chip takes the sheet's chip radius"],
      ['a', 'color: var(--blue)', 'a link takes a palette token'],
    ];
    for (const [unit, said, why] of marks) {
      expect(declares(unit, said), `${unit}: ${why}`).toBe(true);
    }
  });
});

describe('markdown, as the maintained module renders it', () => {
  it('renders the shapes the prose of a conversation uses', () => {
    const html = renderProse('## a heading\n\n- one\n- two\n\n`code` and **bold**');

    expect(html).toContain('<h2>');
    expect(html).toContain('<li>one</li>');
    expect(html).toContain('<code>code</code>');
    expect(html).toContain('<strong>bold</strong>');
  });

  it('renders a row own line inline: emphasis and code, no block around them', () => {
    // A row is one line by the design's rule, so its line takes the marks it
    // can draw and none of the wrappers a block would arrive in.
    const html = renderInlineProse('the **fold** joins and `cargo check` runs');

    expect(html, 'bold draws bold').toContain('<strong>fold</strong>');
    expect(html, 'code draws code').toContain('<code>cargo check</code>');
    expect(html, 'and nothing wraps it in a paragraph').not.toContain('<p>');
  });

  it('renders a preview without anchors, so no summary holds a tab stop', () => {
    // A preview is a pointer: an anchor inside it is a focus stop nested in a
    // summary and takes the browser's default blue. Every preview surface
    // reads this renderer, so the rule is pinned here once.
    const preview = renderInlineProse(
      'the [PR](https://example.test/x) and <a@example.test> and <irc://example.test/x>',
    );
    expect(preview, 'no anchor at all').not.toContain('<a');
    expect(preview, 'the words stay').toContain('the PR');
    expect(preview, 'the address stays').toContain('a@example.test');
    // The body keeps its links: only the one-line preview turns them to words.
    expect(renderProse('the [PR](https://example.test/x)')).toContain(
      'href="https://example.test/x"',
    );
  });

  it('wraps a report table in its own scroll door, and only a report', () => {
    // The door is the row's keyboard route to the columns past the edge: a
    // six- or seven-column table is wider than the conversation's column.
    const table = '| Exit code | Elapsed time |\n| - | - |\n| 0 | 1m |';
    const report = renderReport(table);

    expect(report, 'the door opens the table').toContain(
      `<div class="tbl" role="region" aria-label="the report's table" data-door-name="the report's table"><table>`,
    );
    expect(report.indexOf('</table>'), 'and closes after it').toBeLessThan(
      report.indexOf('</div>'),
    );
    expect(report, 'the stacked labels still reach their cells').toContain(
      'data-label="Exit code"',
    );
    // **The focus stop is the client's to add** (#3206): the renderer cannot
    // measure, so a door that fits carries none and cannot be a dead stop.
    expect(report, 'the renderer adds no tabindex').not.toContain('tabindex');

    // **The shared renderers keep their own tables.** Only the report's
    // renderer carries the door.
    expect(renderProse(table), 'prose tables stay as they were').not.toContain('class="tbl"');
    expect(renderProse(table, true), 'and so do prompts').not.toContain('class="tbl"');
  });

  it('names each door from its heading, and keeps the base for the client (#3206)', () => {
    // The renderer names each door from its table's preceding heading and
    // keeps that base in `data-door-name`; the client numbers duplicates
    // page-wide, because two ending rows can each carry a "Findings" table.
    const other = renderReport(
      '## Findings\n\n| a |\n| - |\n| 1 |\n\n## Verdict\n\n| b |\n| - |\n| 2 |',
    );
    expect(other).toContain('aria-label="Findings table"');
    expect(other).toContain('aria-label="Verdict table"');
    expect(other).toContain('data-door-name="Findings table"');
    // **The name is the heading's words, not its source.** Emphasis, code and
    // link syntax never reach the region's name: a door named from
    // `inline.content` announced `See [the PR](https://...) table`.
    const marked = renderReport(
      '## See [the PR](https://example.test/x) and `code`\n\n| a |\n| - |\n| 1 |',
    );
    expect(marked, 'the words alone name the door').toContain(
      'aria-label="See the PR and code table"',
    );
    expect(marked, 'no link source in the name').not.toContain('[the PR]');
    // A heading text that would open a tag is escaped rather than drawn.
    expect(renderReport('## <b>x</b>\n\n| a |\n| - |\n| 1 |')).not.toContain('aria-label="<b>');
  });

  it('takes a tab stop only while the table overflows (#3206)', () => {
    expect(doorTakesFocus(0, 0), 'no layout, no stop').toBe(false);
    expect(doorTakesFocus(1531, 1531), 'a fitting table is not a dead stop').toBe(false);
    expect(doorTakesFocus(1229, 731), 'an overflowing table is reachable').toBe(true);
  });

  it('draws a report through the same guards as prose (#3206)', () => {
    // Removing `withPanels(REPORT)` left every test green while a report's
    // images would be fetched and its fences lose the panel.
    expect(renderReport('before <img src=x onerror="alert(1)"> after')).not.toContain('<img');
    expect(renderReport('before ![a picture](https://example.test/x.png) after')).not.toContain(
      '<img',
    );
    const fence = renderReport('```yaml\nkey: value\n```');
    expect(fence, 'a report fence keeps the panel').toContain('<div class="code panel">');
    expect(fence, 'and its language').toContain('<div class="lang">yaml</div>');
    expect(fence, 'with no fence marks').not.toContain('```');
  });

  it('never lets raw HTML through into the page', () => {
    // A session's prose can quote anything it read - a page, a log, a file
    // from someone else's repository - and the page would run what it quotes.
    const html = renderProse('before <img src=x onerror="alert(1)"> after');

    expect(html).not.toContain('<img');
    expect(html).toContain('&lt;img');
  });

  it('draws an image as a row naming it, and makes no request', () => {
    // The module's own `image` rule draws an `<img>`, so `![](url)` in a
    // message was fetched from whatever host the text named. The row names
    // the picture and prints its source instead.
    const html = renderProse('before ![a picture](https://example.test/x.png) after');

    expect(html, 'nothing is fetched').not.toContain('<img');
    expect(html, 'the picture is named').toContain('a picture');
    expect(html, 'and its source is readable').toContain('https://example.test/x.png');
  });

  it('names an image that carries no alt by its source, once', () => {
    const html = renderProse('![](https://example.test/x.png)');

    expect(html, 'nothing is fetched').not.toContain('<img');
    expect(html.match(/https:\/\/example\.test\/x\.png/g), 'the source is the name').toHaveLength(
      1,
    );
  });

  it("draws the image row as the page's own attachment row", () => {
    // The row reuses the piece the chat draws for what a turn attached, so the
    // class and the glyph are what make it that row rather than a bare span the
    // sheet does not stylise.
    const html = renderProse('![a picture](https://example.test/x.png)');

    expect(html, 'the row takes the attachment class').toContain('class="attrow"');
    expect(html, 'and the glyph that marks it an image').toContain('href="#i-read"');
  });

  it('escapes the source it prints in the row', () => {
    // `&` is what a markdown destination gives the row raw, and the row prints
    // its source as text - so it comes out escaped rather than as the start of
    // an entity the page would resolve.
    const html = renderProse('![a picture](https://example.test/a.png?x=1&y=2)');

    expect(html, 'the source draws escaped').toContain('?x=1&amp;y=2');
  });

  it('escapes what an image names rather than drawing it as markup', () => {
    // The alt and the source are the message's own text, so neither may open
    // a tag of its own inside the row.
    const html = renderProse('![<img src=x onerror="alert(1)">](https://example.test/a.png)');

    expect(html, 'the alt cannot open a tag').not.toContain('<img');
    expect(html, 'it draws escaped').toContain('&lt;img');
  });

  it('refuses a link that is not a link', () => {
    // The rendered text keeps the source, which is what leaves it readable;
    // what must not happen is that it becomes an anchor for the page to
    // follow.
    expect(renderProse('[click](javascript:alert(1))')).not.toContain('href');
    expect(renderProse('[a page](https://example.com)')).toContain('href="https://example.com"');
  });
});

describe('a code block in a message', () => {
  it('draws an indented block as the same panel, with no language to name it', () => {
    // Four spaces is a code block with no fence and so no info string, and the
    // panel is what a block of code draws as here.
    const html = renderProse('    seen as code\n');

    expect(html).toContain('<div class="code panel">');
    expect(html).not.toContain('class="lang"');
  });

  it("draws as the page's own code panel, labelled by its info string", () => {
    const html = renderProse('```yaml\nkey: value\n```');

    expect(html).toContain('<div class="code panel">');
    expect(html).toContain('<div class="lang">yaml</div>');
    // The delimiters never reach the panel. What this catches is a rule that
    // slices the source range - the way the splitter in the view this client
    // replaced found a fence - rather than taking the block's body off the
    // token.
    expect(html).not.toContain('```');
  });

  it('draws no label row for a fence that carries no info string', () => {
    // The view this client replaced labelled a panel whenever the fence
    // carried one and drew no row when it did not, so a bare fence must not
    // invent a word for it.
    const html = renderProse('```\nplain text\n```');

    expect(html).toContain('<div class="code panel">');
    expect(html).not.toContain('class="lang"');
  });

  it('draws a fence that has not closed yet as the panel it will be', () => {
    // A message arrives a piece at a time, and a block that drew as prose until
    // its closing fence arrived would flicker on every chunk.
    expect(renderProse('```rust\nfn main() {')).toContain('<div class="lang">rust</div>');
  });

  it('draws a fence naming no language as plain text, not as a throw', () => {
    // `constructor` and `__proto__` are the two keys a lowercased lookup still
    // resolves on an object literal, and an info string is the model's own text
    // - so the one thing this must not do is throw inside the render.
    for (const info of ['constructor', '__proto__']) {
      const html = renderProse(`\`\`\`${info}\nlet a = 1 < 2;\n\`\`\``);

      expect(html, `${info}: the panel draws`).toContain('<div class="code panel">');
      expect(html, `${info}: the fence still labels it`).toContain(
        `<div class="lang">${info}</div>`,
      );
      expect(html, `${info}: the body is escaped text`).toContain('&lt;');
    }
  });

  it('colours the fence through the same lookup a read body uses', () => {
    expect(renderProse('```rust\npub fn main() {}\n```')).toContain('hljs-');
    expect(renderProse('```toml\n[accounts]\n```')).toContain('hljs-');
  });

  it('escapes a fence whose body is markup rather than letting it through', () => {
    // The panel is spliced in as HTML, so a quoted file, log or page must
    // still arrive as text.
    expect(renderProse('```\n<script>x</script>\n```')).not.toContain('<script');
  });

  it('escapes the label rather than drawing the info string as markup', () => {
    // The info string is the model's own text and reaches the page inside an
    // element the panel builds.
    expect(renderProse('```<b>x\ncode\n```')).toContain('<div class="lang">&lt;b&gt;x</div>');
  });
});

describe('the language a fence names', () => {
  it("comes from the same table the paths use, on the info string's first word", () => {
    expect(fenceLanguage('rust')).toBe('rust');
    expect(fenceLanguage('toml')).toBe('ini');
    expect(fenceLanguage('  yaml  ')).toBe('yaml');
    // A markdown fence is the same language a `.md` path names.
    expect(fenceLanguage('md')).toBe('markdown');
    expect(fenceLanguage('markdown')).toBe('markdown');
    // A fence's info string carries attributes after the language.
    expect(fenceLanguage('rust title="x"')).toBe('rust');
    expect(fenceLanguage('klingon')).toBeNull();
    expect(fenceLanguage('')).toBeNull();
  });
});

describe('a source file, as the maintained highlighter draws it', () => {
  it('marks the tokens up in the classes the highlighter emits', () => {
    const html = renderCode('rust', 'pub fn main() { let x = "one"; }');

    expect(html).toContain('hljs-');
    expect(html).toContain('pub');
  });

  it('colours a read body as markdown, not only code-shaped ones', () => {
    // A Read arrives line-numbered (`N\t` prefixes), which keeps markdown's
    // line-anchored tokens plain; the inline ones still colour, and only the
    // markdown grammar emits them for this text.
    const html = renderCode('markdown', '1\t# Title\n2\t\n3\t**bold** and `code`');

    expect(html).toContain('hljs-strong');
    expect(html).toContain('hljs-code');
  });

  it('escapes a file it has no language for rather than dropping it', () => {
    // The page never invents text a reader cannot use, and it never lets a
    // file it cannot parse through as markup either.
    const html = renderCode('rust', 'let a = 1 < 2;');

    expect(renderCode(null, 'const a = <div>;')).toContain('&lt;div&gt;');
    expect(html).toContain('&lt;');
  });
});
