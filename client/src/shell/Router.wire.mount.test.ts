// @vitest-environment jsdom
/**
 * The Router's non-home branches across a deferred block commit.
 *
 * `Router.home.mount.test.ts` pins the home route's `lastHomeWire` guard; this
 * pins whether the same reset shape can throw on the branches that read
 * `home.wire` inline (share seats, session and board wire).
 */

import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it } from 'vitest';

import { homeWire } from '../dev/fixture.data';
import type { HomeRead } from '../home/live';
import { PROTOCOL_VERSION, type Subject } from '../protocol';
import type { Route } from '../routes';
import { pendingShare } from '../share/pending';
import type { Connection, ConnectionStatus } from '../socket';
import { Stores } from '../stores';
import { DEFAULT_SETTINGS } from '../wire/types';
import RouteWireRouter from './testing/RouteWireRouter.svelte';

interface RouterHandle {
  resetWire: (whileRoute: Route | null) => void;
  drawnInWindow: () => string;
}

let app: Record<string, unknown> | null = null;

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
  pendingShare.set(null);
});

function reading(wire: HomeRead['wire']): HomeRead {
  return { wire, refused: null, failed: null, report: null };
}

/** A connection that answers only what these routes reach. */
function connectionStub(): Connection {
  const stores = new Stores();
  const quiet = (): (() => void) => () => {};
  return {
    subscribe: (what: Subject) => stores.open(what),
    unsubscribe: (what: Subject) => stores.close(what),
    holds: () => true,
    refresh: () => true,
    relist: () => {},
    declare: () => {},
    release: () => {},
    showing: () => {},
    dispatch: () => Promise.resolve(null),
    more: () => false,
    onMessage: quiet,
    onStatus: (fn: (status: ConnectionStatus) => void) => {
      fn('open');
      return () => {};
    },
    store: (what: Subject) => stores.get(what),
    settings: () => DEFAULT_SETTINGS,
    skew: () => null,
    serverProtocol: () => PROTOCOL_VERSION,
    status: () => 'open' as const,
    close: () => {},
  } as unknown as Connection;
}

function draw(route: Route): RouterHandle {
  app = mount(RouteWireRouter, {
    target: document.body,
    props: {
      initialRoute: route,
      initial: reading(homeWire),
      connection: connectionStub(),
    },
  });
  flushSync();
  return app as unknown as RouterHandle;
}

describe('the Router wire reset', () => {
  it('does not throw when the home wire resets while already on the session route', () => {
    const column = draw({
      name: 'session',
      slot: { org: 'TestOrg', project: 'proj', label: 'orchestrator' },
    });
    expect(
      document.querySelector('.session-page'),
      'precondition: the session branch drew',
    ).not.toBeNull();

    expect(() => {
      column.resetWire(null);
      flushSync();
    }, 'the leaving session branch was handed a null wire').not.toThrow();

    expect(
      column.drawnInWindow(),
      'the leaving session branch still stood on the last home wire',
    ).toContain('projects');
    expect(document.querySelector('.session-page'), 'the session branch left').toBeNull();
    expect(document.body.textContent ?? '', 'the connected wait took its place').toContain(
      'Reading the fleet',
    );
  });

  it('does not throw when the home wire resets while already on the board route', () => {
    const column = draw({ name: 'board', org: 'TestOrg', project: 'proj' });
    expect(
      document.querySelector('.board-page'),
      'precondition: the board branch drew',
    ).not.toBeNull();

    expect(() => {
      column.resetWire(null);
      flushSync();
    }, 'the leaving board branch was handed a null wire').not.toThrow();

    expect(
      column.drawnInWindow(),
      'the leaving board branch still stood on the last home wire',
    ).toContain('orchestrator');
    expect(document.querySelector('.board-page'), 'the board branch left').toBeNull();
    expect(document.body.textContent ?? '', 'the connected wait took its place').toContain(
      'Reading the fleet',
    );
  });

  it('does not throw when the home wire resets under the share route', () => {
    pendingShare.set({
      files: [{ path: '/cache/1/a.jpg', name: 'a.jpg', size: 1, mime: null }],
      error: null,
      empty: false,
      text: null,
    });
    const column = draw({ name: 'connect' });

    expect(() => {
      column.resetWire({ name: 'share' });
      flushSync();
    }, 'the leaving share branch was handed a null wire').not.toThrow();

    expect(
      column.drawnInWindow(),
      'the leaving share branch still stood on the last home wire',
    ).toContain('a.jpg');
    expect(document.querySelector('.share-page'), 'the share branch left').toBeNull();
    expect(document.body.textContent ?? '', 'the connected wait took its place').toContain(
      'Reading the fleet',
    );
  });

  it('does not throw when the home wire resets under the session route', () => {
    const column = draw({ name: 'connect' });

    expect(() => {
      column.resetWire({
        name: 'session',
        slot: { org: 'TestOrg', project: 'proj', label: 'orchestrator' },
      });
      flushSync();
    }, 'the leaving session branch was handed a null wire').not.toThrow();

    expect(
      column.drawnInWindow(),
      'the leaving session branch still stood on the last home wire',
    ).toContain('projects');
    expect(document.querySelector('.session-page'), 'the session branch left').toBeNull();
    expect(document.body.textContent ?? '', 'the connected wait took its place').toContain(
      'Reading the fleet',
    );
  });

  it('does not throw when the home wire resets under the board route', () => {
    const column = draw({ name: 'connect' });

    expect(() => {
      column.resetWire({ name: 'board', org: 'TestOrg', project: 'proj' });
      flushSync();
    }, 'the leaving board branch was handed a null wire').not.toThrow();

    expect(
      column.drawnInWindow(),
      'the leaving board branch still stood on the last home wire',
    ).toContain('orchestrator');
    expect(document.querySelector('.board-page'), 'the board branch left').toBeNull();
    expect(document.body.textContent ?? '', 'the connected wait took its place').toContain(
      'Reading the fleet',
    );
  });

  it('does not throw when the home wire resets while already on the share route', () => {
    pendingShare.set({
      files: [{ path: '/cache/1/a.jpg', name: 'a.jpg', size: 1, mime: null }],
      error: null,
      empty: false,
      text: null,
    });
    const column = draw({ name: 'share' });
    expect(document.body.textContent ?? '', 'the share sheet mounted').toContain('a.jpg');

    expect(() => {
      column.resetWire(null);
      flushSync();
    }, 'the leaving share branch was handed a null wire').not.toThrow();

    expect(
      column.drawnInWindow(),
      'the leaving share branch still stood on the last home wire',
    ).toContain('a.jpg');
    expect(document.querySelector('.share-page'), 'the share branch left').toBeNull();
    expect(document.body.textContent ?? '', 'the connected wait took its place').toContain(
      'Reading the fleet',
    );
  });
});
