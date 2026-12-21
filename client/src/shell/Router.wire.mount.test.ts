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
import type { Route } from '../routes';
import { pendingShare } from '../share/pending';
import RouteWireRouter from './testing/RouteWireRouter.svelte';
import { connectionStub, reading } from './testing/router-mount';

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

const SESSION: Route = {
  name: 'session',
  slot: { org: 'TestOrg', project: 'proj', label: 'orchestrator' },
};
const BOARD: Route = { name: 'board', org: 'TestOrg', project: 'proj' };
const SHARE: Route = { name: 'share' };
const CONNECT: Route = { name: 'connect' };

describe('the Router wire reset', () => {
  it('resets the home wire without throwing on every non-home branch', async () => {
    const cases: {
      name: string;
      from: Route;
      share?: boolean;
      to: Route | null;
      branch: 'session' | 'board' | 'share';
      page: string;
      drawn: string;
      before?: { selector?: string; text?: string; message: string };
    }[] = [
      {
        name: 'does not throw when the home wire resets while already on the session route',
        from: SESSION,
        to: null,
        branch: 'session',
        page: '.session-page',
        drawn: 'projects',
        before: { selector: '.session-page', message: 'precondition: the session branch drew' },
      },
      {
        name: 'does not throw when the home wire resets while already on the board route',
        from: BOARD,
        to: null,
        branch: 'board',
        page: '.board-page',
        drawn: 'orchestrator',
        before: { selector: '.board-page', message: 'precondition: the board branch drew' },
      },
      {
        name: 'does not throw when the home wire resets under the share route',
        from: CONNECT,
        share: true,
        to: SHARE,
        branch: 'share',
        page: '.share-page',
        drawn: 'a.jpg',
      },
      {
        name: 'does not throw when the home wire resets under the session route',
        from: CONNECT,
        to: SESSION,
        branch: 'session',
        page: '.session-page',
        drawn: 'projects',
      },
      {
        name: 'does not throw when the home wire resets under the board route',
        from: CONNECT,
        to: BOARD,
        branch: 'board',
        page: '.board-page',
        drawn: 'orchestrator',
      },
      {
        name: 'does not throw when the home wire resets while already on the share route',
        from: SHARE,
        share: true,
        to: null,
        branch: 'share',
        page: '.share-page',
        drawn: 'a.jpg',
        before: { text: 'a.jpg', message: 'the share sheet mounted' },
      },
    ];
    for (const c of cases) {
      if (app !== null) await unmount(app);
      app = null;
      document.body.innerHTML = '';
      pendingShare.set(null);
      if (c.share === true) {
        pendingShare.set({
          files: [{ path: '/cache/1/a.jpg', name: 'a.jpg', size: 1, mime: null }],
          error: null,
          empty: false,
          text: null,
        });
      }
      const column = draw(c.from);
      const before = c.before;
      if (before !== undefined) {
        if (before.selector !== undefined) {
          expect(document.querySelector(before.selector), before.message).not.toBeNull();
        }
        if (before.text !== undefined) {
          expect(document.body.textContent ?? '', before.message).toContain(before.text);
        }
      }

      expect(() => {
        column.resetWire(c.to);
        flushSync();
      }, `${c.name}: the leaving ${c.branch} branch was handed a null wire`).not.toThrow();

      expect(
        column.drawnInWindow(),
        `${c.name}: the leaving ${c.branch} branch still stood on the last home wire`,
      ).toContain(c.drawn);
      expect(document.querySelector(c.page), `${c.name}: the ${c.branch} branch left`).toBeNull();
      expect(
        document.body.textContent ?? '',
        `${c.name}: the connected wait took its place`,
      ).toContain('Reading the fleet');
    }
  });
});
