// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { canAttach, listTabs, onConnection, onTabs } from '../browser/link';
import type { BrowserTabList } from '../protocol';
import type { SessionSlot } from '../wire/types';
import BrowserSegment from './BrowserSegment.svelte';

type Remembered = { number: number; person: boolean } | null;

const { openSurface, closeSurface, rememberedRow, surface } = vi.hoisted(() => ({
  openSurface: vi.fn(
    (_profile: string | null, _slot: unknown, _tab: number | null): Promise<string | null> =>
      Promise.resolve(null),
  ),
  closeSurface: vi.fn((_profile: string | null, _slot: unknown): Promise<string | null> =>
    Promise.resolve(null),
  ),
  // **The page the seat's surface last showed**, which the badge reopens
  // when the listing still carries it; null unless a test names one.
  rememberedRow: vi.fn((_seat: unknown): Remembered => null),
  // The surface store's fields the badge reads: whether a surface is up, the
  // profile and tab it shows, and the two role holders.
  surface: {
    phase: 'closed',
    profile: null as string | null,
    attachedProfile: null as string | null,
    tab: null as number | null,
    viewer: null as number | null,
    controller: null as number | null,
  },
}));
vi.mock('../browser/surface.svelte', () => ({ openSurface, closeSurface, rememberedRow, surface }));

const SLOT: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

/** One profile's tabs, as the shell answers the read. */
function tabs(over: Partial<BrowserTabList> = {}): BrowserTabList {
  return {
    profile: 'TestOrg/work',
    id: 3,
    up: true,
    connected: true,
    closing_at_ms: null,
    rows: [],
    ...over,
  };
}

/** One tab row, with the server's own fields; an override may be unreadable. */
function row(over: Record<string, unknown> = {}): BrowserTabList['rows'][number] {
  return {
    number: 1,
    title: 'portal',
    url: 'https://x/',
    owner: { org: 'TestOrg', project: 'proj', label: 'orchestrator' },
    person: false,
    opener: null,
    state: 'idle',
    dialog: null,
    ...over,
  };
}

/** The shell's viewer, mocked so the badge's reads and calls have states to drive. */
vi.mock('../browser/link', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../browser/link')>();
  return {
    ...actual,
    canAttach: vi.fn(() => true),
    listTabs: vi.fn(() =>
      Promise.resolve({
        profile: 'TestOrg/work',
        id: 3,
        up: true,
        connected: true,
        closing_at_ms: null,
        rows: [],
      }),
    ),
    onTabs: vi.fn(() => Promise.resolve(() => {})),
    onConnection: vi.fn(() => Promise.resolve(() => {})),
  };
});

let mounted: ReturnType<typeof mount> | null = null;

/** One mounted badge, and a function that takes it down. */
function show(slot: SessionSlot | null = null) {
  const target = document.createElement('div');
  document.body.appendChild(target);
  mounted = mount(BrowserSegment, { target, props: { slot } });
  flushSync();
  return {
    target,
    stop: () => {
      if (mounted !== null) {
        void unmount(mounted);
        mounted = null;
      }
    },
  };
}

const toggle = (target: HTMLElement): HTMLButtonElement => {
  const button = target.querySelector<HTMLButtonElement>('.bz-tog');
  if (button === null) throw new Error('no toggle');
  return button;
};

afterEach(() => {
  if (mounted !== null) void unmount(mounted);
  mounted = null;
  vi.mocked(canAttach).mockReturnValue(true);
  vi.mocked(listTabs).mockResolvedValue(tabs());
  vi.mocked(onTabs).mockImplementation(() => Promise.resolve(() => {}));
  vi.mocked(onConnection).mockImplementation(() => Promise.resolve(() => {}));
  vi.mocked(rememberedRow).mockReturnValue(null);
  surface.phase = 'closed';
  surface.profile = null;
  surface.attachedProfile = null;
  surface.tab = null;
  surface.viewer = null;
  surface.controller = null;
  openSurface.mockClear();
  closeSurface.mockClear();
  document.body.innerHTML = '';
});

describe('the browser badge', () => {
  /// **The badge is the person's door on a slot whose browser has never
  /// opened**: off, and **start** raises the slot's own tab.
  it("is the person's door on a slot with no tab", async () => {
    const shown = show(SLOT);
    await vi.waitFor(() =>
      expect(toggle(shown.target).getAttribute('title'), 'the read landed').toContain(
        'TestOrg/work',
      ),
    );
    const pill = toggle(shown.target);
    expect(pill.textContent).toContain('browser');
    expect(pill.textContent).toContain('off');
    expect(pill.textContent).toContain('start');
    expect(pill.getAttribute('aria-label')).toBe('start the browser');
    pill.click();
    // **A start names no tab**: the server starts or attaches the slot's own.
    await vi.waitFor(() => expect(openSurface).toHaveBeenCalledWith('TestOrg/work', SLOT, null));
    shown.stop();
  });

  /// **Before any list answers the badge says reading, not off.** An unanswered
  /// read is not evidence of no tab, so the door stays live and still opens.
  it('says it is reading before any list answers, and the door still opens', async () => {
    let release: (list: BrowserTabList) => void = () => {};
    vi.mocked(listTabs).mockReturnValueOnce(
      new Promise<BrowserTabList>((resolve) => {
        release = resolve;
      }),
    );
    const shown = show(SLOT);
    const pill = toggle(shown.target);
    expect(pill.textContent).toContain('reading');
    expect(pill.textContent, 'the door still opens').toContain('show');
    expect(pill.querySelector('.dot.idle'), 'the neutral idle dot').not.toBeNull();
    expect(pill.getAttribute('aria-label')).toBe('show the browser, reading');
    expect(pill.getAttribute('title'), 'no claim about a profile yet').not.toContain(
      'TestOrg/work',
    );
    pill.click();
    await vi.waitFor(() => expect(openSurface).toHaveBeenCalledWith(null, SLOT, null));
    release(tabs());
    shown.stop();
  });

  /// **A refused read is drawn, with the shell's own sentence**, and the door
  /// still opens rather than leaving the person with no way in.
  it('says the browser could not be read, and still opens', async () => {
    vi.mocked(listTabs).mockRejectedValueOnce('the browser host is not answering');
    const shown = show(SLOT);
    await vi.waitFor(() =>
      expect(toggle(shown.target).textContent).toContain('the browser could not be read'),
    );
    const pill = toggle(shown.target);
    expect(pill.getAttribute('title'), "the shell's sentence").toBe(
      'the browser host is not answering',
    );
    expect(pill.querySelector('use')?.getAttribute('href'), 'the browser glyph').toBe('#i-web');
    expect(pill.querySelector('svg.bad use')?.getAttribute('href'), 'the bad mark').toBe('#i-x');
    expect(pill.querySelector('.dot.idle'), 'no idle claim').toBeNull();
    expect(pill.getAttribute('aria-label')).toBe('show the browser, the browser could not be read');
    pill.click();
    await vi.waitFor(() => expect(openSurface).toHaveBeenCalledWith(null, SLOT, null));
    shown.stop();
  });

  /// **The slot's own idle tab is the badge's state**, with the idle disc and
  /// **show**; show raises it by slot, never by a tab number.
  it("reads the slot's own idle tab and offers show", async () => {
    vi.mocked(listTabs).mockResolvedValue(tabs({ rows: [row({ number: 4, state: 'idle' })] }));
    const shown = show(SLOT);
    await vi.waitFor(() => expect(toggle(shown.target).textContent).toContain('idle'));
    const pill = toggle(shown.target);
    expect(pill.querySelector('.dot.idle'), 'the idle disc').not.toBeNull();
    expect(pill.querySelector('use')?.getAttribute('href'), 'the browser glyph').toBe('#i-web');
    expect(pill.textContent).toContain('show');
    expect(pill.getAttribute('aria-label')).toBe('show the browser, idle');
    pill.click();
    await vi.waitFor(() => expect(openSurface).toHaveBeenCalledWith('TestOrg/work', SLOT, null));
    shown.stop();
  });

  /// **One slot, one tab**: another seat's tab in the same listing is not this
  /// badge's state, and is not counted anywhere.
  it("ignores another seat's tab", async () => {
    vi.mocked(listTabs).mockResolvedValue(
      tabs({
        rows: [
          row({
            number: 5,
            state: 'in_use',
            owner: { org: 'TestOrg', project: 'proj', label: 'w1' },
          }),
        ],
      }),
    );
    const shown = show(SLOT);
    await vi.waitFor(() =>
      expect(toggle(shown.target).getAttribute('title')).toContain('TestOrg/work'),
    );
    const pill = toggle(shown.target);
    expect(pill.textContent).toContain('off');
    expect(pill.textContent).toContain('start');
    expect(pill.textContent, "another seat's tab is not this badge's").not.toContain('in use');
    shown.stop();
  });

  /// **A person's window is never a page of the slot**, even one the slot
  /// itself owns: it does not move the badge off **start**.
  it("ignores a person's window", async () => {
    vi.mocked(listTabs).mockResolvedValue(
      tabs({ rows: [row({ number: 6, person: true, state: 'in_use' })] }),
    );
    const shown = show(SLOT);
    await vi.waitFor(() =>
      expect(toggle(shown.target).getAttribute('title')).toContain('TestOrg/work'),
    );
    const pill = toggle(shown.target);
    expect(pill.textContent).toContain('off');
    expect(pill.textContent).toContain('start');
    expect(pill.textContent, "a person's window is not the slot's tab").not.toContain('in use');
    shown.stop();
  });

  it('says a parked hand-off is waiting for the person', async () => {
    vi.mocked(listTabs).mockResolvedValue(tabs({ rows: [row({ state: 'held' })] }));
    const shown = show(SLOT);
    await vi.waitFor(() => expect(toggle(shown.target).textContent).toContain('waiting for you'));
    const warn = toggle(shown.target).querySelector('.dot.warn');
    expect(warn, 'the warn dot').not.toBeNull();
    expect(warn?.getAttribute('title')).toBe('a hand-off is waiting here');
    shown.stop();
  });

  it('says a page dialog is waiting', async () => {
    vi.mocked(listTabs).mockResolvedValue(
      tabs({ rows: [row({ dialog: { kind: 'confirm', message: 'Leave this page?' } })] }),
    );
    const shown = show(SLOT);
    await vi.waitFor(() =>
      expect(toggle(shown.target).textContent).toContain('a dialog is waiting'),
    );
    const warn = toggle(shown.target).querySelector('.dot.warn');
    expect(warn, 'the warn dot').not.toBeNull();
    expect(warn?.getAttribute('title')).toBe('a page dialog is holding this tab');
    shown.stop();
  });

  /// **A state this page has no word for is drawn as the server's own**,
  /// never as an idle tab.
  it("draws the server's own word for a state it does not know", async () => {
    vi.mocked(listTabs).mockResolvedValue(tabs({ rows: [row({ state: 'crashed' })] }));
    const shown = show(SLOT);
    await vi.waitFor(() => expect(toggle(shown.target).textContent).toContain('crashed'));
    expect(toggle(shown.target).textContent, 'never read as idle').not.toContain('idle');
    shown.stop();
  });

  /// **The badge is a door only.** The takeover covers and inerts the row
  /// while it is up, so there is no hide and no pressed state: with a live
  /// surface fronting this very tab, the click still opens.
  it('is a door only: no hide, no pressed state', async () => {
    vi.mocked(listTabs).mockResolvedValue(tabs({ rows: [row({ number: 4, state: 'in_use' })] }));
    surface.phase = 'live';
    surface.profile = 'TestOrg/work';
    surface.attachedProfile = 'TestOrg/work';
    surface.tab = 4;
    surface.viewer = 7;
    surface.controller = 7;
    const shown = show(SLOT);
    await vi.waitFor(() => expect(toggle(shown.target).textContent).toContain('in use'));
    const pill = toggle(shown.target);
    expect(pill.textContent, 'no hide word').not.toContain('hide');
    expect(pill.textContent, 'no control claim').not.toContain('you have control');
    expect(pill.hasAttribute('aria-pressed'), 'a door is not a toggle').toBe(false);
    expect(pill.getAttribute('aria-label')).toBe('show the browser, in use');
    pill.click();
    await vi.waitFor(() => expect(openSurface).toHaveBeenCalledWith('TestOrg/work', SLOT, null));
    expect(closeSurface, 'the badge never lowers').not.toHaveBeenCalled();
    shown.stop();
  });

  /// **The badge is one tab, not a list**: a second row never grows a count.
  it('draws no page count', async () => {
    vi.mocked(listTabs).mockResolvedValue(tabs({ rows: [row({ number: 1 }), row({ number: 2 })] }));
    const shown = show(SLOT);
    await vi.waitFor(() => expect(toggle(shown.target).textContent).toContain('idle'));
    expect(shown.target.textContent ?? '').not.toContain('pages');
    expect(shown.target.querySelector('.n'), 'no count cell').toBeNull();
    shown.stop();
  });

  /// **One button, named for its state.** The plain start door is named for
  /// what it does; every other state rides the accessible name.
  it('is one button whose accessible name follows its state', async () => {
    const empty = show(SLOT);
    await vi.waitFor(() =>
      expect(toggle(empty.target).getAttribute('aria-label')).toBe('start the browser'),
    );
    expect(empty.target.querySelectorAll('button'), 'one control, no second button').toHaveLength(
      1,
    );
    empty.stop();

    vi.mocked(listTabs).mockResolvedValue(tabs({ rows: [row()] }));
    const withTab = show(SLOT);
    await vi.waitFor(() =>
      expect(toggle(withTab.target).getAttribute('aria-label')).toBe('show the browser, idle'),
    );
    expect(withTab.target.querySelectorAll('button'), 'one control, no second button').toHaveLength(
      1,
    );
    withTab.stop();
  });

  /// **A page that cannot show the browser says so** instead of drawing a
  /// door that would only fail.
  it('says the page cannot show the browser instead of a door', async () => {
    vi.mocked(canAttach).mockReturnValue(false);
    const shown = show(SLOT);
    await vi.waitFor(() => expect(listTabs).toHaveBeenCalled());
    expect(shown.target.querySelector('button'), 'no door').toBeNull();
    expect(shown.target.textContent).toContain('this page cannot show the browser');
    shown.stop();
  });

  /// **A pushed list moves the badge without a poll**, which is how a tab the
  /// agent opened arrives.
  it('follows a pushed tab list', async () => {
    let push: (answer: BrowserTabList) => void = () => {};
    vi.mocked(onTabs).mockImplementation((fn) => {
      push = fn;
      return Promise.resolve(() => {});
    });
    const shown = show(SLOT);
    await vi.waitFor(() => expect(toggle(shown.target).textContent).toContain('off'));

    push(tabs({ rows: [row({ number: 2 })] }));
    flushSync();
    await vi.waitFor(() => expect(toggle(shown.target).textContent).toContain('idle'));
    shown.stop();
  });

  /// **A push answers the read.** A read issued before the push must not
  /// overwrite what the push already showed when it lands later.
  it('a push answers the read, and an older read cannot flip it back', async () => {
    let release: (list: BrowserTabList) => void = () => {};
    vi.mocked(listTabs).mockReturnValueOnce(
      new Promise<BrowserTabList>((resolve) => {
        release = resolve;
      }),
    );
    let push: (answer: BrowserTabList) => void = () => {};
    vi.mocked(onTabs).mockImplementation((fn) => {
      push = fn;
      return Promise.resolve(() => {});
    });
    const shown = show(SLOT);
    expect(toggle(shown.target).textContent).toContain('reading');

    push(tabs({ rows: [row({ number: 2, state: 'idle' })] }));
    flushSync();
    await vi.waitFor(() => expect(toggle(shown.target).textContent).toContain('idle'));

    release(tabs());
    await Promise.resolve();
    await Promise.resolve();
    expect(toggle(shown.target).textContent).toContain('idle');
    expect(toggle(shown.target).textContent, 'the older read is refused').not.toContain('off');
    shown.stop();
  });

  /// **A push answers a refused read too**: a list that arrives after the
  /// read was refused moves the badge off the failure.
  it('a push answers a refused read', async () => {
    vi.mocked(listTabs).mockRejectedValueOnce('the browser host is not answering');
    let push: (answer: BrowserTabList) => void = () => {};
    vi.mocked(onTabs).mockImplementation((fn) => {
      push = fn;
      return Promise.resolve(() => {});
    });
    const shown = show(SLOT);
    await vi.waitFor(() =>
      expect(toggle(shown.target).textContent).toContain('the browser could not be read'),
    );
    push(tabs({ rows: [row({ number: 2, state: 'idle' })] }));
    flushSync();
    await vi.waitFor(() => expect(toggle(shown.target).textContent).toContain('idle'));
    shown.stop();
  });

  /// **A person window that followed the surface in stays reachable.** The
  /// badge reopens the page the surface last showed when the listing still
  /// carries the same number and kind - **not the title** (a page renames
  /// itself as it loads) **and not the opener** (the server rewrites it when
  /// the tab that opened the window closes while the window stays open).
  it('reopens the remembered page when the listing still carries it', async () => {
    vi.mocked(rememberedRow).mockReturnValue({
      number: 6,
      person: true,
    });
    vi.mocked(listTabs).mockResolvedValue(
      tabs({ rows: [row({ number: 6, person: true, opener: 4, title: 'Sign in to portal' })] }),
    );
    const shown = show(SLOT);
    await vi.waitFor(() =>
      expect(toggle(shown.target).getAttribute('title')).toContain('TestOrg/work'),
    );
    toggle(shown.target).click();
    await vi.waitFor(() => expect(openSurface).toHaveBeenCalledWith('TestOrg/work', SLOT, 6));
    expect(rememberedRow, 'the badge asks for the seat it is for').toHaveBeenCalledWith(SLOT);
    shown.stop();
  });

  /// **A remembered page the listing no longer carries opens nothing by
  /// number**: the number may now be another page, so the slot's own tab is
  /// the door. A different kind at that number is how the badge tells a
  /// replacement from the window it remembered.
  it('opens the slot tab when the remembered page is gone', async () => {
    vi.mocked(rememberedRow).mockReturnValue({
      number: 6,
      person: true,
    });
    vi.mocked(listTabs).mockResolvedValue(tabs({ rows: [row({ number: 6 })] }));
    const shown = show(SLOT);
    await vi.waitFor(() =>
      expect(toggle(shown.target).getAttribute('title')).toContain('TestOrg/work'),
    );
    toggle(shown.target).click();
    await vi.waitFor(() => expect(openSurface).toHaveBeenCalledWith('TestOrg/work', SLOT, null));
    shown.stop();
  });

  /// **A number the listing no longer carries is not a page**: the badge
  /// opens the slot's own tab rather than asking for a tab that is gone.
  it('opens the slot tab when the remembered number is not in the listing', async () => {
    vi.mocked(rememberedRow).mockReturnValue({
      number: 6,
      person: true,
    });
    vi.mocked(listTabs).mockResolvedValue(tabs({ rows: [row({ number: 2 })] }));
    const shown = show(SLOT);
    await vi.waitFor(() =>
      expect(toggle(shown.target).getAttribute('title')).toContain('TestOrg/work'),
    );
    toggle(shown.target).click();
    await vi.waitFor(() => expect(openSurface).toHaveBeenCalledWith('TestOrg/work', SLOT, null));
    shown.stop();
  });

  /// **A reconnect re-reads the tabs.** The push subscription lived on the
  /// socket that dropped; without the read the badge froze on its last list.
  it('re-reads the tabs when the connection is new again', async () => {
    const seen: { notice: (() => void) | null } = { notice: null };
    vi.mocked(onConnection).mockImplementation((fn) => {
      seen.notice = fn;
      return Promise.resolve(() => {});
    });
    const shown = show(SLOT);
    await vi.waitFor(() => expect(listTabs).toHaveBeenCalledTimes(1));

    vi.mocked(listTabs).mockClear();
    vi.mocked(listTabs).mockResolvedValue(tabs({ rows: [row({ number: 3 })] }));
    seen.notice?.();
    await vi.waitFor(() => expect(listTabs).toHaveBeenCalledTimes(1));
    await vi.waitFor(() => expect(toggle(shown.target).textContent).toContain('idle'));
    shown.stop();
  });

  /// **The takeover moving says nothing in this page acted**, so every word
  /// re-reads the row.
  it('re-reads the row when the takeover moves', async () => {
    const shown = show(SLOT);
    await vi.waitFor(() => expect(listTabs).toHaveBeenCalledTimes(1));

    vi.mocked(listTabs).mockClear();
    window.dispatchEvent(new CustomEvent('forge-takeover', { detail: 'lowered' }));
    await vi.waitFor(() => expect(listTabs).toHaveBeenCalledTimes(1));
    shown.stop();
  });

  /// **The idle deadline reads as the minutes the person has**, and the
  /// profile's connection rides the same hover.
  it('names the profile, the connection and the closing time', async () => {
    vi.mocked(listTabs).mockResolvedValue(
      tabs({
        connected: false,
        closing_at_ms: Date.now() + 90_000,
        rows: [row()],
      }),
    );
    const shown = show(SLOT);
    await vi.waitFor(() =>
      expect(toggle(shown.target).getAttribute('title')).toContain(
        'TestOrg/work · the host is up, no driver attached · closing in 2m',
      ),
    );
    shown.stop();
  });
});
