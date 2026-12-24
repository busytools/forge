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
  'marker',
  'pattern',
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
  'xlink:href',
  'src',
  'alt',
  'title',
  'target',
  'rel',
  'lang',
  'dir',
  'datetime',
  'cite',
  'colspan',
  'rowspan',
  'points',
  'transform',
  'start',
  'open',
  'viewBox',
  'preserveAspectRatio',
  'version',
  'd',
  'fill',
  'fill-rule',
  'fill-opacity',
  'stroke',
  'stroke-width',
  'stroke-linecap',
  'stroke-linejoin',
  'stroke-dasharray',
  'stroke-miterlimit',
  'stroke-opacity',
  'opacity',
  'clip-rule',
  'clip-path',
  'mask',
  'filter',
  'cursor',
  'text-anchor',
  'font-family',
  'font-size',
  'font-weight',
  'font-style',
  'dominant-baseline',
  'letter-spacing',
  'text-decoration',
  'dx',
  'dy',
  'rotate',
  'visibility',
  'display',
  'vector-effect',
  'paint-order',
  'stop-color',
  'stop-opacity',
  'offset',
  'gradientUnits',
  'gradientTransform',
  'spreadMethod',
  'marker-start',
  'marker-mid',
  'marker-end',
  'markerWidth',
  'markerHeight',
  'refX',
  'refY',
  'orient',
  'patternUnits',
  'patternContentUnits',
  'pathLength',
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
 * The admitted base64 image data URIs: the five image types, with optional
 * MIME parameters (`;charset=utf-8`) before `;base64,`. Shared by the
 * DOMPurify URI allowlist and the post-sanitize image guard so both admit
 * the same set.
 */
const DATA_IMAGE_URI =
  'data:image\\/(?:png|jpeg|gif|webp|svg\\+xml)(?:;[a-z0-9.+-]+=[a-z0-9.+-]+)*;base64,';
const DATA_IMAGE_SRC_PATTERN = new RegExp(`^${DATA_IMAGE_URI}`, 'i');
/**
 * The URI allowlist DOMPurify applies to URI attributes: `http(s)`, the
 * admitted base64 image `data:` URIs, and relative-looking starts including
 * `//`. Everything else (`javascript:`, `vbscript:`, `data:text/html`,
 * `ftp:`, `mailto:`, `tel:`) fails the regexp and DOMPurify removes it,
 * except that DOMPurify treats `img` as a data-URI tag and lets any `data:`
 * source through to `guardUrls`, which classifies it.
 */
const ALLOWED_URI_REGEXP = new RegExp(
  `^(?:(?:https?):|${DATA_IMAGE_URI}|[^a-z]|[a-z+.-]+(?:[^a-z+.:-]|$))`,
  'i',
);

const PURIFY_CONFIG = {
  ALLOWED_TAGS,
  ALLOWED_ATTR,
  ALLOW_DATA_ATTR: true,
  FORBID_TAGS,
  ALLOWED_URI_REGEXP,
  RETURN_DOM: true as const,
  RETURN_DOM_FRAGMENT: false as const,
};

const ACTIVE_TAGS = new Set([
  ...FORBID_TAGS.map((tag) => tag.toLowerCase()),
  'applet',
  'audio',
  'frame',
  'frameset',
  'portal',
  'source',
  'track',
  'video',
]);

const ACTIVE_ATTRS = new Set([
  'action',
  'archive',
  'background',
  'classid',
  'codebase',
  'data',
  'dynsrc',
  'formaction',
  'href',
  'longdesc',
  'lowsrc',
  'manifest',
  'ping',
  'poster',
  'profile',
  'src',
  'srcdoc',
  'srcset',
  'style',
  'usemap',
  'xlink:href',
  'xml:base',
]);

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

export interface CssOutcome {
  css: string;
  reasons: string[];
}

function isHexDigit(ch: string): boolean {
  return /^[0-9a-fA-F]$/.test(ch);
}

/**
 * Decodes one CSS escape sequence starting at `at` (where `text[at]` is the
 * backslash): a 1-6 hex digit escape with its optional trailing whitespace,
 * a backslash-newline line continuation, or the escaped character itself.
 */
function decodeCssEscape(text: string, at: number): { decoded: string; next: number } {
  const start = at + 1;
  if (start >= text.length) return { decoded: '\\', next: start };
  const first = text[start] ?? '';
  if (first === '\n' || first === '\f') return { decoded: '', next: start + 1 };
  if (first === '\r')
    return { decoded: '', next: text[start + 1] === '\n' ? start + 2 : start + 1 };
  let hex = '';
  let cursor = start;
  while (cursor < text.length && hex.length < 6 && isHexDigit(text[cursor] ?? '')) {
    hex += text[cursor];
    cursor += 1;
  }
  if (hex.length > 0) {
    const after = cursor < text.length ? (text[cursor] ?? '') : '';
    if (after === ' ' || after === '\t' || after === '\n' || after === '\f') cursor += 1;
    else if (after === '\r') cursor += text[cursor + 1] === '\n' ? 2 : 1;
    const code = Number.parseInt(hex, 16);
    const valid = code > 0 && code <= 0x10ffff && (code < 0xd800 || code > 0xdfff);
    return { decoded: valid ? String.fromCodePoint(code) : '�', next: cursor };
  }
  return { decoded: first === '\\' ? '\\' : first, next: start + 1 };
}

/**
 * Walks past one quoted CSS string starting at `start`, returning its end.
 * A raw LF, CR or FF ends the string as a bad-string before the newline, so
 * the returned index points at the newline; backslashes consume a full CSS
 * escape, including hex digits and line continuations.
 */
function skipQuotedString(css: string, start: number): number {
  const quote = css[start] ?? '';
  let i = start + 1;
  while (i < css.length) {
    const ch = css[i] ?? '';
    if (ch === '\\') {
      i = decodeCssEscape(css, i).next;
      continue;
    }
    if (ch === '\n' || ch === '\r' || ch === '\f') return i;
    i += 1;
    if (ch === quote) break;
  }
  return i;
}

interface CssScanView {
  text: string;
  reasons: string[];
}

interface ScanFlags {
  stringNewline: boolean;
  literalBackslash: boolean;
}

/**
 * Consumes an unquoted `url(...)` token's argument in the scan view starting
 * just after `url(`, following the CSS consume-url-token rules: a raw quote,
 * parenthesis or interior whitespace is a bad-url parse error whose remnants
 * run to the closing `)`, so it never opens a quoted string. Returns the
 * decoded text and the index just past the token.
 */
function consumeScanUrlToken(
  css: string,
  start: number,
  flags: ScanFlags,
): { text: string; next: number } {
  let i = start;
  let text = '';
  let bad = false;
  while (i < css.length) {
    const ch = css[i] ?? '';
    if (ch === ')') return { text: `${text})`, next: i + 1 };
    if (ch === '\\') {
      if (isCssEscapeStart(css, i)) {
        const escaped = decodeCssEscape(css, i);
        if (escaped.decoded === '\\') flags.literalBackslash = true;
        text += escaped.decoded;
        i = escaped.next;
      } else {
        // A backslash before a newline is a parse error in a url token.
        bad = true;
        text += ch;
        i += 1;
      }
      continue;
    }
    if (bad) {
      text += ch;
      i += 1;
      continue;
    }
    if (ch === '"' || ch === "'" || ch === '(') {
      bad = true;
      text += ch;
      i += 1;
      continue;
    }
    if (isCssWhitespace(ch)) {
      let end = i;
      while (end < css.length && isCssWhitespace(css[end] ?? '')) end += 1;
      text += css.slice(i, end);
      if (end >= css.length) return { text, next: end };
      if (css[end] === ')') return { text: `${text})`, next: end + 1 };
      bad = true;
      i = end;
      continue;
    }
    text += ch;
    i += 1;
  }
  return { text, next: i };
}

/**
 * Builds the decoded scan view used by the host-selector check: comments and
 * CDO/CDC tokens are deleted (the CSS tokenizer emits nothing for them),
 * quoted strings are blanked to spaces under CSS string rules (a raw LF, CR
 * or FF ends the string as a bad-string before the newline; a backslash
 * consumes one full CSS escape), an unquoted `url(...)` token is consumed
 * with url-token rules so a raw quote in it is a bad-url rather than a string
 * opener, and escapes outside strings are decoded. The view also yields the
 * string/escape reasons: an escape in a quoted string that decodes to LF, CR
 * or FF, a decoded literal backslash, and a comment delimiter left in the
 * scan text (decoded from an escape, since raw comments are deleted, or
 * carried inside an unquoted url token). It is a policy view only: the
 * at-rule and URL checks tokenize the raw CSS itself, and clean author CSS
 * is returned to the browser as the authored text, not as this view.
 */
function decodedCssScan(css: string): CssScanView {
  let out = '';
  const flags: ScanFlags = { stringNewline: false, literalBackslash: false };
  let i = 0;
  while (i < css.length) {
    const ch = css[i] ?? '';
    if (ch === '/' && css[i + 1] === '*') {
      const end = css.indexOf('*/', i + 2);
      // The CSS tokenizer drops comments without emitting whitespace, so a
      // comment between `:` and `host` still forms `:host` for the browser.
      i = end === -1 ? css.length : end + 2;
      continue;
    }
    // The stylesheet parser ignores top-level CDO and CDC tokens; deleting
    // them without a space keeps the selector the browser applies visible to
    // the host check (`<!--:host` applies `:host`).
    if (ch === '<' && css.startsWith('<!--', i)) {
      i += 4;
      continue;
    }
    if (ch === '-' && css.startsWith('-->', i)) {
      i += 3;
      continue;
    }
    if (ch === 'u' || ch === 'U' || ch === '\\') {
      const ident = readCssIdent(css, i);
      if (ident !== null && ident.name.toLowerCase() === 'url' && css[ident.next] === '(') {
        out += 'url(';
        let probe = ident.next + 1;
        while (probe < css.length && isCssWhitespace(css[probe] ?? '')) probe += 1;
        const firstArg = css[probe] ?? '';
        if (firstArg === '"' || firstArg === "'") {
          // A quoted argument is a function token; the main loop emits the
          // whitespace and blanks the string as usual.
          i = ident.next + 1;
          continue;
        }
        const url = consumeScanUrlToken(css, ident.next + 1, flags);
        out += url.text;
        i = url.next;
        continue;
      }
    }
    if (ch === '"' || ch === "'") {
      const quote = ch;
      const start = i;
      i += 1;
      while (i < css.length) {
        const inner = css[i] ?? '';
        if (inner === '\n' || inner === '\r' || inner === '\f') break;
        if (inner === '\\') {
          const escaped = decodeCssEscape(css, i);
          if (escaped.decoded === '\n' || escaped.decoded === '\r' || escaped.decoded === '\f') {
            flags.stringNewline = true;
          }
          if (escaped.decoded === '\\') flags.literalBackslash = true;
          i = escaped.next;
          continue;
        }
        i += 1;
        if (inner === quote) break;
      }
      out += ' '.repeat(i - start);
      continue;
    }
    if (ch === '\\') {
      const escaped = decodeCssEscape(css, i);
      if (escaped.decoded === '\\') flags.literalBackslash = true;
      out += escaped.decoded;
      i = escaped.next;
      continue;
    }
    out += ch;
    i += 1;
  }
  // Escapes outside strings decode into characters that can spell a CDO or
  // CDC token in this view (`\3c !--` decodes to `<!--`), so strip those too.
  // The browser tokenizes an escaped `<` as ident text rather than a CDO, so
  // this drops conservatively.
  const text = out.replace(/<!--/g, '').replace(/-->/g, '');
  const reasons: string[] = [];
  if (flags.stringNewline || flags.literalBackslash) addReason(reasons, 'active content removed');
  if (out.includes('/*') || out.includes('*/')) addReason(reasons, 'active content removed');
  return { text, reasons };
}

function isCssWhitespace(ch: string): boolean {
  return ch === ' ' || ch === '\t' || ch === '\n' || ch === '\r' || ch === '\f';
}

/**
 * Trims the whitespace CSS strips from a url target (space, tab, LF, CR,
 * FF). JavaScript's `trim()` would also strip NBSP, BOM, U+2028 and other
 * Unicode space characters that neither CSS nor the URL parser removes.
 */
function trimCssWhitespace(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && isCssWhitespace(value[start] ?? '')) start += 1;
  while (end > start && isCssWhitespace(value[end - 1] ?? '')) end -= 1;
  return value.slice(start, end);
}

/**
 * Trims a URL attribute the way the URL parser does: leading and trailing
 * C0 controls or space, plus ASCII tab and newline anywhere. It keeps NBSP,
 * BOM and other Unicode spaces that JavaScript's `trim()` would strip, so
 * a non-breaking-space-padded `src` is not mistaken for a data URL.
 */
function trimUrlAttribute(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && value.charCodeAt(start) <= 0x20) start += 1;
  while (end > start && value.charCodeAt(end - 1) <= 0x20) end -= 1;
  let trimmed = '';
  for (let i = start; i < end; i += 1) {
    const ch = value[i] ?? '';
    if (ch === '\t' || ch === '\n' || ch === '\r') continue;
    trimmed += ch;
  }
  return trimmed;
}

function isCssNameStart(ch: string): boolean {
  return /^[A-Za-z_]$/.test(ch) || ch.charCodeAt(0) >= 0x80;
}

function isCssNameChar(ch: string): boolean {
  return isCssNameStart(ch) || /^[0-9-]$/.test(ch);
}

function isCssEscapeStart(css: string, at: number): boolean {
  if (css[at] !== '\\') return false;
  const next = css[at + 1] ?? '';
  return next !== '\n' && next !== '\r' && next !== '\f';
}

interface CssIdent {
  name: string;
  next: number;
}

/** Reads a CSS identifier token from raw CSS, decoding its escapes. */
function readCssIdent(css: string, at: number): CssIdent | null {
  const first = css[at] ?? '';
  if (first === '-') {
    const after = css[at + 1] ?? '';
    if (!(isCssNameStart(after) || after === '-' || isCssEscapeStart(css, at + 1))) {
      return null;
    }
  } else if (!(isCssNameStart(first) || isCssEscapeStart(css, at))) {
    return null;
  }
  let i = at;
  let name = '';
  while (i < css.length) {
    const ch = css[i] ?? '';
    if (ch === '\\') {
      if (!isCssEscapeStart(css, i)) break;
      const escaped = decodeCssEscape(css, i);
      name += escaped.decoded;
      i = escaped.next;
      continue;
    }
    if (isCssNameChar(ch)) {
      name += ch;
      i += 1;
      continue;
    }
    break;
  }
  return { name, next: i };
}

/**
 * Reads the argument of a `url(` function from raw CSS: either one quoted CSS
 * string followed by optional whitespace and `)`, or an unquoted url token
 * ending at `)` with escapes decoded. Only leading CSS whitespace is skipped;
 * a comment inside an unquoted token stays URL text because CSS does not
 * treat `/*` as a comment there. A raw `"`, `'`, `(`, interior whitespace or
 * a missing closing paren is a bad-url token and returns null, which the
 * caller treats as target ''.
 */
function readUrlTarget(css: string, open: number): { target: string; end: number } | null {
  let i = open + 1;
  while (i < css.length) {
    if (isCssWhitespace(css[i] ?? '')) {
      i += 1;
      continue;
    }
    break;
  }
  if (i >= css.length) return null;
  const first = css[i] ?? '';
  if (first === '"' || first === "'") {
    const quote = first;
    i += 1;
    let value = '';
    let closed = false;
    while (i < css.length) {
      const ch = css[i] ?? '';
      if (ch === '\\') {
        const escaped = decodeCssEscape(css, i);
        value += escaped.decoded;
        i = escaped.next;
        continue;
      }
      if (ch === '\n' || ch === '\r' || ch === '\f') return null;
      i += 1;
      if (ch === quote) {
        closed = true;
        break;
      }
      value += ch;
    }
    if (!closed) return null;
    while (i < css.length && isCssWhitespace(css[i] ?? '')) i += 1;
    if (css[i] !== ')') return null;
    return { target: trimCssWhitespace(value), end: i + 1 };
  }
  let value = '';
  while (i < css.length) {
    const ch = css[i] ?? '';
    if (ch === '\\') {
      if (!isCssEscapeStart(css, i)) return null;
      const escaped = decodeCssEscape(css, i);
      value += escaped.decoded;
      i = escaped.next;
      continue;
    }
    if (ch === ')') return { target: trimCssWhitespace(value), end: i + 1 };
    if (ch === '"' || ch === "'" || ch === '(') return null;
    if (isCssWhitespace(ch)) {
      let end = i;
      while (end < css.length && isCssWhitespace(css[end] ?? '')) end += 1;
      if (css[end] === ')') return { target: trimCssWhitespace(value), end: end + 1 };
      return null;
    }
    value += ch;
    i += 1;
  }
  return null;
}

type UrlFunctionKind = 'url' | 'image-set' | 'image' | 'src';

/**
 * Finds every CSS function token that can fetch in raw CSS: `url(`,
 * `image-set(` (and its `-webkit-` alias), `image(` and `src(`. Tokens are
 * read with CSS rules - comments and quoted strings are skipped, identifier
 * escapes are decoded, and a function token needs its identifier immediately
 * followed by `(`. The callback sees the function kind and, for `url`, its
 * decoded, cleaned target ('' when no valid closing paren exists). Scanning
 * resumes after the function name so arguments stay examined.
 */
function scanUrlFunctions(
  css: string,
  onMatch: (kind: UrlFunctionKind, target: string) => void,
): void {
  let i = 0;
  while (i < css.length) {
    const ch = css[i] ?? '';
    if (ch === '/' && css[i + 1] === '*') {
      const end = css.indexOf('*/', i + 2);
      i = end === -1 ? css.length : end + 2;
      continue;
    }
    if (ch === '"' || ch === "'") {
      i = skipQuotedString(css, i);
      continue;
    }
    const ident = readCssIdent(css, i);
    if (ident === null) {
      i += 1;
      continue;
    }
    if (css[ident.next] === '(') {
      const name = ident.name.toLowerCase();
      if (name === 'url') {
        const parsed = readUrlTarget(css, ident.next);
        if (parsed === null) {
          onMatch('url', '');
          i = ident.next + 1;
        } else {
          onMatch('url', parsed.target);
          i = parsed.end;
        }
        continue;
      }
      if (
        name === '-webkit-image-set' ||
        name === 'image-set' ||
        name === 'image' ||
        name === 'src'
      ) {
        const kind: UrlFunctionKind =
          name === 'image-set' || name === '-webkit-image-set'
            ? 'image-set'
            : name === 'image'
              ? 'image'
              : 'src';
        onMatch(kind, '');
        i = ident.next + 1;
        continue;
      }
    }
    i = ident.next;
  }
}

/**
 * Finds CSS at-keywords in raw CSS with CSS token rules: comments are
 * skipped and quoted strings are consumed whole, and an at-keyword is a
 * literal `@` followed immediately by an identifier token (escapes decoded;
 * a comment ends the identifier). A `url(...)` token's argument is skipped
 * too, because `@` inside it is URL text rather than an at-keyword. The
 * callback sees the decoded, lowercased name.
 */
function scanCssAtKeywords(css: string, onMatch: (name: string) => void): void {
  let i = 0;
  while (i < css.length) {
    const ch = css[i] ?? '';
    if (ch === '/' && css[i + 1] === '*') {
      const end = css.indexOf('*/', i + 2);
      i = end === -1 ? css.length : end + 2;
      continue;
    }
    if (ch === '"' || ch === "'") {
      i = skipQuotedString(css, i);
      continue;
    }
    if (ch === '@') {
      const ident = readCssIdent(css, i + 1);
      if (ident === null) {
        i += 1;
        continue;
      }
      onMatch(ident.name.toLowerCase());
      i = ident.next;
      continue;
    }
    const ident = readCssIdent(css, i);
    if (ident === null) {
      i += 1;
      continue;
    }
    if (ident.name.toLowerCase() === 'url' && css[ident.next] === '(') {
      const parsed = readUrlTarget(css, ident.next);
      if (parsed !== null) {
        i = parsed.end;
        continue;
      }
    }
    i = ident.next;
  }
}

function isAllowedCssUrlTarget(target: string): boolean {
  return /^data:/i.test(target) || target.startsWith('#');
}

function isAllowedAttrUrlTarget(target: string): boolean {
  return /^data:image\//i.test(target) || target.startsWith('#');
}

function atRuleReason(name: string): string | null {
  if (name === 'import' || name === 'namespace') return 'active content removed';
  if (name === 'font-face') return 'remote fetch blocked';
  return null;
}

const HOST_SELECTOR_PATTERN = /(?:^|[^\w-])::?(?:host-context|host|part|slotted)(?![\w-])/i;

/**
 * Drops the whole author style block when it carries a construct that
 * fetches or runs active content, returning clean author CSS as the raw
 * authored text unchanged and '' whenever any reason fires. Two scans feed
 * the decision:
 *
 * - The raw-CSS at-keyword scan (`scanCssAtKeywords`) tokenizes the authored
 *   text itself: `@import` and `@namespace` are `active content removed`;
 *   `@font-face` is dropped unconditionally as `remote fetch blocked`.
 * - The decoded scan view (`decodedCssScan`) feeds the host/overlay selector
 *   check (`:host`, `:host-context`, `::part`, `::slotted` -
 *   `active content removed`) and the string/escape triggers: a quoted
 *   string whose escape decodes to LF, CR or FF, a decoded literal
 *   backslash, and a comment delimiter remaining in the scan text are each
 *   `active content removed`.
 * - The raw-CSS URL scan (`scanUrlFunctions`) tokenizes the authored text
 *   itself: a `url(` whose target is not a `data:` URI or a `#fragment` is
 *   `remote fetch blocked`, and every `image-set(`, `-webkit-image-set(`,
 *   `image(` and `src(` function is dropped whatever its target with
 *   `remote fetch blocked`.
 */
export function styleSafe(css: string): CssOutcome {
  const scan = decodedCssScan(css);
  const reasons: string[] = [];
  for (const reason of scan.reasons) addReason(reasons, reason);
  scanCssAtKeywords(css, (name) => {
    const reason = atRuleReason(name);
    if (reason !== null) addReason(reasons, reason);
  });
  if (HOST_SELECTOR_PATTERN.test(scan.text)) addReason(reasons, 'active content removed');
  scanUrlFunctions(css, (kind, target) => {
    if (kind === 'url') {
      if (!isAllowedCssUrlTarget(target)) addReason(reasons, 'remote fetch blocked');
      return;
    }
    addReason(reasons, 'remote fetch blocked');
  });
  if (reasons.length > 0) return { css: '', reasons };
  return { css, reasons };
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
    if (style.closest('noscript') !== null) continue;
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

const URL_BEARING_ATTRS = new Set([
  'href',
  'src',
  'xlink:href',
  'style',
  'fill',
  'stroke',
  'filter',
  'clip-path',
  'mask',
  'marker-start',
  'marker-mid',
  'marker-end',
  'cursor',
]);

function attributeReasons(rawValue: string): string[] {
  const reasons: string[] = [];
  const value = decodedCssScan(rawValue).text;
  if (/(?:javascript|vbscript)\s*:/i.test(value)) addReason(reasons, 'active content removed');
  scanUrlFunctions(rawValue, (kind, target) => {
    if (kind === 'url') {
      if (isAllowedAttrUrlTarget(target)) return;
      if (/^(?:javascript|vbscript):/i.test(target)) addReason(reasons, 'active content removed');
      else addReason(reasons, 'remote fetch blocked');
      return;
    }
    addReason(reasons, 'remote fetch blocked');
  });
  return reasons;
}

/**
 * Classifies every surviving URL after DOMPurify let it through: images keep
 * only base64 `data:` sources for the admitted image types (with optional
 * MIME parameters), anchors keep only absolute `http(s)` on `href` or
 * `xlink:href` (with `target` and `rel` set), an `href` or `xlink:href`
 * outside an anchor keeps only a local `#fragment`, and the URL-bearing and
 * SVG presentation attributes drop any value that fetches or carries an
 * active scheme. Only a real removal counts as a change; an inert link is
 * not one.
 */
function guardUrls(body: HTMLElement, note: (reason: string) => void): void {
  const guardAnchorUrl = (anchor: Element, name: string, rawValue: string): void => {
    const value = trimUrlAttribute(rawValue);
    if (/^https?:\/\//i.test(value)) {
      anchor.setAttribute('target', '_blank');
      anchor.setAttribute('rel', 'noopener noreferrer');
      return;
    }
    anchor.removeAttribute(name);
    if (value.startsWith('//')) note('remote fetch blocked');
  };
  for (const img of Array.from(body.querySelectorAll('img[src]'))) {
    const src = trimUrlAttribute(img.getAttribute('src') ?? '');
    if (DATA_IMAGE_SRC_PATTERN.test(src)) continue;
    img.removeAttribute('src');
    if (/^data:/i.test(src)) note('active content removed');
    else if (/^https?:/i.test(src) || src.startsWith('//')) note('remote fetch blocked');
    else note('relative asset blocked');
  }
  for (const a of Array.from(body.querySelectorAll('a[href]'))) {
    guardAnchorUrl(a, 'href', a.getAttribute('href') ?? '');
  }
  for (const el of Array.from(body.querySelectorAll('*'))) {
    const tag = el.localName.toLowerCase();
    for (const attr of Array.from(el.attributes)) {
      const name = attr.name.toLowerCase();
      if (!URL_BEARING_ATTRS.has(name)) continue;
      if (tag === 'a' && (name === 'href' || name === 'xlink:href')) {
        guardAnchorUrl(el, attr.name, attr.value);
        continue;
      }
      if (tag === 'img' && name === 'src') continue;
      if (name === 'href' || name === 'xlink:href') {
        // href is a URL attribute, not CSS: CSS escapes carry no meaning
        // here, so the raw (entity-decoded) value decides.
        const value = trimUrlAttribute(attr.value);
        if (value.startsWith('#')) continue;
        el.removeAttribute(attr.name);
        if (/^(?:javascript|vbscript|data)\s*:/i.test(value)) note('active content removed');
        else note('remote fetch blocked');
        continue;
      }
      const reasons = attributeReasons(attr.value);
      if (reasons.length === 0) continue;
      el.removeAttribute(attr.name);
      for (const reason of reasons) note(reason);
    }
  }
}

const XLINK_NS = 'http://www.w3.org/1999/xlink';

function hasPrefixedElement(root: Element): boolean {
  if (root.prefix !== null) return true;
  for (const el of Array.from(root.getElementsByTagName('*'))) {
    if (el.prefix !== null) return true;
  }
  return false;
}

/**
 * Rebuilds an SVG tree with every element in the SVG namespace under its
 * local name, dropping prefix and namespace declarations so the allowlist
 * matches local names (`svg:rect` becomes `rect`) and the browser still
 * draws the tree. XLink attributes keep their canonical `xlink:href` name on
 * the XLink namespace so local fragment references survive; other attribute
 * prefixes drop to their local names, putting prefixed handlers through the
 * same allowlist and classifier as unprefixed ones.
 */
function normalizeSvgPrefixes(doc: Document, root: Element): Element {
  const rebuild = (el: Element): Element => {
    const copy = doc.createElementNS(SVG_NS, el.localName);
    for (const attr of Array.from(el.attributes)) {
      if (attr.name === 'xmlns' || attr.name.startsWith('xmlns:')) continue;
      if (attr.namespaceURI === XLINK_NS) {
        copy.setAttributeNS(XLINK_NS, `xlink:${attr.localName}`, attr.value);
        continue;
      }
      copy.setAttribute(attr.localName, attr.value);
    }
    for (const child of Array.from(el.childNodes)) {
      if (child instanceof Element) copy.appendChild(rebuild(child));
      else copy.appendChild(child.cloneNode(true));
    }
    return copy;
  };
  return rebuild(root);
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
    let root: Element = parsed.documentElement;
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
    if (hasPrefixedElement(root)) {
      const normalized = normalizeSvgPrefixes(parsed, root);
      parsed.replaceChild(normalized, root);
      root = normalized;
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
      // Comments, CDATA sections and processing instructions are not active
      // content, and removing them is not a reader-facing change.
      if (entry.element.nodeType !== 1) continue;
      const name = entry.element.nodeName.toLowerCase();
      // DOMPurify's node walk treats the body wrapper it returns as a
      // disallowed element and records it; the wrapper is structural, never
      // content. An author `<body>` in an SVG document is not that wrapper.
      if (entry.element === sanitized) continue;
      if (name === 'script') {
        note('scripts removed');
        continue;
      }
      if (ACTIVE_TAGS.has(name)) {
        note('active content removed');
        continue;
      }
      note('unsupported markup removed');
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
      if (ACTIVE_ATTRS.has(name)) {
        note('active content removed');
        continue;
      }
      note('unsupported markup removed');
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
  contain: layout paint;
  --doc-text: var(--text);
  --doc-muted: var(--muted);
  --doc-line: var(--line);
  --doc-accent: var(--accent);
  --doc-bg: var(--s1);
  --doc-s2: var(--s2);
  --doc-s3: var(--s3);
  --doc-ctl: var(--ctl);
  --doc-dim: var(--dim);
  --doc-ok: var(--ok);
  --doc-warn: var(--warn);
  --doc-bad: var(--bad);
  --doc-blue: var(--blue);
  --doc-teal: var(--teal);
  --doc-violet: var(--violet);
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
  background-color: var(--doc-s2) !important;
  box-shadow: 0 0 0 4px var(--doc-s2) !important;
  border-radius: 8px;
}
[data-forge-active]:is(.d-tldr, .d-callout, .d-kpi, .d-step, .d-figure, .d-code, details) {
  background-color: var(--doc-s3) !important;
  box-shadow: 0 0 0 4px var(--doc-s3) !important;
}
:is(.d-tldr, .d-callout, .d-kpi, .d-step, .d-figure, .d-code, details) [data-forge-active] {
  background-color: var(--doc-s3) !important;
  box-shadow: 0 0 0 4px var(--doc-s3) !important;
}
[data-forge-active]:is(tr, td, th) { box-shadow: none !important; }
:is(.d-tldr, .d-callout, .d-kpi, .d-step, .d-figure, .d-code, details) [data-forge-active]:is(tr, td, th) { box-shadow: none !important; }
svg [data-forge-band] { fill: var(--doc-s2) !important; stroke: none !important; pointer-events: none !important; opacity: 1 !important; }
:is(.d-figure, .d-callout, .d-kpi, .d-step, .d-tldr, .d-code, details) svg [data-forge-band] { fill: var(--doc-s3) !important; }`;

/**
 * The viewer's design layer for the d-* vocabulary. Every qualified rule is
 * scoped to a d-* class, so a document that uses none of the classes renders
 * exactly as it did before; the layer only maps the classes onto the app
 * tokens the shadow host exposes. It passes the same style-safety checks as
 * author CSS.
 */
export const DESIGN_STYLE = `.d-doc { color: var(--doc-text); font-size: 15px; line-height: 1.6; overflow-wrap: anywhere; }
.d-doc h1 { font-size: 29px; line-height: 1.18; font-weight: 500; letter-spacing: -0.015em; margin: 0 0 10px; }
.d-doc h2 { font-size: 19px; line-height: 1.25; font-weight: 500; margin: 0 0 6px; }
.d-doc h3 { font-size: 15.5px; font-weight: 500; margin: 18px 0 6px; }
.d-doc p, .d-doc li { max-width: 72ch; }
.d-doc p { margin: 0 0 10px; }
.d-doc a { color: var(--doc-accent); }
.d-doc code { font-family: ui-monospace, Menlo, monospace; font-size: 12.5px; }
.d-doc header { padding-bottom: 16px; border-bottom: 1px solid var(--doc-line); }
.d-kicker { font-family: ui-monospace, Menlo, monospace; font-size: 11.5px; letter-spacing: .06em; text-transform: uppercase; color: var(--doc-accent); margin: 0 0 8px; }
.d-lede { font-size: 15.5px; line-height: 1.55; color: var(--doc-muted); margin: 0 0 12px; }
.d-meta { display: flex; gap: 8px; flex-wrap: wrap; }
.d-pill { font-family: ui-monospace, Menlo, monospace; font-size: 11.5px; padding: 3px 9px; border-radius: 999px; border: 1px solid var(--doc-line); background: var(--doc-s2); color: var(--doc-muted); }
.d-pill.on { border-color: var(--doc-accent); color: var(--doc-text); }
.d-eyebrow { font-family: ui-monospace, Menlo, monospace; font-size: 11px; letter-spacing: .06em; text-transform: uppercase; color: var(--doc-dim); margin: 0 0 8px; font-weight: 400; }
.d-tldr { margin-top: 20px; display: grid; grid-template-columns: minmax(0, 1.25fr) minmax(0, 1fr); gap: 22px; padding: 16px 18px; border: 1px solid var(--doc-line); border-left: 3px solid var(--doc-accent); border-radius: 0 10px 10px 0; background: var(--doc-s2); }
.d-facts { display: grid; grid-template-columns: auto 1fr; gap: 6px 14px; font-size: 13px; align-content: start; margin: 0; }
.d-facts dt { color: var(--doc-dim); font-family: ui-monospace, Menlo, monospace; font-size: 11.5px; }
.d-facts dd { margin: 0; }
.d-kpis { display: grid; grid-template-columns: repeat(auto-fit, minmax(180px, 1fr)); gap: 10px; margin-top: 14px; }
.d-kpi { display: block; border: 1px solid var(--doc-line); border-radius: 10px; background: var(--doc-s2); padding: 11px 13px; }
.d-kpi .n { display: block; font-size: 25px; line-height: 1.1; font-weight: 500; }
.d-kpi .l { display: block; font-family: ui-monospace, Menlo, monospace; font-size: 11px; color: var(--doc-muted); margin-top: 4px; line-height: 1.4; }
.d-section { margin-top: 30px; padding-top: 20px; border-top: 1px solid var(--doc-line); }
.d-claim { color: var(--doc-muted); max-width: 70ch; margin: 0 0 12px; }
.d-cols { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 16px; }
.d-callout { display: flex; flex-direction: column; gap: 3px; margin: 12px 0; padding: 11px 13px; border: 1px solid var(--doc-line); border-left: 3px solid var(--doc-blue); border-radius: 0 10px 10px 0; background: var(--doc-s2); }
.d-callout .k { font-family: ui-monospace, Menlo, monospace; font-size: 11px; letter-spacing: .05em; text-transform: uppercase; color: var(--doc-blue); }
.d-callout.warn { border-left-color: var(--doc-warn); }
.d-callout.warn .k { color: var(--doc-warn); }
.d-callout.decision { border-left-color: var(--doc-accent); }
.d-callout.decision .k { color: var(--doc-accent); }
.d-callout.ok { border-left-color: var(--doc-ok); }
.d-callout.ok .k { color: var(--doc-ok); }
.d-steps { display: grid; grid-template-columns: repeat(auto-fit, minmax(180px, 1fr)); gap: 10px; margin: 8px 0 12px; }
.d-step { border: 1px solid var(--doc-line); border-radius: 10px; background: var(--doc-s2); padding: 11px 12px; }
.d-step .n { font-family: ui-monospace, Menlo, monospace; font-size: 11.5px; color: var(--doc-accent); }
.d-step .t { font-weight: 500; margin: 3px 0; }
.d-step p { font-size: 12.5px; color: var(--doc-muted); margin: 0; line-height: 1.5; }
.d-table { width: 100%; border-collapse: collapse; font-size: 13px; margin: 6px 0 4px; }
.d-table th { font-family: ui-monospace, Menlo, monospace; font-size: 10.5px; letter-spacing: .05em; text-transform: uppercase; color: var(--doc-dim); font-weight: 400; text-align: left; padding: 7px 9px; border-bottom: 1px solid var(--doc-line); }
.d-table td { padding: 8px 9px; border-bottom: 1px solid var(--doc-line); vertical-align: top; line-height: 1.5; }
.d-figure { margin: 10px 0 12px; padding: 12px; border: 1px solid var(--doc-line); border-radius: 10px; background: var(--doc-s2); }
.d-figure svg { display: block; width: 100%; height: auto; }
.d-code { margin: 8px 0 4px; padding: 11px 13px; border: 1px solid var(--doc-line); border-radius: 8px; background: var(--doc-bg); font-family: ui-monospace, Menlo, monospace; font-size: 12px; line-height: 1.55; white-space: pre-wrap; overflow-wrap: anywhere; }
.d-tag { font-family: ui-monospace, Menlo, monospace; font-size: 11px; color: var(--doc-muted); border: 1px solid var(--doc-line); border-radius: 5px; padding: 0 5px; background: var(--doc-s2); }
.d-node { fill: var(--doc-bg); stroke: var(--doc-ctl); stroke-width: 1.4; }
.d-node-a { fill: var(--doc-bg); stroke: var(--doc-accent); stroke-width: 1.4; }
.d-arrow { fill: none; stroke: var(--doc-dim); stroke-width: 1.4; stroke-linecap: round; stroke-linejoin: round; }
.d-arrow-head { fill: var(--doc-dim); }
.d-text { fill: var(--doc-text); font-size: 13px; font-family: ui-monospace, Menlo, monospace; }
.d-label { fill: var(--doc-muted); font-size: 11.5px; }
@media (max-width: 760px) {
  .d-tldr, .d-cols { grid-template-columns: minmax(0, 1fr); }
  .d-kpis, .d-steps { grid-template-columns: repeat(2, minmax(0, 1fr)); }
}`;

/**
 * Renders a sanitized result into the host's open shadow root, reusing the
 * root and replacing its children so every re-read is safe. The app style
 * comes first, the design style second and the author CSS third, so
 * equal-specificity authored declarations win.
 *
 * All are `<style>` elements built in JS, so a future web CSP would need
 * `style-src 'unsafe-inline'` (or a nonce/hash policy) for this surface.
 */
export function adoptIntoHost(host: HTMLElement, result: SanitizeResult): ShadowRoot | null {
  if (result.refused !== null || result.doc === null) return null;
  const root = host.shadowRoot ?? host.attachShadow({ mode: 'open' });
  const nodes: Node[] = [];
  const appStyle = document.createElement('style');
  appStyle.textContent = APP_STYLE;
  nodes.push(appStyle);
  const designStyle = document.createElement('style');
  designStyle.textContent = DESIGN_STYLE;
  nodes.push(designStyle);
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

/** A 2D affine matrix in SVG order: x' = a*x + c*y + e, y' = b*x + d*y + f. */
export interface Matrix2D {
  a: number;
  b: number;
  c: number;
  d: number;
  e: number;
  f: number;
}

export interface BandRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

interface Box2D {
  x: number;
  y: number;
  width: number;
  height: number;
}

function multiplyMatrix(left: Matrix2D, right: Matrix2D): Matrix2D {
  return {
    a: left.a * right.a + left.c * right.b,
    b: left.b * right.a + left.d * right.b,
    c: left.a * right.c + left.c * right.d,
    d: left.b * right.c + left.d * right.d,
    e: left.a * right.e + left.c * right.f + left.e,
    f: left.b * right.e + left.d * right.f + left.f,
  };
}

function invertMatrix(m: Matrix2D): Matrix2D | null {
  const det = m.a * m.d - m.b * m.c;
  if (det === 0 || !Number.isFinite(det)) return null;
  const a = m.d / det;
  const b = -m.b / det;
  const c = -m.c / det;
  const d = m.a / det;
  return { a, b, c, d, e: -(a * m.e + c * m.f), f: -(b * m.e + d * m.f) };
}

function matrixOf(element: Element): Matrix2D | null {
  const svg = element as Element & { getCTM?: () => Matrix2D | DOMMatrix | null };
  if (typeof svg.getCTM !== 'function') return null;
  const m = svg.getCTM();
  if (m === null || m === undefined) return null;
  return { a: m.a, b: m.b, c: m.c, d: m.d, e: m.e, f: m.f };
}

/**
 * Maps a target's bbox through its element-to-root matrix and pads the
 * axis-aligned result; padding stays in root space so a scaled target keeps
 * the same visual band width.
 */
export function bandRectFor(box: Box2D, elementToRoot: Matrix2D, pad = 8): BandRect {
  const corners = [
    [box.x, box.y],
    [box.x + box.width, box.y],
    [box.x, box.y + box.height],
    [box.x + box.width, box.y + box.height],
  ].map(([x, y]) => ({
    x: elementToRoot.a * (x ?? 0) + elementToRoot.c * (y ?? 0) + elementToRoot.e,
    y: elementToRoot.b * (x ?? 0) + elementToRoot.d * (y ?? 0) + elementToRoot.f,
  }));
  const xs = corners.map((p) => p.x);
  const ys = corners.map((p) => p.y);
  const minX = Math.min(...xs);
  const minY = Math.min(...ys);
  return {
    x: minX - pad,
    y: minY - pad,
    width: Math.max(...xs) - minX + 2 * pad,
    height: Math.max(...ys) - minY + 2 * pad,
  };
}

/** The band rect this viewer inserted under each root, so a clear removes
 *  only its own node and leaves any author element carrying the attribute. */
const bands = new WeakMap<ParentNode, Element>();

/**
 * Draws the neutral band behind an SVG target: removes the band it last
 * inserted under `root`, then inserts one rounded rect as the first child of
 * the outermost root `<svg>` (the target itself when it is that root) so it
 * paints behind the target. A non-SVG target, missing or throwing geometry,
 * or a zero-size bbox draws nothing.
 */
export function markSvgBand(root: ParentNode, target: Element | null): void {
  const previous = bands.get(root);
  if (previous !== undefined) {
    previous.remove();
    bands.delete(root);
  }
  if (target === null || !(target instanceof SVGElement)) return;
  let svg: SVGSVGElement | null = target instanceof SVGSVGElement ? target : target.ownerSVGElement;
  while (svg !== null && svg.ownerSVGElement !== null) svg = svg.ownerSVGElement;
  if (svg === null) return;
  const boxed = target as SVGElement & { getBBox?: () => Box2D };
  if (typeof boxed.getBBox !== 'function') return;
  let box: Box2D;
  try {
    box = boxed.getBBox();
  } catch {
    return;
  }
  if (box.width === 0 && box.height === 0) return;
  let elementToRoot: Matrix2D = { a: 1, b: 0, c: 0, d: 1, e: 0, f: 0 };
  if (target !== svg) {
    const rootCtm = matrixOf(svg);
    const elementCtm = matrixOf(target);
    if (rootCtm === null || elementCtm === null) return;
    const inverse = invertMatrix(rootCtm);
    if (inverse === null) return;
    elementToRoot = multiplyMatrix(inverse, elementCtm);
  }
  const rect = bandRectFor(box, elementToRoot, 8);
  const node = svg.ownerDocument.createElementNS(SVG_NS, 'rect');
  node.setAttribute('data-forge-band', '');
  node.setAttribute('x', String(rect.x));
  node.setAttribute('y', String(rect.y));
  node.setAttribute('width', String(rect.width));
  node.setAttribute('height', String(rect.height));
  node.setAttribute('rx', '10');
  // The band's paint is inline and important, like the HTML band: author
  // rules (`svg rect { ... }`) must not stroke or unfill the viewer's mark.
  const over =
    target.closest(':is(.d-tldr, .d-callout, .d-kpi, .d-step, .d-figure, .d-code, details)') !==
    null;
  node.style.setProperty('fill', over ? 'var(--doc-s3)' : 'var(--doc-s2)', 'important');
  node.style.setProperty('stroke', 'none', 'important');
  node.style.setProperty('pointer-events', 'none', 'important');
  node.style.setProperty('opacity', '1', 'important');
  svg.insertBefore(node, svg.firstChild);
  bands.set(root, node);
}

/**
 * Every block that can outgrow the sheet's width; measuring is the client's.
 * An SVG root is not one: its scrollWidth always equals clientWidth, so it
 * never earns the sideways scroll door.
 */
export function wideBlockCandidates(root: ParentNode): Element[] {
  return Array.from(root.querySelectorAll('table, pre'));
}

function isAutoLeaf(el: Element, tag: string): boolean {
  if (LEAF_TAGS.has(tag) || tag === 'a') return true;
  return tag === 'text' && el.namespaceURI === SVG_NS;
}

function nonEmptyString(value: string | null): string | null {
  return value !== null && value.trim() !== '' ? value : null;
}

function nonEmptyAttr(el: Element, name: string): string | null {
  return nonEmptyString(el.getAttribute(name));
}

function hasAnchoredAncestor(el: Element): boolean {
  let parent = el.parentElement;
  while (parent !== null) {
    if (nonEmptyAttr(parent, 'data-anchor') !== null) return true;
    parent = parent.parentElement;
  }
  return false;
}

function ancestorAnchorValue(el: Element): string | null {
  let parent = el.parentElement;
  while (parent !== null) {
    const value = nonEmptyAttr(parent, 'data-anchor');
    if (value !== null) return value;
    parent = parent.parentElement;
  }
  return null;
}

function segmentOf(el: Element): string {
  const tag = el.localName.toLowerCase();
  const id = nonEmptyAttr(el, 'id');
  if (id !== null) return `${tag}#${id}`;
  const anchor = nonEmptyAttr(el, 'data-anchor');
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
    const dataAnchor = nonEmptyAttr(el, 'data-anchor');
    const id = nonEmptyAttr(el, 'id');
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

/** The target whose element contains the node (for a selection inside it), or null. */
export function targetForNode(
  targets: readonly HtmlTarget[],
  node: Node | null,
): HtmlTarget | null {
  let el: Element | null =
    node === null
      ? null
      : node.nodeType === Node.TEXT_NODE
        ? node.parentElement
        : node instanceof Element
          ? node
          : null;
  while (el !== null) {
    const hit = targets.find((target) => target.element === el);
    if (hit !== undefined) return hit;
    el = el.parentElement;
  }
  return null;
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
  // The wire record gains `html` in the protocol-61 client half; read it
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

export type HtmlTargetResolution =
  | { kind: 'matched'; target: HtmlTarget }
  | { kind: 'tied'; targets: readonly HtmlTarget[] }
  | { kind: 'missing' };

/**
 * Resolves an anchor against candidates a caller already narrowed by key or
 * quote. One candidate matches outright; several are scored by the shared
 * three-signal scorer (prefix, suffix and occurrence against the whole
 * target stream, each cut to PREFIX_CHARS) and only a unique highest score
 * wins. Equal highest scores report every tied candidate as `tied` rather
 * than picking the first: placement marks the thread stale, while an open
 * composer keeps its current target instead of closing or moving to an
 * arbitrary candidate. A null anchor has no context to score, so the first
 * candidate matches.
 */
export function resolveHtmlTarget(
  targets: readonly HtmlTarget[],
  candidates: readonly HtmlTarget[],
  anchor: HtmlAnchor | null,
): HtmlTargetResolution {
  const first = candidates[0];
  if (first === undefined) return { kind: 'missing' };
  if (candidates.length === 1 || anchor === null) return { kind: 'matched', target: first };
  let highest = -1;
  let best: HtmlTarget | null = null;
  let top: HtmlTarget[] = [];
  for (const candidate of candidates) {
    const score = candidateScore(targets, candidate, anchor);
    if (score > highest) {
      highest = score;
      best = candidate;
      top = [candidate];
    } else if (score === highest) {
      best = null;
      top.push(candidate);
    }
  }
  if (best !== null) return { kind: 'matched', target: best };
  return { kind: 'tied', targets: top };
}

/**
 * Places each HTML thread against the rendered targets: a non-null stored
 * key matches only an equal non-null key, and several targets carrying the
 * same key are resolved by the same prefix, suffix and occurrence scorer
 * with the same unique-highest rule; otherwise quote candidates are scored
 * by prefix, suffix and occurrence, and only a unique highest score places.
 * Everything else stays stale with its reason.
 */
export function placeHtmlThreads(
  threads: readonly ReviewThreadRecord[],
  targets: readonly HtmlTarget[],
): HtmlPlacement[] {
  return threads.map((thread) => {
    const html = htmlAnchorOf(thread);
    if (html === null) return staleAt(thread, 'no HTML anchor on this thread');
    const storedKey = nonEmptyString(html.key);
    if (storedKey !== null) {
      const keyed = targets.filter((target) => target.key !== null && target.key === storedKey);
      if (keyed.length === 1) {
        const only = keyed[0];
        if (only !== undefined) return placedAt(thread, only.ordinal);
      } else if (keyed.length > 1) {
        const resolution = resolveHtmlTarget(targets, keyed, html);
        if (resolution.kind === 'matched') return placedAt(thread, resolution.target.ordinal);
        if (resolution.kind === 'missing') return staleAt(thread, 'text not found');
        return staleAt(thread, `matches ${keyed.length} places`);
      }
    }
    const candidates = targets.filter((target) => target.quote === html.quote);
    const resolution = resolveHtmlTarget(targets, candidates, html);
    if (resolution.kind === 'matched') return placedAt(thread, resolution.target.ordinal);
    if (resolution.kind === 'missing') return staleAt(thread, 'text not found');
    return staleAt(thread, `matches ${candidates.length} places`);
  });
}
