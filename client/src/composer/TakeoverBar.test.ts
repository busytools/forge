// @vitest-environment jsdom
import { readFileSync } from 'node:fs';

import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import BrowserSurface from '../browser/BrowserSurface.svelte';
import { focusBar, focusPage, pageHoldsKeyboard } from '../browser/link';
import { surface } from '../browser/surface.svelte';
import { setPlatform } from '../platform';
import { chooseFilesPrompt } from '../platform/picker';
import { fakePlatform } from '../platform/testing';
import type { BrowserTabList } from '../protocol';
import type { Connection } from '../socket';
import type { Dictation } from './dictate.svelte';
import TakeoverBar from './TakeoverBar.svelte';
import type { Take } from './wire';

/** A stand-in for the page's dictation: the bar only reads its take and
 *  toggles it, so a plain object is enough and needs no microphone. */
function mockDictate(): Dictation {
  return {
    take: null,
    held: false,
    panel: false,
    toggle: vi.fn(),
  } as unknown as Dictation;
}

/** A take the bar can draw while it decides whether the answers are offered. */
const barTake: Take = {
  phase: 'recording',
  levels: [0.2, 0.4, 0.3],
  peakDb: -18,
  progress: { done: 0, total: null },
  elapsedMs: 2400,
  floorDb: -55,
};

const SHEET = readFileSync('src/assets/web.css', 'utf8');

/** The two doors a native page adds: whether it holds the keyboard, and the
 *  ask that gives it back. A page with no shell has neither, which is the
 *  default here. */
vi.mock('../browser/link', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../browser/link')>();
  return {
    ...actual,
    pageHoldsKeyboard: vi.fn(() => false),
    focusPage: vi.fn(() => Promise.resolve()),
    focusBar: vi.fn(() => Promise.resolve()),
  };
});

let shown: ReturnType<typeof mount> | null = null;

/**
 * Take the mounted bar down and wait for it: a mount that starts before the
 * previous component finished unmounting is how two bars' handlers end up on
 * one click.
 */
async function stop(): Promise<void> {
  if (shown !== null) await unmount(shown);
  shown = null;
  document.body.innerHTML = '';
  surface.viewer = null;
  surface.controller = null;
  surface.tab = null;
  surface.tabs = null;
  surface.phase = 'closed';
  surface.pageKeys = false;
}

/** One bar, mounted for one test; never re-mounted inside a test. The
 *  surface holds the controller role, so the arrows are live unless a test
 *  takes the role away. */
async function bar(
  nav: { can_back: boolean; can_forward: boolean },
  onnav: (direction: 'back' | 'forward') => void,
  holding = true,
): Promise<HTMLElement> {
  await stop();
  surface.viewer = 1;
  surface.controller = holding ? 1 : null;
  const target = document.createElement('div');
  document.body.appendChild(target);
  shown = mount(TakeoverBar, {
    target,
    props: { title: 'browser hand-off', onback: () => {}, nav, onnav },
  });
  flushSync();
  return target;
}

function arrow(target: HTMLElement, name: 'back' | 'forward'): HTMLButtonElement {
  const button = target.querySelector<HTMLButtonElement>(`[aria-label="${name}"]`);
  if (button === null) throw new Error(`the bar draws no ${name} arrow`);
  return button;
}

afterEach(async () => {
  await stop();
});

describe("the takeover bar's history arrows", () => {
  it('draws both arrows disabled on a fresh page', async () => {
    const target = await bar({ can_back: false, can_forward: false }, () => {});
    expect(arrow(target, 'back').disabled, 'a fresh page goes nowhere back').toBe(true);
    expect(arrow(target, 'forward').disabled, 'a fresh page goes nowhere forward').toBe(true);
  });

  it('opens back after a navigation, with forward still disabled', async () => {
    const target = await bar({ can_back: true, can_forward: false }, () => {});
    expect(arrow(target, 'back').disabled, 'a link was followed: back is open').toBe(false);
    expect(arrow(target, 'forward').disabled, 'forward has nowhere to go yet').toBe(true);
  });

  it('opens forward after going back', async () => {
    const target = await bar({ can_back: true, can_forward: true }, () => {});
    expect(arrow(target, 'back').disabled, 'back after going back is still open').toBe(false);
    expect(arrow(target, 'forward').disabled, 'went back: forward is open').toBe(false);
  });

  it('sends back from the back arrow, and nothing from a disabled forward', async () => {
    const onnav = vi.fn();
    const target = await bar({ can_back: true, can_forward: false }, onnav);
    arrow(target, 'back').click();
    expect(onnav).toHaveBeenCalledWith('back');
    arrow(target, 'forward').click();
    expect(onnav, 'a disabled arrow asks for nothing').toHaveBeenCalledTimes(1);
  });

  it('sends forward from the forward arrow', async () => {
    const onnav = vi.fn();
    const target = await bar({ can_back: true, can_forward: true }, onnav);
    arrow(target, 'forward').click();
    expect(onnav).toHaveBeenCalledWith('forward');
  });

  /// **A watcher's arrows are dead even on a page with history**: the server
  /// refuses the move, and a live-looking arrow would send a gesture the
  /// person can see does nothing.
  it('draws both arrows disabled for a viewer that does not hold the role', async () => {
    const target = await bar({ can_back: true, can_forward: true }, () => {}, false);
    expect(arrow(target, 'back').disabled, 'a watcher moves nothing').toBe(true);
    expect(arrow(target, 'forward').disabled, 'and nothing forward either').toBe(true);
  });

  /// **The browser reserves Cmd+[ and Cmd+]**, so a page without the shell's
  /// key monitor advertises no chord on the arrows; the macOS shell claims
  /// them and the titles name them there.
  it('names the Command chords on the arrows only where the shell claims them', async () => {
    setPlatform(fakePlatform());
    try {
      const plain = await bar({ can_back: true, can_forward: true }, () => {});
      expect(arrow(plain, 'back').title).toBe('back');
      expect(arrow(plain, 'forward').title).toBe('forward');
    } finally {
      setPlatform(null);
    }
    setPlatform(fakePlatform({ shellBrowserChords: () => Promise.resolve(true) }));
    try {
      const shell = await bar({ can_back: true, can_forward: true }, () => {});
      await Promise.resolve();
      flushSync();
      expect(arrow(shell, 'back').title).toBe('back (Cmd+[)');
      expect(arrow(shell, 'forward').title).toBe('forward (Cmd+])');
    } finally {
      setPlatform(null);
    }
  });

  /// **The shell answers asynchronously and may refuse**: until the answer
  /// resolves true, or when it resolves false or rejects, the arrows stay
  /// plain rather than naming chords the shell's monitor does not claim.
  it('leaves the chords unnamed until the shell resolves and when it refuses', async () => {
    let settle: (claimed: boolean) => void = () => undefined;
    const answer = new Promise<boolean>((resolve) => {
      settle = resolve;
    });
    setPlatform(fakePlatform({ shellBrowserChords: () => answer }));
    try {
      const plain = await bar({ can_back: true, can_forward: true }, () => {});
      expect(arrow(plain, 'back').title, 'no chord is named while the shell is silent').toBe(
        'back',
      );
      expect(arrow(plain, 'forward').title, 'nor on forward while it is silent').toBe('forward');
      settle(false);
      await Promise.resolve();
      flushSync();
      expect(arrow(plain, 'back').title).toBe('back');
      expect(arrow(plain, 'forward').title).toBe('forward');
    } finally {
      setPlatform(null);
    }

    let refuse: (why: unknown) => void = () => undefined;
    const refusal = new Promise<boolean>((_resolve, reject) => {
      refuse = reject;
    });
    setPlatform(fakePlatform({ shellBrowserChords: () => refusal }));
    try {
      const refused = await bar({ can_back: true, can_forward: true }, () => {});
      expect(arrow(refused, 'back').title, 'pending refusal: still plain').toBe('back');
      expect(arrow(refused, 'forward').title, 'pending refusal: still plain').toBe('forward');
      refuse(new Error('the monitor did not install'));
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
      flushSync();
      expect(arrow(refused, 'back').title).toBe('back');
      expect(arrow(refused, 'forward').title).toBe('forward');
    } finally {
      setPlatform(null);
    }
  });
});

describe("the takeover bar's page label", () => {
  /** The profile's rows as the wire carries them: a session tab the ask may
   *  name, a person's window opened under it, and a window with neither a
   *  title nor an address (the row's fallback name is then its own
   *  `window N`). */
  const list: BrowserTabList = {
    profile: 'Busytools/work',
    id: 1,
    up: true,
    connected: true,
    closing_at_ms: null,
    rows: [
      {
        number: 2,
        title: 'Vault sign-in',
        url: 'https://vault/',
        owner: { org: 'Busytools', project: 'forge', label: 'w1' },
        person: false,
        opener: null,
        state: 'idle',
        dialog: null,
      },
      {
        number: 3,
        title: 'org tabs fixture',
        url: 'http://127.0.0.1:8799/',
        owner: { org: 'Busytools', project: 'forge', label: 'w1' },
        person: false,
        opener: null,
        state: 'idle',
        dialog: null,
      },
      {
        number: 5,
        title: 'Vault popup',
        url: 'https://vault/popup',
        owner: { org: 'Busytools', project: 'forge', label: 'w1' },
        person: true,
        opener: 2,
        state: 'idle',
        dialog: null,
      },
      {
        number: 6,
        title: '',
        url: '',
        owner: { org: 'Busytools', project: 'forge', label: 'w1' },
        person: false,
        opener: null,
        state: 'idle',
        dialog: null,
      },
      {
        number: 7,
        title: 'Sign in',
        url: 'https://auth/',
        owner: { org: 'Busytools', project: 'forge', label: 'w1' },
        person: true,
        opener: 3,
        state: 'idle',
        dialog: null,
      },
      {
        number: 8,
        title: '',
        url: '',
        owner: { org: 'Busytools', project: 'forge', label: 'w1' },
        person: true,
        opener: 3,
        state: 'idle',
        dialog: null,
      },
    ],
  };

  /** One bar over the given viewed tab, mounted for one test. */
  async function shownLabel(
    tab: number,
    tabs: BrowserTabList | null = list,
    namedTab: number | null = null,
    title = 'browser hand-off',
  ): Promise<{ target: HTMLElement; label: Element | null }> {
    await stop();
    surface.viewer = 1;
    surface.controller = 1;
    surface.tab = tab;
    surface.tabs = tabs;
    const target = document.createElement('div');
    document.body.appendChild(target);
    shown = mount(TakeoverBar, {
      target,
      props: { title, namedTab, onback: () => {} },
    });
    flushSync();
    return { target, label: target.querySelector('.hf-sub') };
  }

  /// **The bar names the one page it is showing and offers no list to pick
  /// from**: one browser instance per slot, so a select here would enumerate
  /// what the surface no longer has.
  it('names the tab it is showing, and draws no control to pick another', async () => {
    const { target, label } = await shownLabel(3);
    if (label === null) throw new Error('the bar names no page');
    expect(label.tagName, 'the label is static text, not a control').toBe('SPAN');
    expect(label.hasAttribute('tabindex'), 'nor a keyboard stop of its own').toBe(false);
    expect(label.textContent?.trim()).toBe('tab 3 · org tabs fixture');
    expect(label.getAttribute('title'), 'the hover title names the address').toBe(
      'http://127.0.0.1:8799/',
    );
    expect(
      label.getAttribute('aria-label'),
      'the visible text is the name; a generic span cannot be named',
    ).toBeNull();
    expect(target.querySelector('select'), 'no list to pick from').toBeNull();
    expect(target.querySelector('[role="combobox"]'), 'and no combobox either').toBeNull();
  });

  /// **A person's window is named a window too**, exactly the words the
  /// strip draws, so the person reads the same kind in both places.
  it("names a person's window by the row's own words", async () => {
    const { label } = await shownLabel(7);
    if (label === null) throw new Error('the bar names no page');
    expect(label.textContent?.trim()).toBe('window 7 · Sign in');
  });

  /// **A fallback title is the name already in front of it**: an untitled,
  /// address-less window reads `window 8 · owner`, never `window 8 · window 8`.
  it('prints an untitled window by its owner, never by its name twice', async () => {
    const { label } = await shownLabel(8);
    if (label === null) throw new Error('the bar names no page');
    const text = label.textContent?.trim() ?? '';
    expect(text).toBe('window 8 · Busytools/forge/w1');
    expect(text.match(/window 8/g) ?? [], 'the fallback is not repeated').toHaveLength(1);
    expect(label.getAttribute('title'), 'no address, no hover title').toBeNull();
  });

  /// **A row the list does not carry still names the tab.** A list not read
  /// yet, or a page gone from it, leaves the number as the only true word.
  it('names the bare tab number when the list does not carry the row', async () => {
    const { label } = await shownLabel(9);
    if (label === null) throw new Error('the bar names no page');
    expect(label.textContent?.trim()).toBe('tab 9');
    expect(label.getAttribute('title'), 'an unknown page has no address').toBeNull();
  });

  /// **The list can land after the bar**: the socket's pushed list arrives
  /// once the attach has answered, so the label starts as the bare number
  /// and takes the row's words when it does.
  it('takes the row once the list lands after the bar', async () => {
    const { target, label } = await shownLabel(3, null);
    if (label === null) throw new Error('the bar names no page');
    expect(label.textContent?.trim(), 'no list yet, the number alone').toBe('tab 3');

    surface.tabs = list;
    flushSync();
    const named = target.querySelector('.hf-sub');
    if (named === null) throw new Error('the bar names no page');
    expect(named.textContent?.trim(), 'the row arrived: its words replace the number').toBe(
      'tab 3 · org tabs fixture',
    );
  });

  /// **The ask's tab is not named twice.** The bar's title already reads
  /// `browser hand-off · tab 2`, so the shown row contributes its title alone
  /// behind the divider rather than repeating the number.
  it("dedupes the ask's own tab out of the label", async () => {
    const { target, label } = await shownLabel(2, list, 2, 'browser hand-off · tab 2');
    if (label === null) throw new Error('the bar names no page');
    expect(label.textContent?.trim()).toBe('· Vault sign-in');
    const bar = target.querySelector('.takeover-region');
    expect(bar?.textContent?.replace(/\s+/g, ' ').trim()).toContain(
      'browser hand-off · tab 2 · Vault sign-in',
    );
    expect(
      bar?.textContent?.match(/tab 2/g) ?? [],
      'the number follows the title once',
    ).toHaveLength(1);
  });

  /// **A window the ask's page opened is its own name**, even while the bar
  /// still names the ask's tab in the title.
  it('names a followed window by its own row, not by the ask', async () => {
    const { label } = await shownLabel(5, list, 2, 'browser hand-off · tab 2');
    if (label === null) throw new Error('the bar names no page');
    expect(label.textContent?.trim()).toBe('window 5 · Vault popup');
  });

  /// **A fallback title keeps the row's name**: with no page title to put
  /// after the divider, the current rule stands and the owner names it.
  it('keeps the tab name and owner when the ask tab has no title', async () => {
    const { label } = await shownLabel(6, list, 6, 'browser hand-off · tab 6');
    if (label === null) throw new Error('the bar names no page');
    expect(label.textContent?.trim()).toBe('tab 6 · Busytools/forge/w1');
  });
});

interface SheetRule {
  selectors: string[];
  body: string;
  media: string | null;
}

/** Every rule in the sheet, with its enclosing at-rule, comments stripped. */
function sheetRules(): SheetRule[] {
  const code = SHEET.replace(/\/\*[\s\S]*?\*\//g, '');
  const found: SheetRule[] = [];
  const stack: string[] = [];
  let start = 0;
  for (let at = 0; at < code.length; at += 1) {
    const ch = code[at];
    if (ch === '{') {
      const head = code.slice(start, at).trim().replace(/\s+/g, ' ');
      if (head.startsWith('@')) {
        stack.push(head);
        start = at + 1;
        continue;
      }
      const close = code.indexOf('}', at);
      if (close === -1) break;
      found.push({
        selectors: head.split(',').map((one) => one.trim()),
        body: code.slice(at + 1, close),
        media: stack.at(-1) ?? null,
      });
      at = close;
      start = close + 1;
    } else if (ch === '}') {
      stack.pop();
      start = at + 1;
    }
  }
  return found;
}

const SHEET_RULES = sheetRules();

/**
 * The first rule in the sheet whose selector list names `selector`, as its
 * selector list and its body - or `null` when no rule names it, optionally
 * inside an at-rule whose head names `media`.
 *
 * **First, because one selector can appear in more than one rule** -
 * `.takeline .tc` is in the line rule and again in its min-height rule - and a
 * caller wants the first rule that names it, which is the one carrying the
 * property it pins.
 *
 * **Membership, not text**: a rule's selectors are reordered and its body
 * re-wrapped by any hand that touches it, and a pin on the text would go red
 * on the formatting rather than on the property.
 */
function ruleWith(
  selector: string,
  media: string | null = null,
): { selectors: string[]; body: string } | null {
  for (const rule of SHEET_RULES) {
    if (media !== null && (rule.media === null || !rule.media.includes(media))) continue;
    if (rule.selectors.includes(selector)) return { selectors: rule.selectors, body: rule.body };
  }
  return null;
}

/**
 * **The note line's mic and send are the dock's own controls**, so their
 * rules have to be bare and keep the box they give: a rule scoped under
 * `.dock .qrow` reaches the dock's row and nothing in this bar, and a bare
 * rule that lost its 26px box falls back to UA sizing in both rows - the same
 * defect at a mouse's pointer as the 19px-wide one on a finger.
 *
 * jsdom has no layout, so what is pinned is the rule the sheet writes and the
 * markup that wears it, not a measured box; the 390x844 pointer:coarse
 * measurement is the PR's.
 */
describe("the takeover bar's note controls", () => {
  it('takes the shared send box at the sheet root', () => {
    expect(SHEET, '.sendb is scoped to the dock, or lost the 26px box the dock gives it').toMatch(
      new RegExp(`(^|\\n)\\.sendb \\{ flex: none; width: 26px; height: 26px;`),
    );
    expect(SHEET, '.sendb loses its width floor on a finger').toMatch(
      new RegExp(
        `@media \\(pointer: coarse\\) \\{\\n(?: {2}[^\\n]*\\n)*? {2}\\.sendb \\{ min-height: 44px; min-width: 44px; \\}`,
      ),
    );
    // **The note line's mic is the shared DictateControl**, so its box is
    // the composer's own `.mic` and takes the same finger floor.
    expect(SHEET, 'the shared mic loses its finger floor').toMatch(
      new RegExp(`\\.mic, \\.voice, \\.send, \\.stop \\{ min-height: 44px; min-width: 44px; \\}`),
    );
    // **The shared deck's buttons and field keep the finger floor too.**
    const coarseButton = ruleWith('.hf-btn', 'pointer: coarse');
    expect(coarseButton, 'the shared button is in no coarse rule').not.toBeNull();
    expect(coarseButton?.body, 'the shared button loses its finger height').toMatch(
      /\bmin-height:\s*44px\b/,
    );
    expect(coarseButton?.body, 'the shared button loses its finger width').toMatch(
      /\bmin-width:\s*44px\b/,
    );
    const coarseField = ruleWith('.hf-field', 'pointer: coarse');
    expect(coarseField, 'the shared field is in no coarse rule').not.toBeNull();
    expect(coarseField?.body, 'the shared field loses its finger floor').toMatch(
      /\bmin-height:\s*44px\b/,
    );
  });

  /// **The take card replaces the field, so it has to take the field's line**,
  /// and so must its graph: outside the line rules the card sizes to its own
  /// content (344px of a 1576px row at 1600, and 344 of 406 at 430 with a
  /// coarse pointer, measured on the dev stack), and the progress bar and the
  /// tick row keep the pill's 116px and their own width, which is the same
  /// empty-row defect one phase later. Each selector is pinned by membership
  /// so a rewrap or a reorder does not read as a lost property.
  it('gives the take card and its graph the line the note field gives up', () => {
    for (const selector of [
      '.takeline .tc',
      '.dock .qrow .tc',
      '.hf-ask .tc',
      '.dock .sendback .tc',
    ]) {
      const rule = ruleWith(selector);
      expect(rule, `${selector} is in no rule, so the card sizes to its content`).not.toBeNull();
      expect(rule?.body, `${selector} is not what makes the card grow`).toMatch(/flex: 1 1 auto/);
      expect(rule?.body, `${selector} does not let it shrink below its content`).toMatch(
        /min-width: 0/,
      );
    }

    for (const selector of [
      '.takeline .tc .bar',
      '.dock .qrow .tc .bar',
      '.hf-ask .tc .bar',
      '.dock .sendback .tc .bar',
    ]) {
      const rule = ruleWith(selector);
      expect(rule, `${selector} is in no rule, so the progress bar stays a bead`).not.toBeNull();
      expect(rule?.body, `${selector} does not take the row the card took`).toMatch(
        /flex: 1 1 auto/,
      );
      expect(rule?.body, `${selector} keeps the pill's fixed width`).toMatch(/width: auto/);
      expect(rule?.body, `${selector} cannot shrink below its content`).toMatch(/min-width: 0/);
    }

    for (const selector of [
      '.takeline .tc .ticks',
      '.dock .qrow .tc .ticks',
      '.hf-ask .tc .ticks',
      '.dock .sendback .tc .ticks',
    ]) {
      const rule = ruleWith(selector);
      expect(
        rule,
        `${selector} is in no rule, so the ticks stay bunched at the left`,
      ).not.toBeNull();
      expect(rule?.body, `${selector} does not take the row the card took`).toMatch(
        /flex: 1 1 auto/,
      );
      expect(rule?.body, `${selector} does not spread across it`).toMatch(
        /justify-content: space-between/,
      );
    }
  });

  /// **What a press on that row is doing is said there**, so the line's looks
  /// have to exist: a rule that lost its tone leaves the reason drawn as bare
  /// text in the deck, and the opening ring and the warning hint are new.
  it('styles the line the deck says a take by', () => {
    const base = ruleWith('.hf-line');
    expect(base, 'no .hf-line rule, so the line draws as bare text').not.toBeNull();
    expect(base?.body, 'the line lost its mono voice').toMatch(/font-family: var\(--mono\)/);
    expect(ruleWith('.hf-line.bad')?.body, 'a refusal lost its tone').toMatch(
      /color: var\(--bad\)/,
    );
    expect(ruleWith('.hf-line.warn')?.body, 'a warning lost its tone').toMatch(
      /color: var\(--warn\)/,
    );
    expect(ruleWith('.hf-line.muted')?.body, 'an opening lost its tone').toMatch(
      /color: var\(--muted\)/,
    );
    expect(ruleWith('.hf-hint.warn')?.body, 'the warning hint has no tone').toMatch(
      /color: var\(--warn\)/,
    );
    expect(ruleWith('.hf-ring')?.body, 'the opening ring lost its accent').toMatch(
      /border-top-color: var\(--accent\)/,
    );
  });

  /// **The abandon halo stops at the card's edge on every row that puts a
  /// control beside it.** Centred, its 22px half reached through the row's gap
  /// and over the mic, and being positioned it painted and hit-tested above
  /// that button - a tap on the mic's left edge could throw the take away.
  it('keeps the abandon halo out of the control beside it', () => {
    for (const selector of [
      '.takeline .tc .x::after',
      '.dock .qrow .tc .x::after',
      '.hf-ask .tc .x::after',
      '.dock .sendback .tc .x::after',
    ]) {
      const rule = ruleWith(selector);
      expect(rule, `${selector} is in no rule, so its halo is still centred`).not.toBeNull();
      expect(rule?.body, `${selector} is still anchored from the left`).toMatch(/left: auto/);
      expect(rule?.body, `${selector} does not stop at the card's edge`).toMatch(/right: 0/);
    }
  });

  /// **The rules reach the bar only through the class the markup wears**, and
  /// dropping one passes every rule pin above: the sheet would style a class
  /// no control carries.
  it('draws the shared mic in the note line', async () => {
    await stop();
    surface.viewer = 1;
    surface.controller = 1;
    const target = document.createElement('div');
    document.body.appendChild(target);
    shown = mount(TakeoverBar, {
      target,
      props: {
        title: 'browser hand-off',
        onback: () => {},
        ondone: () => {},
        onnotnow: () => {},
        onfeedback: () => {},
        dictate: mockDictate(),
        dictation: true,
        notes: 'the upload form rejected the file',
      },
    });
    flushSync();
    expect(
      target.querySelector('.hf-ask .mic'),
      'the note line lost the shared DictateControl',
    ).not.toBeNull();
    expect(
      [...target.querySelectorAll('.hf-ask .hf-acts-row button')].some(
        (button) => button.textContent?.trim() === 'send feedback',
      ),
      'the deck draws its send when the note has words',
    ).toBe(true);
  });

  /// **The line's send is the note's**: an empty note offers no send, and the
  /// bar offers no feedback door either, so the two doors never disagree.
  it('draws no send while the note is empty', async () => {
    await stop();
    surface.viewer = 1;
    surface.controller = 1;
    const target = document.createElement('div');
    document.body.appendChild(target);
    shown = mount(TakeoverBar, {
      target,
      props: {
        title: 'browser hand-off',
        onback: () => {},
        ondone: () => {},
        onnotnow: () => {},
        onfeedback: () => {},
        dictate: mockDictate(),
        dictation: true,
        notes: '   ',
      },
    });
    flushSync();
    expect(
      [...target.querySelectorAll('.hf-ask .hf-acts-row button')].map((button) =>
        button.textContent?.trim(),
      ),
      'an empty note offers Done and Not now alone, no send feedback',
    ).toEqual(['Done', 'Not now']);
  });

  /// **The feedback answer carries the line's words**: the person's note goes
  /// to the agent as their message, and the ending is feedback rather than a
  /// decline.
  it('sends the feedback with the line note when the feedback door is pressed', async () => {
    await stop();
    surface.viewer = 1;
    surface.controller = 1;
    const target = document.createElement('div');
    document.body.appendChild(target);
    const onfeedback = vi.fn();
    shown = mount(TakeoverBar, {
      target,
      props: {
        title: 'browser hand-off',
        onback: () => {},
        ondone: () => {},
        onnotnow: () => {},
        onfeedback,
        dictation: true,
        notes: 'the upload form rejected the file',
      },
    });
    flushSync();
    const feedback = [...target.querySelectorAll('button')].find((button) =>
      button.textContent.includes('send feedback'),
    );
    if (feedback === undefined) throw new Error('the bar draws no feedback door');
    feedback.click();
    flushSync();
    expect(onfeedback).toHaveBeenCalledWith('the upload form rejected the file');
  });

  /// **Done and Not now carry the line's words too**: the note is optional for
  /// every answer, not only feedback.
  it('sends the line note with Done and Not now', async () => {
    await stop();
    surface.viewer = 1;
    surface.controller = 1;
    const target = document.createElement('div');
    document.body.appendChild(target);
    const ondone = vi.fn();
    const onnotnow = vi.fn();
    shown = mount(TakeoverBar, {
      target,
      props: {
        title: 'browser hand-off',
        onback: () => {},
        ondone,
        onnotnow,
        onfeedback: () => {},
        notes: 'the staging chip is missing',
      },
    });
    flushSync();
    const done = [...target.querySelectorAll('button')].find((button) =>
      button.textContent.includes('Done'),
    );
    if (done === undefined) throw new Error('the bar draws no Done');
    done.click();
    flushSync();
    expect(ondone).toHaveBeenCalledWith('the staging chip is missing');

    const notNow = [...target.querySelectorAll('button')].find((button) =>
      button.textContent.includes('Not now'),
    );
    if (notNow === undefined) throw new Error('the bar draws no Not now');
    notNow.click();
    flushSync();
    expect(onnotnow).toHaveBeenCalledWith('the staging chip is missing');
  });

  /// **The answers wait for the take**: a person dictating the note finishes
  /// before picking an ending, so the three doors are not drawn mid-take.
  it('waits for a running take before offering the answers', async () => {
    await stop();
    surface.viewer = 1;
    surface.controller = 1;
    const target = document.createElement('div');
    document.body.appendChild(target);
    shown = mount(TakeoverBar, {
      target,
      props: {
        title: 'browser hand-off',
        onback: () => {},
        ondone: () => {},
        onnotnow: () => {},
        onfeedback: () => {},
        phase: 'recording',
        take: barTake,
        notes: 'the staging chip is missing',
      },
    });
    flushSync();
    const labels = [...target.querySelectorAll('button')].map((button) =>
      button.textContent.trim(),
    );
    expect(labels, 'no answers mid-take').not.toContain('Done');
    expect(labels, 'and no deferral either').not.toContain('Not now');
    expect(
      labels.some((label) => label.includes('send feedback')),
      'and no feedback door',
    ).toBe(false);
  });

  /// **The answers wait for the take's open too**: the microphone is opening,
  /// so the line is not answerable yet.
  it('waits for the mic open before offering the answers', async () => {
    await stop();
    surface.viewer = 1;
    surface.controller = 1;
    const target = document.createElement('div');
    document.body.appendChild(target);
    shown = mount(TakeoverBar, {
      target,
      props: {
        title: 'browser hand-off',
        onback: () => {},
        ondone: () => {},
        onnotnow: () => {},
        onfeedback: () => {},
        opening: true,
        notes: 'the staging chip is missing',
      },
    });
    flushSync();
    const labels = [...target.querySelectorAll('button')].map((button) =>
      button.textContent.trim(),
    );
    expect(labels, 'no answers while the mic opens').not.toContain('Done');
    expect(labels, 'and no deferral either').not.toContain('Not now');
    expect(
      labels.some((label) => label.includes('send feedback')),
      'and no feedback door',
    ).toBe(false);
  });

  /// **A refusal is the take's, not the ask's**: the answers stay live while
  /// the line says why the mic did not open.
  it('answers while a take refusal is drawn', async () => {
    await stop();
    surface.viewer = 1;
    surface.controller = 1;
    const target = document.createElement('div');
    document.body.appendChild(target);
    const ondone = vi.fn();
    shown = mount(TakeoverBar, {
      target,
      props: {
        title: 'browser hand-off',
        onback: () => {},
        ondone,
        onnotnow: () => {},
        onfeedback: () => {},
        takeline: { tone: 'bad', text: 'the microphone did not open' },
        notes: 'the staging chip is missing',
      },
    });
    flushSync();
    const done = [...target.querySelectorAll('button')].find((button) =>
      button.textContent.includes('Done'),
    );
    if (done === undefined) throw new Error('the bar draws no Done');
    done.click();
    flushSync();
    expect(ondone).toHaveBeenCalledWith('the staging chip is missing');
  });

  /// **The deck's note field is named, not only placeheld.** A screen reader
  /// reads the placeholder as a hint, not the field's name.
  it('names the note line for a screen reader', async () => {
    await stop();
    surface.viewer = 1;
    surface.controller = 1;
    const target = document.createElement('div');
    document.body.appendChild(target);
    shown = mount(TakeoverBar, {
      target,
      props: {
        title: 'browser hand-off',
        onback: () => {},
        ondone: () => {},
        onnotnow: () => {},
        onfeedback: () => {},
      },
    });
    flushSync();
    const line = target.querySelector('.hf-ask textarea');
    if (!(line instanceof HTMLTextAreaElement)) throw new Error('the bar drew no note line');
    expect(
      line.getAttribute('aria-label'),
      'the note field carries a persistent accessible name',
    ).toBe('an optional note for the agent');
  });

  /// **The line names its own box.** The caret table routes by this name, so
  /// a line wearing the dock's is indistinguishable from the dock's box in
  /// every rule that reads it.
  it('names the note line as the bar, not the dock', async () => {
    await stop();
    surface.viewer = 1;
    surface.controller = 1;
    const target = document.createElement('div');
    document.body.appendChild(target);
    shown = mount(TakeoverBar, {
      target,
      props: {
        title: 'browser hand-off',
        onback: () => {},
        ondone: () => {},
        onnotnow: () => {},
        onfeedback: () => {},
      },
    });
    flushSync();
    const line = target.querySelector('.hf-ask textarea');
    if (!(line instanceof HTMLTextAreaElement)) throw new Error('the bar drew no note line');
    expect(line.dataset['editor'], 'the line is its own box in the caret table').toBe('bar');
  });
});

/**
 * **The bar is the only thing on screen while it is up**, so it owns the
 * keyboard: it takes focus when it opens, Tab cannot walk out of it into the
 * chat the native layer is covering, and closing it gives focus back.
 */
describe("the takeover bar's keyboard", () => {
  /** A bar with every action a parked hand-off draws, so Tab has more than one stop. */
  async function full(): Promise<HTMLElement> {
    await stop();
    surface.viewer = 1;
    surface.controller = 1;
    const target = document.createElement('div');
    document.body.appendChild(target);
    shown = mount(TakeoverBar, {
      target,
      props: {
        title: 'browser hand-off',
        onback: () => {},
        ondone: () => {},
        onnotnow: () => {},
        onfeedback: () => {},
      },
    });
    flushSync();
    return target;
  }

  function pressTab(element: Element, shift = false): void {
    element.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Tab',
        shiftKey: shift,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
  }

  function controls(target: HTMLElement): HTMLElement[] {
    return [
      ...target.querySelectorAll<HTMLElement>(
        '.takeover-region a[href], .takeover-region button, .takeover-region textarea, .takeover-region input, .takeover-region [tabindex]:not([tabindex="-1"])',
      ),
    ].filter((el) => !el.hasAttribute('disabled') && el.getAttribute('aria-hidden') !== 'true');
  }

  it('takes the keyboard into the bar when it opens', async () => {
    const target = await full();
    expect(
      document.activeElement,
      'the bar holds focus, so a key cannot land in the chat behind the page',
    ).toBe(target.querySelector('.takeover-region'));
  });

  it('wraps Tab at both ends, so the keyboard cannot leave the bar', async () => {
    const target = await full();
    const stops = controls(target);
    expect(stops.length, 'the bar draws more than one stop').toBeGreaterThan(1);
    const first = stops[0];
    const last = stops[stops.length - 1];
    if (first === undefined || last === undefined) throw new Error('the bar lost its controls');

    last.focus();
    pressTab(last);
    expect(document.activeElement, 'Tab from the last stop wraps to the first').toBe(first);

    first.focus();
    pressTab(first, true);
    expect(document.activeElement, 'Shift+Tab from the first wraps to the last').toBe(last);
  });

  it('gives the keyboard back to whatever had it when the bar closes', async () => {
    const behind = document.createElement('button');
    behind.textContent = 'the chat';
    document.body.appendChild(behind);
    behind.focus();
    const target = document.createElement('div');
    document.body.appendChild(target);
    const mounted = mount(TakeoverBar, {
      target,
      props: { title: 'browser hand-off', onback: () => {} },
    });
    flushSync();
    expect(document.activeElement, 'the bar took the keyboard on open').not.toBe(behind);
    await unmount(mounted);
    expect(document.activeElement, 'and hands it back on close').toBe(behind);
    document.body.innerHTML = '';
  });

  /**
   * **The note field stops its own keys**, so the bar has to trap them
   * before that: with no answer row the field is the last stop, and a Tab
   * from it used to leave the takeover (#2571).
   */
  it('wraps Tab from the note field, whose keys stop inside it', async () => {
    await stop();
    surface.viewer = 1;
    surface.controller = 1;
    const target = document.createElement('div');
    document.body.appendChild(target);
    shown = mount(TakeoverBar, {
      target,
      props: {
        title: 'browser hand-off',
        reason: 'an ask with words on the line',
        onback: () => {},
        notes: 'words to keep',
      },
    });
    flushSync();
    const field = target.querySelector('.hf-ask textarea');
    if (!(field instanceof HTMLTextAreaElement)) throw new Error('the bar drew no note field');
    expect(controls(target).at(-1), 'precondition: the field is the last stop').toBe(field);
    // **The field's own handler ends the event for its ancestors**, so the
    // bar only sees a Tab pressed there from the capture phase.
    field.addEventListener('keydown', (event) => event.stopPropagation());
    field.focus();
    pressTab(field);
    expect(
      document.activeElement,
      'Tab from the last stop wraps to the first, not into the chat',
    ).toBe(controls(target)[0]);
  });

  /// **Shift+Tab from the bar's own focus is the other end**: the browser
  /// would walk backwards out of the bar, so the trap takes it to the last stop.
  it('wraps Shift+Tab from the bar itself to its last control', async () => {
    const target = await full();
    const bar = target.querySelector('.takeover-region');
    if (!(bar instanceof HTMLElement)) throw new Error('the bar was not drawn');
    const stops = controls(target);
    bar.focus();
    pressTab(bar, true);
    expect(document.activeElement, 'Shift+Tab from the bar wraps to its last stop').toBe(
      stops[stops.length - 1],
    );
  });

  /// **Focus the bar no longer holds is not its to move**: a person who put
  /// the keyboard somewhere else while the takeover was up keeps it there.
  it('gives the keyboard back only when the bar still holds it', async () => {
    const before = document.createElement('button');
    before.textContent = 'before';
    const elsewhere = document.createElement('button');
    elsewhere.textContent = 'elsewhere';
    const page = document.createElement('div');
    page.append(before, elsewhere);
    document.body.append(page);
    before.focus();
    const target = document.createElement('div');
    document.body.append(target);
    const mounted = mount(TakeoverBar, {
      target,
      props: { title: 'browser hand-off', onback: () => {} },
    });
    flushSync();
    elsewhere.focus();
    await unmount(mounted);
    expect(document.activeElement, 'a focus the bar let go is not taken back').toBe(elsewhere);
    document.body.innerHTML = '';
  });

  /**
   * **Everything behind the bar is inert, and the bar is inside that page**
   * (#2571): the walk gates each sibling on the bar's own path, so the chat,
   * rail and composer stop being tabbable while the picture covers them, and
   * the attributes are given back when it lowers.
   */
  it('gates the page behind the bar inert, and gives it back on close', async () => {
    const page = document.createElement('div');
    const rail = document.createElement('div');
    const picture = document.createElement('div');
    picture.className = 'takeover';
    const host = document.createElement('div');
    page.append(rail, picture, host);
    document.body.append(page);
    const mounted = mount(TakeoverBar, {
      target: host,
      props: { title: 'browser hand-off', onback: () => {} },
    });
    flushSync();
    expect(rail.hasAttribute('inert'), 'the page behind is inert').toBe(true);
    expect(
      picture.hasAttribute('inert'),
      'the picture is kept live: its canvas and keyboard field are in there',
    ).toBe(false);
    expect(page.hasAttribute('inert'), "the bar's own path stays live").toBe(false);
    await unmount(mounted);
    expect(rail.hasAttribute('inert'), 'and the page behind is given back').toBe(false);
    document.body.innerHTML = '';
  });
});

/** **An ask with no words draws no row**: a blank reason would otherwise be an
 *  empty bordered strip that says nothing and takes the page's room. */
describe("the bar's ask", () => {
  async function drawn(reason: string | null): Promise<HTMLElement> {
    if (shown !== null) await unmount(shown);
    document.body.innerHTML = '';
    const target = document.createElement('div');
    document.body.appendChild(target);
    shown = mount(TakeoverBar, {
      target,
      props: { title: 'browser hand-off', reason, onback: () => {} },
    });
    flushSync();
    return target;
  }

  it('draws the ask only when it has words', async () => {
    expect((await drawn(null)).querySelector('.hf-reason'), 'no reason, no row').toBeNull();
    expect(
      (await drawn('   ')).querySelector('.hf-reason'),
      'a blank reason draws no row either',
    ).toBeNull();
    const reason = (await drawn('The sign-in page is showing a CAPTCHA.')).querySelector(
      '.hf-reason',
    );
    expect(reason?.lastElementChild?.textContent, 'and words are drawn as they came').toBe(
      'The sign-in page is showing a CAPTCHA.',
    );
  });
});

/**
 * **The docked ask deck is a fixed band at the bottom**, so the page canvas has
 * to stop above it: the bar watches the `.takeover-deck` wrapper's height,
 * padding included, and hands it to the surface store, so the browser
 * surface's bottom edge follows it.
 */
describe("the takeover bar's deck height observer", () => {
  const connection = {
    onMessage: () => () => {},
    onBrowserFrame: () => () => {},
    browserInput: () => {},
  } as unknown as Connection;

  it('observes the deck, reports its height to the surface and clears it on teardown', async () => {
    const original: unknown = Reflect.get(globalThis, 'ResizeObserver');
    const observers: Watching[] = [];
    class Watching {
      run: () => void;
      nodes: Element[] = [];
      disconnected = false;
      constructor(run: () => void) {
        this.run = run;
        observers.push(this);
      }
      observe(node: Element): void {
        this.nodes.push(node);
      }
      disconnect(): void {
        this.disconnected = true;
      }
    }
    Reflect.set(globalThis, 'ResizeObserver', Watching);
    let surfaceApp: ReturnType<typeof mount> | null = null;
    try {
      await stop();
      surface.deckHeight = 0;
      const target = document.createElement('div');
      document.body.appendChild(target);
      shown = mount(TakeoverBar, {
        target,
        props: {
          title: 'browser hand-off',
          onback: () => {},
          ondone: () => {},
          onnotnow: () => {},
        },
      });
      flushSync();
      const deck = target.querySelector('.takeover-deck');
      if (!(deck instanceof HTMLElement)) throw new Error('the bar drew no deck wrapper');
      const deckObserver = observers.find((observer) => observer.nodes.includes(deck));
      expect(deckObserver, 'the bar observes the deck wrapper').toBeDefined();
      if (deckObserver === undefined) throw new Error('the deck is unobserved');

      const surfaceTarget = document.createElement('div');
      document.body.appendChild(surfaceTarget);
      surfaceApp = mount(BrowserSurface, { target: surfaceTarget, props: { connection } });
      flushSync();
      const takeover = surfaceTarget.querySelector<HTMLElement>('.takeover');
      if (takeover === null) throw new Error('the browser surface drew no takeover');
      expect(takeover.style.bottom, 'no deck yet').toBe('0px');

      Object.defineProperty(deck, 'getBoundingClientRect', {
        configurable: true,
        value: () => ({
          height: 120,
          width: 0,
          x: 0,
          y: 0,
          top: 0,
          left: 0,
          right: 0,
          bottom: 0,
          toJSON: () => ({}),
        }),
      });
      deckObserver.run();
      flushSync();
      expect(surface.deckHeight, 'the deck height reaches the surface store').toBe(120);
      expect(takeover.style.bottom, 'and the page canvas stops above the deck').toBe('120px');

      await unmount(shown);
      shown = null;
      flushSync();
      expect(deckObserver.disconnected, 'teardown disconnects the observer').toBe(true);
      expect(surface.deckHeight, 'and zeroes the deck height').toBe(0);
      expect(takeover.style.bottom, 'so the page canvas reaches the bottom again').toBe('0px');

      await unmount(surfaceApp);
      surfaceApp = null;
    } finally {
      if (surfaceApp !== null) await unmount(surfaceApp);
      Reflect.set(globalThis, 'ResizeObserver', original);
    }
  });
});

/**
 * **The page canvas and the bar are two panes with one keyboard between
 * them.** The live surface's hidden field is the page pane; the bar is the
 * other. The pane chords move the keyboard between them, the bar's hint names
 * the move while the page holds the keys, and a failed page has no field to
 * move to, so the bar keeps the keyboard.
 */
describe("the takeover bar's keyboard over the page canvas", () => {
  const holds = vi.mocked(pageHoldsKeyboard);
  const ask = vi.mocked(focusPage);
  const askBar = vi.mocked(focusBar);

  /** One bar over a page in the given phase, mounted for one test. */
  async function canvasBar(phase: 'live' | 'failed', feedback = false): Promise<HTMLElement> {
    await stop();
    surface.phase = phase;
    surface.viewer = 1;
    surface.controller = 1;
    const target = document.createElement('div');
    document.body.appendChild(target);
    shown = mount(TakeoverBar, {
      target,
      props: {
        title: 'browser hand-off',
        onback: () => {},
        ondone: () => {},
        onnotnow: () => {},
        onfeedback: feedback ? () => {} : null,
      },
    });
    flushSync();
    return target;
  }

  function paneChord(element: Element, key: 'ArrowUp' | 'ArrowDown'): KeyboardEvent {
    const chord = new KeyboardEvent('keydown', {
      key,
      metaKey: true,
      altKey: true,
      bubbles: true,
      cancelable: true,
    });
    element.dispatchEvent(chord);
    flushSync();
    return chord;
  }

  beforeEach(() => {
    holds.mockReturnValue(false);
    ask.mockReset();
    ask.mockReturnValue(Promise.resolve());
    askBar.mockReset();
    askBar.mockReturnValue(Promise.resolve());
  });

  it('takes the keyboard into the bar when the takeover opens on a live page', async () => {
    const target = await canvasBar('live');
    expect(document.activeElement, 'the bar holds focus on open').toBe(
      target.querySelector('.takeover-region'),
    );
    expect(target.querySelector('.hf-kbd'), 'the bar has the keys, so no hint').toBeNull();
    expect(
      target.querySelector('.takeover-region')?.getAttribute('aria-keyshortcuts'),
      'and no chord is announced to the pane that already has them',
    ).toBeNull();
  });

  /// **The chord is the only door from the page into the bar**, so the bar
  /// names it while the page field holds the keys: one in the accessibility
  /// tree, one the eye can read, and both go once the chord has been used.
  it('announces the pane chord and draws its hint while the page holds the keys', async () => {
    const target = await canvasBar('live');
    const bar = target.querySelector('.takeover-region');
    const page = document.createElement('input');
    document.body.appendChild(page);
    page.focus();
    surface.pageKeys = true;
    flushSync();
    expect(bar?.getAttribute('aria-keyshortcuts')).toBe('Meta+Alt+ArrowDown Meta+Alt+ArrowUp');
    expect(target.querySelector('.hf-kbd')?.textContent, 'the hint is readable').toContain(
      'to the bar',
    );
    window.dispatchEvent(new Event('forge-bar-focus'));
    flushSync();
    expect(document.activeElement, 'the chord put the keyboard in the bar').toBe(bar);
    expect(target.querySelector('.hf-kbd'), 'the chord has been used: the hint is done').toBeNull();
    expect(
      bar?.getAttribute('aria-keyshortcuts'),
      'and the bar that holds the keys announces no move',
    ).toBeNull();
  });

  /// **The hint follows the real keyboard holder, not the bar's focus**:
  /// a surface whose field does not have the keys (a watcher, or a
  /// controller whose focus went to the body) advertises no pane move.
  it('draws no hint or chord while the page field does not hold the keys', async () => {
    const target = await canvasBar('live');
    const bar = target.querySelector('.takeover-region');
    expect(surface.pageKeys).toBe(false);
    expect(target.querySelector('.hf-kbd'), 'no page pane holds the keys').toBeNull();
    expect(bar?.getAttribute('aria-keyshortcuts'), 'and none is announced').toBeNull();
    surface.pageKeys = true;
    flushSync();
    expect(target.querySelector('.hf-kbd'), 'the page field has them now').not.toBeNull();
    expect(bar?.getAttribute('aria-keyshortcuts')).toBe('Meta+Alt+ArrowDown Meta+Alt+ArrowUp');
    surface.pageKeys = false;
    flushSync();
    expect(target.querySelector('.hf-kbd'), 'the field let them go').toBeNull();
    expect(bar?.getAttribute('aria-keyshortcuts')).toBeNull();
  });

  /// **The pane chord works from body focus too**: a controller whose focus
  /// fell to the body asks the bar for the keyboard instead of leaving the
  /// chord dead.
  it('takes the keyboard into the bar on the pane chord from body focus', async () => {
    const target = await canvasBar('live');
    const outside = document.createElement('div');
    outside.tabIndex = -1;
    document.body.appendChild(outside);
    outside.focus();
    expect(document.activeElement).toBe(outside);
    const chord = paneChord(outside, 'ArrowDown');
    expect(chord.defaultPrevented, 'the pane chord is claimed').toBe(true);
    expect(askBar, 'the controller asks the bar for the keyboard').toHaveBeenCalledTimes(1);
    expect(ask, 'and the page is not asked').not.toHaveBeenCalled();
    expect(target.querySelector('.takeover-region'), 'the bar is mounted').not.toBeNull();
  });

  /// **A window-targeted chord while the bar holds the keys hands them to
  /// the page**, the other half of the window-level routing.
  it('hands the keyboard to the page from a window chord while the bar holds focus', async () => {
    const target = await canvasBar('live');
    const bar = target.querySelector<HTMLElement>('.takeover-region');
    if (bar === null) throw new Error('the bar was not drawn');
    bar.focus();
    const chord = new KeyboardEvent('keydown', {
      key: 'ArrowUp',
      metaKey: true,
      altKey: true,
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(chord);
    flushSync();
    expect(chord.defaultPrevented).toBe(true);
    expect(ask, 'the page field is asked for the keyboard').toHaveBeenCalledTimes(1);
    expect(askBar, 'the bar already had it').not.toHaveBeenCalled();
  });

  /// **A watcher is not thrown around by the chord**: it has no page
  /// keyboard to drive, so a body-focused chord leaves focus and the event
  /// alone, and no hint advertises a move that does nothing.
  it('leaves a watcher on body focus and steals no focus on the pane chord', async () => {
    const target = await canvasBar('live');
    surface.controller = null;
    surface.pageKeys = false;
    flushSync();
    const outside = document.createElement('div');
    outside.tabIndex = -1;
    document.body.appendChild(outside);
    outside.focus();
    const chord = paneChord(outside, 'ArrowUp');
    expect(chord.defaultPrevented, 'a watcher claims nothing').toBe(false);
    expect(ask, 'no page keyboard to hand over').not.toHaveBeenCalled();
    expect(askBar, 'and no focus to take').not.toHaveBeenCalled();
    expect(document.activeElement, 'the watcher keeps its focus').toBe(outside);
    expect(target.querySelector('.hf-kbd'), 'no hint for a move that does not exist').toBeNull();
  });

  it('takes the keyboard when the page hands it over', async () => {
    const target = await canvasBar('live');
    window.dispatchEvent(new Event('forge-bar-focus'));
    flushSync();
    expect(document.activeElement, 'the bar took the keys').toBe(
      target.querySelector('.takeover-region'),
    );
  });

  it('hands the keyboard back to the page on the pane chord, and lets the focus go', async () => {
    const target = await canvasBar('live');
    const button = target.querySelector<HTMLButtonElement>('.hf-btn');
    if (button === null) throw new Error('the bar drew no control');
    button.focus();
    const chord = paneChord(button, 'ArrowUp');
    expect(ask, 'the page field is asked for the keyboard').toHaveBeenCalledTimes(1);
    expect(
      document.activeElement,
      'the DOM gives the focus up with the keys, rather than ringing a control they cannot reach',
    ).not.toBe(button);
    expect(chord.defaultPrevented, 'the chord is the bar panes, not the page').toBe(true);
  });

  it('gives the focus up when the page takes the keyboard back', async () => {
    const target = await canvasBar('live');
    const button = target.querySelector<HTMLButtonElement>('.hf-btn');
    if (button === null) throw new Error('the bar drew no control');
    button.focus();
    window.dispatchEvent(new Event('forge-page-focus'));
    flushSync();
    expect(document.activeElement, 'the ring goes with the keyboard').not.toBe(button);
  });

  /// **A focus inside the bar is the keyboard's too**: a take's landing puts
  /// the caret in the note field while a native page still holds AppKit's
  /// first responder, so a link that wraps one is asked to hand the keys over.
  it('asks the shell for the keyboard when focus lands inside it', async () => {
    holds.mockReturnValue(true);
    const target = await canvasBar('live');
    askBar.mockClear();
    const button = target.querySelector<HTMLButtonElement>('.hf-btn');
    if (button === null) throw new Error('the bar drew no control');
    button.focus();
    flushSync();
    expect(
      askBar,
      'the webview must take the keys for the DOM focus to mean anything',
    ).toHaveBeenCalledTimes(1);
  });

  it('asks for nothing where this document already owns the keyboard', async () => {
    holds.mockReturnValue(false);
    const target = await canvasBar('live');
    const button = target.querySelector<HTMLButtonElement>('.hf-btn');
    if (button === null) throw new Error('the bar drew no control');
    button.focus();
    flushSync();
    expect(askBar, 'no native page holds a keyboard to take back').not.toHaveBeenCalled();
  });

  /// **A watcher has no page keyboard to drive**, so the chord keeps the
  /// focus in the bar rather than dropping it on the body.
  it('keeps the bar on the pane chord for a viewer that does not hold control', async () => {
    const target = await canvasBar('live');
    surface.controller = null;
    flushSync();
    const button = target.querySelector<HTMLButtonElement>('.hf-btn');
    if (button === null) throw new Error('the bar drew no control');
    button.focus();
    const chord = paneChord(button, 'ArrowDown');
    expect(chord.defaultPrevented, 'the chord is still the panes').toBe(true);
    expect(ask, 'a watcher moves nothing to the page').not.toHaveBeenCalled();
    expect(document.activeElement, 'and the ring stays where the person put it').toBe(button);
  });

  /// **The note field keeps its own editing keys**: the bar claims only the
  /// pane chords, so Cmd+A in the field is ordinary editing.
  it('lets the note field keep its own editing chords', async () => {
    const target = await canvasBar('live', true);
    const field = target.querySelector('.hf-ask textarea');
    if (!(field instanceof HTMLTextAreaElement)) throw new Error('the bar drew no note field');
    field.focus();
    const chord = new KeyboardEvent('keydown', {
      key: 'a',
      metaKey: true,
      bubbles: true,
      cancelable: true,
    });
    field.dispatchEvent(chord);
    flushSync();
    expect(chord.defaultPrevented, 'the field edits its own text').toBe(false);
    expect(ask, 'and no pane moves').not.toHaveBeenCalled();
    expect(document.activeElement).toBe(field);
  });

  /// **A failed page has no field to hold anything**, so the bar is the only
  /// thing left to act on and takes the keyboard itself.
  it('takes the keyboard when the page failed, with no picture to hold it', async () => {
    const target = await canvasBar('failed');
    expect(document.activeElement, 'the bar is the surface that remains').toBe(
      target.querySelector('.takeover-region'),
    );
    // **No page pane means no chord to name**: a failed surface has nothing
    // to move the keyboard to, so the region must not advertise the keys.
    const bar = target.querySelector('.takeover-region');
    expect(bar?.getAttribute('aria-keyshortcuts'), 'no pane, no announcement').toBeNull();
    expect(
      target.querySelector('.hf-kbd'),
      'and no hint for a move that does not exist',
    ).toBeNull();
  });

  /// **The failure lands under a bar that is already up**, which is the case
  /// the mount cannot cover: the page field held the keys, its picture is
  /// taken down with the failure, and the bar is what the keyboard has left.
  it('takes the keyboard when the page fails under it', async () => {
    const target = await canvasBar('live');
    const page = document.createElement('input');
    document.body.appendChild(page);
    page.focus();
    flushSync();
    expect(document.activeElement, 'the page field holds the keys while it is live').not.toBe(
      target.querySelector('.takeover-region'),
    );
    surface.phase = 'failed';
    flushSync();
    expect(document.activeElement, 'the picture is gone, so the bar takes them').toBe(
      target.querySelector('.takeover-region'),
    );
  });

  /// **An open modal owns the keyboard**: a pane chord while the file prompt
  /// is up must not move focus to the bar behind the dialog.
  it('leaves the keyboard in an open modal dialog on the pane chord', async () => {
    const target = await canvasBar('live');
    const modal = document.createElement('div');
    modal.setAttribute('role', 'dialog');
    modal.setAttribute('aria-modal', 'true');
    modal.tabIndex = -1;
    document.body.appendChild(modal);
    modal.focus();
    flushSync();
    askBar.mockClear();
    const chord = paneChord(modal, 'ArrowDown');
    expect(chord.defaultPrevented, 'the dialog owns its keys').toBe(false);
    expect(askBar, 'the bar behind the modal is not asked for focus').not.toHaveBeenCalled();
    expect(document.activeElement, 'the modal keeps the keyboard').toBe(modal);
    expect(target.querySelector('.takeover-region'), 'the bar is still mounted').not.toBeNull();
  });

  /// **A failure under the file prompt waits for the prompt to close**: the
  /// dialog owns the keyboard while it is open, and the failed bar takes it
  /// once the prompt leaves rather than leaving focus on the body.
  it('takes the keyboard into the failed bar once an open file prompt closes', async () => {
    window.history.replaceState({ base: true }, '', '/');
    const target = await canvasBar('live');
    const bar = target.querySelector<HTMLElement>('.takeover-region');
    if (bar === null) throw new Error('the bar was not drawn');
    // **The page field the prompt opens over is taken down with the failed
    // picture**, so the prompt's own restore has nowhere to land.
    const page = document.createElement('input');
    document.body.appendChild(page);
    page.focus();
    flushSync();
    const answer = chooseFilesPrompt({ id: 1, multiple: false });
    flushSync();
    const dialog = document.querySelector<HTMLElement>('[aria-modal="true"]');
    if (dialog === null) throw new Error('the file prompt did not open');
    expect(document.activeElement, 'the prompt holds the keyboard').toBe(dialog);
    surface.phase = 'failed';
    flushSync();
    expect(document.activeElement, 'the open modal keeps the keyboard').toBe(dialog);
    page.remove();

    const cancel = [...dialog.querySelectorAll('button')].find(
      (button) => button.textContent.trim() === 'Cancel',
    );
    if (!(cancel instanceof HTMLButtonElement)) throw new Error('the prompt draws no Cancel');
    cancel.click();
    await expect(answer).resolves.toEqual([]);
    flushSync();
    expect(document.activeElement, 'the failed bar takes the keyboard back').toBe(bar);
    await vi.waitFor(() => expect(window.history.state).toEqual({ base: true }));
  });

  /// **An open modal owns the keyboard**: a page failure under the file
  /// prompt must not steal focus to the bar behind the dialog.
  it('leaves the keyboard in an open modal dialog when the page fails', async () => {
    await canvasBar('live');
    const modal = document.createElement('div');
    modal.setAttribute('role', 'dialog');
    modal.setAttribute('aria-modal', 'true');
    modal.tabIndex = -1;
    document.body.appendChild(modal);
    modal.focus();
    flushSync();
    expect(document.activeElement).toBe(modal);
    surface.phase = 'failed';
    flushSync();
    expect(document.activeElement, 'the modal keeps the keyboard').toBe(modal);
  });

  it('keeps the keyboard when the chord has no page to hand it to', async () => {
    const target = await canvasBar('failed');
    const bar = target.querySelector('.takeover-region');
    if (bar === null) throw new Error('the bar was not drawn');
    const chord = paneChord(bar, 'ArrowUp');
    expect(ask, 'no picture, no ask').not.toHaveBeenCalled();
    expect(document.activeElement, 'and the keyboard stays where the bar took it').toBe(bar);
    expect(chord.defaultPrevented, 'no page pane, so the chord is not claimed').toBe(false);
  });
});
