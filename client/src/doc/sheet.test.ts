import { readFileSync } from 'node:fs';

import { describe, expect, it } from 'vitest';

/**
 * The document route's layout, read off the sheet.
 *
 * **Read off the declarations, not the DOM.** The route's shell, its full-bleed
 * canvas, its margin track and its touch targets are CSS facts; a markup
 * assertion cannot see any of them, and jsdom applies no layout. The drawing
 * beside `docs/book/src/ui/client/document.md` carries the look at 1600 and 430.
 *
 * Comments are stripped first: the patterns below read everything between
 * `}` and `{` as a selector, and the document block's own comments name
 * selectors.
 */
function readable(raw: string): string {
  return raw.replace(/\/\*[\s\S]*?\*\//g, '');
}

const RAW = readFileSync(new URL('../assets/web.css', import.meta.url), 'utf8');
const SHEET = readable(RAW);

/** The document viewer's section alone, from its header to the share sheet. */
function docSection(raw: string): string {
  const start = raw.indexOf('/* ---------- the document viewer ---------- */');
  const end = raw.indexOf('/* ---------- the share sheet ---------- */');
  if (start < 0 || end < 0 || end <= start) throw new Error('the document section was not found');
  return raw.slice(start, end);
}

const DOC = readable(docSection(RAW));

/** Every rule whose selector mentions `fragment`, with its declarations. */
function rulesFor(fragment: string, source = DOC): { selector: string; body: string }[] {
  const escaped = fragment.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const rules = new RegExp(`([^{}]*${escaped}[^{}]*)\\{([^{}]*)\\}`, 'g');
  return [...source.matchAll(rules)].map((hit) => ({
    selector: hit[1] ?? '',
    body: hit[2] ?? '',
  }));
}

/** Every at-rule block with this header, its body read by brace matching. */
function blocks(header: string, source = DOC): string[] {
  const found: string[] = [];
  let from = 0;
  for (;;) {
    const start = source.indexOf(header, from);
    if (start < 0) return found;
    const open = source.indexOf('{', start);
    if (open < 0) return found;
    let depth = 0;
    for (let at = open; at < source.length; at += 1) {
      if (source[at] === '{') depth += 1;
      else if (source[at] === '}') {
        depth -= 1;
        if (depth === 0) {
          found.push(source.slice(open + 1, at));
          from = at + 1;
          break;
        }
      }
    }
    if (from <= open) return found;
  }
}

describe('the document sheet', () => {
  /** **The canvas is full-bleed, not a centred sheet on a desk.** The body
   *  takes the whole width with no border, radius or margin; the padding is
   *  the canvas body's own, and running prose is capped at a reading measure
   *  while structured blocks span the column. */
  it('draws a full-bleed canvas with a reading measure for prose', () => {
    expect(DOC, 'no centred 1400px sheet remains').not.toMatch(/max-width:\s*1400px/);
    const body = rulesFor('.doc-page .doc-canvas .doc-body').find(
      (rule) => rule.selector.trim() === '.doc-page .doc-canvas .doc-body',
    );
    expect(body, 'the canvas body rule exists').toBeDefined();
    expect(body?.body, 'no max-width').toMatch(/max-width:\s*none/);
    expect(body?.body, 'no desk margin').toMatch(/margin:\s*0/);
    expect(body?.body, 'no card border').toMatch(/border:\s*0/);
    expect(body?.body, 'no rounded card').toMatch(/border-radius:\s*0/);
    expect(body?.body, 'the canvas padding has one owner').toMatch(/padding:\s*30px 38px 40px/);
    const prose = rulesFor('.doc-page .doc-canvas .doc-body :is(p, li)').find((rule) =>
      rule.selector.includes(':is(p, li)'),
    );
    expect(prose?.body, 'prose runs the column at a reading measure').toMatch(/max-width:\s*72ch/);
    const container = rulesFor('.doc-page .doc-body').find(
      (rule) => rule.selector.trim() === '.doc-page .doc-body',
    );
    expect(container?.body, 'the body stays the layout container').toMatch(
      /container-type:\s*inline-size/,
    );
    expect(DOC, 'the canvas itself is not a container-type').not.toMatch(
      /\.doc-canvas\s*\{[^}]*container-type/,
    );
  });

  /** The shell is the flex column and the canvas is its own scroller. */
  it('draws the shell and lets the canvas scroll under the theme bar skin', () => {
    const shell = rulesFor('.doc-page.doc-shell').find(
      (rule) => rule.selector.trim() === '.doc-page.doc-shell',
    );
    expect(shell, 'the shell rule exists').toBeDefined();
    expect(shell?.body, 'the shell takes the window').toMatch(/height:\s*100dvh/);
    expect(shell?.body, 'and clips so only the canvas scrolls').toMatch(/overflow:\s*hidden/);
    expect(shell?.body, 'as a column').toMatch(/display:\s*flex/);
    expect(shell?.body, 'with the bar, canvas and deck stacked').toMatch(
      /flex-direction:\s*column/,
    );
    const canvas = rulesFor('.doc-page .doc-canvas').find(
      (rule) => rule.selector.trim() === '.doc-page .doc-canvas',
    );
    expect(canvas, 'the canvas scroller rule exists').toBeDefined();
    expect(canvas?.body, 'the canvas takes the remaining height').toMatch(/flex:\s*1 1 auto/);
    expect(canvas?.body, 'and can shrink').toMatch(/min-height:\s*0/);
    expect(canvas?.body, 'the canvas is the scroller').toMatch(/overflow-y:\s*auto/);

    const skin = rulesFor('.doc-page .doc-canvas::-webkit-scrollbar', SHEET).find((rule) =>
      rule.selector.includes('.doc-page .doc-canvas::-webkit-scrollbar'),
    );
    expect(skin?.body, 'the canvas wears the theme scrollbar width').toMatch(/width:\s*8px/);
    const track = rulesFor('.doc-page .doc-canvas::-webkit-scrollbar-track', SHEET);
    expect(track.some((rule) => /background:\s*transparent/.test(rule.body))).toBe(true);
    const thumb = rulesFor('.doc-page .doc-canvas::-webkit-scrollbar-thumb', SHEET);
    expect(thumb.some((rule) => /background:\s*var\(--s3\)/.test(rule.body))).toBe(true);
    expect(
      rulesFor('.doc-page::-webkit-scrollbar', SHEET).some((rule) =>
        rule.selector.includes('.doc-page'),
      ),
      'the route keeps its own skin entry',
    ).toBe(true);
  });

  /** **HTML and SVG are full-bleed with a 340px margin track beside them
   *  when wide, folding to one column when there is nothing to show.** */
  it('lays the HTML host beside a 340px track when wide and a single column below', () => {
    const layout = rulesFor('.doc-page .doc-html-layout').find(
      (rule) =>
        rule.selector.trim() === '.doc-page .doc-html-layout' && /display:\s*grid/.test(rule.body),
    );
    expect(layout, 'the layout is a grid').toBeDefined();
    expect(layout?.body, 'one column below the breakpoint').toMatch(
      /grid-template-columns:\s*minmax\(0,\s*1fr\)/,
    );
    const track = rulesFor('.doc-page .doc-html-track').find(
      (rule) => rule.selector.trim() === '.doc-page .doc-html-track',
    );
    expect(track?.body, 'the track is hidden below the breakpoint').toMatch(/display:\s*none/);

    const wide = blocks('@container (min-width: 1100px)').join('\n');
    expect(wide, 'the wide layout is a container query on the body').not.toBe('');
    expect(wide, 'the grid gives the track 340px').toMatch(
      /\.doc-html-layout:not\(\.no-rail\)\s*\{[^}]*grid-template-columns:\s*minmax\(0,\s*1fr\) 340px/,
    );
    expect(wide, 'the track draws in the wide layout').toMatch(
      /\.doc-html-layout:not\(\.no-rail\)\s+\.doc-html-track\s*\{[^}]*display:\s*block/,
    );
    expect(wide, 'the track is a positioned column').toMatch(
      /\.doc-html-track\s*\{[^}]*position:\s*relative/,
    );
    expect(wide, 'the track has its own left rule').toMatch(
      /\.doc-html-track\s*\{[^}]*border-left:\s*1px solid var\(--line\)/,
    );
    expect(wide, 'the track owns its padding').toMatch(
      /\.doc-html-track\s*\{[^}]*padding:\s*30px 16px 40px 20px/,
    );
    expect(wide, 'the track stretches to the layout row so its divider spans the document').toMatch(
      /\.doc-html-track\s*\{[^}]*align-self:\s*stretch/,
    );
    expect(wide, 'no-rail collapses to one column').toMatch(
      /\.doc-html-layout\.no-rail\s*\{[^}]*grid-template-columns:\s*minmax\(0,\s*1fr\)/,
    );
  });

  /** **Padding has one owner per kind.** Markdown and text pad the canvas
   *  body; HTML and SVG pad the main column and the track, so nothing gets
   *  double padding. */
  it('owns padding on the canvas body for markdown and on the main column for HTML', () => {
    const htmlBody = rulesFor('.doc-page .doc-canvas .doc-body.doc-html-body').find((rule) =>
      /padding:\s*0/.test(rule.body),
    );
    expect(htmlBody, 'the HTML body carries no padding').toBeDefined();
    expect(htmlBody?.body, 'and no border or radius').toMatch(/border:\s*0/);
    expect(htmlBody?.body).toMatch(/border-radius:\s*0/);
    const main = rulesFor('.doc-page .doc-canvas .doc-html-main').find((rule) =>
      /position:\s*relative/.test(rule.body),
    );
    expect(main, 'the main column is the positioning origin').toBeDefined();
    expect(main?.body, 'and owns the HTML padding').toMatch(
      /padding:\s*30px var\(--doc-marker-gutter\) 40px 38px/,
    );
    const host = rulesFor('.doc-page .doc-html-host').find(
      (rule) => rule.selector.includes('.doc-page') && /display:\s*block/.test(rule.body),
    );
    expect(host, 'the shadow host occupies its column').toBeDefined();
  });

  /** New viewer classes: selection pill, floating composer, sheet composer,
   *  track cards and the bottom slot. */
  it('draws the pill, floating composer, cards and bottom slot', () => {
    const pill = rulesFor('.doc-page .doc-html-pill').find(
      (rule) => rule.selector.trim() === '.doc-page .doc-html-pill',
    );
    expect(pill, 'the selection pill is drawn').toBeDefined();
    expect(pill?.body, 'it rides above its selection').toMatch(/transform:\s*translateY\(-100%\)/);
    expect(pill?.body).toMatch(/position:\s*absolute/);

    const compose = rulesFor('.doc-page .doc-html-compose').find(
      (rule) => rule.selector.trim() === '.doc-page .doc-html-compose',
    );
    expect(compose, 'the floating composer is drawn').toBeDefined();
    expect(compose?.body, 'it floats in body coordinates').toMatch(/position:\s*absolute/);
    expect(compose?.body, 'above the document content').toMatch(/z-index:\s*6/);
    expect(compose?.body, 'taking its own pointer events').toMatch(/pointer-events:\s*auto/);
    expect(compose?.body, 'with no fixed left inset').not.toMatch(/(?<![\w-])left:\s*/);
    expect(compose?.body, 'with no fixed right inset').not.toMatch(/(?<![\w-])right:\s*/);
    const inner = rulesFor('.doc-page .doc-html-compose .doc-compose').find(
      (rule) => rule.selector.trim() === '.doc-page .doc-html-compose .doc-compose',
    );
    expect(inner?.body, 'the inner composer has no flow margin').toMatch(/margin:\s*0/);
    const sheetCompose = rulesFor('.doc-page .doc-html-panel .doc-html-compose').find(
      (rule) => rule.selector.trim() === '.doc-page .doc-html-panel .doc-html-compose',
    );
    expect(sheetCompose, 'the sheet composer rule exists').toBeDefined();
    expect(sheetCompose?.body, 'the sheet composer flows with its list').toMatch(
      /position:\s*static/,
    );

    expect(rulesFor('.doc-inline-layer'), 'no inline layer rule remains').toHaveLength(0);
    expect(rulesFor('.doc-inline-card'), 'no inline card rule remains').toHaveLength(0);
    const trackCard = rulesFor('.doc-page .doc-track-card').find(
      (rule) => rule.selector.trim() === '.doc-page .doc-track-card',
    );
    expect(trackCard?.body, 'track cards sit absolutely in the track').toMatch(
      /position:\s*absolute/,
    );
    expect(trackCard?.body).toMatch(/left:\s*20px/);
    expect(trackCard?.body).toMatch(/right:\s*16px/);
    const bottom = rulesFor('.doc-page .doc-bottom').find(
      (rule) => rule.selector.trim() === '.doc-page .doc-bottom',
    );
    expect(bottom?.body, 'the bottom slot is a flex row').toMatch(/display:\s*flex/);
    expect(bottom?.body).toMatch(/padding:\s*10px 12px/);
    expect(bottom?.body).toMatch(/border-top:\s*1px solid var\(--line\)/);
    expect(bottom?.body).toMatch(/background:\s*var\(--s2\)/);
    const deck = rulesFor('.doc-page.doc-shell > .hf-ask').find(
      (rule) => rule.selector.includes('.hf-ask') && /border-top/.test(rule.body),
    );
    expect(deck, 'the docked deck keeps its top hairline').toBeDefined();
  });

  /** **A finger's targets take the 44px floor** and no affordance is
   *  hover-only. The marker and the selection pill are drawn for touch; the
   *  phone reserves the marker gutter on the main column. */
  it('gives the HTML markers and selection pill a 44px target under a coarse pointer', () => {
    const coarse = blocks('@media (pointer: coarse)').find((block) =>
      block.includes('.doc-html-scroll'),
    );
    expect(coarse, 'the floor is gated on a coarse pointer').toBeDefined();
    if (coarse === undefined) throw new Error('the coarse block did not land');
    expect(coarse, 'the pill joins the floor').toMatch(
      /\.doc-html-pill\s*\{[^{}]*min-height:\s*44px/,
    );
    expect(coarse, 'the door is 44px square').toMatch(
      /\.doc-html-scroll[^{}]*\{[^{}]*width:\s*44px;[^{}]*height:\s*44px/,
    );
    expect(coarse, 'the marker is drawn always and 44px square').toMatch(
      /\.doc-html-add,\s*\.doc-page \.doc-html-scroll\s*\{[^{}]*width:\s*44px;[^{}]*height:\s*44px;[^{}]*opacity:\s*1/,
    );
    expect(coarse, 'the coarse marker gutter widens').toMatch(
      /\.doc-body\.doc-html-body\s*\{[^{}]*--doc-marker-gutter:\s*48px/,
    );
    const add = rulesFor('.doc-page .doc-html-add').find(
      (rule) => rule.selector.trim() === '.doc-page .doc-html-add',
    );
    expect(add?.body, 'the marker is 24px on fine pointers').toMatch(/width:\s*24px/);
    expect(add?.body).toMatch(/height:\s*24px/);
    expect(add?.body, 'hidden until the target is active or hovered').toMatch(/opacity:\s*0/);
    expect(add?.body, 'anchored outside the target by its left edge').toMatch(
      /transform:\s*translateY\(-50%\)/,
    );
    expect(add?.body).not.toMatch(/translate\(|translateX/);
  });

  /** The phone keeps the gutter for markers and the block's own `+`. */
  it('keeps the phone gutter on the main column and the block + inside', () => {
    const phone = blocks('@media (max-width: 760px)').join('\n');
    expect(phone, 'the phone body padding is widened to the narrower inset').toMatch(
      /\.doc-page \.doc-canvas \.doc-body\s*\{[^}]*padding:\s*28px 20px 30px/,
    );
    expect(
      phone,
      'the main column takes the 20px phone gutter and keeps the marker gutter',
    ).toMatch(/\.doc-page \.doc-canvas \.doc-html-main\s*\{[^}]*padding:\s*28px 56px 30px 20px/);
    expect(phone, 'the block keeps room for its +').toMatch(
      /\.doc-page \.doc-block\s*\{[^}]*padding-left:\s*2\.1rem/,
    );
  });

  /** **A card for a target inside a closed fold draws as hidden.** The class
   *  is on the card only if the sheet styles it; a dashed muted left edge
   *  matches the cards' own edge without changing their size or text tone. */
  it('marks a hidden-target HTML card with a visible dashed edge', () => {
    const rules = rulesFor('.doc-html-card-hidden');
    expect(rules.length, 'a rule styles the hidden card').toBeGreaterThan(0);
    const hidden = rules.find(
      (rule) =>
        rule.selector.includes('.doc-note.doc-html-card-hidden') &&
        rule.selector.includes('.doc-html-resolved.doc-html-card-hidden .rv-marker'),
    );
    expect(hidden, 'the thread, draft and resolved cards share the hidden state').toBeDefined();
    expect(hidden?.body, 'the edge is dashed').toMatch(/border-left-style:\s*dashed/);
    expect(hidden?.body, 'and muted with a real contrast token').toMatch(
      /border-left-color:\s*var\(--dim\)/,
    );
  });

  /** The narrow panel stays the comments list opened from the bar count. */
  it('keeps the narrow comments panel fixed to the bottom', () => {
    const panel = rulesFor('.doc-page .doc-html-panel').find(
      (rule) => rule.selector.trim() === '.doc-page .doc-html-panel',
    );
    expect(panel, 'the narrow panel rule exists').toBeDefined();
    expect(panel?.body, 'the narrow panel is fixed to the bottom').toMatch(/position:\s*fixed/);
    expect(panel?.body, 'and pins to the bottom edge').toMatch(/bottom:\s*0/);
    expect(panel?.body, 'above the document').toMatch(/z-index:\s*40/);
    const head = rulesFor('.doc-page .doc-sheet-head').find(
      (rule) => rule.selector.trim() === '.doc-page .doc-sheet-head',
    );
    expect(head, 'the sheet head rule exists').toBeDefined();
    expect(head?.body, 'the head is a flex row').toMatch(/display:\s*flex/);
    expect(head?.body, 'centred vertically').toMatch(/align-items:\s*center/);
    expect(head?.body, 'count and close at opposite ends').toMatch(
      /justify-content:\s*space-between/,
    );
    expect(head?.body, 'with a small gap').toMatch(/gap:\s*8px/);
    const count = rulesFor('.doc-page .doc-sheet-count').find(
      (rule) => rule.selector.trim() === '.doc-page .doc-sheet-count',
    );
    expect(count, 'the sheet count rule exists').toBeDefined();
    expect(count?.body, 'the count is muted').toMatch(/color:\s*var\(--dim\)/);
    expect(count?.body, 'the count uses mono').toMatch(/font-family:\s*var\(--mono\)/);
    expect(count?.body, 'the count takes the label size').toMatch(/font-size:\s*var\(--fs-label\)/);
    expect(count?.body, 'the count keeps the label line height').toMatch(/line-height:\s*1\.6/);
    const cards = rulesFor('.doc-html-track .doc-note').find(
      (rule) =>
        rule.selector.includes('.doc-html-track .doc-note') &&
        rule.selector.includes('.doc-html-panel .doc-note'),
    );
    expect(cards, 'the track and panel card margin rule exists').toBeDefined();
    expect(cards?.selector, 'the inline layer is gone from the margin group').not.toContain(
      '.doc-inline-layer',
    );
    expect(cards?.body, 'cards in the track and panel carry no flow margins').toMatch(
      /margin:\s*0/,
    );
  });

  /** **One shared text inset** aligns Markdown and text composers and cards
   *  with the block's text start at every width. */
  it('shares one text inset between blocks, notes and composers', () => {
    const base = rulesFor('.doc-page .doc-blocks').find(
      (rule) => rule.selector.trim() === '.doc-page .doc-blocks',
    );
    expect(base, 'the inset property is declared on the blocks').toBeDefined();
    expect(base?.body, 'the wide fine inset is zero').toMatch(/--doc-text-inset:\s*0px/);
    const shared = rulesFor('.doc-blocks > .doc-note').find(
      (rule) =>
        rule.selector.includes('.doc-page .doc-blocks > .doc-note') &&
        rule.selector.includes('.doc-page .doc-blocks > .doc-compose'),
    );
    expect(shared, 'notes and composers share the inset').toBeDefined();
    expect(shared?.body, 'both take the block text start').toMatch(
      /margin-left:\s*var\(--doc-text-inset\)/,
    );
    const phone = blocks('@media (max-width: 760px)').join('\n');
    expect(phone, 'the phone inset matches its block padding').toMatch(
      /\.doc-page \.doc-blocks\s*\{[^}]*--doc-text-inset:\s*2\.1rem/,
    );
    const coarse = blocks('@media (pointer: coarse) and (max-width: 760px)').join('\n');
    expect(coarse, 'the phone coarse inset matches its block padding').toMatch(
      /\.doc-page \.doc-blocks\s*\{[^}]*--doc-text-inset:\s*3rem/,
    );
  });

  /** The old `+` mark and table column floor the block path keeps are still
   *  in the sheet, shared with the files reader. */
  it('keeps the block + mark and the first-column floor', () => {
    const base = rulesFor('.doc-add').find(
      (rule) => rule.selector.includes('.doc-page') && /position:\s*absolute/.test(rule.body),
    );
    expect(base, 'the block + rule exists').toBeDefined();
    expect(base?.body, 'the + is hidden until the block is under the pointer').toMatch(
      /opacity:\s*0/,
    );
    expect(base?.body, 'the + is a mark, not a chip').toMatch(/border:\s*0/);
    expect(base?.body, 'with no ground of its own').toMatch(/background:\s*none/);
    expect(base?.body, 'and no circle').not.toMatch(/border-radius/);
    const reveal = rulesFor('.doc-add').find(
      (rule) =>
        /\.doc-block:hover\s+\.doc-add/.test(rule.selector) &&
        /\.doc-block:focus-within\s+\.doc-add/.test(rule.selector),
    );
    expect(reveal?.body, 'hover and focus share the reveal').toMatch(/opacity:\s*1/);
    const coarse = blocks('@media (pointer: coarse)').find((block) => block.includes('.doc-add'));
    expect(coarse, 'the coarse block exists').toBeDefined();
    expect(coarse, 'the + takes the 44px floor').toMatch(
      /\.doc-add\s*\{[^{}]*width:\s*44px;[^{}]*height:\s*44px/,
    );
    const cells = rulesFor('.doc-block :is(th, td):first-child').find(
      (rule) => rule.selector.includes('.doc-page') && rule.selector.includes(':first-child'),
    );
    expect(cells?.body, 'a minimum width').toMatch(/min-width:\s*11rem/);
    expect(cells?.body, 'and a share of the table').toMatch(/width:\s*20%/);
  });
});
