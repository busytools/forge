// @vitest-environment jsdom
import { readFileSync } from 'node:fs';

import { afterEach, describe, expect, it } from 'vitest';

import { repoPath } from '../repo';
import type { ReviewThreadRecord } from '../session/wire';
import {
  DESIGN_STYLE,
  adoptIntoHost,
  bandRectFor,
  captureAnchor,
  collectTargets,
  markSvgBand,
  placeHtmlThreads,
  resolveHtmlTarget,
  sanitizeDocument,
  styleSafe,
  targetForNode,
  wideBlockCandidates,
} from './html';
import type { BandRect, Matrix2D } from './html';
import type { HtmlAnchor, HtmlTarget, SanitizeResult } from './html-types';

function docOf(result: SanitizeResult): Document {
  if (result.doc === null) {
    throw new Error(`expected a drawn document (refused: ${result.refused ?? 'none'})`);
  }
  return result.doc;
}

function bodyOf(result: SanitizeResult): HTMLElement {
  return docOf(result).body;
}

function expectClean(result: SanitizeResult): void {
  expect(result.refused).toBeNull();
  expect(result.stripped).toBe(false);
  expect(result.reasons).toEqual([]);
}

interface AttackCase {
  name: string;
  source: string;
  selector: string;
  attr?: string;
  rawPayload?: string;
  reason: string;
  extraReasons?: string[];
  alsoAbsent?: string[];
  css?: (css: string) => void;
}

const ATTACKS: AttackCase[] = [
  {
    name: 'script element',
    source: '<script>alert(1)</script>',
    selector: 'script',
    reason: 'scripts removed',
  },
  {
    name: 'onerror handler',
    source: '<img src=x onerror=alert(1)>',
    selector: 'img',
    attr: 'onerror',
    reason: 'scripts removed',
    extraReasons: ['relative asset blocked'],
  },
  {
    name: 'javascript href',
    source: '<a href="javascript:alert(1)">go</a>',
    selector: 'a',
    attr: 'href',
    reason: 'active content removed',
  },
  {
    name: 'vbscript href',
    source: '<a href="vbscript:msgbox(1)">go</a>',
    selector: 'a',
    attr: 'href',
    reason: 'active content removed',
  },
  {
    name: 'data text html href',
    source: '<a href="data:text/html,<b>x</b>">go</a>',
    selector: 'a',
    attr: 'href',
    reason: 'active content removed',
  },
  {
    name: 'svg script',
    source: '<svg><script>alert(1)</script></svg>',
    selector: 'script',
    reason: 'scripts removed',
  },
  {
    name: 'svg foreignObject',
    source: '<svg><foreignObject><div>x</div></foreignObject></svg>',
    selector: 'foreignObject',
    reason: 'active content removed',
  },
  {
    name: 'svg use',
    source: '<svg><use href="http://example.com/x.svg#id"/></svg>',
    selector: 'use',
    reason: 'active content removed',
  },
  {
    name: 'svg image',
    source: '<svg><image href="http://example.com/a.png"/></svg>',
    selector: 'image',
    reason: 'active content removed',
  },
  {
    name: 'iframe',
    source: '<iframe src="http://x"></iframe>',
    selector: 'iframe',
    reason: 'active content removed',
  },
  {
    name: 'object',
    source: '<object></object>',
    selector: 'object',
    reason: 'active content removed',
  },
  {
    name: 'embed',
    source: '<embed src="x">',
    selector: 'embed',
    reason: 'active content removed',
  },
  {
    name: 'form controls',
    source: '<form><input><button>Send</button></form>',
    selector: 'form',
    alsoAbsent: ['input', 'button'],
    reason: 'active content removed',
  },
  {
    name: 'link',
    source: '<link rel="stylesheet" href="http://x/a.css">',
    selector: 'link',
    reason: 'active content removed',
  },
  {
    name: 'base',
    source: '<base href="http://x/">',
    selector: 'base',
    reason: 'active content removed',
  },
  {
    name: 'meta refresh',
    source: '<meta http-equiv="refresh" content="0;url=http://x">',
    selector: 'meta',
    reason: 'active content removed',
  },
  {
    name: 'template',
    source: '<template><img src=x onerror=alert(1)></template>',
    selector: 'template',
    reason: 'active content removed',
  },
  {
    name: 'style import',
    source: '<style>@import url(http://x);</style>',
    selector: 'style',
    rawPayload: '@import',
    reason: 'active content removed',
    css: (css) => {
      expect(css).not.toMatch(/@import/i);
      expect(css).not.toContain('http');
    },
  },
  {
    name: 'style import and url uppercase',
    source: '<style>@IMPORT "x"; .a{URL(http://x)}</style>',
    selector: 'style',
    rawPayload: '@IMPORT',
    reason: 'active content removed',
    extraReasons: ['remote fetch blocked'],
    css: (css) => {
      expect(css).not.toMatch(/@import/i);
      expect(css).not.toMatch(/url\s*\(/i);
      expect(css).not.toContain('http');
    },
  },
  {
    name: 'style url',
    source: '<style>.a{background:url(http://x)}</style>',
    selector: 'style',
    rawPayload: 'url(http://x)',
    reason: 'remote fetch blocked',
    css: (css) => {
      expect(css).not.toMatch(/url\s*\(/i);
      expect(css).not.toContain('http');
    },
  },
  {
    name: 'style escaped import',
    source: '<style>@\\69mport "x";</style>',
    selector: 'style',
    rawPayload: '@\\69mport',
    reason: 'active content removed',
    css: (css) => {
      expect(css).toBe('');
    },
  },
  {
    name: 'style escaped url',
    source: '<style>.a{background:u\\72l(http://x)}</style>',
    selector: 'style',
    rawPayload: 'u\\72l(http://x)',
    reason: 'remote fetch blocked',
    css: (css) => {
      expect(css).toBe('');
    },
  },
  {
    name: 'style escaped url with trailing space',
    source: '<style>.a{background:\\75 rl(http://x)}</style>',
    selector: 'style',
    rawPayload: '\\75 rl(http://x)',
    reason: 'remote fetch blocked',
    css: (css) => {
      expect(css).toBe('');
    },
  },
  {
    name: 'style image set',
    source: '<style>.a{background:image-set("http://x" 1x)}</style>',
    selector: 'style',
    rawPayload: 'image-set(',
    reason: 'remote fetch blocked',
    css: (css) => {
      expect(css).toBe('');
    },
  },
  {
    name: 'svg escaped fill url',
    source: '<svg><rect fill="\\75 rl(http://x)"/></svg>',
    selector: 'rect',
    attr: 'fill',
    reason: 'remote fetch blocked',
  },
  {
    name: 'svg escaped fill url without space',
    source: '<svg><rect fill="u\\72l(http://x)"/></svg>',
    selector: 'rect',
    attr: 'fill',
    reason: 'remote fetch blocked',
  },
  {
    name: 'svg gradient href remote',
    source: '<svg><linearGradient id="g" href="//evil.example/g.svg#x"></linearGradient></svg>',
    selector: 'linearGradient',
    attr: 'href',
    reason: 'remote fetch blocked',
  },
  {
    name: 'svg fill url',
    source: '<svg><rect fill="url(http://x/a#g)"/></svg>',
    selector: 'rect',
    attr: 'fill',
    reason: 'remote fetch blocked',
  },
  {
    name: 'svg fill URL uppercase',
    source: '<svg><rect fill="URL(http://x/a#g)"/></svg>',
    selector: 'rect',
    attr: 'fill',
    reason: 'remote fetch blocked',
  },
  {
    name: 'remote image',
    source: '<img src="http://example.com/a.png">',
    selector: 'img',
    attr: 'src',
    reason: 'remote fetch blocked',
  },
  {
    name: 'relative image',
    source: '<img src="relative.png">',
    selector: 'img',
    attr: 'src',
    reason: 'relative asset blocked',
  },
  {
    name: 'protocol-relative link',
    source: '<a href="//evil.example/x">x</a>',
    selector: 'a',
    attr: 'href',
    reason: 'remote fetch blocked',
  },
];

const COMMENT_MERGED_AT_RULES: Array<{ css: string; reason: string }> = [
  { css: '@import/**/url("data:text/css;base64,AAAA");', reason: 'active content removed' },
  { css: '@import/**/url(data:text/css;base64,AAAA);', reason: 'active content removed' },
  { css: '@font-face/**/x{font-family:x}', reason: 'remote fetch blocked' },
  { css: '@namespace/**/url(data:text/css;base64,AAAA);', reason: 'active content removed' },
  { css: '@IMPORT/**/url(data:text/css;base64,AAAA);', reason: 'active content removed' },
  { css: '@\\69mport/**/url(data:text/css;base64,AAAA);', reason: 'active content removed' },
];

function rawHasBanned(source: string, c: AttackCase): boolean {
  const raw = new DOMParser().parseFromString(source, 'text/html');
  const el = raw.querySelector(c.selector);
  if (el === null) return false;
  if (c.attr !== undefined) return el.getAttribute(c.attr) !== null;
  if (c.selector === 'style') {
    if (c.rawPayload === undefined) return false;
    return (el.textContent ?? '').includes(c.rawPayload);
  }
  return true;
}

describe('the HTML sanitizer', () => {
  it('strips every attack in the corpus with a reason', () => {
    for (const c of ATTACKS) {
      const result = sanitizeDocument(c.source, 'html');
      expect(result.refused, c.name).toBeNull();
      const doc = docOf(result);
      const el = doc.querySelector(c.selector);
      if (c.attr === undefined) {
        expect(el, c.name).toBeNull();
      } else {
        expect(el, c.name).not.toBeNull();
        expect(el?.getAttribute(c.attr), c.name).toBeNull();
      }
      for (const extra of c.alsoAbsent ?? []) {
        expect(doc.querySelector(extra), `${c.name} ${extra}`).toBeNull();
      }
      expect(result.stripped, c.name).toBe(true);
      expect(result.reasons, c.name).toContain(c.reason);
      for (const extra of c.extraReasons ?? []) {
        expect(result.reasons, c.name).toContain(extra);
      }
      c.css?.(result.css);
    }
  });

  /**
   * **The corpus is a real negative control**, invoked over the same table:
   * parsed raw, every entry still carries the banned node or attribute the
   * sanitizer is asserted to remove above - so a corpus that quietly stopped
   * containing its attack would fail here first.
   */
  it('the_corpus_fails_without_the_sanitizer', () => {
    for (const c of ATTACKS) {
      expect(rawHasBanned(c.source, c), c.name).toBe(true);
      for (const extra of c.alsoAbsent ?? []) {
        const raw = new DOMParser().parseFromString(c.source, 'text/html');
        expect(raw.querySelector(extra), `${c.name} ${extra}`).not.toBeNull();
      }
    }
  });

  it('sends a benign sentinel through the same filter beside an attack', () => {
    const result = sanitizeDocument(
      '<p data-anchor="sentinel">kept</p><script>alert(1)</script>',
      'html',
    );
    const doc = docOf(result);
    expect(doc.querySelector('[data-anchor="sentinel"]')?.textContent).toBe('kept');
    expect(doc.querySelector('script')).toBeNull();
    expect(result.stripped).toBe(true);
    expect(result.reasons).toContain('scripts removed');
  });

  it('removes inert links without a notice', () => {
    const sources = [
      '<a href="other.html">x</a>',
      '<a href="#top">x</a>',
      '<a href="data:image/png;base64,iVBORw0KGgo=">x</a>',
    ];
    for (const source of sources) {
      const result = sanitizeDocument(source, 'html');
      expectClean(result);
      const a = docOf(result).querySelector('a');
      expect(a, source).not.toBeNull();
      expect(a?.getAttribute('href'), source).toBeNull();
      expect(a?.textContent, source).toBe('x');
    }
  });

  it('keeps inline SVG shapes, attributes and SVG titles', () => {
    const shapes = sanitizeDocument(
      '<svg viewBox="0 0 20 20"><polyline points="0,0 5,5 10,0"></polyline><circle cx="5" cy="5" r="4"></circle><path d="M0 0 L10 10"></path></svg>',
      'html',
    );
    expectClean(shapes);
    const svg = bodyOf(shapes).querySelector('svg');
    expect(svg?.getAttribute('viewBox')).toBe('0 0 20 20');
    expect(bodyOf(shapes).querySelector('polyline')?.getAttribute('points')).toBe('0,0 5,5 10,0');
    expect(bodyOf(shapes).querySelector('circle')?.getAttribute('r')).toBe('4');

    const titled = sanitizeDocument(
      '<svg><title>Chart title</title><rect width="4" height="4"></rect></svg>',
      'html',
    );
    expectClean(titled);
    expect(bodyOf(titled).querySelector('title')?.textContent).toBe('Chart title');
  });

  it('keeps benign SVG presentation and HTML attributes clean', () => {
    const result = sanitizeDocument(
      '<article><p lang="en" dir="ltr" data-note="kept">Text</p>' +
        '<time datetime="2026-01-01">Jan 1</time>' +
        '<blockquote cite="https://example.com/src">Quote</blockquote>' +
        '<svg viewBox="0 0 40 20" preserveAspectRatio="xMidYMid meet" version="1.1">' +
        '<defs><linearGradient id="g" gradientUnits="userSpaceOnUse" gradientTransform="rotate(45)" spreadMethod="pad">' +
        '<stop offset="0" stop-color="#fff" stop-opacity="1"></stop></linearGradient>' +
        '<marker id="m" markerWidth="4" markerHeight="4" refX="2" refY="2" orient="auto"><path d="M0 0 L4 2 L0 4"></path></marker>' +
        '<pattern id="p" patternUnits="userSpaceOnUse" patternContentUnits="userSpaceOnUse"><rect width="2" height="2"></rect></pattern></defs>' +
        '<rect width="10" height="10" fill="url(#g)" clip-path="url(#c)" mask="url(#m2)" filter="url(#f)" stroke-opacity="0.5" stroke-miterlimit="4" pathLength="10"></rect>' +
        '<text x="1" y="15" font-family="serif" font-weight="600" font-style="italic" dx="1" dy="0" letter-spacing="1" text-decoration="underline" rotate="0" visibility="visible">hi</text>' +
        '</svg></article>',
      'html',
    );
    expectClean(result);
    const body = bodyOf(result);
    expect(body.querySelector('p')?.getAttribute('lang')).toBe('en');
    expect(body.querySelector('p')?.getAttribute('dir')).toBe('ltr');
    expect(body.querySelector('p')?.getAttribute('data-note')).toBe('kept');
    expect(body.querySelector('time')?.getAttribute('datetime')).toBe('2026-01-01');
    expect(body.querySelector('blockquote')?.getAttribute('cite')).toBe('https://example.com/src');
    expect(body.querySelector('svg')?.getAttribute('preserveAspectRatio')).toBe('xMidYMid meet');
    expect(body.querySelector('stop')?.getAttribute('offset')).toBe('0');
    expect(body.querySelector('stop')?.getAttribute('stop-color')).toBe('#fff');
    expect(body.querySelector('stop')?.getAttribute('stop-opacity')).toBe('1');
    expect(body.querySelector('linearGradient')?.getAttribute('gradientUnits')).toBe(
      'userSpaceOnUse',
    );
    expect(body.querySelector('linearGradient')?.getAttribute('spreadMethod')).toBe('pad');
    expect(body.querySelector('marker')?.getAttribute('markerWidth')).toBe('4');
    expect(body.querySelector('pattern')?.getAttribute('patternUnits')).toBe('userSpaceOnUse');
    const shape = body.querySelector('svg > rect');
    expect(shape?.getAttribute('clip-path')).toBe('url(#c)');
    expect(shape?.getAttribute('mask')).toBe('url(#m2)');
    expect(shape?.getAttribute('filter')).toBe('url(#f)');
    expect(shape?.getAttribute('stroke-miterlimit')).toBe('4');
    expect(body.querySelector('text')?.getAttribute('font-weight')).toBe('600');
    expect(body.querySelector('text')?.getAttribute('font-family')).toBe('serif');
    expect(body.querySelector('text')?.getAttribute('dx')).toBe('1');
  });

  it('classifies ordinary disallowed removals separately from active content', () => {
    const unsupported = sanitizeDocument(
      '<div foo="bar" contenteditable="true"><marquee>hi</marquee></div>',
      'html',
    );
    expect(unsupported.stripped).toBe(true);
    expect(unsupported.reasons).toContain('unsupported markup removed');
    expect(unsupported.reasons).not.toContain('active content removed');
    const div = bodyOf(unsupported).querySelector('div');
    expect(div?.getAttribute('foo')).toBeNull();
    expect(div?.getAttribute('contenteditable')).toBeNull();
    expect(bodyOf(unsupported).querySelector('marquee')).toBeNull();
    expect(bodyOf(unsupported).textContent).toContain('hi');

    const script = sanitizeDocument(
      '<article><p>ok</p><script>alert(1)</script></article>',
      'html',
    );
    expect(script.reasons).toContain('scripts removed');
    expect(script.reasons).not.toContain('unsupported markup removed');

    const iframe = sanitizeDocument('<iframe src="http://x"></iframe>', 'html');
    expect(iframe.reasons).toContain('active content removed');
    expect(iframe.reasons).not.toContain('unsupported markup removed');

    const form = sanitizeDocument('<form><input><button>Send</button></form>', 'html');
    expect(form.reasons).toContain('active content removed');
    expect(form.reasons).not.toContain('unsupported markup removed');

    const styleAttr = sanitizeDocument('<p style="color:red">x</p>', 'html');
    expect(styleAttr.stripped).toBe(true);
    expect(styleAttr.reasons).toContain('active content removed');
    expect(styleAttr.reasons).not.toContain('unsupported markup removed');
    expect(bodyOf(styleAttr).querySelector('p')?.getAttribute('style')).toBeNull();
  });

  it('treats author comments as benign and removes them without a notice', () => {
    const result = sanitizeDocument(
      '<article><p>kept</p><!-- note --><p data-anchor="after">next</p></article>',
      'html',
    );
    expectClean(result);
    const article = bodyOf(result).querySelector('article');
    expect(article?.textContent).toBe('keptnext');
    expect(Array.from(article?.childNodes ?? []).some((node) => node.nodeType === 8)).toBe(false);

    const script = sanitizeDocument(
      '<article><p>ok</p><script>alert(1)</script></article>',
      'html',
    );
    expect(script.reasons).toContain('scripts removed');
    const iframe = sanitizeDocument('<iframe src="http://x"></iframe>', 'html');
    expect(iframe.reasons).toContain('active content removed');
    const handler = sanitizeDocument('<img src="x" onerror="alert(1)">', 'html');
    expect(handler.reasons).toContain('scripts removed');
  });

  it('keeps tables, details and summary', () => {
    const result = sanitizeDocument(
      '<table><thead><tr><th colspan="2">Head</th></tr></thead><tbody><tr><td>A</td><td>B</td></tr></tbody></table><details open><summary>More</summary><p>Body</p></details>',
      'html',
    );
    expectClean(result);
    const body = bodyOf(result);
    expect(body.querySelector('table th')?.getAttribute('colspan')).toBe('2');
    expect(body.querySelector('details')?.hasAttribute('open')).toBe(true);
    expect(body.querySelector('summary')?.textContent).toBe('More');
    expect(body.querySelector('details p')?.textContent).toBe('Body');
  });

  it('keeps a base64 data image', () => {
    const result = sanitizeDocument(
      '<img src="data:image/png;base64,iVBORw0KGgo=" alt="dot">',
      'html',
    );
    expectClean(result);
    const img = bodyOf(result).querySelector('img');
    expect(img?.getAttribute('src')).toBe('data:image/png;base64,iVBORw0KGgo=');
    expect(img?.getAttribute('alt')).toBe('dot');
  });

  it('keeps parameterised base64 data images and classifies rejected data sources', () => {
    const sources = [
      'data:image/png;charset=utf-8;base64,iVBORw0KGgo=',
      'data:image/jpeg;charset=utf-8;base64,AAAA',
      'data:image/gif;name=dot;base64,AAAA',
      'data:image/webp;charset=utf-8;base64,AAAA',
      'data:image/svg+xml;charset=utf-8;base64,AAAA',
    ];
    for (const src of sources) {
      const result = sanitizeDocument(`<img src="${src}" alt="dot">`, 'html');
      expectClean(result);
      const img = bodyOf(result).querySelector('img');
      expect(img?.getAttribute('src'), src).toBe(src);
      expect(img?.getAttribute('alt'), src).toBe('dot');
    }

    const active = sanitizeDocument('<img src="data:text/html,<b>x</b>" alt="x">', 'html');
    const activeImg = bodyOf(active).querySelector('img');
    expect(activeImg).not.toBeNull();
    expect(activeImg?.getAttribute('src')).toBeNull();
    expect(active.stripped).toBe(true);
    expect(active.reasons).toContain('active content removed');
    expect(active.reasons).not.toContain('relative asset blocked');

    const unadmitted = sanitizeDocument('<img src="data:image/bmp;base64,AAAA" alt="x">', 'html');
    expect(bodyOf(unadmitted).querySelector('img')?.getAttribute('src')).toBeNull();
    expect(unadmitted.stripped).toBe(true);
    expect(unadmitted.reasons).toContain('active content removed');
    expect(unadmitted.reasons).not.toContain('relative asset blocked');

    const relative = sanitizeDocument('<img src="relative.png" alt="x">', 'html');
    expect(bodyOf(relative).querySelector('img')?.getAttribute('src')).toBeNull();
    expect(relative.stripped).toBe(true);
    expect(relative.reasons).toContain('relative asset blocked');
  });

  it('keeps an absolute https link and sets target and rel', () => {
    const without = sanitizeDocument('<a href="https://example.com/x">site</a>', 'html');
    expectClean(without);
    const plain = bodyOf(without).querySelector('a');
    expect(plain?.getAttribute('href')).toBe('https://example.com/x');
    expect(plain?.getAttribute('target')).toBe('_blank');
    expect(plain?.getAttribute('rel')).toBe('noopener noreferrer');

    const withAttrs = sanitizeDocument(
      '<a href="https://example.com/x" target="_blank" rel="noopener noreferrer">site</a>',
      'html',
    );
    expectClean(withAttrs);
    const kept = bodyOf(withAttrs).querySelector('a');
    expect(kept?.getAttribute('href')).toBe('https://example.com/x');
    expect(kept?.getAttribute('target')).toBe('_blank');
    expect(kept?.getAttribute('rel')).toBe('noopener noreferrer');
  });

  it('keeps plain CSS in the result css without a notice', () => {
    const result = sanitizeDocument(
      '<style>.note { color: rgb(1, 2, 3); }</style><p class="note">Hi</p>',
      'html',
    );
    expectClean(result);
    expect(result.css).toContain('.note { color: rgb(1, 2, 3); }');
    expect(docOf(result).querySelector('style')).toBeNull();
    expect(bodyOf(result).querySelector('p.note')?.textContent).toBe('Hi');
  });

  it('does not lift CSS out of a removed noscript', () => {
    const result = sanitizeDocument(
      '<noscript><style>.note{color:blue}</style></noscript><p class="note">hi</p>',
      'html',
    );
    expect(result.css).not.toContain('.note{color:blue}');
    expect(bodyOf(result).querySelector('noscript')).toBeNull();
  });

  it('keeps benign attributes and CSS strings that merely contain url(', () => {
    const link = sanitizeDocument('<a href="https://example.com/search?q=url(foo)">x</a>', 'html');
    expectClean(link);
    const a = bodyOf(link).querySelector('a');
    expect(a?.getAttribute('href')).toBe('https://example.com/search?q=url(foo)');
    expect(a?.getAttribute('target')).toBe('_blank');

    const titled = sanitizeDocument(
      '<p title="call url(foo)" aria-label="url(foo)" class="url(cls)" id="url(id)" data-anchor="url(anchor)">x</p>',
      'html',
    );
    expectClean(titled);
    const p = bodyOf(titled).querySelector('p');
    expect(p?.getAttribute('title')).toBe('call url(foo)');
    expect(p?.getAttribute('aria-label')).toBe('url(foo)');
    expect(p?.getAttribute('data-anchor')).toBe('url(anchor)');

    const image = sanitizeDocument(
      '<img src="data:image/png;base64,iVBORw0KGgo=" alt="url(foo)">',
      'html',
    );
    expectClean(image);
    expect(bodyOf(image).querySelector('img')?.getAttribute('alt')).toBe('url(foo)');

    const styled = sanitizeDocument(
      '<style>.a::before { content: "url(http://x)"; }</style><p class="a">x</p>',
      'html',
    );
    expectClean(styled);
    expect(styled.css).toContain('content: "url(http://x)"');
  });

  it('keeps the shipped document template body with no author CSS', () => {
    const template = readFileSync(
      repoPath('crates/forge-skills/src/skills/forge-document/references/document-template.html'),
      'utf8',
    );
    const result = sanitizeDocument(template, 'html');
    expect(result.refused).toBeNull();
    expect(result.stripped).toBe(false);
    expect(result.reasons).toEqual([]);
    expect(result.css).toBe('');
    const body = bodyOf(result);
    expect(body.querySelector('article.d-doc[data-anchor="document"]')).not.toBeNull();
    expect(body.querySelector('.d-tldr .d-facts')).not.toBeNull();
    expect(body.querySelector('figure[data-anchor="figure"] svg')).not.toBeNull();
    expect(body.querySelector('table.d-table')).not.toBeNull();
  });

  it('keeps the template d-* classes through sanitization', () => {
    const template = readFileSync(
      repoPath('crates/forge-skills/src/skills/forge-document/references/document-template.html'),
      'utf8',
    );
    const body = bodyOf(sanitizeDocument(template, 'html'));
    for (const selector of [
      '.d-claim',
      '.d-callout',
      '.d-step',
      '.d-kpi',
      '.d-node',
      '.d-table',
      '.d-code',
    ]) {
      expect(body.querySelector(selector), selector).not.toBeNull();
    }
  });

  it('drops the author style block when it targets the host or shadow parts', () => {
    const cases = [
      '<style>:host { color: red; } .a { color: blue; }</style>',
      '<style>:host-context(.dark) { color: red; }</style>',
      '<style>x::part(button) { color: red; }</style>',
      '<style>::slotted(p) { color: red; }</style>',
      '<style>:\\68ost { color: red; }</style>',
    ];
    for (const source of cases) {
      const result = sanitizeDocument(source, 'html');
      expect(result.stripped, source).toBe(true);
      expect(result.reasons, source).toContain('active content removed');
      expect(result.css, source).toBe('');
    }
  });

  it('drops the author style block when a comment splits a host or part selector', () => {
    const cases = [
      '<style>:/*x*/host { color: red; } .a { color: blue; }</style>',
      '<style>::/*x*/part(button) { color: red; }</style>',
      '<style>:/*x*/host-context(.dark) { color: red; }</style>',
      '<style>::/*x*/slotted(p) { color: red; }</style>',
      '<style>:/*a*//*b*/host { color: red; }</style>',
      // The browser tokenizes `:ho` and `st` as separate idents across the
      // comment, so this is not :host; deleting comments in the scan view
      // turns it into :host and drops it conservatively.
      '<style>:/*x*/ho/*y*/st { color: red; }</style>',
    ];
    for (const source of cases) {
      const result = sanitizeDocument(source, 'html');
      expect(result.stripped, source).toBe(true);
      expect(result.reasons, source).toContain('active content removed');
      expect(result.css, source).toBe('');
    }
  });

  it('drops the author style block when CDO/CDC tokens precede a host selector', () => {
    const cases = [
      '<style><!--:host{position:fixed;inset:0;contain:none;z-index:99999}</style>',
      '<style><!--:host-context(body){position:fixed;inset:0;contain:none;z-index:99999}</style>',
      '<style>-->:host{position:fixed;inset:0;contain:none;z-index:99999}</style>',
      '<style>::/*x*/part(button){color:red}</style>',
      '<style>/**/<!--:host{position:fixed;inset:0;contain:none;z-index:99999}</style>',
      '<style><!--:\\68 ost{position:fixed;inset:0;contain:none;z-index:99999}</style>',
      '<style>\\3c !--:host{position:fixed;inset:0;contain:none;z-index:99999}</style>',
    ];
    for (const source of cases) {
      const result = sanitizeDocument(source, 'html');
      expect(result.stripped, source).toBe(true);
      expect(result.reasons, source).toContain('active content removed');
      expect(result.css, source).toBe('');
    }
  });

  it('drops styles whose unquoted url harbors a quote before a host selector', () => {
    const cases = [
      '<style>url(#a"){}:host{position:fixed;inset:0;contain:none;z-index:99999}</style>',
      "<style>url(#a'){}:host{position:fixed;inset:0;contain:none;z-index:99999}</style>",
      '<style>url(#a"){}:host-context(body){position:fixed;inset:0;contain:none;z-index:99999}</style>',
      "<style>url(#a'){}:host-context(body){position:fixed;inset:0;contain:none;z-index:99999}</style>",
      '<style>@media all{:host{position:fixed;inset:0;contain:none;z-index:99999}}</style>',
      '<style>@media all{url(#a"){}:host{position:fixed;inset:0;contain:none;z-index:99999}}</style>',
      '<style>@media all{\\75 rl(#a"){}:host{position:fixed;inset:0;contain:none;z-index:99999}}</style>',
    ];
    for (const source of cases) {
      const result = sanitizeDocument(source, 'html');
      expect(result.stripped, source).toBe(true);
      expect(result.reasons, source).toContain('active content removed');
      expect(result.css, source).toBe('');
    }
  });

  it('treats raw quotes, parens and whitespace in unquoted url targets as bad urls', () => {
    const cases = [
      '<style>.a{background:url(#a")}</style>',
      "<style>.a{background:url(#a')}</style>",
      '<style>.a{background:url(#a(b)}</style>',
      '<style>.a{background:url(#a b)}</style>',
      '<style>.a{background:url(http://x\\)y)}</style>',
    ];
    for (const source of cases) {
      const result = sanitizeDocument(source, 'html');
      expect(result.stripped, source).toBe(true);
      expect(result.reasons, source).toContain('remote fetch blocked');
      expect(result.css, source).toBe('');
    }
  });

  it('lets malformed HTML parse without throwing or refusing', () => {
    const result = sanitizeDocument('<div><p>unclosed', 'html');
    expect(result.refused).toBeNull();
    expect(result.stripped).toBe(false);
    expect(bodyOf(result).textContent).toContain('unclosed');
  });

  it('drops the whole author style block for escaped and hidden-fetch CSS', () => {
    const cases: Array<{ source: string; reason: string }> = [
      { source: '<style>@\\69mport "x";</style>', reason: 'active content removed' },
      {
        source: '<style>@\\66ont-face { font-family: x; }</style>',
        reason: 'remote fetch blocked',
      },
      { source: '<style>@namespace svg url(http://x);</style>', reason: 'active content removed' },
      {
        source: '<style>.a { background: u\\72l(http://x); }</style>',
        reason: 'remote fetch blocked',
      },
      {
        source: '<style>.a { background: \\75 rl(http://x); }</style>',
        reason: 'remote fetch blocked',
      },
      {
        source: '<style>.a { background: url(/*c*/ http://x); }</style>',
        reason: 'remote fetch blocked',
      },
      {
        source: '<style>.a { background: url("http://x"); }</style>',
        reason: 'remote fetch blocked',
      },
      {
        source: '<style>.a { background: image-set("http://x" 1x); }</style>',
        reason: 'remote fetch blocked',
      },
      {
        source: '<style>.a { background: -webkit-image-set(url(http://x) 1x); }</style>',
        reason: 'remote fetch blocked',
      },
      {
        source: '<style>.a { background: image(http://x); }</style>',
        reason: 'remote fetch blocked',
      },
      { source: '<style>@font-face { src: local(x); }</style>', reason: 'remote fetch blocked' },
    ];
    for (const { source, reason } of cases) {
      const result = sanitizeDocument(source, 'html');
      expect(result.stripped, source).toBe(true);
      expect(result.reasons, source).toContain(reason);
      expect(result.css, source).toBe('');
    }
  });

  it('drops the author style block for src() functions in CSS and SVG', () => {
    const htmlCases = [
      '<style>.a { background: src("http://x/a.png"); }</style>',
      '<style>.b { background: src(http://x/b.png); }</style>',
    ];
    for (const source of htmlCases) {
      const result = sanitizeDocument(source, 'html');
      expect(result.stripped, source).toBe(true);
      expect(result.reasons, source).toContain('remote fetch blocked');
      expect(result.css, source).toBe('');
    }

    const svg = sanitizeDocument(
      '<svg xmlns="http://www.w3.org/2000/svg"><style>.a{fill:src(http://x/c.svg#i)}</style><rect class="a"/></svg>',
      'svg',
    );
    expect(svg.stripped).toBe(true);
    expect(svg.reasons).toContain('remote fetch blocked');
    expect(svg.css).toBe('');
  });

  it('drops at-rules whose keyword a comment hides from the boundary check', () => {
    for (const { css, reason } of COMMENT_MERGED_AT_RULES) {
      const source = `<style>${css}</style><p>x</p>`;
      const result = sanitizeDocument(source, 'html');
      expect(result.stripped, css).toBe(true);
      expect(result.reasons, css).toContain(reason);
      expect(result.css, css).toBe('');
    }

    const benign = sanitizeDocument(
      '<style>/* @import url(data:text/css;base64,AAAA) */ .a { content: "@import url(x)"; }</style><p>ok</p>',
      'html',
    );
    expectClean(benign);
    expect(benign.css).toContain('/* @import url(data:text/css;base64,AAAA) */');
  });

  it('drops CSS strings terminated by raw newlines or carrying escaped newlines', () => {
    for (const nl of ['\n', '\r', '\f']) {
      const source = `<style>.a { content: "x${nl}; background-image: url(http://evil.example/p.png); " }</style>`;
      const result = sanitizeDocument(source, 'html');
      expect(result.stripped, JSON.stringify(nl)).toBe(true);
      expect(result.reasons, JSON.stringify(nl)).toContain('remote fetch blocked');
      expect(result.css, JSON.stringify(nl)).toBe('');
    }
    for (const hex of ['a', 'd', 'c']) {
      const escapedNewline = sanitizeDocument(
        `<style>.a { content: "x\\${hex} ; background-image: url(http://evil.example/p.png); " }</style>`,
        'html',
      );
      expect(escapedNewline.stripped, hex).toBe(true);
      expect(escapedNewline.reasons, hex).toContain('active content removed');
      expect(escapedNewline.css, hex).toBe('');
    }
    const hostBreakout = sanitizeDocument(
      '<style>.a { content: "x\\a ; }\n:host { position: fixed; inset: 0; contain: none; z-index: 99999; } /* "</style>',
      'html',
    );
    expect(hostBreakout.stripped).toBe(true);
    expect(hostBreakout.reasons).toContain('active content removed');
    expect(hostBreakout.css).toBe('');

    // Isolate each rule: the escaped newline alone, and a host selector
    // reached after a string terminated by a raw newline.
    const escapedNewline = sanitizeDocument('<style>.a { content: "x\\a ; } /* "</style>', 'html');
    expect(escapedNewline.stripped).toBe(true);
    expect(escapedNewline.reasons).toContain('active content removed');
    expect(escapedNewline.css).toBe('');

    const hostSelector = sanitizeDocument(
      '<style>.a { content: "x ; }\n:host { position: fixed; inset: 0; contain: none; z-index: 99999; } /* "</style>',
      'html',
    );
    expect(hostSelector.stripped).toBe(true);
    expect(hostSelector.reasons).toContain('active content removed');
    expect(hostSelector.css).toBe('');
  });

  it('keeps benign CSS strings with escaped quotes or hex escapes', () => {
    const cases = [
      '<style>.a { content: "\\"q\\""; }</style>',
      '<style>.a { content: "x\\6a y"; }</style>',
    ];
    for (const source of cases) {
      const authored = /<style>([\s\S]*)<\/style>/.exec(source)?.[1] ?? '';
      const result = sanitizeDocument(source, 'html');
      expectClean(result);
      expect(result.css, source).toBe(authored);
      expect(result.css, source).not.toMatch(/[\n\r\f]/);
    }
  });

  it('drops CSS with a decoded literal backslash in a string or outside it', () => {
    const cases = [
      '<style>.a { content: "\\\\"; }</style>',
      '<style>.a { color: \\\\red; }</style>',
    ];
    for (const source of cases) {
      const result = sanitizeDocument(source, 'html');
      expect(result.stripped, source).toBe(true);
      expect(result.reasons, source).toContain('active content removed');
      expect(result.css, source).toBe('');
    }
  });

  it('drops escaped comment delimiters that hide active CSS', () => {
    const cases = [
      '<style>\\2f\\2a " \\2a\\2f @import url(http://evil.example/x.css);</style>',
      '<style>\\2f\\2a " \\2a\\2f .a { background-image: url(http://evil.example/p.png); }</style>',
      '<style>\\2f\\2a " \\2a\\2f :host { contain: none; position: fixed; inset: 0; z-index: 99999; }</style>',
    ];
    for (const source of cases) {
      const result = sanitizeDocument(source, 'html');
      expect(result.stripped, source).toBe(true);
      expect(result.reasons, source).toContain('active content removed');
      expect(result.css, source).toBe('');
    }
  });

  it('returns clean author CSS unchanged with comments and comment-like strings', () => {
    const commented = sanitizeDocument(
      '<style>/* build note */ .a { color: red; }</style>',
      'html',
    );
    expectClean(commented);
    expect(commented.css).toContain('/* build note */');
    expect(commented.css).toContain('.a { color: red; }');

    const stringed = sanitizeDocument(
      '<style>.a::before { content: "/* not a comment */"; }</style>',
      'html',
    );
    expectClean(stringed);
    expect(stringed.css).not.toBe('');
    expect(stringed.css).toContain('/* not a comment */');
  });

  it('checks raw non-anchor hrefs for a leading fragment and rejects escaped hashes', () => {
    const escaped = sanitizeDocument(
      '<svg><linearGradient id="g" href="\\23 x"></linearGradient><rect fill="url(#g)"/></svg>',
      'html',
    );
    const grad = bodyOf(escaped).querySelector('linearGradient');
    expect(grad).not.toBeNull();
    expect(grad?.getAttribute('href')).toBeNull();
    expect(escaped.stripped).toBe(true);
    expect(escaped.reasons).toContain('remote fetch blocked');

    const local = sanitizeDocument(
      '<svg><linearGradient id="g" href="#g"></linearGradient><rect fill="url(#g)"/></svg>',
      'html',
    );
    expectClean(local);
    expect(bodyOf(local).querySelector('linearGradient')?.getAttribute('href')).toBe('#g');
  });

  it('keeps local xlink:href fragment references and drops remote ones', () => {
    const localHtml = sanitizeDocument(
      '<svg><defs><linearGradient id="g" xlink:href="#h"></linearGradient></defs><rect width="4" height="4" fill="url(#g)"/></svg>',
      'html',
    );
    expectClean(localHtml);
    expect(bodyOf(localHtml).querySelector('linearGradient')?.getAttribute('xlink:href')).toBe(
      '#h',
    );

    const localSvg = sanitizeDocument(
      '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink">' +
        '<defs><linearGradient id="g" xlink:href="#h"/></defs>' +
        '<rect width="4" height="4" fill="url(#g)"/></svg>',
      'svg',
    );
    expectClean(localSvg);
    expect(bodyOf(localSvg).querySelector('linearGradient')?.getAttribute('xlink:href')).toBe('#h');

    const remoteHtml = sanitizeDocument(
      '<svg><defs><linearGradient id="g" xlink:href="//evil.example/g.svg#x"></linearGradient>' +
        '<pattern id="p" xlink:href="other.svg#pt"></pattern></defs></svg>',
      'html',
    );
    expect(
      bodyOf(remoteHtml).querySelector('linearGradient')?.getAttribute('xlink:href'),
    ).toBeNull();
    expect(bodyOf(remoteHtml).querySelector('pattern')?.getAttribute('xlink:href')).toBeNull();
    expect(remoteHtml.stripped).toBe(true);
    expect(remoteHtml.reasons).toContain('remote fetch blocked');

    const remoteSvg = sanitizeDocument(
      '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink">' +
        '<defs><linearGradient id="g" xlink:href="http://example.com/g.svg#x"/></defs></svg>',
      'svg',
    );
    expect(
      bodyOf(remoteSvg).querySelector('linearGradient')?.getAttribute('xlink:href'),
    ).toBeNull();
    expect(remoteSvg.stripped).toBe(true);
    expect(remoteSvg.reasons).toContain('remote fetch blocked');
  });

  it('applies anchor rules to an SVG anchor xlink:href', () => {
    const keptSvg = sanitizeDocument(
      '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink">' +
        '<a xlink:href="https://example.com/x"><text x="1" y="8">site</text></a></svg>',
      'svg',
    );
    expectClean(keptSvg);
    const keptLink = bodyOf(keptSvg).querySelector('a');
    expect(keptLink?.getAttribute('xlink:href')).toBe('https://example.com/x');
    expect(keptLink?.getAttribute('target')).toBe('_blank');
    expect(keptLink?.getAttribute('rel')).toBe('noopener noreferrer');

    const remote = sanitizeDocument(
      '<svg><a xlink:href="//evil.example/x"><text>go</text></a></svg>',
      'html',
    );
    expect(bodyOf(remote).querySelector('a')?.getAttribute('xlink:href')).toBeNull();
    expect(remote.stripped).toBe(true);
    expect(remote.reasons).toContain('remote fetch blocked');

    const relative = sanitizeDocument(
      '<svg><a xlink:href="other.svg"><text>go</text></a></svg>',
      'html',
    );
    expectClean(relative);
    expect(bodyOf(relative).querySelector('a')?.getAttribute('xlink:href')).toBeNull();
  });

  it('removes escaped SVG presentation attributes and non-anchor remote hrefs', () => {
    const escapedFill = sanitizeDocument('<svg><rect fill="u\\72l(http://x)"/></svg>', 'html');
    const rect = bodyOf(escapedFill).querySelector('rect');
    expect(rect).not.toBeNull();
    expect(rect?.getAttribute('fill')).toBeNull();
    expect(escapedFill.stripped).toBe(true);
    expect(escapedFill.reasons).toContain('remote fetch blocked');

    const gradient = sanitizeDocument(
      '<svg><defs><linearGradient id="g" href="//evil.example/x.svg#y"></linearGradient></defs><rect fill="url(#g)"/></svg>',
      'html',
    );
    const grad = bodyOf(gradient).querySelector('linearGradient');
    expect(grad).not.toBeNull();
    expect(grad?.getAttribute('href')).toBeNull();
    expect(gradient.stripped).toBe(true);
    expect(gradient.reasons).toContain('remote fetch blocked');
    expect(bodyOf(gradient).querySelector('rect')?.getAttribute('fill')).toBe('url(#g)');

    const active = sanitizeDocument('<svg><rect fill="url(javascript:alert(1))"/></svg>', 'html');
    expect(bodyOf(active).querySelector('rect')?.getAttribute('fill')).toBeNull();
    expect(active.reasons).toContain('active content removed');
  });

  it('treats comments inside an unquoted url() as URL text', () => {
    const cssCases = [
      '<style>.a{background:url(/*x*/data:image/png;base64,AA)}</style>',
      '<style>.b{background:url(/*c*/#g)}</style>',
    ];
    for (const source of cssCases) {
      const result = sanitizeDocument(source, 'html');
      expect(result.stripped, source).toBe(true);
      expect(result.reasons, source).toContain('remote fetch blocked');
      expect(result.css, source).toBe('');
    }

    const attr = sanitizeDocument('<svg><rect fill="url(/*x*/#g)"/></svg>', 'html');
    expect(bodyOf(attr).querySelector('rect')).not.toBeNull();
    expect(bodyOf(attr).querySelector('rect')?.getAttribute('fill')).toBeNull();
    expect(attr.stripped).toBe(true);
    expect(attr.reasons).toContain('remote fetch blocked');
  });

  it('keeps local fragment url(#id) references in SVG attributes and CSS', () => {
    const svg = sanitizeDocument(
      '<svg><defs><linearGradient id="grad"></linearGradient></defs><rect fill="url(#grad)" stroke="url( #grad )"/></svg>',
      'html',
    );
    expectClean(svg);
    const rect = bodyOf(svg).querySelector('rect');
    expect(rect?.getAttribute('fill')).toBe('url(#grad)');
    expect(rect?.getAttribute('stroke')).toBe('url( #grad )');

    const styled = sanitizeDocument(
      '<style>.a { fill: url(#grad); }</style><svg><path class="a" d="M0 0"/></svg>',
      'html',
    );
    expectClean(styled);
    expect(styled.css).toContain('fill: url(#grad);');
  });

  it('keeps a base64 image data URL in CSS without a notice', () => {
    const result = sanitizeDocument(
      '<style>.a { background: url(data:image/png;base64,iVBORw0KGgo=); }</style><p class="a">x</p>',
      'html',
    );
    expectClean(result);
    expect(result.css).toContain('url(data:image/png;base64,iVBORw0KGgo=)');
  });

  it('does not treat Unicode-space-padded url targets as data or fragment refs', () => {
    const nbsp = ' ';
    const bom = '﻿';
    const cssCases = [
      `<style>.a{background:url("${nbsp}data:image/png;base64,AA")}</style>`,
      `<style>.b{background:url(${nbsp}data:image/png;base64,BB)}</style>`,
      `<style>.c{background:url("${nbsp}#g")}</style>`,
      `<style>.d{background:url("${bom}data:image/png;base64,CC")}</style>`,
    ];
    for (const source of cssCases) {
      const result = sanitizeDocument(source, 'html');
      expect(result.stripped, source).toBe(true);
      expect(result.reasons, source).toContain('remote fetch blocked');
      expect(result.css, source).toBe('');
    }

    const attr = sanitizeDocument(`<svg><rect fill="url('${nbsp}#g')"/></svg>`, 'html');
    expect(bodyOf(attr).querySelector('rect')).not.toBeNull();
    expect(bodyOf(attr).querySelector('rect')?.getAttribute('fill')).toBeNull();
    expect(attr.stripped).toBe(true);
    expect(attr.reasons).toContain('remote fetch blocked');

    // DOMPurify rewrites each attribute value after its own trim before
    // guardUrls runs, so the padded value never reaches the browser padded.
    const img = sanitizeDocument(`<img src="${nbsp}data:image/png;base64,AA" alt="dot">`, 'html');
    expect(img.stripped).toBe(false);
    const imgEl = bodyOf(img).querySelector('img');
    expect(imgEl).not.toBeNull();
    expect(imgEl?.getAttribute('src')).toBe('data:image/png;base64,AA');

    const link = sanitizeDocument(`<a href="${nbsp}https://example.com/x">site</a>`, 'html');
    expect(link.stripped).toBe(false);
    const a = bodyOf(link).querySelector('a');
    expect(a?.getAttribute('href')).toBe('https://example.com/x');
    expect(a?.getAttribute('target')).toBe('_blank');
    expect(a?.getAttribute('rel')).toBe('noopener noreferrer');
    expect(a?.textContent).toBe('site');
  });
});

describe('the SVG parse and refusals', () => {
  it('refuses an SVG document that cannot be parsed', () => {
    const result = sanitizeDocument('<svg><rect></svg>', 'svg');
    expect(result.doc).toBeNull();
    expect(result.css).toBe('');
    expect(result.stripped).toBe(false);
    expect(result.reasons).toEqual([]);
    expect(result.refused).toBe('This .svg document could not be parsed, so it cannot be drawn.');

    // A raw form feed is not legal XML, so the document is refused before any
    // style is read.
    const formFeed = sanitizeDocument(
      '<svg xmlns="http://www.w3.org/2000/svg">' +
        '<style>.a { content: "x\f; background-image: url(http://evil.example/p.png); " }</style>' +
        '<rect class="a"/></svg>',
      'svg',
    );
    expect(formFeed.doc).toBeNull();
    expect(formFeed.stripped).toBe(false);
    expect(formFeed.css).toBe('');
    expect(formFeed.refused).toBe('This .svg document could not be parsed, so it cannot be drawn.');
  });

  it('refuses an SVG document with no svg root', () => {
    const result = sanitizeDocument('<html><body><p>hi</p></body></html>', 'svg');
    expect(result.doc).toBeNull();
    expect(result.refused).toBe('This .svg document has no <svg> root, so it cannot be drawn.');
  });

  it('renders a parsed SVG as one svg root in the body', () => {
    const result = sanitizeDocument(
      '<svg viewBox="0 0 10 10"><rect width="4" height="4"></rect></svg>',
      'svg',
    );
    expect(result.refused).toBeNull();
    expect(result.stripped).toBe(false);
    expect(result.reasons).toEqual([]);
    const body = bodyOf(result);
    expect(body.children.length).toBe(1);
    expect(body.firstElementChild?.localName).toBe('svg');
  });

  it('normalizes prefixed SVG elements so the tree draws cleanly', () => {
    const result = sanitizeDocument(
      '<svg:svg xmlns:svg="http://www.w3.org/2000/svg" viewBox="0 0 10 10">' +
        '<svg:defs><svg:linearGradient id="g" xlink:href="#h" xmlns:xlink="http://www.w3.org/1999/xlink"/></svg:defs>' +
        '<svg:g fill="#f00"><svg:rect width="4" height="4"/><svg:circle cx="5" cy="5" r="2"/></svg:g></svg:svg>',
      'svg',
    );
    expectClean(result);
    const body = bodyOf(result);
    expect(body.querySelector('svg rect')?.getAttribute('width')).toBe('4');
    expect(body.querySelector('svg g')?.getAttribute('fill')).toBe('#f00');
    expect(body.querySelector('circle')?.getAttribute('r')).toBe('2');
    expect(body.querySelector('linearGradient')?.getAttribute('xlink:href')).toBe('#h');
  });

  it('keeps the allowlist for foreign prefixed elements inside a prefixed root', () => {
    const result = sanitizeDocument(
      '<svg:svg xmlns:svg="http://www.w3.org/2000/svg" xmlns:x="urn:x">' +
        '<x:script>alert(1)</x:script><x:iframe src="http://x"></x:iframe>' +
        '<svg:rect width="4" height="4"/></svg:svg>',
      'svg',
    );
    expect(result.refused).toBeNull();
    const body = bodyOf(result);
    expect(body.querySelector('script')).toBeNull();
    expect(body.querySelector('iframe')).toBeNull();
    expect(body.querySelector('svg rect')).not.toBeNull();
    expect(result.stripped).toBe(true);
    expect(result.reasons).toContain('scripts removed');
    expect(result.reasons).toContain('active content removed');
  });

  it('keeps a standalone SVG namespace declaration without a notice', () => {
    const result = sanitizeDocument(
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 4 4"><rect width="4" height="4"></rect></svg>',
      'svg',
    );
    expect(result.refused).toBeNull();
    expect(result.stripped).toBe(false);
    expect(result.reasons).toEqual([]);
    expect(bodyOf(result).querySelector('svg rect')).not.toBeNull();
  });
});

interface SvgAttackCase {
  name: string;
  source: string;
  selector: string;
  attr?: string;
  reason: string;
  css?: (css: string) => void;
}

const SVG_ATTACKS: SvgAttackCase[] = [
  {
    name: 'svg script with xmlns',
    source: '<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>',
    selector: 'script',
    reason: 'scripts removed',
  },
  {
    name: 'svg script without xmlns',
    source: '<svg><script>alert(1)</script></svg>',
    selector: 'script',
    reason: 'scripts removed',
  },
  {
    name: 'svg onload handler',
    source:
      '<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)"><rect width="1" height="1"/></svg>',
    selector: 'svg',
    attr: 'onload',
    reason: 'scripts removed',
  },
  {
    name: 'svg foreignObject',
    source:
      '<svg xmlns="http://www.w3.org/2000/svg"><foreignObject><div>x</div></foreignObject></svg>',
    selector: 'foreignObject',
    reason: 'active content removed',
  },
  {
    name: 'svg image href',
    source:
      '<svg xmlns="http://www.w3.org/2000/svg"><image href="http://example.com/a.png"/></svg>',
    selector: 'image',
    reason: 'active content removed',
  },
  {
    name: 'svg use href',
    source:
      '<svg xmlns="http://www.w3.org/2000/svg"><use href="http://example.com/x.svg#id"/></svg>',
    selector: 'use',
    reason: 'active content removed',
  },
  {
    name: 'svg style remote url',
    source:
      '<svg xmlns="http://www.w3.org/2000/svg"><style>.a{fill:url(http://x)}</style><rect class="a"/></svg>',
    selector: 'style',
    reason: 'remote fetch blocked',
    css: (css) => {
      expect(css).toBe('');
    },
  },
  {
    name: 'svg escaped fill url',
    source: '<svg xmlns="http://www.w3.org/2000/svg"><rect fill="u\\72l(http://x)"/></svg>',
    selector: 'rect',
    attr: 'fill',
    reason: 'remote fetch blocked',
  },
];

function rawSvgHasBanned(source: string, c: SvgAttackCase): boolean {
  const raw = new DOMParser().parseFromString(source, 'image/svg+xml');
  if (raw.getElementsByTagName('parsererror').length > 0) return false;
  const el = raw.querySelector(c.selector);
  if (el === null) return false;
  if (c.attr !== undefined) return el.getAttribute(c.attr) !== null;
  return true;
}

describe('the SVG sanitizer corpus', () => {
  it('strips every SVG attack with a reason', () => {
    for (const c of SVG_ATTACKS) {
      const result = sanitizeDocument(c.source, 'svg');
      expect(result.refused, c.name).toBeNull();
      const doc = docOf(result);
      const el = doc.querySelector(c.selector);
      if (c.attr === undefined) {
        expect(el, c.name).toBeNull();
      } else {
        expect(el, c.name).not.toBeNull();
        expect(el?.getAttribute(c.attr), c.name).toBeNull();
      }
      expect(result.stripped, c.name).toBe(true);
      expect(result.reasons, c.name).toContain(c.reason);
      c.css?.(result.css);
    }
  });

  it('the SVG corpus fails with a bare DOMParser', () => {
    for (const c of SVG_ATTACKS) {
      expect(rawSvgHasBanned(c.source, c), c.name).toBe(true);
    }
  });

  it('classifies an author body element removed from an SVG document', () => {
    const result = sanitizeDocument(
      '<svg xmlns="http://www.w3.org/2000/svg"><body onload="alert(1)"><rect width="4" height="4"/></body></svg>',
      'svg',
    );
    expect(result.refused).toBeNull();
    expect(result.stripped).toBe(true);
    expect(result.reasons).toContain('unsupported markup removed');
    expect(bodyOf(result).querySelector('svg body')).toBeNull();
    expect(bodyOf(result).querySelector('svg')).not.toBeNull();
  });

  it('skips only the structural HTML body wrapper', () => {
    expectClean(sanitizeDocument('<article><p>kept</p></article>', 'html'));

    const handler = sanitizeDocument(
      '<html><body onload="alert(1)"><p>kept</p></body></html>',
      'html',
    );
    expect(handler.stripped).toBe(true);
    expect(handler.reasons).toContain('scripts removed');
    expect(bodyOf(handler).querySelector('p')?.textContent).toBe('kept');
  });

  it('treats SVG comments and processing instructions as benign', () => {
    const result = sanitizeDocument(
      '<svg xmlns="http://www.w3.org/2000/svg"><!-- note --><?pi keep?><rect width="4" height="4"/></svg>',
      'svg',
    );
    expectClean(result);
    const svg = bodyOf(result).querySelector('svg');
    expect(svg?.querySelector('rect')?.getAttribute('width')).toBe('4');
    expect(
      Array.from(svg?.childNodes ?? []).some(
        (node) => node.nodeType === 4 || node.nodeType === 7 || node.nodeType === 8,
      ),
    ).toBe(false);
  });

  it('keeps benign SVG content clean', () => {
    const result = sanitizeDocument(
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><defs><linearGradient id="g"></linearGradient></defs><rect width="4" height="4" fill="url(#g)"/><text x="1" y="5">Hi</text></svg>',
      'svg',
    );
    expectClean(result);
    expect(bodyOf(result).querySelector('svg rect')?.getAttribute('fill')).toBe('url(#g)');
  });
});

/**
 * Splits a stylesheet into the preludes of its qualified rules. At-rule
 * preludes (`@media` and the like) are skipped, while blocks they wrap are
 * walked so the qualified rules inside them are still reported.
 */
function qualifiedRulePreludes(css: string): string[] {
  const preludes: string[] = [];
  let i = 0;
  const skipTrivia = (): void => {
    while (i < css.length) {
      const ch = css[i] ?? '';
      if (/\s/.test(ch)) {
        i += 1;
        continue;
      }
      if (ch === '/' && css[i + 1] === '*') {
        const close = css.indexOf('*/', i + 2);
        i = close === -1 ? css.length : close + 2;
        continue;
      }
      break;
    }
  };
  const readBlock = (nested: boolean): void => {
    while (i < css.length) {
      skipTrivia();
      if (i >= css.length) return;
      if (css[i] === '}') {
        i += 1;
        if (nested) return;
        continue;
      }
      const start = i;
      while (i < css.length) {
        const ch = css[i] ?? '';
        if (ch === '/' && css[i + 1] === '*') {
          const close = css.indexOf('*/', i + 2);
          i = close === -1 ? css.length : close + 2;
          continue;
        }
        if (ch === '"' || ch === "'") {
          const quote = ch;
          i += 1;
          while (i < css.length && css[i] !== quote) {
            if (css[i] === '\\') i += 1;
            i += 1;
          }
          i += 1;
          continue;
        }
        if (ch === '{' || ch === ';' || ch === '}') break;
        i += 1;
      }
      const prelude = css
        .slice(start, i)
        .replace(/\/\*[\s\S]*?\*\//g, '')
        .trim();
      if (i >= css.length) return;
      const delimiter = css[i];
      if (delimiter === ';') {
        i += 1;
        continue;
      }
      if (delimiter === '}') {
        i += 1;
        if (nested) return;
        continue;
      }
      i += 1;
      if (prelude !== '' && !prelude.startsWith('@')) preludes.push(prelude);
      readBlock(true);
    }
  };
  readBlock(false);
  return preludes;
}

describe('adopting into a shadow host', () => {
  afterEach(() => {
    document.body.replaceChildren();
  });

  it('injects the app tokens before the design style and the author css and imports the content', () => {
    const result = sanitizeDocument(
      '<style>.note { color: rgb(1, 2, 3); }</style><p class="note">Hi</p>',
      'html',
    );
    const host = document.createElement('div');
    document.body.appendChild(host);
    const root = adoptIntoHost(host, result);
    if (root === null) throw new Error('expected a shadow root');

    const styles = Array.from(root.querySelectorAll('style'));
    expect(styles.length).toBe(3);
    const appCss = styles[0]?.textContent ?? '';
    expect(appCss).toContain('--doc-text: var(--text)');
    expect(appCss).toContain('contain: layout paint;');
    expect(appCss).toContain('--doc-muted: var(--muted)');
    expect(appCss).toContain('--doc-line: var(--line)');
    expect(appCss).toContain('--doc-accent: var(--accent)');
    expect(appCss).toContain('--doc-bg: var(--s1)');
    // The band rules are pinned by selector and property, not by one
    // formatted block, so a reflowed stylesheet still satisfies them.
    expect(appCss).toMatch(
      /\[data-forge-active\]\s*\{[^}]*background-color:\s*var\(--doc-s2\)\s*!important/,
    );
    expect(appCss).toMatch(
      /\[data-forge-active\]\s*\{[^}]*box-shadow:\s*0 0 0 4px var\(--doc-s2\)\s*!important/,
    );
    expect(appCss).toMatch(/\[data-forge-active\]\s*\{[^}]*border-radius:\s*8px/);
    expect(appCss).toMatch(
      /\[data-forge-active\]:is\(\.d-tldr,\s*\.d-callout,\s*\.d-kpi,\s*\.d-step,\s*\.d-figure,\s*\.d-code,\s*details\)\s*\{[^}]*background-color:\s*var\(--doc-s3\)\s*!important/,
    );
    expect(appCss).toMatch(
      /\[data-forge-active\]:is\(\.d-tldr,\s*\.d-callout,\s*\.d-kpi,\s*\.d-step,\s*\.d-figure,\s*\.d-code,\s*details\)\s*\{[^}]*box-shadow:\s*0 0 0 4px var\(--doc-s3\)\s*!important/,
    );
    expect(appCss).toMatch(
      /:is\(\.d-tldr,\s*\.d-callout,\s*\.d-kpi,\s*\.d-step,\s*\.d-figure,\s*\.d-code,\s*details\)\s+\[data-forge-active\]\s*\{[^}]*background-color:\s*var\(--doc-s3\)\s*!important/,
    );
    expect(appCss).toMatch(
      /:is\(\.d-tldr,\s*\.d-callout,\s*\.d-kpi,\s*\.d-step,\s*\.d-figure,\s*\.d-code,\s*details\)\s+\[data-forge-active\]\s*\{[^}]*box-shadow:\s*0 0 0 4px var\(--doc-s3\)\s*!important/,
    );
    expect(appCss).toMatch(
      /\[data-forge-active\]:is\(tr,\s*td,\s*th\)\s*\{[^}]*box-shadow:\s*none\s*!important/,
    );
    expect(appCss).toMatch(
      /:is\(\.d-tldr,\s*\.d-callout,\s*\.d-kpi,\s*\.d-step,\s*\.d-figure,\s*\.d-code,\s*details\)\s+\[data-forge-active\]:is\(tr,\s*td,\s*th\)\s*\{[^}]*box-shadow:\s*none\s*!important/,
    );
    const descendantBand = appCss.search(/:is\([^)]*\)\s+\[data-forge-active\]\s*\{/);
    const descendantCell = appCss.search(
      /:is\([^)]*\)\s+\[data-forge-active\]:is\(tr,\s*td,\s*th\)/,
    );
    expect(
      descendantCell,
      'the descendant cell exception is placed after the band rule',
    ).toBeGreaterThan(descendantBand);
    expect(appCss).toMatch(
      /(?:^|\})\s*svg\s+\[data-forge-band\]\s*\{[^}]*fill:\s*var\(--doc-s2\)\s*!important[^}]*stroke:\s*none\s*!important[^}]*pointer-events:\s*none\s*!important/,
    );
    const ancestorBand = /:is\(([^)]*)\)\s+svg\s+\[data-forge-band\]\s*\{([^}]*)\}/.exec(appCss);
    expect(ancestorBand, 'the ancestor-scoped SVG band rule exists').not.toBeNull();
    for (const name of [
      '.d-figure',
      '.d-callout',
      '.d-kpi',
      '.d-step',
      '.d-tldr',
      '.d-code',
      'details',
    ]) {
      expect(ancestorBand?.[1], `${name} scopes the stronger band`).toContain(name);
    }
    expect(ancestorBand?.[2], 'the scoped band takes the s3 fill').toMatch(
      /fill:\s*var\(--doc-s3\)\s*!important/,
    );
    expect(appCss).not.toContain('outline: 2px solid var(--doc-accent)');
    expect(appCss).toMatch(/svg,\s*img,\s*pre,\s*table\s*\{\s*max-width:\s*100%;\s*\}/);
    expect(styles[1]?.textContent).toBe(DESIGN_STYLE);
    expect(styles[2]?.textContent).toBe(result.css);

    const paragraph = root.querySelector('p');
    expect(paragraph?.textContent).toBe('Hi');
    expect(paragraph?.ownerDocument).toBe(document);
    const kids = Array.from(root.children);
    const appStyle = styles[0];
    const designStyle = styles[1];
    const authorStyle = styles[2];
    if (appStyle === undefined || designStyle === undefined || authorStyle === undefined) {
      throw new Error('expected styles');
    }
    expect(kids.indexOf(appStyle)).toBeLessThan(kids.indexOf(designStyle));
    expect(kids.indexOf(designStyle)).toBeLessThan(kids.indexOf(authorStyle));
  });

  it('injects only the app and design styles when there is no author css', () => {
    const result = sanitizeDocument('<p>Plain</p>', 'html');
    expect(result.css).toBe('');
    const host = document.createElement('div');
    document.body.appendChild(host);
    const root = adoptIntoHost(host, result);
    if (root === null) throw new Error('expected a shadow root');

    const styles = Array.from(root.querySelectorAll('style'));
    expect(styles.length).toBe(2);
    expect(styles[0]?.textContent).toContain('--doc-text: var(--text)');
    expect(styles[1]?.textContent).toBe(DESIGN_STYLE);
    const designStyle = styles[1];
    const paragraph = root.querySelector('p');
    if (designStyle === undefined || paragraph === null) throw new Error('expected style and p');
    const kids = Array.from(root.children);
    expect(kids.indexOf(designStyle)).toBeLessThan(kids.indexOf(paragraph));
  });

  it('maps the extended design tokens in the app style', () => {
    const result = sanitizeDocument('<p>Plain</p>', 'html');
    const host = document.createElement('div');
    document.body.appendChild(host);
    const root = adoptIntoHost(host, result);
    if (root === null) throw new Error('expected a shadow root');
    const appCss = root.querySelector('style')?.textContent ?? '';
    for (const token of [
      '--doc-s2: var(--s2)',
      '--doc-s3: var(--s3)',
      '--doc-ctl: var(--ctl)',
      '--doc-dim: var(--dim)',
      '--doc-ok: var(--ok)',
      '--doc-warn: var(--warn)',
      '--doc-bad: var(--bad)',
      '--doc-blue: var(--blue)',
      '--doc-teal: var(--teal)',
      '--doc-violet: var(--violet)',
    ]) {
      expect(appCss, token).toContain(token);
    }
  });

  it('scopes every qualified design rule to a d-* class', () => {
    const preludes = qualifiedRulePreludes(DESIGN_STYLE);
    // The parser must actually see the sheet: the rules count guards a check
    // that silently parsed nothing.
    expect(preludes.length).toBeGreaterThanOrEqual(50);
    expect(preludes).toContain('.d-tldr, .d-cols');
    expect(preludes).toContain('.d-kpi .n');
    for (const prelude of preludes) {
      expect(prelude, prelude).toMatch(/\.d-[a-z0-9-]/);
    }
  });

  it('passes the design style through the author css safety checks', () => {
    const outcome = styleSafe(DESIGN_STYLE);
    expect(outcome.reasons).toEqual([]);
    expect(outcome.css).toBe(DESIGN_STYLE);
  });

  it('places author css after the design style so an author rule on .d-callout wins', () => {
    const result = sanitizeDocument(
      '<style>.d-callout { border-left-color: rgb(1, 2, 3); }</style><div class="d-callout">Note</div>',
      'html',
    );
    expect(result.css).toContain('.d-callout');
    const host = document.createElement('div');
    document.body.appendChild(host);
    const root = adoptIntoHost(host, result);
    if (root === null) throw new Error('expected a shadow root');
    const styles = Array.from(root.querySelectorAll('style'));
    const designIndex = styles.findIndex((style) => style.textContent === DESIGN_STYLE);
    const authorIndex = styles.findIndex((style) => style.textContent === result.css);
    if (designIndex === -1 || authorIndex === -1) {
      throw new Error('expected design and author styles');
    }
    expect(designIndex).toBeLessThan(authorIndex);
    expect(styles[styles.length - 1]?.textContent).toBe(result.css);
  });

  it('re-adopts into the same shadow root and replaces its children', () => {
    const host = document.createElement('div');
    document.body.appendChild(host);
    const first = sanitizeDocument('<p data-anchor="a">One</p>', 'html');
    const root1 = adoptIntoHost(host, first);
    if (root1 === null) throw new Error('expected a shadow root');
    expect(host.shadowRoot).toBe(root1);
    expect(root1.querySelector('p')?.textContent).toBe('One');

    const second = sanitizeDocument('<p data-anchor="b">Two</p>', 'html');
    const root2 = adoptIntoHost(host, second);
    expect(root2).toBe(root1);
    expect(host.shadowRoot).toBe(root1);
    expect(root1.querySelector('p')?.textContent).toBe('Two');
    expect(root1.querySelector('p')?.getAttribute('data-anchor')).toBe('b');
    expect(root1.querySelector('[data-anchor="a"]')).toBeNull();
  });

  it('returns null for a refused document and attaches no shadow root', () => {
    const host = document.createElement('div');
    document.body.appendChild(host);
    const refused = sanitizeDocument('<p>no svg here</p>', 'svg');
    expect(adoptIntoHost(host, refused)).toBeNull();
    expect(host.shadowRoot).toBeNull();
  });

  it('selects wide block candidates inside the host without measuring', () => {
    const result = sanitizeDocument(
      '<table><tr><td>A</td></tr></table><pre>code</pre><svg><rect width="2" height="2"></rect></svg><p>plain</p>',
      'html',
    );
    const host = document.createElement('div');
    document.body.appendChild(host);
    const root = adoptIntoHost(host, result);
    if (root === null) throw new Error('expected a shadow root');
    expect(wideBlockCandidates(root).map((el) => el.localName)).toEqual(['table', 'pre']);
  });

  it('never selects an overflowing-width svg as a wide block candidate', () => {
    const result = sanitizeDocument(
      '<svg width="2000" height="100" viewBox="0 0 2000 100"><rect width="2000" height="100"></rect></svg>',
      'html',
    );
    const host = document.createElement('div');
    document.body.appendChild(host);
    const root = adoptIntoHost(host, result);
    if (root === null) throw new Error('expected a shadow root');
    expect(root.querySelector('svg')).not.toBeNull();
    expect(wideBlockCandidates(root)).toEqual([]);

    const standalone = sanitizeDocument(
      '<svg xmlns="http://www.w3.org/2000/svg" width="2000" height="100"><rect width="2000" height="100"></rect></svg>',
      'svg',
    );
    const host2 = document.createElement('div');
    document.body.appendChild(host2);
    const root2 = adoptIntoHost(host2, standalone);
    if (root2 === null) throw new Error('expected a shadow root');
    expect(root2.querySelector('svg')).not.toBeNull();
    expect(wideBlockCandidates(root2)).toEqual([]);
  });
});

interface StubBox {
  x: number;
  y: number;
  width: number;
  height: number;
}

interface StubMatrix {
  a: number;
  b: number;
  c: number;
  d: number;
  e: number;
  f: number;
}

const BAND_BOX: StubBox = { x: 10, y: 20, width: 100, height: 40 };
const SCALE_2: StubMatrix = { a: 2, b: 0, c: 0, d: 2, e: 0, f: 0 };

function stubBox(element: Element, box: StubBox): void {
  Object.defineProperty(element, 'getBBox', { value: () => box, configurable: true });
}

function stubCtm(element: Element, matrix: StubMatrix | null): void {
  Object.defineProperty(element, 'getCTM', { value: () => matrix, configurable: true });
}

function svgFixture(): { root: HTMLDivElement; svg: SVGSVGElement } {
  const root = document.createElement('div');
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  root.appendChild(svg);
  return { root, svg };
}

function expectBand(svg: Element, expected: BandRect): void {
  const band = svg.firstElementChild;
  expect(svg.firstChild).toBe(band);
  expect(band?.namespaceURI).toBe('http://www.w3.org/2000/svg');
  expect(band?.localName).toBe('rect');
  expect(band?.getAttribute('data-forge-band')).toBe('');
  expect(band?.getAttribute('x')).toBe(String(expected.x));
  expect(band?.getAttribute('y')).toBe(String(expected.y));
  expect(band?.getAttribute('width')).toBe(String(expected.width));
  expect(band?.getAttribute('height')).toBe(String(expected.height));
  expect(band?.getAttribute('rx')).toBe('10');
}

describe('the SVG highlight band', () => {
  it('maps a target bbox through its element-to-root matrix into a band rect', () => {
    const cases: { name: string; matrix: Matrix2D; expected: BandRect }[] = [
      {
        name: 'identity',
        matrix: { a: 1, b: 0, c: 0, d: 1, e: 0, f: 0 },
        expected: { x: 2, y: 12, width: 116, height: 56 },
      },
      {
        name: 'scale 0.5',
        matrix: { a: 0.5, b: 0, c: 0, d: 0.5, e: 0, f: 0 },
        expected: { x: -3, y: 2, width: 66, height: 36 },
      },
      {
        name: 'translate 20,30',
        matrix: { a: 1, b: 0, c: 0, d: 1, e: 20, f: 30 },
        expected: { x: 22, y: 42, width: 116, height: 56 },
      },
    ];
    for (const { name, matrix, expected } of cases) {
      expect(bandRectFor(BAND_BOX, matrix, 8), name).toEqual(expected);
    }
  });

  it('inserts the SVG band as the first child and removes it on clear', () => {
    // (a) text under a scaled root whose CTM equals the root's: identity map.
    {
      const { root, svg } = svgFixture();
      const text = document.createElementNS('http://www.w3.org/2000/svg', 'text');
      svg.appendChild(text);
      stubCtm(svg, SCALE_2);
      stubCtm(text, SCALE_2);
      stubBox(text, BAND_BOX);
      markSvgBand(root, text);
      expectBand(svg, { x: 2, y: 12, width: 116, height: 56 });
    }

    // (b) target CTM differs from the root CTM: elementToRoot is scale 0.5.
    {
      const { root, svg } = svgFixture();
      const text = document.createElementNS('http://www.w3.org/2000/svg', 'text');
      svg.appendChild(text);
      stubCtm(svg, { a: 4, b: 0, c: 0, d: 4, e: 0, f: 0 });
      stubCtm(text, SCALE_2);
      stubBox(text, BAND_BOX);
      markSvgBand(root, text);
      expectBand(svg, { x: -3, y: 2, width: 66, height: 36 });
    }

    // (c) the outermost root svg itself is the target: identity, first child.
    {
      const { root, svg } = svgFixture();
      const child = document.createElementNS('http://www.w3.org/2000/svg', 'rect');
      svg.appendChild(child);
      stubCtm(svg, SCALE_2);
      stubBox(svg, BAND_BOX);
      markSvgBand(root, svg);
      expectBand(svg, { x: 2, y: 12, width: 116, height: 56 });
      expect(svg.children[1]).toBe(child);
    }

    // (d) a nested svg target lands on the outermost root svg.
    {
      const { root, svg } = svgFixture();
      const nested = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
      svg.appendChild(nested);
      stubCtm(svg, { a: 4, b: 0, c: 0, d: 4, e: 0, f: 0 });
      stubCtm(nested, SCALE_2);
      stubBox(nested, BAND_BOX);
      markSvgBand(root, nested);
      expectBand(svg, { x: -3, y: 2, width: 66, height: 36 });
      expect(nested.querySelector('[data-forge-band]')).toBeNull();
    }

    // (e) a zero-bbox target (closed details) draws nothing.
    {
      const { root, svg } = svgFixture();
      const text = document.createElementNS('http://www.w3.org/2000/svg', 'text');
      svg.appendChild(text);
      stubCtm(svg, SCALE_2);
      stubCtm(text, SCALE_2);
      stubBox(text, { x: 0, y: 0, width: 0, height: 0 });
      markSvgBand(root, text);
      expect(root.querySelector('[data-forge-band]')).toBeNull();
      expect(svg.firstElementChild).toBe(text);
    }

    // (f) clearing with a null target removes the band.
    {
      const { root, svg } = svgFixture();
      const text = document.createElementNS('http://www.w3.org/2000/svg', 'text');
      svg.appendChild(text);
      stubCtm(svg, SCALE_2);
      stubCtm(text, SCALE_2);
      stubBox(text, BAND_BOX);
      markSvgBand(root, text);
      expect(root.querySelector('[data-forge-band]')).not.toBeNull();
      markSvgBand(root, null);
      expect(root.querySelector('[data-forge-band]')).toBeNull();
      expect(svg.firstElementChild).toBe(text);
    }
  });

  it('draws no band and clears the old one when the root matrix has no inverse', () => {
    const { root, svg } = svgFixture();
    const text = document.createElementNS('http://www.w3.org/2000/svg', 'text');
    svg.appendChild(text);
    stubCtm(svg, { a: 4, b: 0, c: 0, d: 4, e: 0, f: 0 });
    stubCtm(text, SCALE_2);
    stubBox(text, BAND_BOX);
    markSvgBand(root, text);
    expect(root.querySelector('[data-forge-band]'), 'precondition: a band drew').not.toBeNull();

    stubCtm(svg, { a: 0, b: 0, c: 0, d: 0, e: 0, f: 0 });
    markSvgBand(root, text);
    expect(root.querySelector('[data-forge-band]'), 'a singular root draws no band').toBeNull();
    expect(svg.firstElementChild).toBe(text);
    expect(() => markSvgBand(root, null), 'clearing stays safe').not.toThrow();
    expect(root.querySelector('[data-forge-band]')).toBeNull();
  });

  it('draws no band and does not throw without usable geometry', () => {
    // A target missing getBBox.
    {
      const { root, svg } = svgFixture();
      const text = document.createElementNS('http://www.w3.org/2000/svg', 'text');
      svg.appendChild(text);
      stubCtm(svg, SCALE_2);
      stubCtm(text, SCALE_2);
      Object.defineProperty(text, 'getBBox', { configurable: true, value: undefined });
      expect(() => markSvgBand(root, text), 'a target without getBBox').not.toThrow();
      expect(root.querySelector('[data-forge-band]'), 'no band without getBBox').toBeNull();
      expect(svg.firstElementChild).toBe(text);
    }

    // A target whose getBBox throws.
    {
      const { root, svg } = svgFixture();
      const text = document.createElementNS('http://www.w3.org/2000/svg', 'text');
      svg.appendChild(text);
      stubCtm(svg, SCALE_2);
      stubCtm(text, SCALE_2);
      Object.defineProperty(text, 'getBBox', {
        configurable: true,
        value: () => {
          throw new Error('no geometry');
        },
      });
      expect(() => markSvgBand(root, text), 'a target whose getBBox throws').not.toThrow();
      expect(root.querySelector('[data-forge-band]'), 'no band when getBBox throws').toBeNull();
    }

    // A target whose CTM is null.
    {
      const { root, svg } = svgFixture();
      const text = document.createElementNS('http://www.w3.org/2000/svg', 'text');
      svg.appendChild(text);
      stubCtm(svg, SCALE_2);
      stubCtm(text, null);
      stubBox(text, BAND_BOX);
      expect(() => markSvgBand(root, text), 'a target with null getCTM').not.toThrow();
      expect(root.querySelector('[data-forge-band]'), 'no band with a null target CTM').toBeNull();
    }

    // A root svg whose CTM is null.
    {
      const { root, svg } = svgFixture();
      const text = document.createElementNS('http://www.w3.org/2000/svg', 'text');
      svg.appendChild(text);
      stubCtm(svg, null);
      stubCtm(text, SCALE_2);
      stubBox(text, BAND_BOX);
      expect(() => markSvgBand(root, text), 'a root with null getCTM').not.toThrow();
      expect(root.querySelector('[data-forge-band]'), 'no band with a null root CTM').toBeNull();
    }
  });

  it('marks the band with important inline styles the author CSS cannot override', () => {
    const cases: { name: string; wrap: string; tint: string }[] = [
      { name: 'a plain target', wrap: '', tint: 'var(--doc-s2)' },
      { name: 'a target inside a d-* surface', wrap: 'd-figure', tint: 'var(--doc-s3)' },
    ];
    for (const c of cases) {
      const root = document.createElement('div');
      const holder = c.wrap === '' ? root : document.createElement('div');
      if (holder !== root) {
        holder.className = c.wrap;
        root.appendChild(holder);
      }
      const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
      holder.appendChild(svg);
      const text = document.createElementNS('http://www.w3.org/2000/svg', 'text');
      svg.appendChild(text);
      stubCtm(svg, SCALE_2);
      stubCtm(text, SCALE_2);
      stubBox(text, BAND_BOX);
      markSvgBand(root, text);
      const band = svg.querySelector('[data-forge-band]');
      if (!(band instanceof SVGElement)) throw new Error(`${c.name}: no band inserted`);
      expect(band.style.getPropertyValue('fill'), `${c.name}: the fill tint`).toBe(c.tint);
      expect(band.style.getPropertyPriority('fill'), `${c.name}: fill is important`).toBe(
        'important',
      );
      expect(band.style.getPropertyValue('stroke'), `${c.name}: no author stroke`).toBe('none');
      expect(band.style.getPropertyPriority('stroke'), `${c.name}: stroke is important`).toBe(
        'important',
      );
      expect(
        band.style.getPropertyValue('pointer-events'),
        `${c.name}: the band takes no pointer events`,
      ).toBe('none');
      expect(
        band.style.getPropertyPriority('pointer-events'),
        `${c.name}: pointer-events is important`,
      ).toBe('important');
      expect(band.style.getPropertyValue('opacity'), `${c.name}: opacity stays at one`).toBe('1');
      expect(band.style.getPropertyPriority('opacity'), `${c.name}: opacity is important`).toBe(
        'important',
      );
    }
  });

  it('leaves author nodes carrying the band attribute untouched', () => {
    const { root, svg } = svgFixture();
    const author = document.createElementNS('http://www.w3.org/2000/svg', 'rect');
    author.setAttribute('data-forge-band', '');
    svg.appendChild(author);
    const text = document.createElementNS('http://www.w3.org/2000/svg', 'text');
    svg.appendChild(text);
    stubCtm(svg, SCALE_2);
    stubCtm(text, SCALE_2);
    stubBox(text, BAND_BOX);

    markSvgBand(root, text);
    expect(
      svg.querySelectorAll('[data-forge-band]'),
      'the viewer band and the author node both draw',
    ).toHaveLength(2);
    expect(svg.contains(author), 'the author node stays').toBe(true);

    markSvgBand(root, null);
    expect(svg.contains(author), 'clearing the mark leaves the author node').toBe(true);
    expect(svg.querySelectorAll('[data-forge-band]'), 'only the viewer band goes').toHaveLength(1);
    expect(svg.firstElementChild, 'the author node is first again').toBe(author);
  });

  it('replaces only its own band when the mark moves', () => {
    const { root, svg } = svgFixture();
    const author = document.createElementNS('http://www.w3.org/2000/svg', 'rect');
    author.setAttribute('data-forge-band', '');
    svg.appendChild(author);
    const one = document.createElementNS('http://www.w3.org/2000/svg', 'text');
    const two = document.createElementNS('http://www.w3.org/2000/svg', 'text');
    svg.appendChild(one);
    svg.appendChild(two);
    stubCtm(svg, SCALE_2);
    stubCtm(one, SCALE_2);
    stubCtm(two, SCALE_2);
    stubBox(one, BAND_BOX);
    stubBox(two, BAND_BOX);

    markSvgBand(root, one);
    markSvgBand(root, two);
    expect(
      svg.querySelectorAll('[data-forge-band]'),
      'one viewer band plus the author node',
    ).toHaveLength(2);
    expect(svg.contains(author), 'the author node stays through a move').toBe(true);
  });
});

function targetsOf(source: string): HtmlTarget[] {
  const result = sanitizeDocument(source, 'html');
  const host = document.createElement('div');
  document.body.appendChild(host);
  const root = adoptIntoHost(host, result);
  if (root === null) throw new Error('expected a shadow root');
  return collectTargets(root);
}

function summary(target: HtmlTarget): Omit<HtmlTarget, 'element'> {
  return {
    ordinal: target.ordinal,
    key: target.key,
    quote: target.quote,
    label: target.label,
    path: target.path,
  };
}

describe('collecting HTML targets', () => {
  afterEach(() => {
    document.body.replaceChildren();
  });

  it('numbers data-anchor, id and leaf targets in document order with labels and paths', () => {
    const targets = targetsOf(
      `<div id="sec">
  <h2 id="pricing">Pricing</h2>
  <p data-anchor="p-one">First <b>bold</b> point.</p>
  <p id="pid" data-anchor="panchor">Both</p>
  <p>Plain <em>text</em> here.</p>
  <ul><li>Item one</li></ul>
</div>`,
    );
    expect(targets.map(summary)).toEqual([
      {
        ordinal: 1,
        key: 'sec',
        quote: 'Pricing First bold point. Both Plain text here. Item one',
        label: 'Document · div',
        path: 'div#sec',
      },
      {
        ordinal: 2,
        key: 'pricing',
        quote: 'Pricing',
        label: 'Document · h2',
        path: 'div#sec > h2#pricing',
      },
      {
        ordinal: 3,
        key: 'p-one',
        quote: 'First bold point.',
        label: 'Pricing · p',
        path: 'div#sec > p[data-anchor="p-one"]',
      },
      {
        ordinal: 4,
        key: 'panchor',
        quote: 'Both',
        label: 'Pricing · p',
        path: 'div#sec > p#pid',
      },
      {
        ordinal: 5,
        key: null,
        quote: 'Plain text here.',
        label: 'Pricing · p',
        path: 'div#sec > p:nth-of-type(3)',
      },
      {
        ordinal: 6,
        key: null,
        quote: 'Item one',
        label: 'Pricing · li',
        path: 'div#sec > ul:nth-of-type(1) > li:nth-of-type(1)',
      },
    ]);
  });

  it('suppresses descendant leaf targets under a data-anchor unless they own one', () => {
    const targets = targetsOf(
      `<div data-anchor="outer">
  <p>inner paragraph</p>
  <p data-anchor="owned">Owned text</p>
  <span>plain span</span>
  <h3 data-anchor="inner-heading">Heading</h3>
</div>
<p>after</p>`,
    );
    expect(targets.map((t) => ({ key: t.key, quote: t.quote, path: t.path }))).toEqual([
      {
        key: 'outer',
        quote: 'inner paragraph Owned text plain span Heading',
        path: 'div[data-anchor="outer"]',
      },
      {
        key: 'owned',
        quote: 'Owned text',
        path: 'div[data-anchor="outer"] > p[data-anchor="owned"]',
      },
      {
        key: 'inner-heading',
        quote: 'Heading',
        path: 'div[data-anchor="outer"] > h3[data-anchor="inner-heading"]',
      },
      {
        key: null,
        quote: 'after',
        path: 'p:nth-of-type(1)',
      },
    ]);
    expect(targets[1]?.label).toBe('outer · p');
    expect(targets[3]?.label).toBe('Heading · p');
  });

  it('treats empty or whitespace anchors and ids as absent', () => {
    const targets = targetsOf(
      '<div data-anchor=" " id="  "><p data-anchor="">One</p><p id="   ">Two</p></div>',
    );
    expect(
      targets.map((t) => ({ key: t.key, quote: t.quote, label: t.label, path: t.path })),
    ).toEqual([
      {
        key: null,
        quote: 'One',
        label: 'Document · p',
        path: 'div:nth-of-type(1) > p:nth-of-type(1)',
      },
      {
        key: null,
        quote: 'Two',
        label: 'Document · p',
        path: 'div:nth-of-type(1) > p:nth-of-type(2)',
      },
    ]);
  });

  it('targets SVG text and suppresses it under an anchored group', () => {
    const targets = targetsOf(
      '<svg viewBox="0 0 20 20"><text x="2" y="5">Hello</text><g data-anchor="grp"><text x="2" y="14">Nested</text></g><text data-anchor="t2" x="2" y="18">World</text></svg>',
    );
    expect(targets.map(summary)).toEqual([
      {
        ordinal: 1,
        key: null,
        quote: 'Hello',
        label: 'Document · text',
        path: 'svg:nth-of-type(1) > text:nth-of-type(1)',
      },
      {
        ordinal: 2,
        key: 'grp',
        quote: 'Nested',
        label: 'Document · g',
        path: 'svg:nth-of-type(1) > g[data-anchor="grp"]',
      },
      {
        ordinal: 3,
        key: 't2',
        quote: 'World',
        label: 'Document · text',
        path: 'svg:nth-of-type(1) > text[data-anchor="t2"]',
      },
    ]);
  });
});

describe('capturing HTML anchors', () => {
  afterEach(() => {
    document.body.replaceChildren();
  });

  it('captures prefix, suffix and occurrence from the target stream', () => {
    const targets = targetsOf(
      `<p data-anchor="a">Alpha</p>
<p data-anchor="b">Beta</p>
<p data-anchor="c">Alpha</p>`,
    );
    const [first, second, third] = targets;
    if (first === undefined || second === undefined || third === undefined) {
      throw new Error('expected three targets');
    }
    expect(captureAnchor(first, targets)).toEqual({
      key: 'a',
      quote: 'Alpha',
      prefix: '',
      suffix: ' Beta Alpha',
      occurrence: 1,
      label: 'Document · p',
      path: 'p[data-anchor="a"]',
    });
    expect(captureAnchor(second, targets)).toEqual({
      key: 'b',
      quote: 'Beta',
      prefix: 'Alpha ',
      suffix: ' Alpha',
      occurrence: 1,
      label: 'Document · p',
      path: 'p[data-anchor="b"]',
    });
    expect(captureAnchor(third, targets)).toEqual({
      key: 'c',
      quote: 'Alpha',
      prefix: 'Alpha Beta ',
      suffix: '',
      occurrence: 2,
      label: 'Document · p',
      path: 'p[data-anchor="c"]',
    });
  });

  it('caps prefix and suffix at 32 characters', () => {
    const left = 'x'.repeat(40);
    const right = 'z'.repeat(40);
    const targets = targetsOf(
      `<p data-anchor="x">${left}</p><p data-anchor="y">Y</p><p data-anchor="z">${right}</p>`,
    );
    const middle = targets[1];
    if (middle === undefined) throw new Error('expected the middle target');
    const anchor = captureAnchor(middle, targets);
    expect(anchor.prefix).toBe(`${'x'.repeat(31)} `);
    expect(anchor.suffix).toBe(` ${'z'.repeat(31)}`);
    expect(anchor.prefix.length).toBe(32);
    expect(anchor.suffix.length).toBe(32);
  });
});

function threadOf(anchor: HtmlAnchor | null, line = 1, id = 't1'): ReviewThreadRecord {
  const base: ReviewThreadRecord = {
    id,
    anchor: {
      path: 'doc:/proj/docs/report.html',
      side: 'new',
      line,
      content_hash: '1',
      context: [],
      base_ref: 'doc:/proj/docs/report.html',
    },
    comments: [],
    status: 'open',
    created_at: 'x',
    updated_at: 'x',
    commit: null,
    resolution: null,
    excerpt: null,
  };
  if (anchor === null) return base;
  const anchorRecord: ReviewThreadRecord['anchor'] & { html: HtmlAnchor | null } = {
    ...base.anchor,
    html: anchor,
  };
  return { ...base, anchor: anchorRecord };
}

describe('placing HTML threads', () => {
  afterEach(() => {
    document.body.replaceChildren();
  });

  const ONE_HTML = `<h2 data-anchor="pricing">Pricing</h2>
<p data-anchor="p-one">New text here.</p>`;
  const ONE_ANCHOR: HtmlAnchor = {
    key: 'p-one',
    quote: 'Old text here.',
    prefix: '',
    suffix: '',
    occurrence: 1,
    label: 'Pricing · p',
    path: 'p[data-anchor="p-one"]',
  };

  it('re-attaches on a kept key even when the text changed', () => {
    const targets = targetsOf(ONE_HTML);
    const kept = threadOf(ONE_ANCHOR, 2, 'kept');
    const [placed] = placeHtmlThreads([kept], targets);
    expect(placed).toEqual({ thread: kept, ordinal: 2, movedFrom: null, stale: false, why: '' });
  });

  it('records movedFrom when the ordinal moved', () => {
    const targets = targetsOf(ONE_HTML);
    const moved = threadOf(ONE_ANCHOR, 7, 'moved');
    const [placed] = placeHtmlThreads([moved], targets);
    expect(placed).toEqual({ thread: moved, ordinal: 2, movedFrom: 7, stale: false, why: '' });
  });

  it('falls back to the old quote when the key is dropped', () => {
    const targets = targetsOf(ONE_HTML);
    const changed = targets[1];
    if (changed === undefined) throw new Error('expected the paragraph target');
    const captured = captureAnchor(changed, targets);
    const anchor: HtmlAnchor = { ...captured, key: null };
    const thread = threadOf(anchor, 2);
    const [placed] = placeHtmlThreads([thread], targets);
    expect(placed).toEqual({ thread, ordinal: 2, movedFrom: null, stale: false, why: '' });
  });

  it('treats an empty or whitespace stored key as absent and falls back to quote', () => {
    const targets = targetsOf(ONE_HTML);
    const changed = targets[1];
    if (changed === undefined) throw new Error('expected the paragraph target');
    const captured = captureAnchor(changed, targets);
    for (const key of ['', '   ']) {
      const anchor: HtmlAnchor = { ...captured, key };
      const thread = threadOf(anchor, 2);
      const [placed] = placeHtmlThreads([thread], targets);
      expect(placed, JSON.stringify(key)).toEqual({
        thread,
        ordinal: 2,
        movedFrom: null,
        stale: false,
        why: '',
      });
    }
  });

  const DUPLICATE_KEY_HTML = `<p data-anchor="dup">First paragraph.</p>
<p data-anchor="dup">Second paragraph.</p>`;

  it('scopes a duplicate key to the candidate its quote and context match', () => {
    const targets = targetsOf(DUPLICATE_KEY_HTML);
    const second = targets[1];
    if (second === undefined) throw new Error('expected the second duplicate-key target');
    const captured = captureAnchor(second, targets);
    const thread = threadOf(captured, 2);
    const [placed] = placeHtmlThreads([thread], targets);
    expect(placed).toEqual({ thread, ordinal: 2, movedFrom: null, stale: false, why: '' });
  });

  it('marks a duplicate key with an indistinguishable quote stale with the match count', () => {
    const targets = targetsOf(
      '<p data-anchor="dup">Same text.</p>\n<p data-anchor="dup">Same text.</p>',
    );
    const anchor: HtmlAnchor = {
      key: 'dup',
      quote: 'Same text.',
      prefix: '',
      suffix: '',
      occurrence: 99,
      label: 'Document · p',
      path: 'p[data-anchor="dup"]',
    };
    const thread = threadOf(anchor, 1);
    const [placed] = placeHtmlThreads([thread], targets);
    expect(placed).toEqual({
      thread,
      ordinal: null,
      movedFrom: null,
      stale: true,
      why: 'matches 2 places',
    });
  });

  const DUPLICATE_HTML = `<p data-anchor="first">Intro sentence.</p>
<p data-anchor="target-one">Same text.</p>
<p data-anchor="middle">Middle words here.</p>
<p data-anchor="target-two">Same text.</p>
<p data-anchor="last">Outro words.</p>`;

  it('disambiguates duplicate quotes by prefix, suffix and occurrence', () => {
    const targets = targetsOf(DUPLICATE_HTML);
    const one = targets[1];
    if (one === undefined) throw new Error('expected the first duplicate target');
    const captured = captureAnchor(one, targets);
    const anchor: HtmlAnchor = { ...captured, key: null };
    const thread = threadOf(anchor, 2);
    const [placed] = placeHtmlThreads([thread], targets);
    expect(placed).toEqual({ thread, ordinal: 2, movedFrom: null, stale: false, why: '' });
  });

  it('lets prefix and suffix decide when occurrence ties', () => {
    const targets = targetsOf(DUPLICATE_HTML);
    const second = targets[3];
    if (second === undefined) throw new Error('expected the second duplicate target');
    const captured = captureAnchor(second, targets);
    const anchor: HtmlAnchor = { ...captured, key: null, occurrence: 99 };
    const thread = threadOf(anchor, 4);
    const [placed] = placeHtmlThreads([thread], targets);
    expect(placed).toEqual({ thread, ordinal: 4, movedFrom: null, stale: false, why: '' });
  });

  it('does not bind a keyless anchor to the first keyless target', () => {
    const targets = targetsOf('<p>First unkeyed.</p>\n<p>Second unkeyed.</p>');
    const anchor: HtmlAnchor = {
      key: null,
      quote: 'Second unkeyed.',
      prefix: '',
      suffix: '',
      occurrence: 1,
      label: 'Document · p',
      path: 'p:nth-of-type(2)',
    };
    const thread = threadOf(anchor, 2);
    const [placed] = placeHtmlThreads([thread], targets);
    expect(placed).toEqual({ thread, ordinal: 2, movedFrom: null, stale: false, why: '' });

    const missing: HtmlAnchor = { ...anchor, quote: 'Absent text.' };
    const missingThread = threadOf(missing, 2, 't2');
    const [missingPlacement] = placeHtmlThreads([missingThread], targets);
    expect(missingPlacement).toEqual({
      thread: missingThread,
      ordinal: null,
      movedFrom: null,
      stale: true,
      why: 'text not found',
    });
  });

  it('marks an ambiguous quote stale with the match count', () => {
    const targets = targetsOf(DUPLICATE_HTML);
    const anchor: HtmlAnchor = {
      key: null,
      quote: 'Same text.',
      prefix: '',
      suffix: '',
      occurrence: 99,
      label: 'Document · p',
      path: 'p:nth-of-type(1)',
    };
    const thread = threadOf(anchor, 2);
    const [placed] = placeHtmlThreads([thread], targets);
    expect(placed).toEqual({
      thread,
      ordinal: null,
      movedFrom: null,
      stale: true,
      why: 'matches 2 places',
    });
  });

  it('matches a unique highest score and reports tied candidates as tied', () => {
    const targets = targetsOf(DUPLICATE_HTML);
    const candidates = targets.filter((target) => target.quote === 'Same text.');
    const one = targets[1];
    if (one === undefined) throw new Error('expected the first duplicate target');
    const captured = captureAnchor(one, targets);
    const uniqueAnchor: HtmlAnchor = { ...captured, key: null };
    expect(resolveHtmlTarget(targets, candidates, uniqueAnchor)).toEqual({
      kind: 'matched',
      target: one,
    });

    const tiedAnchor: HtmlAnchor = {
      key: null,
      quote: 'Same text.',
      prefix: '',
      suffix: '',
      occurrence: 99,
      label: 'Document · p',
      path: 'p:nth-of-type(1)',
    };
    const tie = resolveHtmlTarget(targets, candidates, tiedAnchor);
    expect(tie.kind, 'equal highest scores are tied, not resolved to the first').toBe('tied');
    if (tie.kind === 'tied') {
      expect(tie.targets.map((target) => target.ordinal)).toEqual([2, 4]);
    }
    expect(resolveHtmlTarget(targets, [], tiedAnchor)).toEqual({ kind: 'missing' });
    expect(resolveHtmlTarget(targets, [one], tiedAnchor)).toEqual({
      kind: 'matched',
      target: one,
    });
    expect(resolveHtmlTarget(targets, candidates, null)).toEqual({
      kind: 'matched',
      target: candidates[0],
    });
  });

  it('marks a missing quote stale as text not found', () => {
    const targets = targetsOf('<p data-anchor="a">Alpha</p>');
    const anchor: HtmlAnchor = {
      key: null,
      quote: 'Missing text.',
      prefix: '',
      suffix: '',
      occurrence: 1,
      label: 'Document · p',
      path: 'p',
    };
    const thread = threadOf(anchor, 1);
    const [placed] = placeHtmlThreads([thread], targets);
    expect(placed).toEqual({
      thread,
      ordinal: null,
      movedFrom: null,
      stale: true,
      why: 'text not found',
    });
  });

  it('marks a thread with no HTML anchor stale', () => {
    const targets = targetsOf('<p data-anchor="a">Alpha</p>');
    const thread = threadOf(null, 1);
    const [placed] = placeHtmlThreads([thread], targets);
    expect(placed).toEqual({
      thread,
      ordinal: null,
      movedFrom: null,
      stale: true,
      why: 'no HTML anchor on this thread',
    });
  });
});

describe('the selection target and block host helpers', () => {
  afterEach(() => {
    document.body.replaceChildren();
  });

  it('walks from a selection node up through nested inline elements to its target', () => {
    const targets = targetsOf(
      '<article><p data-anchor="p1">Hello <em><strong>world</strong></em></p></article>',
    );
    const paragraph = targets.find((target) => target.key === 'p1');
    expect(paragraph, 'the anchored paragraph is a target').toBeDefined();
    const strong = paragraph?.element.querySelector('strong') ?? null;
    const strongText = strong?.firstChild ?? null;
    expect(strongText, 'the nested inline text exists').not.toBeNull();
    expect(targetForNode(targets, strongText)).toBe(paragraph);
    expect(targetForNode(targets, strong)).toBe(paragraph);
    expect(targetForNode(targets, null)).toBeNull();
    expect(targetForNode(targets, document.createTextNode('outside'))).toBeNull();
  });

  it('returns null for a node outside every target', () => {
    const targets = targetsOf('<article><p data-anchor="p1">One</p><div>loose</div></article>');
    const paragraph = targets.find((target) => target.key === 'p1');
    expect(paragraph, 'the anchored paragraph is a target').toBeDefined();
    const loose = paragraph?.element.parentElement?.querySelector('div')?.firstChild ?? null;
    expect(loose, 'the loose node exists').not.toBeNull();
    expect(targetForNode(targets, loose)).toBeNull();
  });
});
