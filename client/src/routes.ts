/**
 * The app's URLs, which are the ones the server served: the home at the
 * root and a session at `/session/{org}/{project}/{label}`, so a session
 * stays addressable and a deep link works in a browser and a shell alike.
 *
 * The app adds more than the connect screen: `/connect` (point it at any
 * forge), `/models`, `/vault`, `/board/{org}/{project}`, a seat's
 * `review/` and `files/` sub-paths, and one document's own path.
 */

import { writable } from 'svelte/store';

import type { SessionSlot } from './wire/types';

export type Route =
  | { name: 'home' }
  | { name: 'session'; slot: SessionSlot }
  | { name: 'connect' }
  /**
   * One document in the viewer: the seat whose tree its path resolves
   * against, and the resolved absolute path - the document IS the address,
   * so a hand-off and a thread's deep link spell one.
   *
   * `reviewable` and `handoff` are the hand-off's own facts rather than the
   * address's: they ride the ask's Open into this route, and an address read
   * back from the URL carries neither (the read decides `reviewable` again
   * where it opens, and a deep-linked viewer has no parked call to release).
   */
  | {
      name: 'doc';
      slot: SessionSlot;
      path: string;
      reviewable: boolean;
      handoff?: string;
    }
  /** The models page: the three models forge runs and their live state. */
  | { name: 'models' }
  /** The vault page: this client and the enrolled devices. */
  | { name: 'vault' }
  /**
   * One project's board: its rows, the waiting-on-you pair, and the
   * takeover the tasks row above the composer opens. One project only -
   * nothing of any other project appears on it.
   */
  | { name: 'board'; org: string; project: string }
  /** The seat's review: its rounds, their threads and the loop's state. A
   *  sub-path of the seat, because the seat is what the review is keyed to. */
  | { name: 'review'; slot: SessionSlot }
  /** The seat's files: the tree, the read-only reader, and the comments
   *  dropped on what was read. A sub-path of the seat, because the tree
   *  follows the seat - a thread's own worktree, the orchestrator's
   *  checkout. */
  | { name: 'files'; slot: SessionSlot }
  /**
   * The share sheet: the files another app shared with forge, waiting for a
   * seat and a send. A page of its own rather than an overlay, so the
   * hardware Back closes it through the same history every page uses.
   */
  | { name: 'share' }
  /** A development route: the home drawn from the fixture, with no server. */
  | { name: 'fixture' }
  | { name: 'notFound' };

/**
 * The root the app is served at, when a pathname names the document itself.
 *
 * A shell's window url, a hand-typed address or a link may spell out
 * `index.html` at the root, which is the app rather than a route; without
 * this it lands on the not-a-page screen, where no reader can act on it
 * (#2159's look hit it). **The root document, and only it**: a doc route's
 * own `/…/index.html` is a document's path, and stripping that tail as well
 * would resolve a different file - or none.
 */
function withoutDocument(path: string): string {
  return path === '/index.html' ? '/' : path;
}

/** The seat a route has on screen, which is what the server reads as showing. */
export function shownSeat(at: Route): SessionSlot | null {
  return 'slot' in at ? at.slot : null;
}

/**
 * The seat the reader was last on.
 *
 * A global page has no seat of its own, and the share sheet opens on a seat -
 * the reader's last one rather than the roster's first. `null` before the
 * reader has opened a session.
 */
export const lastSeat = writable<SessionSlot | null>(null);

/** The route a path names. Anything the server does not serve is `notFound`. */
export function parseRoute(path: string): Route {
  const segments = withoutDocument(path)
    .split('/')
    .filter((segment) => segment !== '');
  if (segments.length === 0) return { name: 'home' };
  if (segments.length === 1 && segments[0] === 'connect') return { name: 'connect' };
  if (segments.length === 1 && segments[0] === 'models') return { name: 'models' };
  if (segments.length === 1 && segments[0] === 'vault') return { name: 'vault' };
  if (segments.length === 1 && segments[0] === 'share') return { name: 'share' };
  if (segments.length === 1 && segments[0] === 'fixture') return { name: 'fixture' };
  if (segments.length === 3 && segments[0] === 'board') {
    const [, org, project] = segments as [string, string, string];
    return { name: 'board', org: decode(org), project: decode(project) };
  }
  if (segments.length === 4 && segments[0] === 'session') {
    const [, org, project, label] = segments as [string, string, string, string];
    return {
      name: 'session',
      slot: { org: decode(org), project: decode(project), label: decode(label) },
    };
  }
  if (segments.length === 5 && segments[0] === 'session' && segments[4] === 'review') {
    const [, org, project, label] = segments as [string, string, string, string, string];
    return {
      name: 'review',
      slot: { org: decode(org), project: decode(project), label: decode(label) },
    };
  }
  if (segments.length === 5 && segments[0] === 'session' && segments[4] === 'files') {
    const [, org, project, label] = segments as [string, string, string, string, string];
    return {
      name: 'files',
      slot: { org: decode(org), project: decode(project), label: decode(label) },
    };
  }
  if (segments.length >= 5 && segments[0] === 'doc') {
    const [, org, project, label] = segments as [string, string, string, string, ...string[]];
    return {
      name: 'doc',
      slot: { org: decode(org), project: decode(project), label: decode(label) },
      // The path is absolute on the wire (the read answers the resolved
      // one), so its leading slash comes back here rather than from a
      // segment the filter dropped.
      path: `/${segments.slice(4).map(decode).join('/')}`,
      reviewable: false,
    };
  }
  return { name: 'notFound' };
}

/** The path a route is addressed by. */
export function hrefFor(route: Route): string {
  switch (route.name) {
    case 'home':
      return '/';
    case 'connect':
      return '/connect';
    case 'models':
      return '/models';
    case 'vault':
      return '/vault';
    case 'share':
      return '/share';
    case 'fixture':
      return '/fixture';
    case 'board':
      return `/board/${encode(route.org)}/${encode(route.project)}`;
    case 'session':
      return `/session/${encode(route.slot.org)}/${encode(route.slot.project)}/${encode(route.slot.label)}`;
    case 'review':
      return `/session/${encode(route.slot.org)}/${encode(route.slot.project)}/${encode(route.slot.label)}/review`;
    case 'files':
      return `/session/${encode(route.slot.org)}/${encode(route.slot.project)}/${encode(route.slot.label)}/files`;
    case 'doc': {
      const document = route.path
        .split('/')
        .filter((segment) => segment !== '')
        .map(encode)
        .join('/');
      return `/doc/${encode(route.slot.org)}/${encode(route.slot.project)}/${encode(route.slot.label)}/${document}`;
    }
    case 'notFound':
      return '/';
  }
}

/**
 * A slot's own path, for a link built from a value rather than a route.
 *
 * One encoder for both, so a label with a space or a slash in it cannot
 * produce a URL one half of this module reads back differently from the
 * other.
 */
export function hrefForSlot(slot: SessionSlot): string {
  return `/session/${encode(slot.org)}/${encode(slot.project)}/${encode(slot.label)}`;
}

/**
 * The tab's title: the project of the seat being shown, then a thread's own
 * label. A slot's project is already the name `forge.toml` declares, so it
 * crosses as it stands; everywhere else keeps the plain `forge`.
 */
export function titleFor(route: Route): string {
  if (route.name === 'models') return 'forge \u{b7} models';
  if (route.name === 'vault') return 'forge \u{b7} vault';
  if (route.name === 'share') return 'forge \u{b7} share';
  if (route.name === 'board') return `forge \u{b7} ${route.project}`;
  if (route.name === 'review') {
    const { project, label } = route.slot;
    const seat = label === 'orchestrator' ? project : `${project} \u{b7} ${label}`;
    return `${seat} \u{b7} review`;
  }
  if (route.name === 'files') {
    const { project, label } = route.slot;
    const seat = label === 'orchestrator' ? project : `${project} \u{b7} ${label}`;
    return `${seat} \u{b7} files`;
  }
  if (route.name === 'doc') {
    const name = route.path
      .split('/')
      .filter((segment) => segment !== '')
      .pop();
    return name === undefined ? 'forge' : `forge \u{b7} ${name}`;
  }
  if (route.name !== 'session') return 'forge';
  const { project, label } = route.slot;
  return label === 'orchestrator' ? project : `${project} \u{b7} ${label}`;
}

/**
 * The route the app is showing, which is what a component that moves the
 * reader (a close, an ask's Open) reaches without owning the shell's state.
 *
 * **A store rather than a URL round-trip**, because the URL is not the
 * whole route: a hand-off's Open carries a reviewable flag and the parked
 * call's id, and re-parsing the address would drop both. A back or forward
 * is the URL's own move, so the shell re-parses it there - and that is
 * exactly the documented difference: an address read back carries neither.
 */
export const currentRoute = writable<Route>({ name: 'home' });

/**
 * The route a `popstate` should show.
 *
 * **A pop to the address the app is already showing is not a route change.**
 * The document viewer's narrow panel opens a history entry at the document's
 * own URL so Back closes it, and stepping back over that entry fires
 * `popstate` with the same address; re-parsing it would build a fresh doc
 * route without the hand-off's `reviewable` flag or parked call id, which the
 * URL cannot carry, and move the viewer back into a read that drops the
 * answer row. A genuinely different address still parses as usual, so the
 * back/forward move remains the URL's own.
 */
export function routeForPop(current: Route, pathname: string): Route {
  // **notFound has no address of its own**: `hrefFor` answers `/` for it,
  // so the same-URL shortcut would keep the error screen through a pop to
  // the root. Only a route the URL really names can survive a matching pop.
  if (current.name === 'notFound') return parseRoute(pathname);
  return hrefFor(current) === pathname ? current : parseRoute(pathname);
}

/**
 * The history-state key the document viewer's narrow panel entry carries.
 *
 * The panel pushes one entry at the document's own URL so a hardware Back
 * closes it; the shell's popstate handler reads the marker to step over an
 * entry the viewer left buried when it moved on with the panel still open.
 */
export const DOC_PANEL_STATE = 'docPanel';

/**
 * The per-open token the same panel entry carries beside the marker.
 *
 * A reload leaves the marker in history with no panel open, and a later open
 * pushes another marked entry over it; the token tells this open's entry from
 * an older one, so a back onto the older entry cannot pass for the live panel.
 */
export const DOC_PANEL_TOKEN = 'docPanelToken';

/** Whether a history state is a document viewer's narrow-panel entry. */
export function isDocPanelState(state: unknown): boolean {
  return (
    state !== null &&
    typeof state === 'object' &&
    (state as Record<string, unknown>)[DOC_PANEL_STATE] === true
  );
}

/**
 * Move the app to `route` in place.
 *
 * The store is what moves it; the push is for the address bar and history.
 * No popstate event rides this: a listener re-parses the URL, which would
 * drop fields the URL cannot carry.
 *
 * **The search rides along**, because `?server=` names the forge THIS tab
 * is pointed at and outranks the remembered address at the next launch. A
 * push that dropped it left a reloaded tab dialing whatever was remembered
 * instead - a dead scratch stack, measured 2026-10-14. The search carries
 * nothing else: the parameter is its only reader.
 */
export function goTo(route: Route): void {
  // **A document panel's history entry is cleaned on the way out.** The
  // viewer pushes a marked entry at its own URL while its narrow panel is
  // open; pushing the next route on top of it would bury a marked entry
  // the shell's popstate handler steps backward over, making the page just
  // left unreachable by Forward. Clearing the mark and its token leaves
  // the entry as the document's own address before the next route is pushed.
  if (isDocPanelState(history.state)) {
    const state: Record<string, unknown> = {
      ...(history.state as Record<string, unknown>),
    };
    delete state[DOC_PANEL_STATE];
    delete state[DOC_PANEL_TOKEN];
    history.replaceState(Object.keys(state).length === 0 ? null : state, '', location.href);
  }
  currentRoute.set(route);
  history.pushState(null, '', `${hrefFor(route)}${location.search}`);
}

function encode(segment: string): string {
  return encodeURIComponent(segment);
}

function decode(segment: string): string {
  try {
    return decodeURIComponent(segment);
  } catch {
    // A segment that is not valid percent-encoding is left as it arrived,
    // so a label carrying a bare `%` still resolves to a route rather than
    // throwing the app into a blank page.
    return segment;
  }
}
