import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';

import { homeWire } from '../dev/fixture.data';
import { PROTOCOL_VERSION } from '../protocol';
import type { Connection } from '../socket';
import { DEFAULT_SETTINGS, type SessionSlot } from '../wire/types';
import Router from './Router.svelte';

const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

/**
 * A connection the server render never reaches.
 *
 * The session page subscribes in an effect, and `render` from `svelte/server`
 * runs no effects - so this is here to satisfy the prop. Every method throws
 * rather than answering quietly, so a render that did start reaching it fails
 * loudly instead of drawing a page built on a connection that is not there.
 */
function untouched(): Connection {
  const refuse = (): never => {
    throw new Error('the server render reached the connection');
  };
  return {
    subscribe: refuse,
    unsubscribe: refuse,
    holds: refuse,
    refresh: refuse,
    showing: refuse,
    claimVaultEnrolment: refuse,
    relist: refuse,
    declare: refuse,
    release: refuse,
    dispatch: refuse,
    more: refuse,
    commitDiff: refuse,
    fileContent: refuse,
    readDocument: refuse,
    seatRange: refuse,
    frame: refuse,
    sendChunk: refuse,
    watchCallOutput: refuse,
    browserInput: refuse,
    browserFileAnswer: refuse,
    onBrowserFrame: refuse,
    onMessage: refuse,
    onStatus: refuse,
    onAsk: refuse,
    store: refuse,
    settings: refuse,
    skew: refuse,
    // The rail's footer reads the protocol pair as it RENDERS, so this one
    // answers: refusing it would be refusing the page, not the connection.
    serverProtocol: () => PROTOCOL_VERSION,
    status: refuse,
    lastHeard: () => null,
    onHeard: () => () => {},
    probe: refuse,
    close: refuse,
  };
}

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
   * **A failed read is not a reason to drop what the stream held.** The held
   * patches are the stream's own record of frames this client could not
   * place; inside the `wire` branch they were hidden exactly when the read
   * had failed and the reader most needed to know they were kept.
   */
  it('says a failed read and the patches it held, together', () => {
    const body = render(Router, {
      props: {
        route: { name: 'home' },
        settings: DEFAULT_SETTINGS,
        address: '127.0.0.1:8790',
        home: {
          wire: null,
          refused: null,
          failed: 'a bad frame',
          report: null,
          heldPatches: [{}],
        },
        failure: null,
        connected: true,
        connection: untouched(),
        notice: null,
        onconnect: () => {},
      },
    }).body;

    expect(body, 'the failed read is not drawn').toContain('a bad frame');
    expect(body, 'the held patch was dropped with the failed read').toContain('1 server update');
  });

  /**
   * **A patch held while the home's first read is in flight is not a
   * failure.** The answer on its way carries it, so the loading state draws
   * the read wait and no unread-update line.
   */
  it('does not draw a pre-answer hold as an unread update', () => {
    const body = render(Router, {
      props: {
        route: { name: 'home' },
        settings: DEFAULT_SETTINGS,
        address: '127.0.0.1:8790',
        home: {
          wire: null,
          refused: null,
          failed: null,
          report: null,
          heldPatches: [{}],
        },
        failure: null,
        connected: true,
        connection: untouched(),
        notice: null,
        onconnect: () => {},
      },
    }).body;

    expect(body, 'a pre-answer hold was drawn as an unread update').not.toContain(
      'could not be read and',
    );
  });

  /**
   * **An answered home with a patch it could not place is still said.** The
   * held-updates line's draw condition has another arm: a record has landed,
   * so the held patch is not a pre-answer one and the line draws.
   */
  it('draws a held patch over an answered home', () => {
    const body = render(Router, {
      props: {
        route: { name: 'home' },
        settings: DEFAULT_SETTINGS,
        address: '127.0.0.1:8790',
        home: {
          wire: homeWire,
          refused: null,
          failed: null,
          report: null,
          heldPatches: [{}],
        },
        failure: null,
        connected: true,
        connection: untouched(),
        notice: null,
        onconnect: () => {},
      },
    }).body;

    expect(body, 'the held patch over an answered home was dropped').toContain('1 server update');
  });

  /**
   * **A refused home still says the patches it kept.** The draw condition's
   * third arm: the read was turned down, so a held patch is not a pre-answer
   * one and the rule-25 line draws with the refusal.
   */
  it('draws a held patch over a refused home', () => {
    const body = render(Router, {
      props: {
        route: { name: 'home' },
        settings: DEFAULT_SETTINGS,
        address: '127.0.0.1:8790',
        home: {
          wire: null,
          refused: 'not this client',
          failed: null,
          report: null,
          heldPatches: [{}],
        },
        failure: null,
        connected: true,
        connection: untouched(),
        notice: null,
        onconnect: () => {},
      },
    }).body;

    expect(body, 'the held patch over a refused home was dropped').toContain('1 server update');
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
