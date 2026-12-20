import { readFileSync } from 'node:fs';

import { describe, expect, it } from 'vitest';

/**
 * The document route's layout, read off the sheet.
 *
 * **Read off the declarations, not the DOM.** The route's width, its
 * scroller and its touch targets are CSS facts; a markup assertion cannot
 * see any of them, and jsdom applies no layout. The drawing beside
 * `docs/book/src/ui/client/document.md` carries the look at 1600 and 430.
 *
 * Comments are stripped first: the patterns below read everything between
 * `}` and `{` as a selector, and the document block's own comments name
 * selectors.
 */
function readable(raw: string): string {
  return raw.replace(/\/\*[\s\S]*?\*\//g, '');
}

const SHEET = readable(readFileSync(new URL('../assets/web.css', import.meta.url), 'utf8'));

/** Every rule whose selector mentions `fragment`, with its declarations. */
function rulesFor(fragment: string): { selector: string; body: string }[] {
  const escaped = fragment.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const rules = new RegExp(`([^{}]*${escaped}[^{}]*)\\{([^{}]*)\\}`, 'g');
  return [...SHEET.matchAll(rules)].map((hit) => ({
    selector: hit[1] ?? '',
    body: hit[2] ?? '',
  }));
}

/** Every at-rule block with this header, its body read by brace matching. */
function mediaBlocks(header: string): string[] {
  const blocks: string[] = [];
  let from = 0;
  for (;;) {
    const start = SHEET.indexOf(header, from);
    if (start < 0) return blocks;
    const open = SHEET.indexOf('{', start);
    if (open < 0) return blocks;
    let depth = 0;
    for (let at = open; at < SHEET.length; at += 1) {
      if (SHEET[at] === '{') depth += 1;
      else if (SHEET[at] === '}') {
        depth -= 1;
        if (depth === 0) {
          blocks.push(SHEET.slice(open + 1, at));
          from = at + 1;
          break;
        }
      }
    }
    if (from <= open) return blocks;
  }
}

describe('the document sheet', () => {
  /** **The sheet is a wide centred page.** The page background stays full
   *  width, the body uses the space at a wide cap and is centred, and prose
   *  runs the sheet's whole width rather than a narrow measure. */
  it('centres a wide sheet, with prose filling it', () => {
    const page = rulesFor('.doc-page');
    expect(
      page.some(
        (rule) => rule.selector.trim() === '.doc-page' && /max-width:\s*none/.test(rule.body),
      ),
      'the page background stays full width',
    ).toBe(true);

    const bodies = rulesFor('.doc-page .doc-body');
    expect(
      bodies.some(
        (rule) =>
          rule.selector.trim() === '.doc-page .doc-body' &&
          /max-width:\s*1400px/.test(rule.body) &&
          /margin-inline:\s*auto/.test(rule.body),
      ),
      'the document body is a wide centred sheet',
    ).toBe(true);

    const prose = rulesFor('.doc-page .doc-body :is(h1, h2, h3, p, li, blockquote)');
    expect(
      prose.some((rule) => /max-width:/.test(rule.body)),
      'prose runs the sheet, not a narrow measure',
    ).toBe(false);
  });

  /** The body of the grouped rule that names this scroller part. */
  function skinBody(part: string): string | undefined {
    const token = `.doc-page::-webkit-scrollbar${part}`;
    return rulesFor(token).find(
      (rule) => rule.selector.includes(`${token},`) || rule.selector.trim().endsWith(token),
    )?.body;
  }

  /** **The route is its own scroller, under the one theme skin.** The page
   *  scrolls itself rather than the platform drawing a bar at the window's
   *  edge, and every part of that bar - corner included - carries the
   *  theme's declarations, so no white block survives at the bottom-right. */
  it('scrolls its own route under the theme scrollbar skin', () => {
    const page = rulesFor('.doc-page');
    expect(
      page.some(
        (rule) =>
          rule.selector.trim() === '.doc-page' &&
          /overflow-y:\s*auto/.test(rule.body) &&
          /height:\s*100dvh/.test(rule.body),
      ),
      'the document route is the scroller',
    ).toBe(true);
    expect(skinBody(''), 'the bar is the theme width').toMatch(/width:\s*8px/);
    expect(skinBody('-track'), 'the track is the ground').toMatch(/background:\s*transparent/);
    expect(skinBody('-corner'), 'the corner is the ground').toMatch(/background:\s*transparent/);
    expect(skinBody('-thumb'), 'the thumb is the theme thumb').toMatch(/background:\s*var\(--s3\)/);
  });

  /** **A finger's targets are the hover `+` and the answers.** Both join
   *  the 44px floor the page's other controls carry, inside the
   *  coarse-pointer gate, and the `+` is drawn always there because a finger
   *  has no hover to reveal it. */
  it('gives the hover target and the answers a 44px target under a coarse pointer', () => {
    // The `+`'s rules are shared with the files reader's rendered markdown,
    // so the selector list names both pages; the document's own name is what
    // this test is about.
    const coarse = mediaBlocks('@media (pointer: coarse)').find((block) =>
      block.includes('.doc-add'),
    );
    expect(coarse, 'the floor is gated on a coarse pointer').toBeDefined();
    if (coarse === undefined) throw new Error('the coarse block did not land');
    // **The document's name is pinned on the `+` rule itself**, not anywhere
    // in the media block: the answers' own selector also carries
    // `.doc-page`, so a `toContain` on the whole block stays green when the
    // shared `:is()` is narrowed to the files reader alone.
    const addRules = [
      ...coarse.matchAll(
        /([^{}]*)\.doc-add[^{}]*\{[^{}]*width:\s*44px;[^{}]*height:\s*44px[^{}]*\}/g,
      ),
    ];
    expect(addRules.length, 'the `+` takes the 44px floor').toBeGreaterThan(0);
    expect(
      addRules.every((hit) => (hit[1] ?? '').includes('.doc-page')),
      'the document page is on the shared `+` rule',
    ).toBe(true);
    expect(coarse, 'the answers share the hover target rule').toContain(
      '.doc-page .doc-answer-btn',
    );
    expect(coarse, 'and the rule is the 44px floor').toMatch(/min-height:\s*44px/);
    expect(coarse, 'the `+` is always drawn for a finger').toMatch(/opacity:\s*1/);
    expect(coarse, 'the `+` itself takes the 44px floor, not any neighbour').toMatch(
      /\.doc-add\s*\{[^}]*width:\s*44px[^}]*height:\s*44px/,
    );
  });

  /** **The `+` is a plain margin mark, revealed by hover or focus.** No chip,
   *  no rule; the block under the pointer shows it, focus-within covers the
   *  keyboard, and the base rule keeps it out of sight otherwise. */
  it('reveals a plain + on hover or focus', () => {
    // The `+`'s rules are shared with the files reader's rendered markdown,
    // so the base rule is the one carrying the mark's own declarations.
    const base = rulesFor('.doc-add').find(
      (rule) => rule.selector.includes('.doc-page') && /position:\s*absolute/.test(rule.body),
    );
    expect(base, 'the base rule exists').toBeDefined();
    expect(base?.body, 'the `+` is hidden until the block is under the pointer').toMatch(
      /opacity:\s*0/,
    );
    expect(base?.body, 'the `+` is a mark, not a chip').toMatch(/border:\s*0/);
    expect(base?.body, 'with no ground of its own').toMatch(/background:\s*none/);
    expect(base?.body, 'and no circle').not.toMatch(/border-radius/);
    const reveal = rulesFor('.doc-add').find(
      (rule) =>
        /\.doc-block:hover\s+\.doc-add/.test(rule.selector) &&
        /\.doc-block:focus-within\s+\.doc-add/.test(rule.selector),
    );
    expect(reveal, 'hover and focus share the reveal rule').toBeDefined();
    expect(reveal?.body, 'and the reveal is drawn').toMatch(/opacity:\s*1/);

    const hover = rulesFor('.doc-block:hover').find((rule) =>
      rule.selector.includes('.doc-block:hover'),
    );
    expect(hover, 'the block highlight rule exists').toBeDefined();
    expect(hover?.body, 'the highlight is neutral, with no accent bar').not.toMatch(
      /--accent|box-shadow/,
    );

    const block = rulesFor('.doc-block').find(
      (rule) => rule.selector.includes('.doc-page') && /padding:\s*0 12px/.test(rule.body),
    );
    expect(block?.body, 'the highlight band gives both sides air').toMatch(/padding:\s*0 12px/);
    expect(block?.body, 'and is the same width on both sides').toMatch(/margin:\s*0 -12px/);
  });

  /** **A table's first column keeps room to read as a name.** Auto layout
   *  otherwise ribbons it while the prose columns take the width. */
  it("gives a table's first column a name-width floor", () => {
    const cells = rulesFor('.doc-block :is(th, td):first-child').find(
      (rule) => rule.selector.includes('.doc-page') && rule.selector.includes(':first-child'),
    );
    expect(cells, 'the first-column rule exists').toBeDefined();
    expect(cells?.body, 'a minimum width').toMatch(/min-width:\s*11rem/);
    expect(cells?.body, 'and a share of the table').toMatch(/width:\s*20%/);
  });

  /** **The answer row sits in the same column as the sheet.** Its width and
   *  padding follow the sheet's, the phone inset follows the sheet's own
   *  padding, and a refusal draws where the buttons are. */
  it('aligns the answer row to the reading column', () => {
    const exit = rulesFor('.doc-exit').find(
      (rule) => rule.selector.trim() === '.doc-page .doc-exit',
    );
    expect(exit, 'the exit rule exists').toBeDefined();
    expect(exit?.body, 'the exit keeps the sheet width').toMatch(/max-width:\s*1400px/);
    expect(exit?.body, 'and is centred with the sheet').toMatch(/margin-inline:\s*auto/);
    expect(exit?.body, "and carries the sheet's inset").toMatch(/padding:\s*14px 48px 0/);

    const phone = mediaBlocks('@media (max-width: 760px)').find((block) =>
      block.includes('.doc-page .doc-exit'),
    );
    expect(phone, 'the phone inset follows the sheet').toMatch(/padding-inline:\s*20px/);

    const refused = rulesFor('.doc-exit .doc-said').find((rule) =>
      rule.selector.includes('.doc-exit .doc-said'),
    );
    expect(refused?.body, 'a refused answer is drawn at the buttons').toMatch(/margin-top:\s*0/);
  });

  /** **An HTML/SVG document lays out as host plus sticky rail when the body
   *  is wide**, and the rail collapses to a fixed panel below 1100px. The
   *  notice sits above the host; badges and doors overlay in the body's own
   *  coordinates. */
  it('lays the HTML host beside a sticky rail when wide and a fixed panel below', () => {
    const layout = rulesFor('.doc-html-layout').find(
      (rule) =>
        rule.selector.trim() === '.doc-page .doc-html-layout' && /display:\s*grid/.test(rule.body),
    );
    expect(layout, 'the layout is a grid').toBeDefined();
    expect(layout?.body, 'one main column below the breakpoint').toMatch(
      /grid-template-columns:\s*minmax\(0,\s*1fr\)/,
    );

    const wide = mediaBlocks('@container (min-width: 1100px)');
    expect(wide.length, 'the wide rules are a container query on the body').toBeGreaterThan(0);
    const wideText = wide.join('\n');
    expect(wideText, 'the rail takes a 320px column').toContain('minmax(0, 1fr) 320px');
    expect(wideText, 'the rail is sticky').toMatch(/\.doc-html-rail\s*\{[^}]*position:\s*sticky/);
    expect(wideText, 'the rail is a column of cards').toMatch(
      /\.doc-html-rail\s*\{[^}]*display:\s*flex/,
    );

    const host = rulesFor('.doc-html-host').find(
      (rule) => rule.selector.includes('.doc-page') && /display:\s*block/.test(rule.body),
    );
    expect(host, 'the shadow host occupies its column').toBeDefined();
    const notice = rulesFor('.doc-html-notice').find((rule) => rule.selector.includes('.doc-page'));
    expect(notice, 'the stripped notice draws above the host').toBeDefined();
    expect(notice?.body).toMatch(/border-left:\s*2px solid var\(--warn\)/);
    const panel = rulesFor('.doc-html-panel').find((rule) => rule.selector.includes('.doc-page'));
    expect(panel?.body, 'the narrow panel is fixed to the bottom').toMatch(/position:\s*fixed/);
    expect(panel?.body, 'and pins to the bottom edge').toMatch(/bottom:\s*0/);
    const badge = rulesFor('.doc-html-badge').find(
      (rule) => rule.selector.trim() === '.doc-page .doc-html-badge',
    );
    expect(badge, 'the badge is an overlay button').toBeDefined();
    expect(badge?.body).toMatch(/position:\s*absolute/);
    const active = rulesFor('.doc-html-badge.is-active').find((rule) =>
      rule.selector.includes('.doc-html-badge.is-active'),
    );
    expect(active?.body, 'the selected badge carries the accent').toMatch(
      /background:\s*var\(--accent\)/,
    );
    const add = rulesFor('.doc-html-add').find(
      (rule) => rule.selector.trim() === '.doc-page .doc-html-add',
    );
    expect(add, 'the + door is an overlay button').toBeDefined();
    expect(add?.body).toMatch(/position:\s*absolute/);
    expect(add?.body, 'hidden until the target is active or focused').toMatch(/opacity:\s*0/);
    const scroll = rulesFor('.doc-html-scroll').find((rule) =>
      rule.selector.includes('.doc-page .doc-html-scroll'),
    );
    expect(scroll, 'the sideways door is an overlay button').toBeDefined();
    expect(scroll?.body).toMatch(/position:\s*absolute/);
  });

  /** **The wide main column reserves room for the markers that hang past a
   *  target's right edge.** Without the gutter a full-width target puts its
   *  24px (fine) or 44px (coarse) door and badge over the 320px rail; the
   *  gutter holds the whole marker and the grid gap then clears the rail. */
  it('reserves a marker gutter on the wide main column so markers clear the rail', () => {
    const body = rulesFor('.doc-body.doc-html-body').find((rule) =>
      /--doc-marker-gutter:\s*\d+px/.test(rule.body),
    );
    expect(body, 'the HTML body declares its marker gutter').toBeDefined();
    const fineGutter = Number(/--doc-marker-gutter:\s*(\d+)px/.exec(body?.body ?? '')?.[1] ?? 0);

    const wide = mediaBlocks('@container (min-width: 1100px)');
    const wideText = wide.join('\n');
    expect(wideText, 'the rail keeps its 320px column').toContain('minmax(0, 1fr) 320px');
    expect(wideText, 'the wide main column reserves the marker gutter').toMatch(
      /\.doc-html-main\s*\{[^}]*padding-right:\s*var\(--doc-marker-gutter\)/,
    );

    const coarse = mediaBlocks('@media (pointer: coarse)').find((block) =>
      block.includes('--doc-marker-gutter'),
    );
    expect(coarse, 'the coarse pointer widens the marker gutter').toBeDefined();
    const coarseGutter = Number(/--doc-marker-gutter:\s*(\d+)px/.exec(coarse ?? '')?.[1] ?? 0);

    const layout = rulesFor('.doc-html-layout').find(
      (rule) =>
        rule.selector.trim() === '.doc-page .doc-html-layout' && /gap:\s*\d+px/.test(rule.body),
    );
    expect(layout, 'the layout declares the gap between main and rail').toBeDefined();
    const gap = Number(/gap:\s*(\d+)px/.exec(layout?.body ?? '')?.[1] ?? 0);
    expect(gap, 'the grid gap is real').toBeGreaterThan(0);

    const fineMarker = 24;
    const coarseMarker = 44;
    const markerGap = 4;
    expect(fineGutter, 'the fine marker fits inside the main column').toBeGreaterThanOrEqual(
      markerGap + fineMarker,
    );
    expect(coarseGutter, 'the coarse marker fits inside the main column').toBeGreaterThanOrEqual(
      markerGap + coarseMarker,
    );
    const fineClearance = gap + fineGutter - (markerGap + fineMarker);
    const coarseClearance = gap + coarseGutter - (markerGap + coarseMarker);
    expect(fineClearance, 'fine markers stop before the rail box').toBeGreaterThan(0);
    expect(coarseClearance, 'coarse markers stop before the rail box').toBeGreaterThan(0);
  });

  /** **A wide document with no comments keeps no empty rail column.** The
   *  grid collapses to the one column and the main column gives its marker
   *  gutter back to the sheet. */
  it('collapses the wide HTML layout to one full-width column when no comments exist', () => {
    const wideText = mediaBlocks('@container (min-width: 1100px)').join('\n');
    expect(wideText, 'the no-rail grid takes the single full-width column').toMatch(
      /\.doc-html-layout\.no-rail\s*\{[^}]*grid-template-columns:\s*minmax\(0,\s*1fr\)/,
    );
    expect(wideText, 'the no-rail main column gives its gutter back to the sheet').toMatch(
      /\.doc-html-layout\.no-rail\s+\.doc-html-main\s*\{[^}]*padding-right:\s*0/,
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

  /** A finger's targets: badges, the `+` door, the sideways door and the
   *  narrow comments control all take the 44px floor, and the doors are
   *  drawn always because a finger has no hover. */
  it('gives the HTML badges and doors a 44px target under a coarse pointer', () => {
    const coarse = mediaBlocks('@media (pointer: coarse)').find((block) =>
      block.includes('.doc-html-scroll'),
    );
    expect(coarse, 'the floor is gated on a coarse pointer').toBeDefined();
    if (coarse === undefined) throw new Error('the coarse block did not land');
    expect(coarse, 'the badges and controls join the floor').toMatch(
      /\.doc-html-badge[^{}]*\{[^{}]*min-height:\s*44px/,
    );
    expect(coarse, 'the door is 44px square').toMatch(
      /\.doc-html-scroll[^{}]*\{[^{}]*width:\s*44px;[^{}]*height:\s*44px/,
    );
    const rules = [...coarse.matchAll(/([^{}]*)\{([^{}]*)\}/g)].map((hit) => ({
      selector: hit[1] ?? '',
      body: hit[2] ?? '',
    }));
    const floor = rules.find(
      (rule) =>
        rule.selector.includes('.doc-html-add') &&
        rule.selector.includes('.doc-html-comments') &&
        /min-height:\s*44px/.test(rule.body) &&
        /min-width:\s*44px/.test(rule.body),
    );
    expect(floor, 'the + door and narrow comments control take the 44px floor').toBeDefined();
    const drawn = rules.find(
      (rule) =>
        rule.selector.includes('.doc-html-add') &&
        /width:\s*44px/.test(rule.body) &&
        /height:\s*44px/.test(rule.body) &&
        /opacity:\s*1/.test(rule.body),
    );
    expect(drawn, 'the + door is 44px square and drawn always for a finger').toBeDefined();
    expect(drawn?.selector, 'the always-drawn rule names the + door').toContain('.doc-html-add');
  });

  /** **The coarse `+` door and badge do not overlap.** Fine boxes are 24px on
   *  a 28px drop (4px clear); the coarse boxes are 44px, so the badge steps
   *  further down - centers 48px apart - and the boxes clear by 4px. */
  it('separates the coarse HTML + door and badge so their 44px boxes do not overlap', () => {
    const coarse = mediaBlocks('@media (pointer: coarse)').find((block) =>
      block.includes('.doc-html-badge'),
    );
    expect(coarse, 'the coarse HTML block exists').toBeDefined();
    if (coarse === undefined) throw new Error('the coarse block did not land');
    const shift =
      /\.doc-html-badge\s*\{[^}]*transform:\s*translateY\(calc\(-50% \+ (\d+)px\)\)/.exec(coarse);
    expect(shift, 'the coarse badge takes a downward transform shift').not.toBeNull();
    const drop = Number(shift?.[1] ?? '0');
    // The badge's inline top is 28px below the + door's; each box is 44px
    // tall and both are centred on their own top, so the gap is 28 + shift - 44.
    expect(28 + drop - 44, 'the coarse boxes overlap').toBeGreaterThanOrEqual(0);
  });

  /** Fine pointers still meet the 24px WCAG target floor, and the badge and
   *  `+` door centers sit far enough apart not to overlap. */
  it('gives the HTML badge and + door 24px hit boxes on fine pointers', () => {
    const badge = rulesFor('.doc-html-badge').find(
      (rule) => rule.selector.trim() === '.doc-page .doc-html-badge',
    );
    expect(badge, 'the badge rule exists').toBeDefined();
    expect(badge?.body, 'the badge is at least 24px wide').toMatch(/min-width:\s*24px/);
    expect(badge?.body, 'and at least 24px tall').toMatch(/min-height:\s*24px/);
    const add = rulesFor('.doc-html-add').find(
      (rule) => rule.selector.trim() === '.doc-page .doc-html-add',
    );
    expect(add, 'the + door rule exists').toBeDefined();
    expect(add?.body, 'the + door is 24px wide').toMatch(/width:\s*24px/);
    expect(add?.body, 'and 24px tall').toMatch(/height:\s*24px/);
  });

  /** **The overlay markers sit outside their target's right edge.** The
   *  inline `left` is the target's right edge plus a gap, so the markers may
   *  not be horizontally centred over that point - a tall scaled SVG text
   *  box would lie under them - and the phone body reserves the gutter they
   *  sit in so they stay inside the sheet. */
  it('anchors the HTML markers outside the target right edge with a reserved gutter', () => {
    for (const selector of ['.doc-page .doc-html-add', '.doc-page .doc-html-badge']) {
      const rule = rulesFor(selector.split('.').at(-1) ?? '').find(
        (hit) => hit.selector.trim() === selector,
      );
      expect(rule, `${selector} exists`).toBeDefined();
      expect(rule?.body, `${selector} is anchored by its left edge`).toMatch(
        /transform:\s*translateY\(-50%\)/,
      );
      expect(rule?.body, `${selector} has no horizontal centring`).not.toMatch(
        /translate\(|translateX/,
      );
    }
    const phone = mediaBlocks('@media (max-width: 760px)').find((block) =>
      block.includes('.doc-html-body'),
    );
    expect(phone, 'the phone sheet reserves the marker gutter').toMatch(
      /\.doc-html-body[^{}]*\{[^}]*padding-right:\s*56px/,
    );
  });
});
