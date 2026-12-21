// @vitest-environment jsdom
/**
 * The dock hand-off cards on the shared HandoffCard: one card for browser,
 * terminal and document, with the document's reason and Approve.
 */
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import Dock from './Dock.svelte';
import { surface as browserSurface } from '../browser/surface.svelte';
import { surface as terminalSurface } from '../terminal/surface.svelte';
import type { Ask } from './wire';

const SLOT = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

let app: ReturnType<typeof mount> | null = null;
const dispatched: unknown[][] = [];
const answered: (string | null)[] = [];

function browserAsk(): Ask {
  return {
    kind: 'browser_hand_off',
    request: {
      id: 'browser-1',
      reason: 'The sign-in page is showing a CAPTCHA.',
      tab: 2,
      target: 'page-2',
    },
  };
}

function terminalAsk(): Ask {
  return {
    kind: 'terminal_hand_off',
    request: {
      id: 'terminal-1',
      reason: 'sudo needs the account password before the reinstall can run.',
      terminal: 1,
    },
  };
}

function documentAsk(): Ask {
  return {
    kind: 'document_hand_off',
    request: {
      id: 'document-1',
      path: '/proj/docs/plan.md',
      reviewable: true,
      reason: 'Read the plan and leave comments on the rollout.',
    },
  };
}

function mountDock(ask: Ask, options: { carried?: string | null } = {}): void {
  app = mount(Dock, {
    target: document.body,
    props: {
      ask,
      slot: SLOT,
      connection: {
        claimVaultEnrolment: () => {},
        dispatch: (command: unknown, slot: unknown) => {
          dispatched.push([command, slot]);
          return Promise.resolve();
        },
        onMessage: () => () => {},
      },
      onanswer: (id: string | null) => {
        answered.push(id);
      },
      carried: options.carried ?? null,
    },
  });
  flushSync();
}

/** The button in the card's action row whose label is `label`. */
function action(label: string): HTMLButtonElement {
  const found = [...document.querySelectorAll<HTMLButtonElement>('.dock .hc-acts button')].find(
    (button) => button.textContent?.trim() === label,
  );
  if (found === undefined) throw new Error(`the card drew no ${label}`);
  return found;
}

/** Every button label the card's action row draws, in order. */
function actionLabels(): string[] {
  return [...document.querySelectorAll<HTMLButtonElement>('.dock .hc-acts button')].map(
    (button) => button.textContent?.trim() ?? '',
  );
}

function textOf(selector: string): string {
  return (document.querySelector(selector)?.textContent ?? '').replace(/\s+/g, ' ').trim();
}

function pressEscape(): void {
  const dock = document.querySelector('.dock');
  if (!(dock instanceof HTMLElement)) throw new Error('the dock did not draw');
  dock.dispatchEvent(
    new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
  );
  flushSync();
}

beforeEach(() => {
  dispatched.length = 0;
  answered.length = 0;
  browserSurface.phase = 'closed';
  browserSurface.tab = null;
  browserSurface.seat = null;
  browserSurface.reason = null;
  terminalSurface.phase = 'closed';
  terminalSurface.seat = null;
  terminalSurface.id = null;
  terminalSurface.reason = null;
});

afterEach(() => {
  if (app !== null) void unmount(app);
  app = null;
  document.body.innerHTML = '';
});

describe('the dock hand-off cards', () => {
  it('draws the document card with its reason, title, description and three verbs', () => {
    mountDock(documentAsk());

    expect(document.querySelector('.dock .hc')?.getAttribute('data-kind')).toBe('document');
    expect(textOf('.dock .hc-title')).toBe('document hand-off · plan.md');
    expect(textOf('.dock .hc-reason')).toBe('Read the plan and leave comments on the rollout.');
    expect(textOf('.dock .hc-desc')).toContain(
      'Open reads it in the viewer, where the session asked for comments',
    );
    expect(textOf('.dock .hc-desc')).toContain('Approve answers without opening');
    expect(actionLabels()).toEqual(['Open document', 'Approve', 'Not now']);
  });

  it('approves the document with the approve ending and marks the ask answered', () => {
    mountDock(documentAsk());

    action('Approve').click();
    flushSync();

    expect(dispatched).toEqual([
      [
        {
          answer_document_hand_off: {
            key: SLOT,
            id: 'document-1',
            answer: { approve: { review_id: null, note: null } },
          },
        },
        SLOT,
      ],
    ]);
    expect(answered, 'the ask is marked answered once the answer crossed').toEqual(['document-1']);
  });

  it('keeps the browser card actions and note, and draws the live line while its page is up', () => {
    mountDock(browserAsk(), { carried: 'the submit button did nothing' });

    expect(textOf('.dock .hc-title')).toBe('browser hand-off · tab 2');
    expect(textOf('.dock .hc-reason')).toBe('The sign-in page is showing a CAPTCHA.');
    expect(textOf('.dock .hc-note')).toContain(
      "What you said at the bar is in the chat's draft: the submit button did nothing",
    );
    expect(actionLabels()).toEqual(['Open browser', 'Done', 'Not now']);

    browserSurface.phase = 'live';
    browserSurface.tab = 2;
    flushSync();

    expect(textOf('.dock .hc-live')).toBe('the browser is open over the window');
    expect(
      document.querySelector('.dock .hc-acts'),
      'the actions stand down while live',
    ).toBeNull();
  });

  it('draws the browser actions while the live page is not the tab the ask names', () => {
    mountDock(browserAsk());

    browserSurface.phase = 'live';
    browserSurface.tab = 3;
    flushSync();

    expect(document.querySelector('.dock .hc-live')).toBeNull();
    expect(actionLabels()).toEqual(['Open browser', 'Done', 'Not now']);
  });

  it('keeps the terminal card actions and draws the live line while its surface is up', () => {
    mountDock(terminalAsk());

    expect(textOf('.dock .hc-title')).toBe('terminal hand-off · terminal 1');
    expect(textOf('.dock .hc-reason')).toBe(
      'sudo needs the account password before the reinstall can run.',
    );
    expect(textOf('.dock .hc-desc')).toContain("Open terminal raises the seat's terminal");
    expect(actionLabels()).toEqual(['Open terminal', 'Done', 'Not now']);

    terminalSurface.phase = 'live';
    flushSync();

    expect(textOf('.dock .hc-live')).toBe('the terminal is open over the window');
    expect(
      document.querySelector('.dock .hc-acts'),
      'the actions stand down while live',
    ).toBeNull();
  });

  it('maps Escape to Not now for every hand-off kind', () => {
    const cases = [
      {
        ask: browserAsk(),
        id: 'browser-1',
        command: {
          respond_browser_hand_off: {
            key: SLOT,
            id: 'browser-1',
            answer: { ending: { type: 'not_now' }, source: 'dock_escape' },
          },
        },
      },
      {
        ask: terminalAsk(),
        id: 'terminal-1',
        command: {
          respond_terminal_hand_off: {
            key: SLOT,
            id: 'terminal-1',
            answer: { ending: { type: 'not_now' }, source: 'dock_escape' },
          },
        },
      },
      {
        ask: documentAsk(),
        id: 'document-1',
        command: {
          answer_document_hand_off: { key: SLOT, id: 'document-1', answer: 'not_now' },
        },
      },
    ];
    for (const one of cases) {
      if (app !== null) {
        void unmount(app);
        app = null;
      }
      document.body.innerHTML = '';
      dispatched.length = 0;
      answered.length = 0;

      mountDock(one.ask);
      pressEscape();

      expect(dispatched, `${one.id} declines with its own ending`).toEqual([[one.command, SLOT]]);
      expect(answered, `${one.id} marks the ask answered`).toEqual([one.id]);
    }
  });
});
