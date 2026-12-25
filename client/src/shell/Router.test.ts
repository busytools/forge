import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';

import { homeWire } from '../dev/fixture.data';
import type { HomeRead } from '../home/live';
import { DEFAULT_SETTINGS, type SessionSlot } from '../wire/types';
import Router from './Router.svelte';
import { untouched } from './testing/router-mount';

const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

/**
 * A session address, drawn.
 *
 * **The two columns on this page are the router's to mount**, because the
 * session page takes them as snippets rather than importing them: it stands on
 * its own until they land, and a page that mounted neither draws a header and
 * an empty column with nothing to say it is broken. That is exactly what a
 * session address drew while the conversation was never handed over.
 */
function draw(): string {
  return render(Router, {
    props: {
      route: { name: 'session', slot: ORCHESTRATOR },
      settings: DEFAULT_SETTINGS,
      address: '127.0.0.1:8790',
      home: { wire: homeWire, refused: null, failed: null, report: null },
      failure: null,
      connected: true,
      connection: untouched(),
      notice: null,
      onconnect: () => {},
    },
  }).body;
}

describe('the router at a document address', () => {
  /**
   * The viewer is what a document address exists for: a route that drew the
   * not-found page would make every hand-off and every thread deep link a
   * dead end.
   */
  it("mounts the document viewer for the route's document", () => {
    const body = render(Router, {
      props: {
        route: { name: 'doc', slot: ORCHESTRATOR, path: '/proj/docs/plan.md', reviewable: false },
        settings: DEFAULT_SETTINGS,
        address: '127.0.0.1:8790',
        home: { wire: homeWire, refused: null, failed: null, report: null },
        failure: null,
        connected: true,
        connection: untouched(),
        notice: null,
        onconnect: () => {},
      },
    }).body;

    expect(body, 'the document address drew no viewer').toContain('Opening /proj/docs/plan.md');
  });
});

describe('the router at the home address', () => {
  /**
   * **Held patches draw whenever a home has an answer or a failure, and never
   * before its first answer.** The held-updates line's draw condition has
   * three arms - a failed read, an answered wire and a refusal - and all
   * three keep the stream's own record of frames this client could not place.
   * A patch held while the home's first read is in flight is not a failure:
   * the answer on its way carries it, so the loading state draws the read
   * wait and no unread-update line.
   */
  it('says the patches a home read held, and not a pre-answer hold', () => {
    const cases: {
      name: string;
      home: HomeRead;
      shown: { text: string; message: string }[];
      hidden: { text: string; message: string }[];
    }[] = [
      {
        name: 'says a failed read and the patches it held, together',
        home: { wire: null, refused: null, failed: 'a bad frame', report: null, heldPatches: [{}] },
        shown: [
          { text: 'a bad frame', message: 'the failed read is not drawn' },
          { text: '1 server update', message: 'the held patch was dropped with the failed read' },
        ],
        hidden: [],
      },
      {
        name: 'does not draw a pre-answer hold as an unread update',
        home: { wire: null, refused: null, failed: null, report: null, heldPatches: [{}] },
        shown: [],
        hidden: [
          {
            text: 'could not be read and',
            message: 'a pre-answer hold was drawn as an unread update',
          },
        ],
      },
      {
        name: 'draws a held patch over an answered home',
        home: { wire: homeWire, refused: null, failed: null, report: null, heldPatches: [{}] },
        shown: [
          { text: '1 server update', message: 'the held patch over an answered home was dropped' },
        ],
        hidden: [],
      },
      {
        name: 'draws a held patch over a refused home',
        home: {
          wire: null,
          refused: 'not this client',
          failed: null,
          report: null,
          heldPatches: [{}],
        },
        shown: [
          { text: '1 server update', message: 'the held patch over a refused home was dropped' },
        ],
        hidden: [],
      },
    ];
    for (const c of cases) {
      const body = render(Router, {
        props: {
          route: { name: 'home' },
          settings: DEFAULT_SETTINGS,
          address: '127.0.0.1:8790',
          home: c.home,
          failure: null,
          connected: true,
          connection: untouched(),
          notice: null,
          onconnect: () => {},
        },
      }).body;

      for (const check of c.shown) {
        expect(body, `${c.name}: ${check.message}`).toContain(check.text);
      }
      for (const check of c.hidden) {
        expect(body, `${c.name}: ${check.message}`).not.toContain(check.text);
      }
    }
  });
});

describe('the router at the vault address', () => {
  /**
   * **The vault page reads its facts off the home wire.** A refused or
   * unreadable home read is an answer, not a silence: without these arms the
   * route drew the page's "Reading the vault..." forever.
   */
  function drawVault(home: HomeRead): string {
    return render(Router, {
      props: {
        route: { name: 'vault' },
        settings: DEFAULT_SETTINGS,
        address: '127.0.0.1:8790',
        home,
        failure: null,
        connected: true,
        connection: untouched(),
        notice: null,
        onconnect: () => {},
      },
    }).body;
  }

  it('draws the refused home read rather than waiting for a wire', () => {
    const body = drawVault({ wire: null, refused: 'not this client', failed: null, report: null });
    expect(body, 'the vault route left the refused home read unsaid').toContain(
      'This forge would not answer for the home: not this client',
    );
    expect(body).not.toContain('Reading the vault...');
  });

  it('draws the unreadable home read rather than waiting for a wire', () => {
    const body = drawVault({ wire: null, refused: null, failed: 'a bad frame', report: null });
    expect(body, 'the vault route left the unreadable home read unsaid').toContain(
      'This forge sent a home this client could not read: a bad frame',
    );
    expect(body).not.toContain('Reading the vault...');
  });

  it('mounts the vault page with the home wire it is handed', () => {
    const body = drawVault({ wire: homeWire, refused: null, failed: null, report: null });
    expect(body, 'the vault route drew no page root').toContain('vault-page');
    expect(body, 'the vault route drew no heading').toMatch(/<h1[^>]*>vault<\/h1>/);
  });

  it('draws the connect screen when no connection is open', () => {
    const body = render(Router, {
      props: {
        route: { name: 'vault' },
        settings: DEFAULT_SETTINGS,
        address: '127.0.0.1:8790',
        home: { wire: null, refused: null, failed: null, report: null },
        failure: null,
        connected: false,
        connection: null,
        notice: null,
        onconnect: () => {},
      },
    }).body;
    expect(body, 'the vault route without a connection drew no connect screen').toContain(
      'This app connects to a forge that is already running.',
    );
    expect(body, 'the vault page rendered without a connection').not.toContain('vault-page');
  });
});

describe('the router at a session address', () => {
  /**
   * The conversation column is where the seat's history draws, and it is the
   * one thing on this page a reader opens a session for. A router that hands
   * over only the composer leaves the column empty with no state at all: not
   * loading, not empty, not refused.
   */
  it('mounts the conversation column', () => {
    // The column's own element, not a line it used to draw: the read wait is
    // the composer band's, and the column is what the page still owes.
    expect(draw(), 'the session page drew no conversation column').toContain('class="conv"');
  });

  /**
   * The composer draws with the page rather than after the seat's first read.
   *
   * It used to wait for a non-null record, so the box was absent for a read
   * round-trip - measured at 128 ms on a cold open (the maintainer, 2026-10-09) - which
   * read as the page arriving half-built. The empty record draws the idle box
   * and the seat's own record fills it in.
   */
  it('mounts the composer before the seat has a record, with the read wait holding the box', () => {
    const body = draw();
    expect(body, 'the page drew no composer').toContain('class="composer"');
    // **The wait is the body until the column reports the page landed**:
    // there is nothing to type into, so the field is not drawn and the hold
    // says why.
    expect(body, 'the box did not say it is reading').toContain('Reading the conversation');
    expect(body, 'the box drew a field before the page landed').not.toContain('<textarea');
  });
});
