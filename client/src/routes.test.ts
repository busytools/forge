// @vitest-environment jsdom
import { get } from 'svelte/store';
import { afterEach, describe, expect, it } from 'vitest';

import {
  currentRoute,
  goTo,
  hrefFor,
  hrefForSlot,
  parseRoute,
  routeForPop,
  shownSeat,
  titleFor,
  type Route,
} from './routes';
import type { SessionSlot } from './wire/types';

/**
 * The jsdom location is one per file: `goTo` pushes and the parameter test
 * seeds a search, so the next test would inherit both rather than start
 * clean.
 */
afterEach(() => {
  history.replaceState(null, '', '/');
});

describe('the URLs the server serves', () => {
  it('resolves the home at the root', () => {
    expect(parseRoute('/')).toEqual({ name: 'home' });
  });

  /**
   * A pathname that names the document is the root it was served at.
   *
   * A shell's window url, a hand-typed address or a link can spell
   * `index.html`; parsing that segment as a route lands the launch on the
   * not-a-page screen, which no reader can act on and which #2159's look hit.
   */
  it('reads a pathname carrying the document as the root it was served at', () => {
    expect(parseRoute('/index.html')).toEqual({ name: 'home' });
  });

  it('resolves a session to the slot its three segments name', () => {
    expect(parseRoute('/session/Busytools/forge/orchestrator')).toEqual({
      name: 'session',
      slot: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
    });
  });

  it('refuses a session with a segment missing', () => {
    expect(parseRoute('/session/Busytools/forge')).toEqual({ name: 'notFound' });
  });

  it('resolves the connect screen', () => {
    expect(parseRoute('/connect')).toEqual({ name: 'connect' });
  });

  it('resolves the models page and round-trips it', () => {
    expect(parseRoute('/models')).toEqual({ name: 'models' });
    expect(parseRoute(hrefFor({ name: 'models' }))).toEqual({ name: 'models' });
  });

  it('resolves the vault page, round-trips it and names its title', () => {
    expect(parseRoute('/vault')).toEqual({ name: 'vault' });
    expect(hrefFor({ name: 'vault' })).toBe('/vault');
    expect(parseRoute(hrefFor({ name: 'vault' }))).toEqual({ name: 'vault' });
    expect(titleFor({ name: 'vault' })).toBe('forge \u{b7} vault');
  });

  it('resolves the share sheet and round-trips it', () => {
    expect(parseRoute('/share')).toEqual({ name: 'share' });
    expect(parseRoute(hrefFor({ name: 'share' }))).toEqual({ name: 'share' });
  });

  it('resolves a seat review as a sub-path of the seat and round-trips it', () => {
    // The plausible regression is the bare four-segment path swallowing the
    // fifth: `/session/o/p/l/review` parsing as a label called `l` with a
    // stray segment, which the not-found copy would then have to explain.
    const review = {
      name: 'review',
      slot: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
    } as const;
    expect(parseRoute('/session/Busytools/forge/orchestrator/review')).toEqual(review);
    expect(parseRoute(hrefFor(review))).toEqual(review);
  });

  it('refuses a review path whose last segment is not `review`', () => {
    expect(parseRoute('/session/Busytools/forge/orchestrator/reviewe')).toEqual({
      name: 'notFound',
    });
    expect(parseRoute('/session/Busytools/forge/orchestrator/review/extra')).toEqual({
      name: 'notFound',
    });
  });

  it('resolves a seat files path as a sub-path of the seat and round-trips it', () => {
    // The same swallow the review case guards: the bare four-segment path
    // must not eat the fifth.
    const files = {
      name: 'files',
      slot: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
    } as const;
    expect(parseRoute('/session/Busytools/forge/orchestrator/files')).toEqual(files);
    expect(parseRoute(hrefFor(files))).toEqual(files);
    expect(titleFor(files)).toBe('forge \u{b7} files');
    expect(titleFor({ name: 'files', slot: { org: 'O', project: 'forge', label: 'w1' } })).toBe(
      'forge \u{b7} w1 \u{b7} files',
    );
  });

  it('refuses a files path whose last segment is not `files`', () => {
    expect(parseRoute('/session/Busytools/forge/orchestrator/filez')).toEqual({ name: 'notFound' });
    expect(parseRoute('/session/Busytools/forge/orchestrator/files/extra')).toEqual({
      name: 'notFound',
    });
  });

  it('refuses a path the server does not serve', () => {
    expect(parseRoute('/sessions')).toEqual({ name: 'notFound' });
    expect(parseRoute('/session/Busytools/forge/orchestrator/extra')).toEqual({ name: 'notFound' });
    // **The settings and extensions pages are gone, and their URLs say so by
    // name.** The fallthrough covers them, but a route reintroduced here would
    // take the URL back silently without these pins.
    expect(parseRoute('/settings')).toEqual({ name: 'notFound' });
    expect(parseRoute('/extensions')).toEqual({ name: 'notFound' });
  });

  it('percent-decodes the segments', () => {
    expect(parseRoute('/session/Busytools/forge/two%20words')).toEqual({
      name: 'session',
      slot: { org: 'Busytools', project: 'forge', label: 'two words' },
    });
  });

  it('round-trips a slot through its URL', () => {
    const route = parseRoute('/session/Busytools/forge/orchestrator');
    expect(route.name).toBe('session');
    if (route.name !== 'session') return;
    expect(parseRoute(hrefFor(route))).toEqual(route);
  });

  /**
   * A row's link is built by `hrefForSlot`, and one encoder is the point:
   * a label with a space or a slash in it has to arrive back as the same
   * label, or the two halves of this module disagree about one address.
   */
  it('escapes a segment that would otherwise change the path', () => {
    const slot = { org: 'Busytools', project: 'forge', label: 'two words/and-ch#1' };
    expect(hrefForSlot(slot)).toBe('/session/Busytools/forge/two%20words%2Fand-ch%231');
    expect(parseRoute(hrefForSlot(slot))).toEqual({ name: 'session', slot });
  });

  /**
   * A bare `%` is not valid percent-encoding and `decodeURIComponent`
   * throws on it. Every popstate parses the URL, so an unguarded decode
   * blanks the whole page rather than one segment.
   */
  it('leaves a segment it cannot percent-decode as it arrived', () => {
    expect(() => parseRoute('/session/O/P/100%')).not.toThrow();
    expect(parseRoute('/session/O/P/100%')).toEqual({
      name: 'session',
      slot: { org: 'O', project: 'P', label: '100%' },
    });
  });
});

describe("the tab's title", () => {
  it('names the seat being shown, the project first and a thread by its label', () => {
    expect(titleFor({ name: 'home' }), 'the home is the forge itself').toBe('forge');
    expect(titleFor({ name: 'connect' })).toBe('forge');
    expect(titleFor({ name: 'models' }), 'the models page names what it is').toBe(
      'forge \u{b7} models',
    );
    expect(titleFor({ name: 'vault' }), 'the vault page names what it is').toBe(
      'forge \u{b7} vault',
    );
    expect(
      titleFor({
        name: 'session',
        slot: { org: 'Busytools', project: 'core-v1', label: 'orchestrator' },
      }),
      "an orchestrator's seat is its project",
    ).toBe('core-v1');
    expect(
      titleFor({ name: 'session', slot: { org: 'Busytools', project: 'core-v1', label: 'w1' } }),
      'a thread adds its own label',
    ).toBe('core-v1 \u{b7} w1');
    expect(
      titleFor({
        name: 'review',
        slot: { org: 'Busytools', project: 'core-v1', label: 'orchestrator' },
      }),
      'a review says whose it is and what it is',
    ).toBe('core-v1 \u{b7} review');
    expect(
      titleFor({ name: 'review', slot: { org: 'Busytools', project: 'core-v1', label: 'w1' } }),
      'and a thread keeps its label ahead of it',
    ).toBe('core-v1 \u{b7} w1 \u{b7} review');
  });
});

describe('moving the app in place', () => {
  /**
   * **The store is what moves the shell, and the push writes the address.**
   * A `goTo` that only pushed would leave the page on the seat it was
   * showing; one that fired a popstate instead would have the shell
   * re-parse the URL, which drops the fields an address cannot carry.
   */
  it('sets the route store and writes the same address', () => {
    goTo({ name: 'session', slot: { org: 'TestOrg', project: 'proj', label: 'w1' } });

    expect(get(currentRoute)).toEqual({
      name: 'session',
      slot: { org: 'TestOrg', project: 'proj', label: 'w1' },
    });
    expect(location.pathname).toBe('/session/TestOrg/proj/w1');
  });

  /**
   * **The launch's own instruction rides every move.** `?server=` names the
   * forge this tab is pointed at and outranks the remembered address at the
   * next launch - so a move that dropped it left a reloaded tab opening on
   * whatever was remembered instead, which may be a dead scratch stack.
   */
  it('carries the server parameter through a move', () => {
    history.replaceState(null, '', '/?server=127.0.0.1:8795');

    goTo({ name: 'session', slot: { org: 'TestOrg', project: 'proj', label: 'w1' } });

    expect(location.pathname, 'the move did not land on the seat').toBe('/session/TestOrg/proj/w1');
    expect(location.search, 'the move dropped the server parameter').toBe('?server=127.0.0.1:8795');
  });

  /** **A hand-off's own fields cross whole.** `reviewable` and the parked
   *  call's id ride the ask's Open into the route, and the address carries
   *  neither - the store is what keeps them. */
  it('carries the fields the address cannot', () => {
    goTo({
      name: 'doc',
      slot: { org: 'TestOrg', project: 'proj', label: 'orchestrator' },
      path: '/proj/docs/plan.md',
      reviewable: true,
      handoff: 'h-1',
    });

    expect(get(currentRoute), 'the parked id survives the move').toMatchObject({
      reviewable: true,
      handoff: 'h-1',
    });
    expect(location.pathname, 'and the address is the document, without them').toBe(
      '/doc/TestOrg/proj/orchestrator/proj/docs/plan.md',
    );
  });
});

describe('the document route', () => {
  /**
   * The viewer's address IS the document: the seat whose tree the path
   * resolves against, then the resolved absolute path. A hand-off raises
   * this route, and a thread's deep link reopens it, so the two must spell
   * one address.
   */
  it('reads a doc address as its seat and the absolute document path', () => {
    expect(
      parseRoute('/doc/Busytools/forge/orchestrator/Users/me/Projects/forge/docs/plan.md'),
    ).toEqual({
      name: 'doc',
      slot: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
      path: '/Users/me/Projects/forge/docs/plan.md',
      reviewable: false,
    });
  });

  /**
   * **A document named `index.html` is a document, not the app's own file.**
   * The root-document normalization is an exact match on `/index.html` and
   * nothing else: a tail-strip would take these two addresses apart - the
   * first resolving no route at all, the second opening the directory.
   */
  it('keeps the app-document normalization off a doc path that ends in one', () => {
    expect(parseRoute('/doc/Busytools/forge/orchestrator/index.html')).toEqual({
      name: 'doc',
      slot: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
      path: '/index.html',
      reviewable: false,
    });
    expect(parseRoute('/doc/Busytools/forge/orchestrator/web/index.html')).toEqual({
      name: 'doc',
      slot: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
      path: '/web/index.html',
      reviewable: false,
    });
  });

  it('addresses a document back to the same path', () => {
    const route: Route = {
      name: 'doc',
      slot: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
      path: '/Users/me/Projects/forge/docs/plan.md',
      reviewable: true,
    };

    const href = hrefFor(route);

    expect(href).toBe('/doc/Busytools/forge/orchestrator/Users/me/Projects/forge/docs/plan.md');
    // The flag is the hand-off's, not the address's: a reopened link is the
    // document, and whether it is reviewable is re-decided where it opens.
    expect(parseRoute(href)).toEqual({ ...route, reviewable: false });
  });

  it('keeps a segment that carries a space or a slash', () => {
    const route: Route = {
      name: 'doc',
      slot: { org: 'My Org', project: 'proj', label: 'orchestrator' },
      path: '/Users/me/My Docs/a plan.md',
      reviewable: false,
    };

    expect(parseRoute(hrefFor(route))).toEqual(route);
  });

  it('names the document in the tab', () => {
    expect(
      titleFor({
        name: 'doc',
        slot: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
        path: '/Users/me/Projects/forge/docs/plan.md',
        reviewable: false,
      }),
    ).toBe('forge \u{b7} plan.md');
  });

  it('is not a document without a path', () => {
    expect(parseRoute('/doc/Busytools/forge/orchestrator')).toEqual({ name: 'notFound' });
  });
});

describe('the route a popstate shows', () => {
  /** **notFound has no URL of its own.** Its synthetic href is `/`, so a
   *  same-URL match on it would keep the error screen when the browser
   *  pops back to the root - and Forward past it would never land. */
  it('leaves notFound on a Back or Forward pop to the root', () => {
    const notFound: Route = { name: 'notFound' };
    expect(routeForPop(notFound, '/')).toEqual({ name: 'home' });
    expect(routeForPop({ name: 'home' }, '/sessions')).toEqual({ name: 'notFound' });
  });

  it('keeps a hand-off route only when the pop lands on its own address', () => {
    const doc: Route = {
      name: 'doc',
      slot: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
      path: '/proj/docs/plan.md',
      reviewable: true,
      handoff: 'h-1',
    };
    expect(routeForPop(doc, hrefFor(doc)), 'same URL keeps the fields the URL cannot').toBe(doc);
    expect(
      routeForPop(doc, '/session/Busytools/forge/orchestrator'),
      'a genuinely different address parses as usual',
    ).toEqual({
      name: 'session',
      slot: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
    });
  });
});

describe('the seat a route has on screen', () => {
  const slot: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

  /**
   * **The route is the only thing that decides what is shown.** Every page
   * that carries a seat shows it; a page that carries none shows none.
   */
  it('names the seat a route has on screen, and none for every other page', () => {
    expect(shownSeat({ name: 'session', slot })).toEqual(slot);
    expect(shownSeat({ name: 'review', slot })).toEqual(slot);
    expect(shownSeat({ name: 'files', slot })).toEqual(slot);
    expect(shownSeat({ name: 'doc', slot, path: '/a.md', reviewable: false })).toEqual(slot);
    expect(shownSeat({ name: 'home' })).toBeNull();
    expect(shownSeat({ name: 'board', org: 'o', project: 'p' })).toBeNull();
    expect(shownSeat({ name: 'models' })).toBeNull();
    expect(shownSeat({ name: 'vault' })).toBeNull();
  });
});
