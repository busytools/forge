/**
 * The browser's link: the one seam between what the page draws and what the
 * server's browser is driven through.
 *
 * Every client draws the takeover on its own canvas over the page socket;
 * everything above this file - the surface store, the strip, the dock, the
 * painter - is the same code. A platform check anywhere but here is the
 * defect this interface exists to delete.
 *
 * **A page with no connection draws no browser.** The link answers with its
 * own refusal rather than invoking something that is not there.
 */

import type { BrowserTabList } from '../protocol';
import type { BrowserFrame, BrowserWire, Connection } from '../socket';
import type { SessionSlot } from '../wire/types';
import type { HideAnswer, OpenAnswer } from './host';
import { wireLink } from './wire';

/** What the surface store, the strip and the dock read and call. */
export interface BrowserLink {
  /** Whether this page can reach a browser at all. */
  readonly attachable: boolean;
  /** Whether this page draws the takeover: the takeover's bar and states. */
  readonly drawsSurface: boolean;
  /** Whether the page paints the frames itself, on a canvas. */
  readonly paintsCanvas: boolean;
  /**
   * Whether this page lays the viewed page out to its own box while it is a
   * watcher.
   *
   * **The page is the client behind its own view**, so the wire link lays the
   * page out whenever it watches; the server refuses a watcher's resize under
   * a held role anyway.
   */
  readonly sizesAsWatcher: boolean;
  /**
   * Whether this page re-attaches its surface itself when the connection
   * comes back.
   *
   * The attach lived on the socket that dropped, so the page asks again or
   * the surface keeps a picture no gesture can reach; the wire link answers
   * true on every client.
   */
  readonly reattachesOnReconnect: boolean;
  /**
   * Whether a native layer over this page holds the keyboard while the
   * takeover is up.
   *
   * On today's wire link this is false on every client: the page paints its
   * own canvas, so the keys stay in this document where the bar's focus is
   * real. The flag remains for a link that wraps a native layer.
   */
  readonly pageHoldsKeyboard: boolean;
  /**
   * Whether the takeover pushes a page-history entry so the browser's Back
   * lowers it.
   *
   * A browser tab's Back would otherwise leave the seat, so the wire link
   * pushes the entry and answers true on every client.
   */
  readonly usesPageHistory: boolean;
  /**
   * Open a seat's browser at a tab, or at the page a hand-off named.
   *
   * `page` is the hand-off's CDP target: **a number names a different tab
   * after a host replacement**, so a parked ask opens by page.
   */
  show(
    profile: string | null,
    seat: SessionSlot | null,
    tab: number | null,
    page?: string | null,
  ): Promise<OpenAnswer>;
  hide(profile: string | null, seat: SessionSlot | null): Promise<HideAnswer>;
  /** The page area's box, for a link whose shell places a native layer in
   *  it; the wire link draws in it and reports nothing. */
  reportRect(
    rect: { x: number; y: number; width: number; height: number },
    viewport: { width: number; height: number },
    scale: number,
  ): Promise<void>;
  /** Lay the page out to this surface, in device pixels and the ratio. */
  resize(width: number, height: number, scale: number): Promise<void>;
  navigate(direction: 'back' | 'forward'): Promise<void>;
  takeControl(take: boolean): Promise<void>;
  /** Hand the keyboard to a native page that takes it, for a link that has
   *  one. */
  focusPage?: () => Promise<void>;
  /** Take the keyboard from a native page, for a link that has one: focus has
   *  landed in the bar. */
  focusBar?: () => Promise<void>;
  /** The newest frame the link kept, for a canvas that mounts after it. */
  keptFrame(): Promise<BrowserFrame | null>;
  listTabs(seat: SessionSlot | null): Promise<BrowserTabList>;
  /** The pushed tab list, already narrowed; a list this page cannot read is
   *  said on the console rather than handed on as one. */
  onTabs(fn: (list: BrowserTabList) => void): Promise<() => void>;
  onConnection(fn: () => void): Promise<() => void>;
  /** The attach's own state: the profile id, the tab, the role holders. */
  onView(fn: (state: Record<string, unknown>) => void): Promise<() => void>;
  /** The viewed page's history, as the arrows may move it. */
  onNav(fn: (flags: Record<string, unknown>) => void): Promise<() => void>;
  /** The viewed tab's browser stopped, and why. */
  onFailed(fn: (payload: unknown) => void): Promise<() => void>;
  /** An optional platform hook: a shell's own keyboard way out. Today's wire
   *  link has its own doors, so it leaves this unset. */
  onLower?: (fn: () => void) => Promise<() => void>;
  /** An optional platform hook: a shell's re-measure ask. Today's wire link's
   *  layout is its own box, so it leaves this unset. */
  onRemeasure?: (fn: () => void) => Promise<() => void>;
  /**
   * An optional platform hook: bare modifiers from a native layer that holds
   * the keyboard, its raw `keyCode` and whether it is now down.
   *
   * While a native layer holds the keyboard the page gets no keydown at all,
   * so a link forwards what the OS delivered and the page decides which side
   * is its key. Today's wire link keeps the keyboard in this document and
   * leaves this unset; the DOM window route hears the modifiers itself.
   */
  onModifier?: (fn: (press: { code: number; down: boolean }) => void) => Promise<() => void>;
  /**
   * An optional platform hook: a key that arrived while a native layer's
   * Command or Control was held.
   *
   * While a native layer holds the keyboard the page sees no keydown for it,
   * so without this a chord would leave the take its modifier's press began
   * standing and submit it on release; a link says only that the key arrived
   * and the page marks its own press. Today's wire link leaves this unset.
   */
  onModifierChord?: (fn: () => void) => Promise<() => void>;
  /**
   * An optional platform hook: whose keyboard it is, the native page's or
   * this document's bar, for a link that wraps a native layer.
   *
   * While a native layer holds first responder the bar gets no keydown at
   * all, so a link reports when the pane chords moved the keyboard into the
   * webview and when the picture took it back. Today's wire link leaves this
   * unset: the keys never leave this document.
   */
  onKeyboard?: (fn: (holder: 'bar' | 'page') => void) => Promise<() => void>;
}

/** A page with no connection: every ask answers the same refusal. */
const OFFLINE: BrowserLink = {
  attachable: false,
  drawsSurface: false,
  paintsCanvas: false,
  sizesAsWatcher: false,
  reattachesOnReconnect: false,
  pageHoldsKeyboard: false,
  usesPageHistory: false,
  show: () => Promise.resolve('this page is not connected'),
  hide: () => Promise.resolve('this page is not connected'),
  reportRect: () => Promise.resolve(),
  resize: () => Promise.resolve(),
  navigate: () => Promise.resolve(),
  takeControl: () => Promise.resolve(),
  keptFrame: () => Promise.resolve(null),
  listTabs: () => Promise.reject(new Error('this page is not connected')),
  onTabs: () => Promise.resolve(() => {}),
  onConnection: () => Promise.resolve(() => {}),
  onView: () => Promise.resolve(() => {}),
  onNav: () => Promise.resolve(() => {}),
  onFailed: () => Promise.resolve(() => {}),
};

let active: BrowserLink | null = null;

/** The link this page draws through. */
function browserLink(): BrowserLink {
  return active ?? OFFLINE;
}

/**
 * Choose the link for this connection and make it the one every surface uses.
 *
 * One link on every client: the server's browser is driven over the page
 * socket, and drawn on the page canvas.
 */
export function installBrowserLink(connection: Connection): void {
  active = hasWire(connection) ? wireLink(connection) : OFFLINE;
}

/** Give the link up with the connection it was made for. */
export function clearBrowserLink(): void {
  active = null;
}

/** Whether this connection carries the browser's own client messages. */
function hasWire(connection: Connection): connection is Connection & BrowserWire {
  const held = connection as unknown as Partial<BrowserWire>;
  return typeof held.browserView === 'function' && typeof held.browserTabs === 'function';
}

// **The surface, the strip and the dock call these, never a platform check.**
export function canAttach(): boolean {
  return browserLink().attachable;
}

export function drawsSurface(): boolean {
  return browserLink().drawsSurface;
}

export function drawsCanvas(): boolean {
  return browserLink().paintsCanvas;
}

/** Whether this page sizes the viewed page while it is only watching. */
export function sizesAsWatcher(): boolean {
  return browserLink().sizesAsWatcher;
}

/** Whether this page asks for its attach again when the socket comes back. */
export function reattachesOnReconnect(): boolean {
  return browserLink().reattachesOnReconnect;
}

/** Whether the takeover is lowered by the browser's own Back. */
export function usesPageHistory(): boolean {
  return browserLink().usesPageHistory;
}

/** Whether a native layer over this page holds the keyboard while it is up;
 *  false on today's wire link, whose canvas keeps the keys in this document. */
export function pageHoldsKeyboard(): boolean {
  return browserLink().pageHoldsKeyboard;
}

/** Hand the keyboard to a native page that takes it, or `null` where the
 *  keys stay in this document. */
export function focusPage(): Promise<void> | null {
  const focus = browserLink().focusPage;
  return focus === undefined ? null : focus();
}

/** Take the keyboard from a native page, or `null` where the keys never
 *  left this document. */
export function focusBar(): Promise<void> | null {
  const focus = browserLink().focusBar;
  return focus === undefined ? null : focus();
}

export function showBrowser(
  profile: string | null,
  seat: SessionSlot | null,
  tab: number | null,
  page: string | null = null,
): Promise<OpenAnswer> {
  return browserLink().show(profile, seat, tab, page);
}

export function hideBrowser(
  profile: string | null = null,
  seat: SessionSlot | null = null,
): Promise<HideAnswer> {
  return browserLink().hide(profile, seat);
}

export function reportSurfaceRect(
  rect: { x: number; y: number; width: number; height: number },
  viewport: { width: number; height: number },
  scale: number,
): Promise<void> {
  return browserLink().reportRect(rect, viewport, scale);
}

export function resizeBrowser(width: number, height: number, scale: number): Promise<void> {
  return browserLink().resize(width, height, scale);
}

export function navigateBrowser(direction: 'back' | 'forward'): Promise<void> {
  return browserLink().navigate(direction);
}

export function takeControl(take: boolean): Promise<void> {
  return browserLink().takeControl(take);
}

export function keptFrame(): Promise<BrowserFrame | null> {
  return browserLink().keptFrame();
}

export function listTabs(seat: SessionSlot | null = null): Promise<BrowserTabList> {
  return browserLink().listTabs(seat);
}

export function onTabs(fn: (list: BrowserTabList) => void): Promise<() => void> {
  return browserLink().onTabs(fn);
}

export function onConnection(fn: () => void): Promise<() => void> {
  return browserLink().onConnection(fn);
}

export function onView(fn: (state: Record<string, unknown>) => void): Promise<() => void> {
  return browserLink().onView(fn);
}

export function onNav(fn: (flags: Record<string, unknown>) => void): Promise<() => void> {
  return browserLink().onNav(fn);
}

export function onFailed(fn: (payload: unknown) => void): Promise<() => void> {
  return browserLink().onFailed(fn);
}

/** An optional platform hook: a shell's keyboard way out, or `null` where
 *  the link has no such door. */
export function onLower(fn: () => void): Promise<() => void> | null {
  const start = browserLink().onLower;
  return start === undefined ? null : start(fn);
}

/** An optional platform hook: a shell's re-measure ask, or `null` where the
 *  page's box is its own. */
export function onRemeasure(fn: () => void): Promise<() => void> | null {
  const start = browserLink().onRemeasure;
  return start === undefined ? null : start(fn);
}

/** An optional platform hook: a native layer's bare modifiers, or `null`
 *  where the link has no such hook (today's wire link answers `null`). */
export function onModifier(
  fn: (press: { code: number; down: boolean }) => void,
): Promise<() => void> | null {
  const start = browserLink().onModifier;
  return start === undefined ? null : start(fn);
}

/** An optional platform hook: a native layer's chord signal, or `null`
 *  where the link has no such hook (today's wire link answers `null`). */
export function onModifierChord(fn: () => void): Promise<() => void> | null {
  const start = browserLink().onModifierChord;
  return start === undefined ? null : start(fn);
}

/** An optional platform hook: a shell's keyboard holder, or `null` where the
 *  keys never leave this document. */
export function onKeyboard(fn: (holder: 'bar' | 'page') => void): Promise<() => void> | null {
  const start = browserLink().onKeyboard;
  return start === undefined ? null : start(fn);
}
