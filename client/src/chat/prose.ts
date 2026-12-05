/**
 * The assistant's prose, as the page draws it.
 *
 * **`markdown-it` rather than a renderer of our own.** The project's rule is
 * to reach for an upstream module and keep it maintained there, and markdown
 * is the last thing worth hand-rolling. It is the pick over the alternatives
 * for one reason that matters here: raw HTML is OFF by default, so a session's
 * prose can quote a page, a log or a file from someone else's repository and
 * the page will not run what it quotes. The Rust renderer this replaces did
 * the same thing by hand, escaping every `<` before parsing. An image is the
 * module's own tag rather than quoted HTML, so `withPanels` draws it as a row
 * naming it: the page does not fetch a host a message names either.
 *
 * `linkify` is off too: a URL in prose is already readable as text, and
 * turning every bare domain into a link is a change to the text rather than a
 * rendering of it.
 */

import MarkdownIt from 'markdown-it';
import type { MarkdownIt as Module, RendererRule, Token } from 'markdown-it';

import { codePanel, fenceLanguage } from './code';

const READER = new MarkdownIt({
  html: false,
  linkify: false,
  typographer: false,
});

/**
 * The same renderer with soft breaks kept, for what the reader typed.
 *
 * The split the view this client replaced kept: its user path preserved
 * newlines and its assistant path did not - so a prompt's newlines survive as
 * breaks where a wrapped assistant line joins back into one. A prompt is
 * usually several lines, so this is the shape a person meets first. It is a
 * second instance rather than a flag on the shared one, because turning it on
 * there would change assistant prose, which that view did not do.
 */
const PROMPT = new MarkdownIt({
  html: false,
  linkify: false,
  typographer: false,
  breaks: true,
});

/**
 * A fenced block, as the page's own code panel: the fence's info string on the
 * header, the text under it coloured through the same lookup the tool-call
 * bodies use.
 *
 * The module's own `<pre><code>` is not that panel - the sheet's inline-code
 * rule boxes it and the fence's language only reaches the page as a class
 * nothing reads.
 */
function withPanels(module: Module): Module {
  // The module's own escaper, so a rule here escapes what the module escapes.
  const { escapeHtml } = module.utils;
  const fence: RendererRule = (tokens, index) => {
    const token = tokens[index];
    if (token === undefined) return '';
    const info = token.info.trim();
    return codePanel(info === '' ? null : info, fenceLanguage(info), token.content);
  };
  /**
   * An indented block, which is a code block with no fence and so no info
   * string to label it. Without this it keeps the module's own `<pre><code>`
   * and is drawn as the thing this rule exists to delete.
   */
  const indented: RendererRule = (tokens, index) => {
    const token = tokens[index];
    return token === undefined ? '' : codePanel(null, null, token.content);
  };
  /**
   * An image, named rather than fetched.
   *
   * The module's own rule draws an `<img>`, and the page would then request
   * whatever host the message named. A message is text someone else wrote, so
   * the page makes no request for it: the row names the picture and prints its
   * source as text, which leaves the reader something to read and to copy.
   */
  const image: RendererRule = (tokens, index, options, env, renderer) => {
    const token = tokens[index];
    if (token === undefined) return '';
    const alt = escapeHtml(renderer.renderInlineAsText(token.children ?? [], options, env));
    const src = escapeHtml(String(token.attrGet('src') ?? ''));
    const name = alt === '' ? src : alt;
    const source = alt === '' ? '' : `<span class="n">${src}</span>`;
    return `<span class="attrow"><svg class="ic gl"><use href="#i-read"></use></svg><span>${name}</span>${source}</span>`;
  };
  module.renderer.rules.fence = fence;
  module.renderer.rules.code_block = indented;
  module.renderer.rules.image = image;
  return module;
}

/**
 * Name every data cell with its column's heading, on the token itself.
 *
 * **A table that cannot fit is stacked, and a stacked cell needs its label.**
 * The header row is hidden in the stacked layout, so each cell carries the
 * heading it would have sat under; the sheet draws that in `::before`. Worked
 * on the token stream rather than in the renderer because a cell's column is
 * its place in the row, which the rendered HTML no longer knows.
 */
function withStackedTables(module: Module): Module {
  module.core.ruler.push('table_cell_labels', (state) => {
    const tokens = state.tokens;
    /** The heading of each column, by index, as the header row states it. */
    let headings: string[] = [];
    let inHead = false;
    let column = 0;
    for (let at = 0; at < tokens.length; at += 1) {
      const token = tokens[at];
      if (token === undefined) continue;
      if (token.type === 'table_open') {
        headings = [];
        inHead = false;
        column = 0;
      } else if (token.type === 'thead_open') {
        inHead = true;
      } else if (token.type === 'thead_close') {
        inHead = false;
      } else if (token.type === 'tr_open') {
        column = 0;
      } else if (token.type === 'th_open') {
        if (inHead) {
          const inline = tokens[at + 1];
          headings[column] =
            inline === undefined
              ? ''
              : module.renderer.renderInlineAsText(
                  inline.children ?? [],
                  module.options,
                  state.env,
                );
        }
        column += 1;
      } else if (token.type === 'td_open') {
        const heading = headings[column];
        if (heading !== undefined && heading !== '') token.attrSet('data-label', heading);
        column += 1;
      }
    }
  });
  return module;
}

const REPORT = new MarkdownIt({
  html: false,
  linkify: false,
  typographer: false,
});

/**
 * The nearest heading before the table at `index`, as its rendered text, or
 * null when it has none.
 *
 * **The name is the heading's words, not its source.** A heading drawn as
 * `## See [the PR](https://...)` carries link and emphasis syntax in
 * `inline.content`, and a door named from that source announces the brackets
 * and the URL. The inline children rendered as text - the primitive the
 * stacked-table labels already use - leave the words.
 */
function precedingHeading(
  module: Module,
  tokens: readonly Token[],
  index: number,
): string | null {
  for (let at = index - 1; at >= 0; at -= 1) {
    const token = tokens[at];
    if (token?.type !== 'heading_open') continue;
    const inline = tokens[at + 1];
    if (inline?.type !== 'inline') return null;
    const said = module.renderer
      .renderInlineAsText(inline.children ?? [], module.options, {})
      .trim();
    return said === '' ? null : said;
  }
  return null;
}

/**
 * A report's table gets a door of its own.
 *
 * **A six- or seven-column table is wider than the column** (#3206): it sets
 * about a thousand pixels in the conversation's seven hundred, and the stacked
 * guard only fires below 760. Wrapping the table in its own scroller keeps the
 * prose around it still, and the wrapper is the row's keyboard door - a focus
 * stop with a region name, so a keyboard-only reader can reach the columns
 * past the edge. The door exists only on this renderer; every other prose
 * surface keeps its own width decision.
 *
 * **Every door needs a name of its own, unique on the page.** The renderer
 * names each from its table's preceding heading and keeps that base in
 * `data-door-name`; two ending rows can both say "Findings table", and axe's
 * landmark-unique reports it, so `nameDoorRegions` numbers the duplicates
 * page-wide once the client mounts.
 *
 * **The focus stop is the client's to add.** A door is tabbed to only while its
 * table actually overflows; the renderer cannot measure, so it leaves
 * `tabindex` off and `Prose`'s effect adds it after mount where it is needed.
 */
function withTableDoor(module: Module): Module {
  const door: RendererRule = (tokens, index, options, _env, self) => {
    const token = tokens[index];
    if (token === undefined) return '';
    if (token.nesting === 1) {
      const heading = precedingHeading(module, tokens, index);
      const base = heading === null ? "the report's table" : `${heading} table`;
      const label = module.utils.escapeHtml(base);
      return `<div class="tbl" role="region" aria-label="${label}" data-door-name="${label}">${self.renderToken(tokens, index, options)}`;
    }
    return `${self.renderToken(tokens, index, options)}</div>`;
  };
  module.renderer.rules.table_open = door;
  module.renderer.rules.table_close = door;
  return module;
}

/** Whether a table's door should take a tab stop: only while it overflows. */
export function doorTakesFocus(scrollWidth: number, clientWidth: number): boolean {
  return scrollWidth > clientWidth;
}

/**
 * Give every report door on the page a name no other door shares.
 *
 * **Two rows, one label.** Each render names its doors from their headings,
 * and two endings each carrying a "Findings" table both say "Findings table"
 * (#3206). The pass runs from the client after mount - `data-door-name` keeps
 * the base untouched, so repeated runs converge - and numbers duplicates in
 * page order.
 */
export function nameDoorRegions(root: ParentNode): void {
  const seen = new Map<string, number>();
  for (const door of root.querySelectorAll<HTMLElement>('.tbl[role="region"][data-door-name]')) {
    const base = door.dataset['doorName'] ?? '';
    if (base === '') continue;
    const nth = (seen.get(base) ?? 0) + 1;
    seen.set(base, nth);
    door.setAttribute('aria-label', nth === 1 ? base : `${base} ${nth}`);
  }
}

withPanels(READER);
withPanels(PROMPT);
withPanels(REPORT);
withStackedTables(READER);
withStackedTables(PROMPT);
withStackedTables(REPORT);
withTableDoor(REPORT);

/**
 * `text` as a report body: markdown, each table behind its own scroll door.
 *
 * The report renderer is a third instance rather than a flag on the shared
 * one: the door is the report's alone (#3206), and a table in a peer message
 * or a document must keep the surface it already has.
 */
export function renderReport(text: string): string {
  return REPORT.render(text);
}

/**
 * `text` as HTML, with everything that is not markdown left as text.
 *
 * `preserveLines` is for the reader's own block, where a newline someone typed
 * is a break they meant.
 */
export function renderProse(text: string, preserveLines = false): string {
  return (preserveLines ? PROMPT : READER).render(text);
}

/**
 * `text` as inline markdown: emphasis and code, no block of its own.
 *
 * For a row's own line, which is one line by the design's rule and cannot hold
 * a paragraph, a heading or a list. Same renderer and same escaping as the
 * body, so a row and its open body read the marks alike.
 *
 * **A link is its words.** A preview is a pointer, not a place to follow it:
 * an anchor rendered here is a tab stop nested inside a summary, reachable
 * only by tabbing through a control that opens something else, and it takes
 * the browser's default blue. Every preview surface reads this function, so
 * the rule lives here once rather than per row (#3206).
 */
export function renderInlineProse(text: string): string {
  return READER.renderInline(text).replace(/<a\b[^>]*>([\s\S]*?)<\/a>/g, '$1');
}

/** One comment target of `text`, rendered on its own. */
interface ProseTarget {
  /** 1-based first source line the target came from. */
  line: number;
  /** 1-based last source line, inclusive. */
  end: number;
  /** The target's own HTML, through the same renderer as the body. */
  html: string;
}

/** The containers whose direct children are targets of their own: a list's
 *  items, a quote's paragraphs. A table stays one target. */
const SPLIT_CONTAINERS = new Set(['bullet_list_open', 'ordered_list_open', 'blockquote_open']);

/**
 * `text` as its comment targets, each rendered on its own.
 *
 * **The document viewer's target is finer than a top-level block.** A list of
 * ten states is ten things a reader may comment on, and a quote can carry
 * several paragraphs; a container's direct children become the targets, so
 * one anchor is one thing. The tokens carry the source span - markdown-it
 * records the lines every block token came from - and every slice opens and
 * closes together, which is what makes rendering the pieces draw what the
 * whole would.
 */
export function renderProseTargets(text: string): ProseTarget[] {
  const env = {};
  const tokens = READER.parse(text, env);
  const targets: ProseTarget[] = [];
  for (let at = 0; at < tokens.length; at += 1) {
    const token = tokens[at];
    if (token === undefined || token.level !== 0 || token.nesting < 0) continue;
    const map = token.map;
    if (map === null || map === undefined) continue;
    // A top-level block opens and closes (nesting 1); a fence, a rule or a
    // table stands alone (nesting 0).
    const close = token.nesting === 1 ? matchingClose(tokens, at) : at;
    if (close < 0) continue;
    if (!SPLIT_CONTAINERS.has(token.type)) {
      targets.push({
        line: map[0] + 1,
        end: map[1],
        html: READER.renderer.render(tokens.slice(at, close + 1), READER.options, env),
      });
      at = close;
      continue;
    }
    let ordinal = 0;
    for (let child = at + 1; child < close; child += 1) {
      const inner = tokens[child];
      if (inner === undefined || inner.level !== 1 || inner.nesting < 0) continue;
      const innerMap = inner.map;
      if (innerMap === null || innerMap === undefined) continue;
      // A leaf inside the container (a fence, a code block, a rule) opens
      // nothing, so it closes at itself; only a nesting child has a closer.
      const innerClose = inner.nesting === 0 ? child : matchingClose(tokens, child);
      if (innerClose < 0 || innerClose > close) continue;
      ordinal += 1;
      const body = READER.renderer.render(tokens.slice(child, innerClose + 1), READER.options, env);
      targets.push({
        line: innerMap[0] + 1,
        end: innerMap[1],
        html: wrapped(token, ordinal, body),
      });
      child = innerClose;
    }
    at = close;
  }
  return targets;
}

/** The index of the token that closes the block opened at `at`, by nesting. */
function matchingClose(tokens: { level: number; nesting: number }[], at: number): number {
  const open = tokens[at];
  if (open === undefined) return -1;
  let depth = 0;
  for (let index = at; index < tokens.length; index += 1) {
    const token = tokens[index];
    if (token === undefined || token.level !== open.level) continue;
    if (token.nesting === 1) depth += 1;
    else if (token.nesting === -1) {
      depth -= 1;
      if (depth === 0) return index;
    }
  }
  return -1;
}

/** A container child's own wrapper, so a one-item list still draws its marker
 *  and an ordered list keeps each item's number. */
function wrapped(
  container: { type: string; attrs: [string, string | number][] | null },
  ordinal: number,
  body: string,
): string {
  if (container.type === 'bullet_list_open') return `<ul>${body}</ul>`;
  if (container.type === 'blockquote_open') return `<blockquote>${body}</blockquote>`;
  const start = container.attrs?.find(([name]) => name === 'start')?.[1];
  const first = start === undefined ? 1 : Number(start);
  const at = first + ordinal - 1;
  return at === 1 ? `<ol>${body}</ol>` : `<ol start="${at}">${body}</ol>`;
}
