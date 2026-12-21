/**
 * The browser surface: the full-window takeover the person's Open opens, and
 * every state between it and the chat they go back to.
 *
 * **One surface at a time, and the host outlives it.** Going back to the
 * chat is not closing the browser: the sessions keep driving the same page,
 * and the next Open shows it exactly as they left it.
 *
 * **The takeover's answers are the seat's hand-off's.** The bar carries back
 * to chat whenever this surface is up; Done, Not now and the feedback line are
 * drawn by the composer that owns the ask, and only while this surface is the
 * page that ask named: the seat it was raised for and the tab it shows are
 * what a hand-off on this page is answered from.
 *
 * A superseded open never lands: the generation is read after every await,
 * so a second Open (or a close) while the first is still starting leaves the
 * store on the LATEST request, not the slowest one.
 */

import { SvelteMap } from 'svelte/reactivity';

import { withoutPromptState } from '../platform/prompt-state';
import type { BrowserTabList } from '../protocol';
import type { Connection } from '../socket';
import type { SessionSlot } from '../wire/types';
import { whyText } from './host';
import {
  canAttach,
  clearBrowserLink,
  drawsSurface,
  hideBrowser,
  installBrowserLink,
  listTabs,
  onConnection,
  onFailed,
  onKeyboard,
  onLower,
  onNav,
  onRemeasure,
  onTabs,
  onView,
  reattachesOnReconnect,
  reportSurfaceRect,
  resizeBrowser,
  showBrowser,
  sizesAsWatcher,
  takeControl as sendControl,
  usesPageHistory,
} from './link';

export type SurfacePhase = 'closed' | 'opening' | 'live' | 'failed';

/** What the open page's own history allows, as the server reads it. */
export interface NavState {
  can_back: boolean;
  can_forward: boolean;
}

interface Surface {
  phase: SurfacePhase;
  /** The name the person opened, `null` for the shared browser. */
  profile: string | null;
  /** The server's sentence when the surface could not open. */
  reason: string | null;
  /**
   * The viewed profile's wire id, from the server's `browser_view`: **the
   * frames this page paints are filtered by it**, so one relayed for another
   * profile never lands on this canvas.
   */
  id: number | null;
  /**
   * The viewed tab, the other half of the frame filter: a frame for another
   * tab never paints, whichever profile it names.
   */
  tab: number | null;
  /**
   * The seat whose browser this is, kept for a tab switch: a re-attach names
   * the same seat and the new tab.
   */
  seat: SessionSlot | null;
  /**
   * The viewed profile's tabs: **the bar's page label names the shown row
   * from this list, and the popup follow and hand-back read it**. The strip
   * reads its own copy; this one follows the surface, so a list for a
   * profile the page is no longer showing is not this surface's.
   */
  tabs: BrowserTabList | null;
  /**
   * The profile the server actually attached, from `browser_view` - the
   * requested name resolved (the seat's own when none was named). **The bar
   * spells it**, so two devices looking at two different browsers cannot read
   * as one browser with a shared role.
   */
  attachedProfile: string | null;
  /** The bar's two history arrows; both disabled until the server answers. */
  nav: NavState;
  /**
   * This connection's own viewer number, from the server's `browser_view`.
   * The server names it, so the bar can tell whose role it is reading.
   */
  viewer: number | null;
  /** The viewer that holds the controller role; `null` when nobody does. */
  controller: number | null;
  /**
   * **Whether the page's focused node is editable**, from the server's
   * `browser_view`. The phone's soft keyboard follows it - up while a text
   * field holds focus, down when one does not - so a tap on a button raises
   * nothing unless a field still holds focus. **`null` is a server older
   * than the field**: nothing can follow focus, so the tap path keeps the
   * old every-tap behaviour rather than leaving the phone unable to type.
   * Unused on a fine pointer, where the keyboard is physical.
   */
  editable: boolean | null;
  /**
   * Whether the page's hidden keyboard field actually holds the document's
   * keyboard: the surface is live, this viewer holds control, the field has
   * focus and the window has focus. **The bar's pane hint and
   * aria-keyshortcuts are drawn only while this is true**: the hint names the
   * move from the page field, so it waits for the field to hold the keys. A
   * watcher is the no-op case; a controller whose focus fell to the body
   * still has the working window-level pane chord and is simply not
   * advertised the hint.
   */
  pageKeys: boolean;
  /**
   * The dock's bar height, which the page area starts under.
   *
   * **The bar is DOM above the page area**, so anything the bar grows by
   * (the feedback row, a take's card) has to move the page's rect down or
   * the bar is drawn over the picture.
   */
  barHeight: number;
  /**
   * The docked ask deck's height, which the page area stops above.
   *
   * **The deck is a fixed band at the bottom of the window**; the page canvas
   * fills the space between the bar and it, so the picture is never drawn
   * under the answer row. `0` while no deck is docked.
   */
  deckHeight: number;
  /**
   * The refusal words for a download that did not reach a save door, drawn in
   * the takeover's page area until the next download, a close, or a dismiss.
   */
  downloadRefusal: string | null;
}

export const surface: Surface = $state({
  phase: 'closed',
  profile: null,
  reason: null,
  id: null,
  tab: null,
  seat: null,
  tabs: null,
  attachedProfile: null,
  nav: { can_back: false, can_forward: false },
  viewer: null,
  controller: null,
  editable: null,
  pageKeys: false,
  barHeight: 38,
  deckHeight: 0,
  downloadRefusal: null,
});

/**
 * A platform Back asks this first: a live takeover is its door, and the answer
 * says whether the Back was consumed. It goes the same way every lower does -
 * the `forge-takeover` word the dock and the strip already fold - so the
 * hand-off is left parked exactly as back-to-chat leaves it.
 */
if (typeof window !== 'undefined') {
  (window as unknown as { __forgeLower?: () => boolean }).__forgeLower = (): boolean => {
    if (surface.phase === 'closed') return false;
    window.dispatchEvent(new CustomEvent('forge-takeover', { detail: 'lowered' }));
    return true;
  };
  // **Every lower lands here, whichever door asked for it.** The hardware
  // Back's `__forgeLower` dispatches the word, and it goes through the same
  // close the dock and the strip call - the viewer is given up and the chat
  // comes back, not just the store's phase.
  window.addEventListener('forge-takeover', (event: Event) => {
    if ((event as CustomEvent<string>).detail !== 'lowered') return;
    if (surface.phase === 'closed') return;
    void closeSurface();
  });
}

/**
 * Whether this takeover pushed a page-history entry of its own, and the
 * token that entry carries.
 *
 * **A browser tab's Back lowers the takeover** - rule 22's hardware Back, for
 * a tab: opening pushes an entry, and a Back while the surface is up lowers it
 * instead of leaving the seat. The UI's own lower pops the entry, so a Back
 * after Done does not land on a takeover that is already down.
 *
 * **The token tells this open's entry from a stale one.** Closing leaves the
 * entry in the forward stack, and a reopen copies its flagged state forward;
 * a marker alone would then read the old entry as this open's own. Each open
 * mints a fresh token, and only a pop landing on that token is ignored.
 */
let pushed = false;
let openToken: number | null = null;
let tokens = 0;

function pushHistory(): void {
  if (!usesPageHistory() || pushed) return;
  const token = (tokens += 1);
  pushed = true;
  openToken = token;
  // The DOM types `history.state` as any; it is this page's own entry, and a
  // non-object one is replaced by the takeover's alone.
  const held: unknown = history.state;
  const base = withoutPromptState(
    typeof held === 'object' && held !== null ? (held as Record<string, unknown>) : {},
  );
  history.pushState({ ...base, forgeTakeover: true, forgeTakeoverToken: token }, '');
}

function popHistory(): void {
  if (!pushed) return;
  // Cleared first: the popstate that follows finds a closed surface and adds
  // nothing, rather than lowering a second time.
  pushed = false;
  openToken = null;
  history.back();
}

if (typeof window !== 'undefined') {
  window.addEventListener('popstate', () => {
    if (!pushed) return;
    // **A pop landing on this open's own entry is an overlay above it
    // closing, not the takeover leaving.** The file prompt pushes its own
    // entry carrying this state forward; only a pop past this open's token
    // lowers the surface, so a stale flagged entry from an earlier open
    // still lowers it.
    const held: unknown = history.state;
    if (
      typeof held === 'object' &&
      held !== null &&
      openToken !== null &&
      (held as Record<string, unknown>)['forgeTakeoverToken'] === openToken
    ) {
      return;
    }
    pushed = false;
    openToken = null;
    if (surface.phase === 'closed') return;
    window.dispatchEvent(new CustomEvent('forge-takeover', { detail: 'lowered' }));
  });
}

/** Whether this surface's input will reach the page: the controller role. */
export function holdsControl(): boolean {
  return surface.viewer !== null && surface.controller === surface.viewer;
}

/**
 * Take the controller role for this surface, or give it back.
 *
 * **The role is the server's to give, and its `browser_view` push is what
 * settles it.** A take it refuses - no attach, a tab that moved - must leave
 * the bar saying this surface does not hold it, or the page shows a driver
 * whose every gesture the server then refuses. A release is the one this side
 * can settle itself: the state it claims is the one nobody holds.
 */
export async function takeControl(take: boolean): Promise<void> {
  if (!drawsSurface()) return;
  await sendControl(take);
  if (!take) surface.controller = null;
  if (take) void resizeToRegion();
}

/** The request that is current; a result from an older one is dropped. */
let generation = 0;

/**
 * A failure that named a surface while this page was still opening, held
 * until the pair proves it was the surface this open lands on (#2575). **A
 * failure in that window is otherwise dropped** - the page is `opening` with
 * no pair of its own - and the store then went live over a page the server
 * had already lowered.
 */
let openingFailure: { id: number; tab: number; why: string } | null = null;

/**
 * Whether a tab pick is in flight: **a pick is a surface move**, so a failure
 * for the tab being picked is held until its landing names the pair, the
 * same window an open has (#2575).
 */
let picking = false;

/**
 * The reason a held failure was settled with while its move was still in
 * flight, so the landing answers with it instead of going live over a page
 * the store has already failed (#2575).
 */
let settledFailure: string | null = null;

/** The newest mount token. **A mount claims one**, so only a newer mount
 *  makes an older instance's teardown stale; a retry or a tab pick is not a
 *  new mount and must not. */
let mounts = 0;

/** Claim a mount token for one takeover component. */
export function claimSurfaceMount(): number {
  mounts += 1;
  return mounts;
}

/** Whether `token` is the newest mount's. */
export function surfaceMountIsCurrent(token: number): boolean {
  return token === mounts;
}

/**
 * The last page one seat's surface showed, as the badge remembers it.
 *
 * **The title is deliberately not part of the identity.** A page's title
 * changes as it loads - the birth title becomes the real one - and the memory
 * is written while the surface is up, so matching the title would strand a
 * followed window as soon as its page renamed itself.
 *
 * **The number and kind are the identity.** Within one host a tab number is
 * never handed out twice, so the pair names the page exactly; the opener is
 * not kept because the server rewrites a window's opener to its ancestor's
 * when the tab that opened it closes, while the window stays open. The
 * residual is a host restart, which renumbers: a vanished number simply
 * fails the match and the badge opens the slot's own tab, and a new page at
 * the same number and kind after a restart is the one case the memory can
 * name wrongly - a live page of the same profile, one click away.
 */
export interface RememberedRow {
  number: number;
  person: boolean;
}

/**
 * **The page each seat's surface last showed, one row per seat.** A person
 * window that followed the surface in is unreachable once the takeover is
 * lowered, so the badge reopens the remembered page when its listing still
 * carries it. One row, never a list.
 */
const remembered = new SvelteMap<string, RememberedRow>();

/** The key one seat's memory is filed under: its slot's own label. */
function seatKey(seat: SessionSlot): string {
  return `${seat.org}/${seat.project}/${seat.label}`;
}

/** The last page a seat's surface showed, or `null` when none was named. */
export function rememberedRow(seat: SessionSlot): RememberedRow | null {
  return remembered.get(seatKey(seat)) ?? null;
}

/**
 * Remember the page the surface is showing, from the list that names it.
 * Called wherever `surface.tab` moves and whenever a list is applied to
 * `surface.tabs`, so the memory follows both the surface and the listing.
 */
function rememberShown(): void {
  const seat = surface.seat;
  const tab = surface.tab;
  if (seat === null || tab === null || surface.tabs === null) return;
  const row = surface.tabs.rows.find((entry) => entry.number === tab);
  if (row === undefined) return;
  remembered.set(seatKey(seat), { number: row.number, person: row.person });
}

/**
 * Open the takeover for one of a seat's browser tabs.
 *
 * `profile` is the name the row already knows, drawn while the attach is in
 * flight; `tab` is the tab to show, and `null` the seat's current one (else
 * the profile's first). Answers why it could not open, or `null` when it did.
 */
export async function openSurface(
  profile: string | null,
  seat: SessionSlot | null = null,
  tab: number | null = null,
  page: string | null = null,
): Promise<string | null> {
  // **A page with no connection draws no browser.** The refusal belongs to
  // the strip's row, not to a full-screen error.
  if (!canAttach()) return 'this page is not the client';
  const mine = ++generation;
  openingFailure = null;
  settledFailure = null;
  picking = false;
  const here = drawsSurface();
  if (here) {
    surface.phase = 'opening';
    surface.profile = profile;
    surface.reason = null;
    // **A fresh page has nowhere to go until the server says otherwise.**
    surface.nav = { can_back: false, can_forward: false };
    surface.id = null;
    surface.tab = tab;
    surface.seat = seat;
    surface.tabs = null;
    surface.attachedProfile = null;
    surface.viewer = null;
    surface.controller = null;
    // **A new open starts with no answer yet**: the attach's own
    // `browser_view` carries the page's current focus.
    surface.editable = null;
    surface.pageKeys = false;
    surface.downloadRefusal = null;
    // The link's install is the normal one; this retries it after a listener
    // that was refused then, so a rejected fetch cannot cost the page its
    // subscriptions for life. Idempotent, and started before the show so the
    // first open already has the listeners a refusal asks through.
    void installSurfaceEvents();
  }
  const answer = await showBrowser(profile, seat, tab, page);
  const why = typeof answer === 'string' ? answer : null;
  // **A page that does not draw the takeover has no store to update**, so the
  // answer is all it can report.
  if (!here) return why;
  if (mine !== generation) {
    // A stale open that landed after a close still has a surface up; it is
    // taken down rather than left drawing under a closed store.
    if (typeof answer !== 'string' && surface.phase === 'closed') {
      void hideBrowser(answer.profile);
    }
    return why;
  }
  if (typeof answer === 'string') {
    surface.phase = 'failed';
    surface.reason = answer;
    openingFailure = null;
    return answer;
  }
  // **The server's answer is the profile and tab it attached**, which a
  // hand-off with no tab resolves to the asking seat's current one.
  surface.profile = answer.profile;
  surface.tab = answer.tab;
  // **The landing names the page**, so the badge's memory follows it whenever
  // the list that names the row is already in hand.
  rememberShown();
  const lost = failureOnLanding();
  if (lost !== null) return lost;
  // **The push settled it first**: the caller is owed the sentence the bar
  // is drawing, not the silence of an open that went live behind it.
  if (settledFailure !== null) {
    const why = settledFailure;
    settledFailure = null;
    return why;
  }
  if (surface.phase === 'opening') {
    surface.phase = 'live';
    surface.reason = null;
    pushHistory();
    // **The tab list is an aid, not the open**: a slow read must not delay
    // the caller that is waiting to hear the raise landed.
    void readSurfaceTabs(seat);
  }
  return null;
}

/**
 * Move the viewed surface to another tab or person window: a re-attach on
 * the same seat.
 *
 * The frame stream switches with the attach, and `browser_view` pushes the
 * row it landed on - so this only starts the move and reads its answer.
 */
export async function selectTab(tab: number | null): Promise<string | null> {
  if (!canAttach()) return 'this page is not the client';
  // **A failed surface can still pick a live tab**: the page it was showing
  // may be gone while the profile's other tabs are not.
  if ((surface.phase !== 'live' && surface.phase !== 'failed') || surface.seat === null) {
    return 'no browser is open';
  }
  // **A pick is a surface move like any other**, so it takes a generation:
  // an answer that lands after a close, a newer open or a later pick is not
  // this call's to apply.
  const mine = ++generation;
  openingFailure = null;
  settledFailure = null;
  picking = true;
  // **A pick is a move to another page, and the phone's keyboard belongs to
  // the page it was raised for.** `false` rather than `null` so the effect
  // drops the old page's keyboard now; the new attach's own answer arrives
  // with the surface it lands on.
  surface.editable = false;
  let answer: Awaited<ReturnType<typeof showBrowser>>;
  try {
    answer = await showBrowser(surface.profile, surface.seat, tab);
  } finally {
    // **Only the move still current ends the window**: a pick superseded by
    // a newer one must not close the flag the newer move is still using,
    // or a failure for the newer tab is refused as another pair's (#2726).
    if (mine === generation) picking = false;
  }
  if (typeof answer === 'string') {
    // A superseded refusal is not the current surface's to fail.
    if (mine !== generation) return answer;
    surface.phase = 'failed';
    surface.reason = answer;
    // **A pick that failed left the dead connection's role and arrows
    // behind**: nothing is attached to be driven, and no page is there to
    // move through, so the bar draws neither.
    surface.viewer = null;
    surface.controller = null;
    surface.nav = { can_back: false, can_forward: false };
    return answer;
  }
  if (mine !== generation) return null;
  surface.profile = answer.profile;
  surface.tab = answer.tab;
  // **The landing names the page**, so the badge's memory follows it whenever
  // the list that names the row is already in hand.
  rememberShown();
  const lost = failureOnLanding();
  if (lost !== null) {
    surface.viewer = null;
    surface.controller = null;
    return lost;
  }
  if (settledFailure !== null) {
    // The push named the pair while the pick was in flight: the landing is
    // still this call's answer, and the bar is already drawing its sentence.
    const why = settledFailure;
    settledFailure = null;
    surface.viewer = null;
    surface.controller = null;
    return why;
  }
  // **A successful pick is a live surface again.** Attaching from the failed
  // state used to leave the phase (and the reason) behind, so the surface
  // never painted and could keep controlling a browser its bar called failed.
  surface.phase = 'live';
  surface.reason = null;
  void readSurfaceTabs(surface.seat);
  return null;
}

/** The token of the newest tabs read; an older answer must not overwrite it. */
let tabsRead = 0;

/** The profile's tabs, read for the bar's page label and popup follow; a failed read leaves the last. */
async function readSurfaceTabs(seat: SessionSlot | null): Promise<void> {
  const token = (tabsRead += 1);
  try {
    const list = await listTabs(seat);
    // **A slower read must not replace a newer one's rows**, and a list for
    // another profile must never become this surface's: its rows would name
    // a page in a browser the surface is not on.
    if (token !== tabsRead) return;
    if (surface.attachedProfile !== null && list.profile !== surface.attachedProfile) return;
    if (surface.phase !== 'closed') {
      surface.tabs = list;
      // **The list that names the shown page is what the badge remembers it
      // from**, so a read landing under a moved surface updates the memory.
      rememberShown();
    }
  } catch (why) {
    if (token !== tabsRead) return;
    // The tab list is an aid, not the surface: a read that could not run is
    // said in the console and the last list stays drawn.
    console.warn(`the browser's tabs could not be read: ${whyText(why)}`);
  }
}

/**
 * Take the surface away; the browser keeps running. `profile` names the one
 * to lower - a row knows its own name even when this page's store was reset
 * by a reload while the browser stayed up. **`seat` is the asking
 * hand-off's when `profile` is null**: the raise resolved it to that seat's
 * own profile, and Done must lower the same browser. Answers why it could
 * not, or `null` when it is closed.
 */
export async function closeSurface(
  profile: string | null = surface.profile,
  seat: SessionSlot | null = null,
): Promise<string | null> {
  const mine = ++generation;
  openingFailure = null;
  settledFailure = null;
  picking = false;
  const answer = await hideBrowser(profile, seat);
  // **A lower superseded by a newer open is not this surface's to close.**
  if (mine !== generation) return null;
  if (typeof answer === 'string') {
    surface.phase = 'failed';
    surface.reason = answer;
    return answer;
  }
  // **A lower has two answers**: the server's sentence or a taken-down page.
  // A string was returned above, so this is the closed state.
  surface.phase = 'closed';
  surface.profile = null;
  surface.reason = null;
  surface.nav = { can_back: false, can_forward: false };
  surface.id = null;
  surface.tab = null;
  surface.seat = null;
  surface.tabs = null;
  surface.attachedProfile = null;
  surface.viewer = null;
  surface.controller = null;
  surface.editable = null;
  surface.pageKeys = false;
  surface.downloadRefusal = null;
  // **An open file prompt goes with the takeover.** Cancelling it first pops
  // its own history entry (it sits above the takeover's) and answers the
  // page's chooser empty, before this surface pops its entry.
  window.dispatchEvent(new Event('forge-file-prompt-cancel'));
  popHistory();
  return null;
}

/** The link's own pushes, as steps; `null` is a door this link has not. */
interface Step {
  what: string;
  start: () => Promise<() => void> | null;
}

/**
 * What the surface follows while it is up: the failure state, the keyboard's
 * way out, the remeasure ask, the roles, and the page's history as it moves.
 *
 * **The order is the link's**, and the counter below makes an install that
 * was refused resumable: a listener that failed is retried from where it
 * stopped, never from the start.
 */
const STEPS: Step[] = [
  {
    what: "the keyboard's way out",
    start: () =>
      onLower(() => {
        // **The keyboard's way out.** A link that wraps a native layer
        // delivers its own lower gesture here (Cmd+W) while the surface is
        // up; the page lowers the surface the same way back-to-chat does -
        // the hand-off stays parked for the next answer.
        void closeSurface();
      }),
  },
  {
    what: 'the remeasure ask',
    start: () =>
      onRemeasure(() => {
        // **A refused report is measured again on the next frame.** The page
        // that measured a transient layout is the only one that can read the
        // settled one, and no ResizeObserver fires when only the position
        // changed.
        window.dispatchEvent(new Event('forge-surface-remeasure'));
      }),
  },
  { what: 'a failure', start: () => onFailed(failed) },
  { what: 'the history', start: () => onNav(nav) },
  { what: 'the viewer state', start: () => onView(viewed) },
  { what: 'the tabs', start: () => onTabs(tabs) },
  {
    what: "the keyboard's holder",
    start: () =>
      onKeyboard((holder) => {
        // **A shell's pane chords arrive here, and the bar is the listener**:
        // the window event keeps the store from reaching into the composer,
        // the same way the remeasure ask reaches the surface's own component.
        window.dispatchEvent(new Event(holder === 'bar' ? 'forge-bar-focus' : 'forge-page-focus'));
      }),
  },
  { what: 'the connection', start: () => onConnection(reconnect) },
];

/** How many steps are registered; all of them is a surface that follows. */
let installed = 0;
/** The attempt in flight, so callers arriving mid-install wait for it. */
let inFlight: Promise<void> | null = null;
/** Bumped by a new link, so a stale install cannot count its steps. */
let armed = 0;
/** The stops of the listeners already up, replaced with the link. */
const stops: Array<() => void> = [];

/**
 * Install the link for this connection and re-arm the surface's listeners.
 *
 * **A new connection is a new link, and a new set of pushes**: the listeners
 * that folded the old connection's frames are let go rather than left folding
 * another socket's.
 */
export function installBrowser(connection: Connection): void {
  installBrowserLink(connection);
  releaseEvents();
  if (drawsSurface()) void installSurfaceEvents();
}

/** Give the link up with the connection it was made for. */
export function uninstallBrowser(): void {
  releaseEvents();
  clearBrowserLink();
}

function releaseEvents(): void {
  armed += 1;
  inFlight = null;
  for (const stop of stops.splice(0)) {
    try {
      stop();
    } catch {
      // A listener the platform already dropped is not a surface's problem.
    }
  }
  installed = 0;
}

/**
 * The link's pushes while the surface is up.
 *
 * **The counter is what makes it resumable**: a listener that failed is
 * retried on the next call, from where it stopped, never from the start. The
 * in-flight promise is what keeps two callers from running the steps at once
 * - an open landing during the load-time attempt waits for it and then takes
 * it up, rather than being dismissed by it.
 */
export async function installSurfaceEvents(): Promise<void> {
  if (installed >= STEPS.length || !canAttach()) return;
  while (inFlight !== null) {
    await inFlight;
    if (installed >= STEPS.length) return;
  }
  inFlight = installOnce();
  try {
    await inFlight;
  } finally {
    inFlight = null;
  }
}

async function installOnce(): Promise<void> {
  const mine = armed;
  while (installed < STEPS.length) {
    const step = STEPS[installed];
    if (step === undefined) return;
    // A link with no such door (a page has no Cmd+W) skips the step rather
    // than stopping the install.
    const started = step.start();
    if (started === null) {
      installed += 1;
      continue;
    }
    try {
      const stop = await started;
      if (mine !== armed) {
        // A newer link replaced this one while the listener was registering:
        // let this registration go with it.
        if (typeof stop === 'function') stop();
        return;
      }
      if (typeof stop === 'function') stops.push(stop);
    } catch {
      // No event API (a plain page, a test harness), or one listener refused:
      // the count stays where it got to, and the next call resumes there.
      return;
    }
    installed += 1;
  }
}

/** **A failed page says why, and has no page left to move.** */
function markFailed(why: string): void {
  surface.phase = 'failed';
  surface.reason = why;
  // There is no page left to move: the arrows go back to disabled.
  surface.nav = { can_back: false, can_forward: false };
  // **A page that stopped has no focused field**, so the keyboard it held
  // drops with it.
  surface.editable = false;
  surface.pageKeys = false;
  // The surface is gone with the host; the store keeps the sentence up until
  // the person answers the hand-off.
  void hideBrowser(surface.profile);
}

/**
 * Settle a failure held during the open against the pair its answer landed
 * on. **An answer that beats the view push cannot prove the id**, so the
 * failure stays held for the push rather than failing a same-tab page from
 * another profile.
 */
function failureOnLanding(): string | null {
  const held = openingFailure;
  if (held === null || held.tab !== surface.tab) {
    openingFailure = null;
    return null;
  }
  if (surface.id === null) return null;
  openingFailure = null;
  if (held.id !== surface.id) return null;
  markFailed(held.why);
  return held.why;
}

/** Apply a failure held during the open once the push names the surface it belongs to. */
function settleOpeningFailure(): void {
  const held = openingFailure;
  if (held === null || surface.id === null || surface.tab === null) return;
  openingFailure = null;
  if (held.id !== surface.id || held.tab !== surface.tab) return;
  if (surface.phase === 'opening' || picking) settledFailure = held.why;
  markFailed(held.why);
}

/** **A failure after the surface closed is nobody's.** It must not re-mount
 *  the store as failed. */
function failed(payload: unknown): void {
  if (surface.phase === 'closed') return;
  let why = 'the browser stopped answering';
  let named: { id: number; tab: number } | null = null;
  if (typeof payload === 'string' && payload !== '') {
    why = payload;
  } else if (typeof payload === 'object' && payload !== null) {
    const fields = payload as Record<string, unknown>;
    const id = typeof fields['id'] === 'number' ? fields['id'] : null;
    const tab = typeof fields['tab'] === 'number' ? fields['tab'] : null;
    if (id !== null && tab !== null) named = { id, tab };
    if (typeof fields['reason'] === 'string' && fields['reason'] !== '') {
      why = fields['reason'];
    }
  }
  if (named !== null) {
    // **A surface move in flight cannot say whose pair this is**: the answer
    // and the view push are what name the surface this page lands on, so the
    // failure is held for them rather than failing a page that may already
    // be gone.
    if (surface.phase === 'opening' || picking) {
      openingFailure = { ...named, why };
      return;
    }
    if (
      surface.id !== null &&
      surface.tab !== null &&
      (named.id !== surface.id || named.tab !== surface.tab)
    ) {
      // **A failure that names another surface is not this one's**: a late
      // frame for a superseded attach must not fail the tab now up.
      return;
    }
  } else if (surface.phase === 'opening' || picking) {
    // **A nameless failure during a surface move belongs to the attach that
    // sent it**, which this move may have superseded: the answer settles
    // whether this page came up, and applying it here would lower the surface
    // under an open that then lands live.
    return;
  }
  markFailed(why);
}

/** **The arrows are the server's reading of the page's history**, pushed on
 *  every committed navigation, so the bar never guesses what it can do. */
function nav(flags: Record<string, unknown>): void {
  surface.nav = {
    can_back: flags['can_back'] === true,
    can_forward: flags['can_forward'] === true,
  };
}

/**
 * **The role's truth is the server's push**, so two surfaces draw the same
 * answer about who is driving; `viewer` is this connection's own number, which
 * is what makes "take control" a read rather than a guess.
 */
function viewed(state: Record<string, unknown>): void {
  surface.id = typeof state['id'] === 'number' ? state['id'] : null;
  // **The tab is the other half of the frame filter**, and a re-attach pushes
  // the tab it landed on rather than the one this page asked for.
  surface.tab = typeof state['tab'] === 'number' ? state['tab'] : surface.tab;
  surface.viewer = typeof state['viewer'] === 'number' ? state['viewer'] : null;
  surface.controller = typeof state['controller'] === 'number' ? state['controller'] : null;
  // **The page's own answer, never a guess.** A frame without the field is a
  // v32 server, which knows nothing of focus; it is carried as `null` rather
  // than `false` so the tap path keeps the old every-tap behaviour instead of
  // leaving the phone unable to type. The greeting's skew notice is what
  // names the pairing - nothing refuses the connection over it.
  surface.editable = typeof state['editable'] === 'boolean' ? state['editable'] : null;
  // **The server resolves the name**, so a null request reads as the seat's
  // own profile.
  if (typeof state['profile'] === 'string') surface.attachedProfile = state['profile'];
  // **A view push that moves the surface moves the badge's memory with it**,
  // when the list that names the new page is already in hand.
  rememberShown();
  settleOpeningFailure();
}

/**
 * **The surface follows the pushed list**: the bar's page label names the
 * shown row from it and the popup follow and hand-back read it, so a tab
 * opening or closing under the person moves the surface with it. A list for
 * another profile is not this surface's.
 */
function tabs(list: BrowserTabList): void {
  if (surface.attachedProfile !== null && list.profile !== surface.attachedProfile) return;
  const before = surface.tabs;
  const viewed = surface.tab;
  const seat = surface.seat;
  surface.tabs = list;
  // **A pushed list is the badge's memory of the shown page**, whether it
  // arrived as the landing's read or on its own clock.
  rememberShown();
  if (seat === null || viewed === null || picking) return;

  // **A popup born from the tab this surface shows moves it.** The platform
  // puts the popup in front of its opener; so does this, on the one surface
  // that already exists, and the ask stays parked on the opener's page.
  //
  // **Only a row NEW in this list moves it.** Lists republish on their own
  // clock, so following every row that names the viewed tab as its opener
  // would yank the person back each time they picked the opener. A popup
  // that already existed when this surface opened is not followed either:
  // the person chose the opener, and that choice stands.
  if (surface.phase === 'live' && before !== null) {
    const held = new Set(before.rows.map((row) => row.number));
    const born = list.rows.find(
      (row) =>
        row.opener === viewed &&
        row.number !== viewed &&
        !held.has(row.number) &&
        sameSlot(row.owner, seat),
    );
    if (born !== undefined) {
      void selectTab(born.number);
      return;
    }
  }

  // **A person window that closed hands the surface back to the tab that
  // opened it.** The session never left that tab; this is the view following
  // the window out. The failure for the old tab lands after this row removal
  // and is refused as another pair's, so the hand-back is not a flash of "tab
  // was closed".
  if (surface.phase === 'live' || surface.phase === 'failed') {
    if (!list.rows.some((row) => row.number === viewed)) {
      const was = before?.rows.find((row) => row.number === viewed);
      const opener = was?.opener ?? null;
      if (opener !== null && list.rows.some((row) => row.number === opener)) {
        void selectTab(opener);
      }
    }
  }
}

/** Whether two seats name the same slot. */
function sameSlot(one: SessionSlot, other: SessionSlot): boolean {
  return one.org === other.org && one.project === other.project && one.label === other.label;
}

/**
 * **A subscribe lives with its socket.** A reconnect starts a new one, so the
 * surface re-reads the tabs it was following rather than freezing on the last
 * list the dead socket pushed.
 */
function reconnect(): void {
  if (surface.phase === 'closed') return;
  void readSurfaceTabs(surface.seat);
  // **A page's attach died with the socket.** The server dropped this viewer
  // with the connection it attached on, so the surface would keep a picture
  // no gesture could reach; a re-attach either restores it or fails it. Every
  // client's link asks again on reconnect.
  if (reattachesOnReconnect() && surface.seat !== null) void selectTab(surface.tab);
}

/** The last page area measured, for the size the server lays the page out to. */
let region: { width: number; height: number; scale: number } | null = null;

/**
 * The takeover's own page area, in CSS pixels: the size this surface asks the
 * server to lay the page out at, and the page a gesture falls back to before
 * any frame names one.
 *
 * **A painted frame's page is the frame's own** (`BrowserFrame.page_width`),
 * not this: the page may be laid out for another surface, or resized by an
 * agent under the controller, and the picture is then letterboxed here.
 */
export function pageArea(): { width: number; height: number } | null {
  return region === null ? null : { width: region.width, height: region.height };
}

/** Ask the server for this surface's size: the controller's job, no one else's. */
function resizeToRegion(): Promise<void> {
  if (region === null) return Promise.resolve();
  const width = Math.max(1, Math.round(region.width * region.scale));
  const height = Math.max(1, Math.round(region.height * region.scale));
  return resizeBrowser(width, height, region.scale);
}

/** The takeover's page area: CSS pixels from the viewport's top-left, the
 *  page's own viewport, the device pixel ratio drawn at. */
export function setRegion(
  rect: { x: number; y: number; width: number; height: number },
  viewport: { width: number; height: number },
  scale: number,
): void {
  region = { width: rect.width, height: rect.height, scale };
  void reportSurfaceRect(rect, viewport, scale);
  // **The page is the only client behind its own view**, so it lays the page
  // out while it is only watching; the server refuses a watcher's resize
  // under a held role anyway.
  if (holdsControl() || sizesAsWatcher()) void resizeToRegion();
}
