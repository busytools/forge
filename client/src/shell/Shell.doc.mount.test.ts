// @vitest-environment jsdom
/**
 * The document viewer inside the real shell.
 *
 * **A same-URL history pop is not a route change.** The narrow panel opens
 * its own history entry at the document's address so Back closes it; closing
 * the panel steps back over that entry and fires `popstate` at the same URL.
 * Re-parsing the address there would drop the hand-off's `reviewable` flag
 * and parked call id - the fields the URL cannot carry - and re-read the
 * document, taking the approve/send-feedback footer and its feedback box away
 * from the reader.
 */
import { createRequire } from 'node:module';

import { flushSync, mount, unmount } from 'svelte';
import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { AddressInfo, RawData, WebSocket } from 'ws';

import { homeWire } from '../dev/fixture.data';
import { setPlatform } from '../platform';
import { PROTOCOL_VERSION } from '../protocol';
import { anchorHash } from '../review/write';
import { currentRoute, goTo, hrefFor } from '../routes';
import { pendingShare } from '../share/pending';
import { DEFAULT_SETTINGS, type SessionSlot } from '../wire/types';
import { settingsFrame } from './settings-frame';
import Shell from './Shell.svelte';

/**
 * The launch's update check, wrapped so a test never reaches the network:
 * every other export stays real because the pages read them.
 */
vi.mock('../update/state', async (importOriginal) => {
  const real = await importOriginal<typeof import('../update/state')>();
  return { ...real, watchUpdate: vi.fn() };
});

/**
 * The socket a test in this realm can use: `ws` through `node`'s require, as
 * Shell.test.ts does, because jsdom's own WebSocket cannot carry `ws` frames.
 */
const { WebSocket: Socket, WebSocketServer } = createRequire(import.meta.url)(
  'ws',
) as typeof import('ws');

const SLOT: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
const DOC_PATH = '/proj/docs/spec.html';
const DOC_BODY =
  '<article><h1 data-anchor="title">Pricing</h1>' +
  '<p data-anchor="pricing-model">The model bills per seat.</p></article>';

const HTML_ANCHOR = {
  key: 'pricing-model',
  quote: 'The model bills per seat.',
  prefix: 'Pricing ',
  suffix: '',
  occurrence: 1,
  label: 'Pricing · p',
  path: 'article:nth-of-type(1) > p[data-anchor="pricing-model"]',
};

function docThread(): Record<string, unknown> {
  return {
    id: 't-1',
    anchor: {
      path: DOC_PATH,
      side: 'New',
      line: 2,
      content_hash: anchorHash('pricing-model').toString(),
      context: [HTML_ANCHOR.quote],
      base_ref: `doc:${DOC_PATH}`,
      html: HTML_ANCHOR,
    },
    comments: [{ author: 'User', text: 'from before', at: 'x', review_id: null }],
    status: 'Open',
    created_at: 'x',
    updated_at: 'x',
    commit: null,
    resolution: null,
  };
}

function frameText(raw: RawData): string {
  if (typeof raw === 'string') return raw;
  if (Array.isArray(raw)) return Buffer.concat(raw).toString('utf8');
  if (Buffer.isBuffer(raw)) return raw.toString('utf8');
  return Buffer.from(raw).toString('utf8');
}

interface DocForge {
  address: string;
  reads: { slot: SessionSlot; path: string; reviewable: boolean }[];
  homeReads: () => number;
  /** Wait for a WebSocket ping/pong round-trip: every frame the client sent
   *  before this call has reached the server by the time it resolves. */
  barrier: () => Promise<void>;
  close: () => Promise<void>;
}

/** A forge that greets, answers the home read and the document read. */
async function stubForge(): Promise<DocForge> {
  const server = new WebSocketServer({ host: '127.0.0.1', port: 0 });
  await new Promise((resolve) => server.once('listening', resolve));
  const { port } = server.address() as AddressInfo;
  const reads: { slot: SessionSlot; path: string; reviewable: boolean }[] = [];
  let homeReads = 0;
  let live: WebSocket | null = null;
  server.on('connection', (socket: WebSocket) => {
    live = socket;
    socket.on('close', () => {
      if (live === socket) live = null;
    });
    socket.send(
      JSON.stringify({
        kind: 'greeting',
        version: PROTOCOL_VERSION,
        settings: DEFAULT_SETTINGS,
      }),
    );
    socket.on('message', (raw) => {
      const message = JSON.parse(frameText(raw)) as Record<string, unknown>;
      if (message['kind'] === 'subscribe' && message['what'] === 'home') {
        homeReads += 1;
        socket.send(
          JSON.stringify({
            kind: 'snapshot',
            subject: 'home',
            ask: message['ask'],
            data: homeWire,
          }),
        );
        return;
      }
      if (
        message['kind'] === 'subscribe' &&
        typeof message['what'] === 'object' &&
        message['what'] !== null &&
        'session' in (message['what'] as Record<string, unknown>)
      ) {
        const subject = message['what'] as { session: SessionSlot };
        socket.send(
          JSON.stringify({
            kind: 'snapshot',
            subject,
            ask: message['ask'],
            data: {
              slot: subject.session,
              state: { scan_cwd: '/tmp' },
              pending_asks: [
                {
                  kind: 'document_hand_off',
                  request: {
                    id: 'h-1',
                    path: DOC_PATH,
                    reviewable: true,
                    reason: 'Read the pricing page and approve it.',
                  },
                },
              ],
            },
          }),
        );
        return;
      }
      if (message['kind'] === 'document_read') {
        const session = message['session'] as SessionSlot;
        const path = message['path'] as string;
        const reviewable = message['reviewable'] as boolean;
        reads.push({ slot: session, path, reviewable });
        socket.send(
          JSON.stringify({
            kind: 'document_read',
            session,
            path,
            document_kind: 'html',
            bytes: btoa(DOC_BODY),
            reviewable: true,
            content_hash: '42',
            threads: [docThread()],
            reviews: [],
          }),
        );
      }
    });
  });
  return {
    address: `127.0.0.1:${port}`,
    reads,
    homeReads: () => homeReads,
    async barrier() {
      const socket = live;
      if (socket === null || socket.readyState !== Socket.OPEN) return;
      await new Promise<void>((resolve, reject) => {
        const timer = setTimeout(() => {
          socket.off('pong', onPong);
          reject(new Error('the WebSocket barrier timed out'));
        }, WAIT_MS);
        const onPong = (): void => {
          clearTimeout(timer);
          resolve();
        };
        socket.once('pong', onPong);
        socket.ping();
      });
    },
    async close() {
      for (const client of server.clients) client.terminate();
      await new Promise((resolve) => server.close(resolve));
    },
  };
}

const forges: DocForge[] = [];
let app: Record<string, unknown> | null = null;

const WAIT_MS = 5_000;

async function until(what: () => boolean, why = 'the page to settle'): Promise<void> {
  const deadline = Date.now() + WAIT_MS;
  for (;;) {
    flushSync();
    if (what()) break;
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${why}`);
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
  flushSync();
}

function buttonByText(text: string): HTMLButtonElement | undefined {
  return [...document.querySelectorAll<HTMLButtonElement>('button')].find(
    (button) => button.textContent?.trim() === text,
  );
}

/** Open the real shell on a stub forge and arrive at the hand-off document. */
async function openDocument(): Promise<DocForge> {
  const forge = await stubForge();
  forges.push(forge);
  history.replaceState(null, '', `/?server=${forge.address}`);
  app = mount(Shell, { target: document.body, props: {} });
  await until(() => forge.homeReads() >= 1, 'the shell to take its connection');
  await until(() => get(currentRoute).name === 'home', 'the launch to land on the home');
  goTo({ name: 'doc', slot: SLOT, path: DOC_PATH, reviewable: true, handoff: 'h-1' });
  await until(
    () => document.querySelector('.doc-shell .hf-bar .hf-btn.sm') !== null,
    'the handoff document to draw with its comments control',
  );
  await until(() => document.querySelector('.hf-ask') !== null, 'the parked hand-off deck to draw');
  expect(forge.reads, 'the viewer asked for the document once').toHaveLength(1);
  return forge;
}

/** The bar's comments control. */
function commentsControl(): HTMLButtonElement {
  const found = document.querySelector<HTMLButtonElement>('.doc-shell .hf-bar .hf-btn.sm');
  if (found === null) throw new Error('the comments control did not draw');
  return found;
}

/** The hand-off's answer row: the feedback box and the two parked answers. */
function handoffFooter(): {
  box: HTMLTextAreaElement | null;
  approve: HTMLButtonElement | undefined;
  feedback: HTMLButtonElement | undefined;
} {
  return {
    box: document.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder="feedback on the document..."]',
    ),
    approve: buttonByText('Approve'),
    feedback: buttonByText('send feedback'),
  };
}

function closePanelButton(): HTMLButtonElement {
  const close = document.querySelector<HTMLButtonElement>('.doc-html-panel-close');
  if (close === null) throw new Error('the narrow panel drew no close button');
  return close;
}

beforeEach(() => {
  Object.defineProperty(globalThis, 'WebSocket', { configurable: true, value: Socket });
  setPlatform(null);
  Object.defineProperty(window, 'innerWidth', {
    configurable: true,
    writable: true,
    value: 1024,
  });
});

afterEach(async () => {
  for (const forge of forges.splice(0)) await forge.close();
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
  setPlatform(null);
  pendingShare.set(null);
  settingsFrame.set({ status: 'waiting' });
  localStorage.clear();
  history.replaceState(null, '', '/');
  vi.restoreAllMocks();
});

describe('the document viewer through the shell', () => {
  it('keeps the handoff route, footer and read across Escape, close and hardware Back', async () => {
    const forge = await openDocument();
    const baseState: unknown = history.state;
    const back = vi.spyOn(history, 'back').mockImplementation(() => {
      history.replaceState(baseState, '', `${location.pathname}${location.search}`);
      dispatchEvent(new PopStateEvent('popstate'));
    });

    const control = commentsControl();

    /** Open the panel and assert the parked handoff's footer is on screen. */
    const openPanel = (): void => {
      control.click();
      flushSync();
      expect(document.querySelector('.doc-html-panel'), 'the panel opened').not.toBeNull();
      const footer = handoffFooter();
      expect(footer.box, 'the handoff feedback box is drawn').not.toBeNull();
      expect(footer.approve, 'approve is drawn').toBeDefined();
      expect(footer.feedback, 'send feedback is drawn').toBeDefined();
    };

    /** The route, footer, focus and read count after the panel closed. */
    const assertIntact = async (how: string): Promise<void> => {
      await forge.barrier();
      expect(document.querySelector('.doc-html-panel'), `${how}: the panel closed`).toBeNull();
      const footer = handoffFooter();
      expect(footer.box, `${how}: the feedback box remains`).not.toBeNull();
      expect(footer.approve, `${how}: approve remains`).toBeDefined();
      expect(footer.feedback, `${how}: send feedback remains`).toBeDefined();
      expect(get(currentRoute), `${how}: the handoff route is not re-parsed`).toMatchObject({
        name: 'doc',
        path: DOC_PATH,
        reviewable: true,
        handoff: 'h-1',
      });
      expect(document.activeElement, `${how}: focus returns to the opener`).toBe(control);
      expect(forge.reads, `${how}: the document was not re-read`).toHaveLength(1);
    };

    // Escape closes the panel.
    openPanel();
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    flushSync();
    expect(back, 'Escape steps back over the panel entry').toHaveBeenCalledTimes(1);
    await assertIntact('Escape');

    // The panel's close button does the same.
    openPanel();
    closePanelButton().click();
    flushSync();
    expect(back, 'close steps back over the panel entry').toHaveBeenCalledTimes(2);
    await assertIntact('close');

    // A hardware Back pops the panel entry itself.
    openPanel();
    history.replaceState(baseState, '', `${location.pathname}${location.search}`);
    dispatchEvent(new PopStateEvent('popstate'));
    flushSync();
    await assertIntact('hardware Back');
  });

  it('keeps Forward able to reach the page left after a panel was open', async () => {
    await openDocument();
    const control = commentsControl();
    control.click();
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'the panel opened').not.toBeNull();
    expect((history.state as Record<string, unknown> | null)?.['docPanel']).toBe(true);

    // Leave the viewer while the panel is open, as the door's answer does.
    goTo({ name: 'session', slot: SLOT });
    flushSync();
    expect(get(currentRoute)).toEqual({ name: 'session', slot: SLOT });

    history.back();
    await until(() => get(currentRoute).name === 'doc', 'Back to reach the document');
    expect(get(currentRoute), 'Back lands on the document itself').toMatchObject({
      name: 'doc',
      path: DOC_PATH,
    });

    history.forward();
    await until(() => get(currentRoute).name === 'session', 'Forward to reach the session');
    expect(get(currentRoute), 'Forward reaches the page the reader left').toEqual({
      name: 'session',
      slot: SLOT,
    });
  });

  it('leaves a live panel entry open on its own pop and steps over a stale one', async () => {
    const forge = await openDocument();
    const control = commentsControl();
    control.click();
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'the panel opened').not.toBeNull();
    const livePanelState = history.state as Record<string, unknown> | null;
    expect(livePanelState?.['docPanel'], 'precondition: panel entry').toBe(true);
    expect(
      typeof livePanelState?.['docPanelToken'],
      'precondition: the panel entry carries this open token',
    ).toBe('string');

    // A nested overlay above the panel pushes its own entry; closing it pops
    // back onto the live panel entry with the panel's own state current.
    history.pushState({ nested: true }, '', `${location.pathname}${location.search}`);
    const back = vi.spyOn(history, 'back').mockImplementation(() => {});
    history.replaceState(livePanelState, '', `${location.pathname}${location.search}`);
    dispatchEvent(new PopStateEvent('popstate'));
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'the live panel stays open').not.toBeNull();
    expect(back, 'the live panel entry is not stepped over').not.toHaveBeenCalled();
    expect(get(currentRoute), 'the handoff route is kept').toMatchObject({
      name: 'doc',
      path: DOC_PATH,
      reviewable: true,
      handoff: 'h-1',
    });
    await forge.barrier();
    expect(forge.reads, 'the document is not read again').toHaveLength(1);

    // A pop landing on the entry below the panel closes it, leaving no live
    // panel; a stale marked entry reached afterwards is still stepped over.
    history.replaceState(null, '', `${location.pathname}${location.search}`);
    dispatchEvent(new PopStateEvent('popstate'));
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'the panel closed').toBeNull();
    expect(back, 'closing the panel needed no step-over').not.toHaveBeenCalled();

    history.replaceState(
      { docPanel: true, docPanelToken: 'old-token' },
      '',
      hrefFor({ name: 'doc', slot: SLOT, path: DOC_PATH, reviewable: false }),
    );
    dispatchEvent(new PopStateEvent('popstate'));
    flushSync();
    expect(back, 'the stale panel entry is stepped over').toHaveBeenCalledTimes(1);
    expect(get(currentRoute), 'and the route does not move to the stale entry').toMatchObject({
      name: 'doc',
      slot: SLOT,
      path: DOC_PATH,
      reviewable: true,
      handoff: 'h-1',
    });
    await forge.barrier();
    expect(forge.reads, 'and the document is not read again').toHaveLength(1);
  });

  it('steps over a stale panel entry when a later Back reaches it', async () => {
    const forge = await openDocument();
    const control = commentsControl();
    control.click();
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'the panel opened').not.toBeNull();
    expect((history.state as Record<string, unknown> | null)?.['docPanel']).toBe(true);

    // Leaving the document with the panel open buries the panel's entry.
    goTo({ name: 'session', slot: SLOT });
    flushSync();

    const back = vi.spyOn(history, 'back').mockImplementation(() => {});
    history.replaceState(
      { docPanel: true },
      '',
      hrefFor({ name: 'doc', slot: SLOT, path: DOC_PATH, reviewable: false }),
    );
    dispatchEvent(new PopStateEvent('popstate'));
    flushSync();
    expect(back, 'the stale panel entry is stepped over').toHaveBeenCalledTimes(1);
    expect(get(currentRoute), 'and the route does not move to the stale entry').toEqual({
      name: 'session',
      slot: SLOT,
    });
    await forge.barrier();
    expect(forge.reads, 'and the document is not read again').toHaveLength(1);
  });
});
