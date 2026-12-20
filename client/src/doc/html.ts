/**
 * The HTML/SVG document sanitizer and the pure anchor machinery around it.
 *
 * **The pipeline is fixed and ordered**: parse the raw source, pull the
 * author CSS out and handle the HTML head chrome before anything sanitizes,
 * run DOMPurify over the body (or SVG root) with the allowlists below, then
 * run the URL and attribute guard over the result. The sanitized nodes land
 * in a fresh document, built only through createElement, importNode and
 * appendChild.
 *
 * **Anchors are captured from the rendered DOM and placed against the next
 * revision's rendered DOM**, not on the server: a kept `data-anchor` key
 * re-attaches even after wording changes, and a dropped key falls back to the
 * stored quote, scored by its surrounding text and occurrence.
 */

import DOMPurify from 'dompurify';

import type { ReviewThreadRecord } from '../session/wire';
import type {
  HtmlAnchor,
  HtmlDocKind,
  HtmlPlacement,
  HtmlTarget,
  SanitizeResult,
} from './html-types';

const ALLOWED_TAGS = [
  'article',
  'section',
  'header',
  'footer',
  'main',
  'aside',
  'nav',
  'h1',
  'h2',
  'h3',
  'h4',
  'h5',
  'h6',
  'p',
  'ul',
  'ol',
  'li',
  'dl',
  'dt',
  'dd',
  'blockquote',
  'pre',
  'code',
  'figure',
  'figcaption',
  'table',
  'thead',
  'tbody',
  'tr',
  'th',
  'td',
  'caption',
  'details',
  'summary',
  'hr',
  'br',
  'span',
  'div',
  'a',
  'img',
  'strong',
  'em',
  'b',
  'i',
  'u',
  'small',
  'sub',
  'sup',
  'mark',
  'time',
  'svg',
  'g',
  'path',
  'rect',
  'circle',
  'ellipse',
  'line',
  'polyline',
  'polygon',
  'text',
  'tspan',
  'defs',
  'linearGradient',
  'radialGradient',
  'stop',
  'symbol',
  'clipPath',
  'mask',
  'title',
  'desc',
];

const ALLOWED_ATTR = [
  'class',
  'id',
  'href',
  'src',
  'alt',
  'title',
  'target',
  'rel',
  'colspan',
  'rowspan',
  'points',
  'transform',
  'start',
  'open',
  'viewBox',
  'd',
  'fill',
  'fill-rule',
  'stroke',
  'stroke-width',
  'stroke-linecap',
  'stroke-linejoin',
  'stroke-dasharray',
  'opacity',
  'clip-rule',
  'text-anchor',
  'font-size',
  'dominant-baseline',
  'x',
  'y',
  'x1',
  'y1',
  'x2',
  'y2',
  'cx',
  'cy',
  'r',
  'rx',
  'ry',
  'width',
  'height',
  'aria-label',
  'role',
  'data-anchor',
];

const FORBID_TAGS = [
  'script',
  'iframe',
  'object',
  'embed',
  'form',
  'input',
  'button',
  'select',
  'textarea',
  'link',
  'base',
  'meta',
  'template',
  'foreignObject',
  'use',
  'image',
];

/**
 * The URI allowlist the guard depends on: `http(s)`, the one base64 image
 * `data:` arm, and relative-looking starts including `//`. Everything else
 * (`javascript:`, `vbscript:`, `data:text/html`, `ftp:`, `mailto:`, `tel:`)
 * fails the regexp and DOMPurify removes it before the guard sees it.
 */
const ALLOWED_URI_REGEXP =
  /^(?:(?:https?):|data:image\/(?:png|jpeg|gif|webp|svg\+xml);base64,|[^a-z]|[a-z+.-]+(?:[^a-z+.:-]|$))/i;

const PURIFY_CONFIG = {
  ALLOWED_TAGS,
  ALLOWED_ATTR,
  ALLOW_DATA_ATTR: false,
  FORBID_TAGS,
  ALLOWED_URI_REGEXP,
  RETURN_DOM: true as const,
  RETURN_DOM_FRAGMENT: false as const,
};

const REFUSED_NO_SVG_ROOT = 'This .svg document has no <svg> root, so it cannot be drawn.';
const REFUSED_SVG_PARSE = 'This .svg document could not be parsed, so it cannot be drawn.';

const PREFIX_CHARS = 32;

const HEADING_TAGS = new Set(['h1', 'h2', 'h3', 'h4', 'h5', 'h6']);
const LEAF_TAGS = new Set([
  'h1',
  'h2',
  'h3',
  'h4',
  'h5',
  'h6',
  'p',
  'li',
  'blockquote',
  'pre',
  'figcaption',
  'dt',
  'dd',
  'td',
  'th',
  'caption',
]);
const SVG_NS = 'http://www.w3.org/2000/svg';

function refusedResult(refused: string): SanitizeResult {
  return { doc: null, css: '', stripped: false, reasons: [], refused };
}

function addReason(reasons: string[], reason: string): void {
  if (!reasons.includes(reason)) reasons.push(reason);
}

function normalizedText(el: Element): string {
  return (el.textContent ?? '').replace(/\s+/g, ' ').trim();
}

interface CssOutcome {
  css: string;
  reasons: string[];
}

/**
 * Drops CSS that fetches or loads active content, case-insensitively:
 * `@import` rules and any `url(...)` whose inner target is not `data:`.
 */
function styleSafe(css: string): CssOutcome {
  const reasons: string[] = [];
  let out = css.replace(/@import\b[^;{}]*(?:;|$)/gi, () => {
    addReason(reasons, 'active content removed');
    return '';
  });
  out = out.replace(/url\s*\(\s*([^)]*?)\s*\)/gi, (match: string, inner: string): string => {
    const target = inner
      .trim()
      .replace(/^(['"])(.*)\1$/, '$2')
      .trim();
    if (/^data:/i.test(target)) return match;
    addReason(reasons, 'remote fetch blocked');
    return 'none';
  });
  return { css: out, reasons };
}

interface PreparedSource {
  css: string;
  reasons: string[];
}

/**
 * Pulls every `<style>` out of the parsed document and handles the HTML head
 * chrome. Charset, viewport and title are silent; active chrome is removed
 * with a reason. SVG is left to DOMPurify (its `<title>` is kept).
 */
function prepareSource(parsed: Document, kind: HtmlDocKind): PreparedSource {
  const styleTexts: string[] = [];
  for (const style of Array.from(parsed.getElementsByTagName('style'))) {
    styleTexts.push(style.textContent ?? '');
    style.remove();
  }
  const reasons: string[] = [];
  if (kind === 'html') {
    const head = parsed.head;
    if (head !== null) {
      for (const el of Array.from(head.children)) {
        const tag = el.localName.toLowerCase();
        if (tag === 'title') {
          el.remove();
          continue;
        }
        if (tag === 'meta') {
          const charset = el.hasAttribute('charset');
          const name = (el.getAttribute('name') ?? '').trim().toLowerCase();
          const equiv = (el.getAttribute('http-equiv') ?? '').trim().toLowerCase();
          if (charset || name === 'viewport') {
            el.remove();
            continue;
          }
          if (equiv === 'refresh') {
            el.remove();
            addReason(reasons, 'active content removed');
            continue;
          }
          continue;
        }
        if (tag === 'link' || tag === 'base') {
          el.remove();
          addReason(reasons, 'active content removed');
          continue;
        }
        if (tag === 'script') {
          el.remove();
          addReason(reasons, 'scripts removed');
          continue;
        }
        if (tag === 'template' || tag === 'noscript') {
          el.remove();
          addReason(reasons, 'active content removed');
        }
      }
    }
  }
  return { css: styleTexts.join('\n'), reasons };
}

type UrlVerdict = 'active' | 'remote' | null;

function urlTargetsIn(value: string): string[] {
  const targets: string[] = [];
  const re = /url\s*\(\s*([^)]*)\)/gi;
  for (const match of value.matchAll(re)) {
    const raw = match[1] ?? '';
    targets.push(
      raw
        .trim()
        .replace(/^(['"])(.*)\1$/, '$2')
        .trim(),
    );
  }
  return targets;
}

function urlAttributeVerdict(value: string): UrlVerdict {
  if (!/url\s*\(/i.test(value)) return null;
  const targets = urlTargetsIn(value);
  const openings = value.match(/url\s*\(/gi)?.length ?? 0;
  let active = false;
  let remote = openings > targets.length;
  for (const target of targets) {
    if (/^(?:javascript|vbscript):/i.test(target)) active = true;
    else if (!/^data:/i.test(target)) remote = true;
  }
  if (active) return 'active';
  if (remote) return 'remote';
  return null;
}

/**
 * Classifies every surviving URL after DOMPurify let it through: images keep
 * only base64 `data:` sources, links keep only absolute `http(s)` (with
 * `target` and `rel` set), and any attribute carrying a non-data `url(` is
 * dropped. Only a real removal counts as a change; an inert link is not one.
 */
function guardUrls(body: HTMLElement, note: (reason: string) => void): void {
  for (const img of Array.from(body.querySelectorAll('img[src]'))) {
    const src = (img.getAttribute('src') ?? '').trim();
    if (/^data:image\/[a-z0-9.+-]+;base64,/i.test(src)) continue;
    img.removeAttribute('src');
    if (/^https?:/i.test(src) || src.startsWith('//')) note('remote fetch blocked');
    else note('relative asset blocked');
  }
  for (const a of Array.from(body.querySelectorAll('a[href]'))) {
    const href = (a.getAttribute('href') ?? '').trim();
    if (/^https?:\/\//i.test(href)) {
      a.setAttribute('target', '_blank');
      a.setAttribute('rel', 'noopener noreferrer');
      continue;
    }
    a.removeAttribute('href');
    if (href.startsWith('//')) note('remote fetch blocked');
  }
  for (const el of Array.from(body.querySelectorAll('*'))) {
    for (const attr of Array.from(el.attributes)) {
      const verdict = urlAttributeVerdict(attr.value);
      if (verdict === null) continue;
      el.removeAttribute(attr.name);
      note(verdict === 'active' ? 'active content removed' : 'remote fetch blocked');
    }
  }
}

/**
 * Parses, sanitizes and wraps one document. A refusal returns `doc: null`
 * before any node is drawn; malformed HTML still parses best-effort.
 */
export function sanitizeDocument(source: string, kind: HtmlDocKind): SanitizeResult {
  const parser = new DOMParser();
  let parsed: Document;
  let node: Node;
  if (kind === 'svg') {
    parsed = parser.parseFromString(source, 'image/svg+xml');
    if (parsed.getElementsByTagName('parsererror').length > 0) {
      return refusedResult(REFUSED_SVG_PARSE);
    }
    let root = parsed.documentElement;
    if (root.localName !== 'svg') return refusedResult(REFUSED_NO_SVG_ROOT);
    if (root.namespaceURI === null) {
      // An XML parse without a default namespace leaves every element in no
      // namespace, which DOMPurify rejects as outside HTML/SVG. Give the
      // parsed tree the SVG namespace and parse it again as XML (never the
      // HTML parser, so malformed XML is still refused above).
      root.setAttribute('xmlns', SVG_NS);
      const namespaced = new XMLSerializer().serializeToString(parsed);
      parsed = parser.parseFromString(namespaced, 'image/svg+xml');
      if (parsed.getElementsByTagName('parsererror').length > 0) {
        return refusedResult(REFUSED_SVG_PARSE);
      }
      root = parsed.documentElement;
      if (root.localName !== 'svg') return refusedResult(REFUSED_NO_SVG_ROOT);
    }
    node = root;
  } else {
    parsed = parser.parseFromString(source, 'text/html');
    node = parsed.body;
  }

  const reasons: string[] = [];
  let stripped = false;
  const note = (reason: string): void => {
    stripped = true;
    addReason(reasons, reason);
  };

  const prepared = prepareSource(parsed, kind);
  for (const reason of prepared.reasons) note(reason);
  const safeCss = styleSafe(prepared.css);
  for (const reason of safeCss.reasons) note(reason);

  const sanitized = DOMPurify.sanitize(node, PURIFY_CONFIG);
  for (const entry of [...DOMPurify.removed]) {
    if ('element' in entry) {
      const name = entry.element.nodeName.toLowerCase();
      // DOMPurify's node walk treats the body wrapper it receives (or its
      // own scratch body for an SVG root) as a disallowed element and records
      // it; the wrapper is structural, never content.
      if (name === 'body') continue;
      if (name === 'script') {
        note('scripts removed');
        continue;
      }
      note('active content removed');
    } else {
      const name = (entry.attribute?.name ?? '').toLowerCase();
      // Namespace declarations are not active content and HTML embedding
      // needs none of them; stripping `xmlns` from a standalone SVG is not a
      // reader-facing change.
      if (name === 'xmlns' || name.startsWith('xmlns:')) continue;
      if (name.startsWith('on')) {
        note('scripts removed');
        continue;
      }
      note('active content removed');
    }
  }

  const out = document.implementation.createHTMLDocument('');
  if (sanitized !== null) {
    for (const child of Array.from(sanitized.childNodes)) {
      out.body.appendChild(out.importNode(child, true));
    }
  }
  guardUrls(out.body, note);
  return { doc: out, css: safeCss.css, stripped, reasons, refused: null };
}

const APP_STYLE = `:host {
  all: initial;
  display: block;
  --doc-text: var(--text);
  --doc-muted: var(--muted);
  --doc-line: var(--line);
  --doc-accent: var(--accent);
  --doc-bg: var(--s1);
  color: var(--doc-text);
  background: var(--doc-bg);
  font-family: system-ui, -apple-system, "Segoe UI", Roboto, Helvetica, Arial, sans-serif;
  font-size: 15px;
  line-height: 1.55;
  overflow-wrap: anywhere;
}
*, *::before, *::after {
  box-sizing: border-box;
}
svg, img, pre, table {
  max-width: 100%;
}
[data-forge-active] {
  outline: 2px solid var(--doc-accent);
  outline-offset: 2px;
}`;

/**
 * Renders a sanitized result into the host's open shadow root, reusing the
 * root and replacing its children so every re-read is safe. The app style
 * comes first and the author CSS second, so equal-specificity authored
 * declarations win.
 *
 * Both are `<style>` elements built in JS, so a future web CSP would need
 * `style-src 'unsafe-inline'` (or a nonce/hash policy) for this surface.
 */
export function adoptIntoHost(host: HTMLElement, result: SanitizeResult): ShadowRoot | null {
  if (result.refused !== null || result.doc === null) return null;
  const root = host.shadowRoot ?? host.attachShadow({ mode: 'open' });
  const nodes: Node[] = [];
  const appStyle = document.createElement('style');
  appStyle.textContent = APP_STYLE;
  nodes.push(appStyle);
  if (result.css !== '') {
    const authorStyle = document.createElement('style');
    authorStyle.textContent = result.css;
    nodes.push(authorStyle);
  }
  for (const child of Array.from(result.doc.body.childNodes)) {
    nodes.push(document.importNode(child, true));
  }
  root.replaceChildren(...nodes);
  return root;
}

/** Every block that can outgrow the sheet's width; measuring is the client's. */
export function wideBlockCandidates(root: ParentNode): Element[] {
  return Array.from(root.querySelectorAll('table, pre, svg'));
}

function isAutoLeaf(el: Element, tag: string): boolean {
  if (LEAF_TAGS.has(tag) || tag === 'a') return true;
  return tag === 'text' && el.namespaceURI === SVG_NS;
}

function hasAnchoredAncestor(el: Element): boolean {
  let parent = el.parentElement;
  while (parent !== null) {
    if (parent.hasAttribute('data-anchor')) return true;
    parent = parent.parentElement;
  }
  return false;
}

function ancestorAnchorValue(el: Element): string | null {
  let parent = el.parentElement;
  while (parent !== null) {
    const value = parent.getAttribute('data-anchor');
    if (value !== null && value !== '') return value;
    parent = parent.parentElement;
  }
  return null;
}

function segmentOf(el: Element): string {
  const tag = el.localName.toLowerCase();
  const id = el.getAttribute('id');
  if (id !== null) return `${tag}#${id}`;
  const anchor = el.getAttribute('data-anchor');
  if (anchor !== null) return `${tag}[data-anchor="${anchor}"]`;
  let position = 1;
  for (
    let sibling = el.previousElementSibling;
    sibling !== null;
    sibling = sibling.previousElementSibling
  ) {
    if (sibling.localName.toLowerCase() === tag) position += 1;
  }
  return `${tag}:nth-of-type(${position})`;
}

function pathOf(el: Element, root: ParentNode): string {
  const chain: Element[] = [];
  let cur: Element | null = el;
  while (cur !== null) {
    if (cur === root) break;
    chain.push(cur);
    cur = cur.parentElement;
  }
  chain.reverse();
  return chain.map(segmentOf).join(' > ');
}

/**
 * The rendered document's comment targets, in document order: every
 * `[data-anchor]`, every element with an id, the leaf blocks, SVG `text`
 * and links. A `[data-anchor]` element suppresses descendant auto leaves
 * unless they carry their own `data-anchor`.
 */
export function collectTargets(root: ParentNode): HtmlTarget[] {
  const targets: HtmlTarget[] = [];
  let precedingHeading = '';
  for (const el of Array.from(root.querySelectorAll('*'))) {
    const tag = el.localName.toLowerCase();
    const dataAnchor = el.getAttribute('data-anchor');
    const id = el.getAttribute('id');
    const explicit = dataAnchor !== null || id !== null;
    const auto = isAutoLeaf(el, tag);
    if (explicit || (auto && !hasAnchoredAncestor(el))) {
      const key = dataAnchor ?? id;
      const base = precedingHeading || ancestorAnchorValue(el) || 'Document';
      targets.push({
        ordinal: targets.length + 1,
        element: el,
        key,
        quote: normalizedText(el),
        label: `${base} · ${tag}`,
        path: pathOf(el, root),
      });
    }
    if (HEADING_TAGS.has(tag)) {
      const heading = normalizedText(el);
      if (heading !== '') precedingHeading = heading;
    }
  }
  return targets;
}

function streamOf(targets: readonly HtmlTarget[]): string {
  return targets.map((target) => target.quote).join(' ');
}

function streamOffset(targets: readonly HtmlTarget[], target: HtmlTarget): number {
  let sum = 0;
  for (const other of targets) {
    if (other.ordinal < target.ordinal) sum += other.quote.length;
  }
  return sum + (target.ordinal - 1);
}

function occurrenceUpTo(targets: readonly HtmlTarget[], target: HtmlTarget): number {
  let occurrence = 1;
  for (const other of targets) {
    if (other.ordinal < target.ordinal && other.quote === target.quote) occurrence += 1;
  }
  return occurrence;
}

export function captureAnchor(target: HtmlTarget, targets: readonly HtmlTarget[]): HtmlAnchor {
  const stream = streamOf(targets);
  const offset = streamOffset(targets, target);
  const prefix = stream.slice(Math.max(0, offset - PREFIX_CHARS), offset);
  const suffix = stream.slice(
    offset + target.quote.length,
    offset + target.quote.length + PREFIX_CHARS,
  );
  return {
    key: target.key,
    quote: target.quote,
    prefix,
    suffix,
    occurrence: occurrenceUpTo(targets, target),
    label: target.label,
    path: target.path,
  };
}

interface AnchorCarrier {
  html?: HtmlAnchor | null;
}

function htmlAnchorOf(thread: ReviewThreadRecord): HtmlAnchor | null {
  // The wire record gains `html` in the protocol-60 client half; read it
  // structurally here so this module compiles against either shape.
  const anchor = thread.anchor as ReviewThreadRecord['anchor'] & AnchorCarrier;
  return anchor.html ?? null;
}

function movedFromOf(thread: ReviewThreadRecord, ordinal: number): number | null {
  const line = thread.anchor.line;
  return line > 0 && line !== ordinal ? line : null;
}

function placedAt(thread: ReviewThreadRecord, ordinal: number): HtmlPlacement {
  return { thread, ordinal, movedFrom: movedFromOf(thread, ordinal), stale: false, why: '' };
}

function staleAt(thread: ReviewThreadRecord, why: string): HtmlPlacement {
  return { thread, ordinal: null, movedFrom: null, stale: true, why };
}

function candidateScore(
  targets: readonly HtmlTarget[],
  candidate: HtmlTarget,
  html: HtmlAnchor,
): number {
  const stream = streamOf(targets);
  const offset = streamOffset(targets, candidate);
  const before = stream.slice(Math.max(0, offset - PREFIX_CHARS), offset);
  const after = stream.slice(
    offset + candidate.quote.length,
    offset + candidate.quote.length + PREFIX_CHARS,
  );
  let score = 0;
  if (before.endsWith(html.prefix)) score += 1;
  if (after.startsWith(html.suffix)) score += 1;
  if (occurrenceUpTo(targets, candidate) === html.occurrence) score += 1;
  return score;
}

/**
 * Places each HTML thread against the rendered targets: a non-null stored
 * key matches only an equal non-null key; otherwise quote candidates are
 * scored by prefix, suffix and occurrence, and only a unique highest score
 * places. Everything else stays stale with its reason.
 */
export function placeHtmlThreads(
  threads: readonly ReviewThreadRecord[],
  targets: readonly HtmlTarget[],
): HtmlPlacement[] {
  return threads.map((thread) => {
    const html = htmlAnchorOf(thread);
    if (html === null) return staleAt(thread, 'no HTML anchor on this thread');
    if (html.key !== null) {
      const keyed = targets.find((target) => target.key !== null && target.key === html.key);
      if (keyed !== undefined) return placedAt(thread, keyed.ordinal);
    }
    const candidates = targets.filter((target) => target.quote === html.quote);
    if (candidates.length === 0) return staleAt(thread, 'text not found');
    if (candidates.length === 1) {
      const only = candidates[0];
      if (only !== undefined) return placedAt(thread, only.ordinal);
    }
    let highest = -1;
    let highestCount = 0;
    let best: HtmlTarget | null = null;
    for (const candidate of candidates) {
      const score = candidateScore(targets, candidate, html);
      if (score > highest) {
        highest = score;
        highestCount = 1;
        best = candidate;
      } else if (score === highest) {
        highestCount += 1;
        best = null;
      }
    }
    if (highestCount === 1 && best !== null) return placedAt(thread, best.ordinal);
    return staleAt(thread, `matches ${candidates.length} places`);
  });
}
