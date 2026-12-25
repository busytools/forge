// @vitest-environment jsdom
/**
 * The dock's document Approve files the drafts written in the viewer. The
 * reader opens a handed document, writes an unsent comment, backs out to chat
 * and presses Approve on the dock's hand-off card; the answer carries the
 * review the filing landed rather than a null review id.
 */
import { flushSync, mount, unmount } from 'svelte';
import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const seat = vi.hoisted(() => ({ listeners: new Set<(read: unknown) => void>() }));

vi.mock('../session/live', () => ({
  watchSession: () => ({
    subscribe: (fn: (read: unknown) => void) => {
      seat.listeners.add(fn);
      return () => {
        seat.listeners.delete(fn);
      };
    },
  }),
}));

vi.mock('../models/live', () => ({
  watchModels: () => ({
    subscribe: (fn: (read: { wire: null; refused: null }) => void) => {
      fn({ wire: null, refused: null });
      return () => {};
    },
  }),
}));

vi.mock('../composer/mic', () => ({
  Microphone: {
    open: (): Promise<unknown> =>
      Promise.resolve({
        onFrame: null,
        resolved: undefined,
        flush: () => null,
        flushWorklet: () => undefined,
        stop: () => undefined,
      }),
  },
  inputs: vi.fn((): Promise<unknown[]> => Promise.resolve([])),
  inputLine: (): string => 'the inputs could not be listed \u{b7} try again',
  micSilence: (): Promise<null> => Promise.resolve(null),
  silenceCause: (): null => null,
}));

import { currentRoute } from '../routes';
import { boxed } from '../session/testing/props.svelte';
import {
  addDraft,
  clearDrafts,
  docScope,
  draftScopeFor,
  draftsFor,
  filedReviewFor,
  forgetFiledReview,
  noteFiledReview,
  scopeForHandoff,
} from './comments';
import type { DocDraft } from './comments';
import { resetFiledReviews } from './filed-reviews';
import { fileDocumentDrafts, resetFilings, type DocumentFiling } from './filing';
import { fakeDoc, SLOT } from './testing';
import Document from './Document.svelte';
import Dock from '../composer/Dock.svelte';
import type { Ask } from '../composer/wire';

const PATH = '/proj/docs/plan.md';
const ROUTE_PATH = '/proj/docs/plan.md';
const RELATIVE_PATH = 'docs/plan.md';

function enc(text: string): Uint8Array {
  return new TextEncoder().encode(text);
}

function buttonByText(text: string): HTMLButtonElement {
  const found = [...document.querySelectorAll('button')].find(
    (button) => button.textContent?.trim() === text,
  );
  if (!(found instanceof HTMLButtonElement)) throw new Error(`no button reads "${text}"`);
  return found;
}

function pushAsk(id: string, path: string): void {
  const read = {
    wire: {
      composer: {
        take: null,
        notice: null,
        machine: null,
        signIn: null,
        bind: 'right_cmd',
        mode: 'auto',
      },
      pending_asks: [
        {
          kind: 'document_hand_off',
          request: {
            id,
            path,
            reviewable: true,
            reason: 'Read the plan and leave comments on the rollout.',
          },
        },
      ],
    },
    refused: null,
  };
  for (const fn of [...seat.listeners]) fn(read);
}

let submitReply: { body: unknown } | { reject: string } = { body: { id: 'r9', number: 4 } };
let submitGate: Promise<void> | null = null;
let rejectAnswer = false;
const dispatched: unknown[] = [];
const answered: string[] = [];
const answerFailed: string[] = [];
const connection = {
  claimVaultEnrolment: () => {},
  dispatch: (command: unknown, slot: unknown) => {
    dispatched.push({ command, slot });
    const variant = typeof command === 'object' && command !== null ? Object.keys(command)[0] : '';
    if (variant === 'submit_review') {
      if (submitGate !== null) {
        return submitGate.then(() => {
          if ('reject' in submitReply) return Promise.reject(new Error(submitReply.reject));
          return Promise.resolve(submitReply.body);
        });
      }
      if ('reject' in submitReply) return Promise.reject(new Error(submitReply.reject));
      return Promise.resolve(submitReply.body);
    }
    if (variant === 'answer_document_hand_off' && rejectAnswer) {
      rejectAnswer = false;
      return Promise.reject(new Error('the socket is not open'));
    }
    return Promise.resolve(null);
  },
  onMessage: () => () => {},
};

let ask: Ask = {
  kind: 'document_hand_off',
  request: {
    id: 'h-0',
    path: PATH,
    reviewable: true,
    reason: 'Read the plan and leave comments on the rollout.',
  },
};
let dockProps: { answered: boolean } | null = null;
const props = boxed({
  ask,
  slot: SLOT,
  connection,
  onanswer: (id: string | null) => {
    if (id !== null) answered.push(id);
    if (dockProps !== null) dockProps.answered = true;
  },
  onanswerfailed: () => {
    answerFailed.push('failed');
    if (dockProps !== null) dockProps.answered = false;
  },
  carried: null,
  answered: false,
});
dockProps = props;

let docApp: Record<string, unknown> | null = null;
let dockApp: Record<string, unknown> | null = null;

function asRecord(value: unknown): Record<string, unknown> {
  return value !== null && typeof value === 'object' ? (value as Record<string, unknown>) : {};
}

function commands(): Record<string, unknown>[] {
  return dispatched.map((entry) => asRecord(asRecord(entry)['command']));
}

function variants(): string[] {
  return commands().map((command) => Object.keys(command)[0] ?? '');
}

function approveAction(): HTMLButtonElement {
  const found = [...document.querySelectorAll<HTMLButtonElement>('.dock .hc-acts button')].find(
    (button) => button.textContent?.trim() === 'Approve',
  );
  if (found === undefined) throw new Error('the dock drew no Approve');
  return found;
}

function mountDock(id: string, askPath: string): void {
  ask = {
    kind: 'document_hand_off',
    request: {
      id,
      path: askPath,
      reviewable: true,
      reason: 'Read the plan and leave comments on the rollout.',
    },
  };
  props.ask = ask;
  props.answered = false;
  dockProps = props;
  dockApp = mount(Dock, { target: document.body, props });
  flushSync();
}

/**
 * Open the document from its route, write one unsent comment, back out to
 * chat, unmount the viewer and mount the dock holding the parked ask. Returns
 * the held draft's id.
 */
async function openAndDraft(
  handoff: string | null,
  routePath: string,
  askPath: string,
  askId: string | null = handoff,
): Promise<string> {
  if (askId === null) throw new Error('the dock ask needs an id');
  const page = fakeDoc({
    kind: 'landed',
    document_kind: 'markdown',
    bytes: enc('# hi\nline two\nline three'),
    reviewable: true,
    content_hash: '42',
  });
  docApp =
    handoff === null
      ? mount(Document, {
          target: document.body,
          props: {
            slot: SLOT,
            path: routePath,
            reviewable: true,
            connection: page.connection,
          },
        })
      : mount(Document, {
          target: document.body,
          props: {
            slot: SLOT,
            path: routePath,
            reviewable: true,
            handoff,
            connection: page.connection,
          },
        });
  flushSync();
  if (handoff !== null) {
    pushAsk(handoff, routePath);
    flushSync();
  }

  const block = [...document.querySelectorAll<HTMLElement>('.doc-block')].find((candidate) =>
    (candidate.textContent ?? '').includes('line two'),
  );
  if (block === undefined) throw new Error('no comment target for line two');
  block.click();
  flushSync();
  const box = document.querySelector('textarea');
  if (!(box instanceof HTMLTextAreaElement)) throw new Error('no comment composer');
  box.value = 'the draft I never sent';
  box.dispatchEvent(new Event('input', { bubbles: true }));
  flushSync();
  buttonByText('comment').click();
  flushSync();

  const scope = docScope(routePath);
  const draftId = draftsFor(scope)[0]?.id;
  if (draftId === undefined) throw new Error('the draft is not held');
  expect(
    draftsFor(scope).map((draft) => draft.text),
    'the draft is held',
  ).toEqual(['the draft I never sent']);
  expect(
    (page.sent as Record<string, unknown>[]).some(
      (command) => 'answer_document_hand_off' in command,
    ),
    'no answer was sent by writing a comment',
  ).toBe(false);

  buttonByText('back to chat').click();
  flushSync();
  expect(get(currentRoute).name, 'the reader is back on the session route').toBe('session');
  expect(
    (page.sent as Record<string, unknown>[]).some(
      (command) => 'answer_document_hand_off' in command,
    ),
    'backing out answers nothing: the call is still parked',
  ).toBe(false);

  await unmount(docApp);
  docApp = null;
  document.body.innerHTML = '';

  mountDock(askId, askPath);
  return draftId;
}

function resetScript(): void {
  dispatched.length = 0;
  answered.length = 0;
  answerFailed.length = 0;
  submitReply = { body: { id: 'r9', number: 4 } };
  submitGate = null;
  rejectAnswer = false;
}

beforeEach(() => {
  resetScript();
});

afterEach(async () => {
  URL.revokeObjectURL = () => {};
  if (docApp !== null) await unmount(docApp);
  docApp = null;
  if (dockApp !== null) await unmount(dockApp);
  dockApp = null;
  document.body.innerHTML = '';
  const scope = docScope(PATH);
  clearDrafts(
    scope,
    draftsFor(scope).map((draft) => draft.id),
  );
  // The filed-review map is module-wide too, and ask ids are reused across
  // cases, so each case starts from none.
  resetFiledReviews();
  resetFilings();
  vi.restoreAllMocks();
});

describe('the dock approve files the viewer drafts', () => {
  it('files the held drafts from the dock approve and answers with the review', async () => {
    const draftId = await openAndDraft('h-1', ROUTE_PATH, PATH);

    approveAction().click();
    await vi.waitFor(() => {
      expect(variants()).toContain('answer_document_hand_off');
    });

    const sent = commands();
    expect(sent[0], 'the review is filed first').toEqual({
      submit_review: {
        project: SLOT.project,
        branch: `doc:${PATH}`,
        summary: null,
        thread_ids: [draftId],
        origin: SLOT,
      },
    });
    const nudge = (
      sent[1] as
        | {
            prompt_under?: {
              key?: unknown;
              text?: unknown;
              attachments?: unknown;
              source?: unknown;
            };
          }
        | undefined
    )?.prompt_under;
    expect(Object.keys(sent[1] ?? {}), 'the nudge carries only the prompt').toEqual([
      'prompt_under',
    ]);
    expect(nudge?.key, 'the nudge rides the slot').toEqual(SLOT);
    expect(nudge?.text, 'the review-ready line follows the filing').toBe(
      `Review #4 ready on the document - scope doc:${PATH}. Read it back under that scope.`,
    );
    expect(nudge?.attachments, 'the nudge carries no attachments').toEqual([]);
    expect(nudge?.source, 'the nudge is from you').toBe('you');
    expect(sent[2], 'the answer carries the filed review id').toEqual({
      answer_document_hand_off: {
        key: SLOT,
        id: 'h-1',
        answer: { approve: { review_id: 'r9', note: null } },
      },
    });
    expect(draftsFor(docScope(PATH)), 'the filed drafts are cleared').toEqual([]);
    expect(answered, 'the ask is marked answered').toEqual(['h-1']);
  });

  it('resolves the dock ask path against the scope the viewer landed on', async () => {
    const draftId = await openAndDraft('h-2', ROUTE_PATH, RELATIVE_PATH);
    expect(scopeForHandoff('h-2'), 'the viewer recorded the resolved scope').toBe(
      `doc:${ROUTE_PATH}`,
    );

    approveAction().click();
    await vi.waitFor(() => {
      expect(variants()).toContain('answer_document_hand_off');
    });

    const sent = commands();
    expect(sent[0], 'the filing uses the scope the viewer landed on').toEqual({
      submit_review: {
        project: SLOT.project,
        branch: `doc:${ROUTE_PATH}`,
        summary: null,
        thread_ids: [draftId],
        origin: SLOT,
      },
    });
    expect(sent[2], 'the answer carries the filed review id').toEqual({
      answer_document_hand_off: {
        key: SLOT,
        id: 'h-2',
        answer: { approve: { review_id: 'r9', note: null } },
      },
    });
    expect(draftsFor(docScope(ROUTE_PATH)), 'the filed drafts are cleared').toEqual([]);
    expect(answered).toEqual(['h-2']);
  });

  it('resolves a fresh relative ask path by its unique suffix scope', async () => {
    const draftId = await openAndDraft(null, ROUTE_PATH, RELATIVE_PATH, 'h-3');
    expect(scopeForHandoff('h-3'), 'no viewer hand-off recorded this ask').toBeNull();

    approveAction().click();
    await vi.waitFor(() => {
      expect(variants()).toContain('answer_document_hand_off');
    });

    const sent = commands();
    expect(sent[0], 'the unique suffix match finds the document scope').toEqual({
      submit_review: {
        project: SLOT.project,
        branch: `doc:${ROUTE_PATH}`,
        summary: null,
        thread_ids: [draftId],
        origin: SLOT,
      },
    });
    expect(sent[2], 'the answer carries the filed review id').toEqual({
      answer_document_hand_off: {
        key: SLOT,
        id: 'h-3',
        answer: { approve: { review_id: 'r9', note: null } },
      },
    });
    expect(draftsFor(docScope(ROUTE_PATH)), 'the filed drafts are cleared').toEqual([]);
    expect(answered).toEqual(['h-3']);
  });

  const refusedCases: [string, { body: unknown } | { reject: string }, string][] = [
    ['sentence', { body: 'the store refused the review' }, 'h-4'],
    ['rejection', { reject: 'the store is not open' }, 'h-5'],
  ];
  it.each(refusedCases)(
    'keeps the drafts and answers nothing when the filing is refused (%s)',
    async (kind, reply, askId) => {
      submitReply = reply;
      const draftId = await openAndDraft(askId, ROUTE_PATH, PATH);
      const why = kind === 'sentence' ? 'the store refused the review' : 'the store is not open';

      approveAction().click();
      await vi.waitFor(() => {
        expect(document.querySelector('.dock .refusal')?.textContent).toContain(why);
      });

      expect(variants(), 'no answer was sent for a refused filing').not.toContain(
        'answer_document_hand_off',
      );
      expect(
        draftsFor(docScope(PATH)).map((draft) => draft.id),
        'the drafts are kept for the retry',
      ).toEqual([draftId]);
      expect(approveAction(), 'the card is live again').toBeDefined();
      expect(
        document.querySelector('.dock .hc-acts'),
        'the actions are drawn again',
      ).not.toBeNull();
    },
  );

  it('sends one filing for a double press while the first is filing', async () => {
    const draftId = await openAndDraft('h-6', ROUTE_PATH, PATH);
    let release: () => void = () => {};
    submitGate = new Promise<void>((resolve) => {
      release = resolve;
    });

    const approve = approveAction();
    approve.click();
    approve.click();
    flushSync();
    expect(
      document.querySelector('.dock .hc-live')?.textContent?.trim(),
      'the live line says what is happening',
    ).toBe('filing your comments...');
    expect(
      document.querySelector('.dock .hc-acts'),
      'the card actions stand down while filing',
    ).toBeNull();
    release();
    await vi.waitFor(() => {
      expect(variants()).toContain('answer_document_hand_off');
    });

    expect(
      variants().filter((name) => name === 'submit_review'),
      'one filing',
    ).toHaveLength(1);
    expect(
      variants().filter((name) => name === 'answer_document_hand_off'),
      'one answer',
    ).toHaveLength(1);
    const submit = commands().find((command) => 'submit_review' in command)?.['submit_review'] as
      { thread_ids?: unknown[] } | undefined;
    expect(submit?.thread_ids).toEqual([draftId]);
  });

  it('ignores Escape while the dock is filing and answers once with the filed review', async () => {
    await openAndDraft('h-esc', ROUTE_PATH, PATH);
    let release: () => void = () => {};
    submitGate = new Promise<void>((resolve) => {
      release = resolve;
    });

    approveAction().click();
    flushSync();
    const dock = document.querySelector('.dock');
    if (!(dock instanceof HTMLElement)) throw new Error('the dock did not draw');
    dock.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
    );
    flushSync();
    release();
    await vi.waitFor(() => {
      expect(variants()).toContain('answer_document_hand_off');
    });

    expect(
      variants().filter((name) => name === 'answer_document_hand_off'),
      'one answer, and no decline was sent alongside the filing',
    ).toHaveLength(1);
    expect(
      commands().filter((command) => 'answer_document_hand_off' in command)[0]?.[
        'answer_document_hand_off'
      ],
      'the single answer is the approve carrying the filed review',
    ).toEqual({
      key: SLOT,
      id: 'h-esc',
      answer: { approve: { review_id: 'r9', note: null } },
    });
    expect(variants(), 'the review-ready nudge follows the filing').toContain('prompt_under');
    expect(draftsFor(docScope(PATH)), 'the filed drafts are cleared').toEqual([]);
    expect(answered, 'the ask is marked answered').toEqual(['h-esc']);
    expect(
      document.querySelector('.dock .hc-acts'),
      'the filing no longer blocks the card',
    ).not.toBeNull();
  });

  it('clears a refused filing sentence when the reader declines', async () => {
    submitReply = { body: 'the store refused the review' };
    await openAndDraft('h-refuse-now', ROUTE_PATH, PATH);

    approveAction().click();
    await vi.waitFor(() => {
      expect(document.querySelector('.dock .refusal')?.textContent).toContain(
        'the store refused the review',
      );
    });

    const notNow = [...document.querySelectorAll<HTMLButtonElement>('.dock .hc-acts button')].find(
      (button) => button.textContent?.trim() === 'Not now',
    );
    if (notNow === undefined) throw new Error('the card drew no Not now');
    notNow.click();
    flushSync();

    expect(
      document.querySelector('.dock .refusal'),
      'the refused filing sentence goes with the decline',
    ).toBeNull();
    expect(commands().find((command) => 'answer_document_hand_off' in command)).toEqual({
      answer_document_hand_off: { key: SLOT, id: 'h-refuse-now', answer: 'not_now' },
    });
  });

  it('moves focus to the dock while filing and back to the primary action when it fails', async () => {
    await openAndDraft('h-focus', ROUTE_PATH, PATH);
    let release: () => void = () => {};
    submitGate = new Promise<void>((resolve) => {
      release = resolve;
    });
    submitReply = { reject: 'the store is not open' };

    const approve = approveAction();
    approve.focus();
    approve.click();
    flushSync();

    const live = document.querySelector('.dock .hc-live');
    expect(live?.getAttribute('role'), 'the live line is announced').toBe('status');
    expect(live?.textContent?.trim()).toBe('filing your comments...');
    expect(
      document.querySelector('.dock .hc-acts'),
      'the actions stand down while filing',
    ).toBeNull();
    expect(
      document.querySelector('.dock .keys'),
      'the key hints stand down while filing',
    ).toBeNull();
    const dock = document.querySelector('.dock');
    expect(document.activeElement, 'focus stays in the dock instead of dropping to the body').toBe(
      dock,
    );

    release();
    await vi.waitFor(() => {
      flushSync();
      expect(document.querySelector('.dock .refusal')?.textContent).toContain(
        'the store is not open',
      );
    });
    const primary = document.querySelector<HTMLButtonElement>(
      '.dock .hc-acts [data-act="primary"]',
    );
    expect(primary, 'the actions come back').not.toBeNull();
    expect(document.activeElement, 'the keyboard returns to the primary action').toBe(primary);
    expect(
      document.querySelector('.dock .keys'),
      'the key hints come back once the filing failed',
    ).not.toBeNull();
    expect(
      document.querySelector('.dock .refusal')?.getAttribute('role'),
      'the refusal is announced',
    ).toBe('alert');
  });

  it('lets a filed review stand and answers nothing when the dock unmounts mid-filing', async () => {
    await openAndDraft('h-7', ROUTE_PATH, PATH);
    let release: () => void = () => {};
    submitGate = new Promise<void>((resolve) => {
      release = resolve;
    });

    approveAction().click();
    flushSync();
    if (dockApp === null) throw new Error('the dock did not mount');
    await unmount(dockApp);
    dockApp = null;
    release();

    await vi.waitFor(() => {
      expect(variants(), 'the filed review is announced').toContain('prompt_under');
    });
    expect(variants(), 'no answer is sent after the dock unmounted').not.toContain(
      'answer_document_hand_off',
    );
    expect(draftsFor(docScope(PATH)), 'the filed drafts cleared').toEqual([]);
  });

  it('remembers a filed review across a dock unmount so a remount answers with it', async () => {
    await openAndDraft('h-remount', ROUTE_PATH, PATH);
    let release: () => void = () => {};
    submitGate = new Promise<void>((resolve) => {
      release = resolve;
    });

    approveAction().click();
    flushSync();
    if (dockApp === null) throw new Error('the dock did not mount');
    await unmount(dockApp);
    dockApp = null;
    release();

    await vi.waitFor(() => {
      expect(variants(), 'the filing landed and was announced').toContain('prompt_under');
    });
    expect(variants(), 'no answer was sent for the unmounted dock').not.toContain(
      'answer_document_hand_off',
    );
    expect(draftsFor(docScope(PATH)), 'the filed drafts cleared').toEqual([]);

    // The same parked ask draws a fresh dock: its approver knows the review
    // the unmounted one landed.
    props.answered = false;
    dockProps = props;
    dockApp = mount(Dock, { target: document.body, props });
    flushSync();
    approveAction().click();
    await vi.waitFor(() => {
      expect(variants(), 'the remounted card answers').toContain('answer_document_hand_off');
    });

    expect(
      commands().filter((command) => 'answer_document_hand_off' in command)[0]?.[
        'answer_document_hand_off'
      ],
      'the remounted answer names the filed review',
    ).toEqual({
      key: SLOT,
      id: 'h-remount',
      answer: { approve: { review_id: 'r9', note: null } },
    });
    expect(
      variants().filter((name) => name === 'submit_review'),
      'no second filing',
    ).toHaveLength(1);
    expect(
      variants().filter((name) => name === 'prompt_under'),
      'no duplicate nudge',
    ).toHaveLength(1);
  });

  it('names the filed review id on a retry after the answer failed', async () => {
    await openAndDraft('h-8', ROUTE_PATH, PATH);
    rejectAnswer = true;

    approveAction().click();
    await vi.waitFor(() => {
      expect(answerFailed).toHaveLength(1);
    });
    await vi.waitFor(() => {
      expect(approveAction()).toBeDefined();
    });

    approveAction().click();
    await vi.waitFor(() => {
      expect(variants().filter((name) => name === 'answer_document_hand_off')).toHaveLength(2);
    });

    const answers = commands()
      .filter((command) => 'answer_document_hand_off' in command)
      .map((command) => {
        const held = command['answer_document_hand_off'] as
          { answer?: { approve?: { review_id?: unknown } } } | undefined;
        return held?.answer?.approve?.review_id;
      });
    expect(answers, 'both answers name the filed review').toEqual(['r9', 'r9']);
    expect(
      variants().filter((name) => name === 'submit_review'),
      'the landed filing is not sent again',
    ).toHaveLength(1);
  });

  it('lets a filed review stand and answers neither ask when another ask parks mid-filing', async () => {
    const draftId = await openAndDraft('h-a', ROUTE_PATH, PATH);
    let release: () => void = () => {};
    submitGate = new Promise<void>((resolve) => {
      release = resolve;
    });

    approveAction().click();
    flushSync();

    ask = {
      kind: 'document_hand_off',
      request: {
        id: 'h-b',
        path: PATH,
        reviewable: true,
        reason: 'Read the next document.',
      },
    };
    props.ask = ask;
    props.answered = false;
    flushSync();
    expect(
      document.querySelector('.dock .hc-live'),
      'the old ask filing state went with the old ask',
    ).toBeNull();
    expect(approveAction(), 'the new ask Approve is drawn').toBeDefined();

    release();
    await vi.waitFor(() => {
      expect(variants(), 'the filing landed').toContain('prompt_under');
    });
    await vi.waitFor(() => {
      expect(draftsFor(docScope(PATH)), 'the filed drafts cleared').toEqual([]);
    });

    expect(
      commands().filter((command) => 'answer_document_hand_off' in command),
      'the stale filing answered neither ask',
    ).toEqual([]);
    const submit = commands().find((command) => 'submit_review' in command)?.['submit_review'] as
      { thread_ids?: unknown[] } | undefined;
    expect(submit?.thread_ids, 'the filing carried the draft').toEqual([draftId]);

    approveAction().click();
    await vi.waitFor(() => {
      expect(variants(), 'the new ask answers').toContain('answer_document_hand_off');
    });
    expect(
      commands().filter((command) => 'answer_document_hand_off' in command)[0]?.[
        'answer_document_hand_off'
      ],
      'the new ask names no review: the filed one belongs to the old ask',
    ).toEqual({
      key: SLOT,
      id: 'h-b',
      answer: { approve: { review_id: null, note: null } },
    });
  });

  /** **The new ask answers with the review the old press's filing lands.**
   *  The drafts are module-wide and already on the wire, so a press that
   *  arrives after the ask changes joins that filing rather than submitting
   *  the same drafts a second time. */
  it('answers the new ask with the filed review when the ask changes mid-filing', async () => {
    const draftId = await openAndDraft('h-a', ROUTE_PATH, PATH);
    let release: () => void = () => {};
    submitGate = new Promise<void>((resolve) => {
      release = resolve;
    });
    approveAction().click();
    flushSync();
    ask = {
      kind: 'document_hand_off',
      request: {
        id: 'h-b',
        path: PATH,
        reviewable: true,
        reason: 'Read the next document.',
      },
    };
    props.ask = ask;
    props.answered = false;
    flushSync();
    approveAction().click();
    flushSync();
    release();
    await vi.waitFor(() => {
      expect(variants()).toContain('answer_document_hand_off');
    });
    expect(variants().filter((name) => name === 'submit_review')).toHaveLength(1);
    expect(variants().filter((name) => name === 'prompt_under')).toHaveLength(1);
    const answers = commands().filter((command) => 'answer_document_hand_off' in command);
    expect(answers).toHaveLength(1);
    expect(answers[0]?.['answer_document_hand_off']).toEqual({
      key: SLOT,
      id: 'h-b',
      answer: { approve: { review_id: 'r9', note: null } },
    });
    expect(commands().find((command) => 'submit_review' in command)?.['submit_review']).toEqual({
      project: SLOT.project,
      branch: `doc:${PATH}`,
      summary: null,
      thread_ids: [draftId],
      origin: SLOT,
    });
    expect(draftsFor(docScope(PATH))).toEqual([]);
  });

  /** **A remounted dock joins the filing the unmounted one started.** The
   *  drafts stay held until the first press's submit resolves, so the
   *  remount's Approve presses while they are still in the scope: it shares
   *  the one filing and answers with the review that lands. */
  it('answers the remounted dock with the filed review when it presses mid-filing', async () => {
    const draftId = await openAndDraft('h-remount', ROUTE_PATH, PATH);
    let release: () => void = () => {};
    submitGate = new Promise<void>((resolve) => {
      release = resolve;
    });
    approveAction().click();
    flushSync();
    if (dockApp === null) throw new Error('the dock did not mount');
    await unmount(dockApp);
    dockApp = null;
    document.body.innerHTML = '';
    mountDock('h-remount', PATH);
    approveAction().click();
    flushSync();
    release();
    await vi.waitFor(() => {
      expect(variants()).toContain('answer_document_hand_off');
    });
    expect(variants().filter((name) => name === 'submit_review')).toHaveLength(1);
    expect(variants().filter((name) => name === 'prompt_under')).toHaveLength(1);
    const answers = commands().filter((command) => 'answer_document_hand_off' in command);
    expect(answers).toHaveLength(1);
    expect(answers[0]?.['answer_document_hand_off']).toEqual({
      key: SLOT,
      id: 'h-remount',
      answer: { approve: { review_id: 'r9', note: null } },
    });
    expect(commands().find((command) => 'submit_review' in command)?.['submit_review']).toEqual({
      project: SLOT.project,
      branch: `doc:${PATH}`,
      summary: null,
      thread_ids: [draftId],
      origin: SLOT,
    });
    expect(draftsFor(docScope(PATH))).toEqual([]);
  });

  it('resets the refused sentence and the filed review when a new document ask parks', async () => {
    submitReply = { reject: 'the store is not open' };
    await openAndDraft('h-r1', ROUTE_PATH, PATH);
    approveAction().click();
    await vi.waitFor(() => {
      expect(document.querySelector('.dock .refusal')?.textContent).toContain(
        'the store is not open',
      );
    });

    // Retry h-r1 successfully; its answer is refused so the card stays parked.
    submitReply = { body: { id: 'r9', number: 4 } };
    rejectAnswer = true;
    approveAction().click();
    await vi.waitFor(() => {
      expect(answerFailed).toHaveLength(1);
    });
    expect(draftsFor(docScope(PATH)), 'the filed drafts cleared').toEqual([]);
    expect(approveAction(), 'the card is live again').toBeDefined();

    // A fresh draft's filing fails, drawing a refusal over the filed review.
    addDraft(docScope(PATH), {
      id: 'late-draft',
      line: 2,
      text: 'a late note',
      context: ['line two'],
    });
    submitReply = { reject: 'the second filing failed' };
    approveAction().click();
    await vi.waitFor(() => {
      expect(document.querySelector('.dock .refusal')?.textContent).toContain(
        'the second filing failed',
      );
    });
    clearDrafts(docScope(PATH), ['late-draft']);

    ask = {
      kind: 'document_hand_off',
      request: {
        id: 'h-r2',
        path: PATH,
        reviewable: true,
        reason: 'Read the next document.',
      },
    };
    props.ask = ask;
    props.answered = false;
    flushSync();
    expect(
      document.querySelector('.dock .refusal'),
      'the refusal went with the old ask',
    ).toBeNull();

    approveAction().click();
    await vi.waitFor(() => {
      expect(variants(), 'the new ask answers').toContain('answer_document_hand_off');
    });
    expect(
      commands()
        .filter((command) => 'answer_document_hand_off' in command)
        .at(-1)?.['answer_document_hand_off'],
      "the new ask names no review: the old ask's filed review was reset",
    ).toEqual({
      key: SLOT,
      id: 'h-r2',
      answer: { approve: { review_id: null, note: null } },
    });
  });

  it('names the review a viewer filed after a refused answer when the dock approves with no drafts', async () => {
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    docApp = mount(Document, {
      target: document.body,
      props: {
        slot: SLOT,
        path: ROUTE_PATH,
        reviewable: true,
        handoff: 'h-viewer',
        connection: page.connection,
      },
    });
    flushSync();
    pushAsk('h-viewer', ROUTE_PATH);
    flushSync();

    const block = [...document.querySelectorAll<HTMLElement>('.doc-block')].find((candidate) =>
      (candidate.textContent ?? '').includes('line two'),
    );
    if (block === undefined) throw new Error('no comment target for line two');
    block.click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no comment composer');
    box.value = 'the draft I never sent';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();
    expect(draftsFor(docScope(ROUTE_PATH)), 'the draft is held').toHaveLength(1);

    page.submitAnswer = { body: { id: 'r9', number: 4 } };
    page.answerReject = 'the socket is not open';
    try {
      buttonByText('Approve').click();
      await vi.waitFor(() => {
        expect(
          filedReviewFor('h-viewer')?.reviewId,
          'the viewer recorded the review its filing landed',
        ).toBe('r9');
      });
      expect(draftsFor(docScope(ROUTE_PATH)), 'the filed drafts are cleared').toEqual([]);

      await unmount(docApp);
      docApp = null;
      document.body.innerHTML = '';
      mountDock('h-viewer', PATH);
      approveAction().click();
      await vi.waitFor(() => {
        expect(variants(), 'the dock answers').toContain('answer_document_hand_off');
      });
      expect(
        commands().find((command) => 'answer_document_hand_off' in command),
        'the dock names the review the viewer filed',
      ).toEqual({
        answer_document_hand_off: {
          key: SLOT,
          id: 'h-viewer',
          answer: { approve: { review_id: 'r9', note: null } },
        },
      });
    } finally {
      forgetFiledReview('h-viewer');
    }
  });

  /** **A known review stands when the scope's remaining draft is on the
   *  wire.** A dock Approve over a draft already held by an earlier ask's
   *  filing answers with the review the ask knows rather than joining the
   *  foreign round or submitting again. */
  it("keeps the known review on a dock retry while an earlier ask's filing is held", async () => {
    await openAndDraft('h-known', ROUTE_PATH, PATH);
    const scope = docScope(PATH);
    let release: () => void = () => {};
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    submitGate = gate;
    const held = fileDocumentDrafts(connection, SLOT, scope, draftsFor(scope), null);
    submitGate = null;
    noteFiledReview('h-known', { reviewId: 'r9', number: 4 });
    try {
      const before = variants().length;
      approveAction().click();
      await vi.waitFor(() => {
        expect(variants(), 'the dock answers').toContain('answer_document_hand_off');
      });
      expect(
        commands().slice(before),
        'the dock answers with the known review and files nothing',
      ).toEqual([
        {
          answer_document_hand_off: {
            key: SLOT,
            id: 'h-known',
            answer: { approve: { review_id: 'r9', note: null } },
          },
        },
      ]);
      expect(
        variants().filter((name) => name === 'submit_review'),
        'only the held filing went out',
      ).toHaveLength(1);
      expect(answered, 'the ask is marked answered').toEqual(['h-known']);
    } finally {
      forgetFiledReview('h-known');
      release();
      await held;
      resetFilings();
    }
  });
});

describe('the document filing path', () => {
  function draft(id: string): DocDraft {
    return { id, line: 1, text: 'a note', context: ['line one'] };
  }

  /** Seed one draft for a scope and run the shared filing path against a
   *  connection that records every command and answers with `reply`; the
   *  draft is cleared whichever way the filing went. `remaining` is what the
   *  filing left in the scope before that cleanup. */
  async function unitFiling(
    scope: string,
    reply: unknown,
    options: { nudgeThrows?: boolean } = {},
  ): Promise<{
    filed: DocumentFiling;
    sent: unknown[];
    drafts: DocDraft[];
    remaining: DocDraft[];
  }> {
    const one = draft('u1');
    const drafts = [one];
    addDraft(scope, one);
    const sent: unknown[] = [];
    const connection = {
      dispatch: (command: unknown): Promise<unknown> => {
        sent.push(command);
        if (
          options.nudgeThrows === true &&
          command !== null &&
          typeof command === 'object' &&
          'prompt_under' in command
        ) {
          throw new Error('the socket is not open');
        }
        return Promise.resolve(reply);
      },
    };
    try {
      const filed = await fileDocumentDrafts(connection, SLOT, scope, drafts, null);
      return { filed, sent, drafts, remaining: draftsFor(scope) };
    } finally {
      clearDrafts(scope, [one.id]);
    }
  }

  it('files nothing for an empty draft list', async () => {
    const scope = docScope('/unit/empty.md');
    const sent: unknown[] = [];
    const connection = {
      dispatch: (command: unknown): Promise<unknown> => {
        sent.push(command);
        return Promise.resolve({ id: 'r9', number: 4 });
      },
    };
    try {
      expect(await fileDocumentDrafts(connection, SLOT, scope, [], null)).toEqual({
        ok: true,
        review: { reviewId: null, number: null },
      });
      expect(sent, 'no command was dispatched').toEqual([]);
    } finally {
      resetFilings();
    }
  });

  it.each([null, undefined])('answers a nullish filing reply as refused (%s)', async (reply) => {
    const scope = docScope('/unit/nullish.md');
    const { filed, sent, drafts, remaining } = await unitFiling(scope, reply);

    expect(filed).toEqual({ ok: false, why: 'the review could not be filed' });
    expect(remaining, 'the drafts are not cleared').toEqual(drafts);
    expect(JSON.stringify(sent), 'no nudge was sent').not.toContain('prompt_under');
    expect(sent, 'only the submit was sent').toHaveLength(1);
  });

  it('answers a filing reply with no readable review id as filed without a nudge', async () => {
    const scope = docScope('/unit/bad-shape.md');
    const { filed, sent, remaining } = await unitFiling(scope, { id: 7, number: 'x' });

    expect(filed).toEqual({ ok: true, review: { reviewId: null, number: null } });
    expect(remaining, 'the drafts cleared').toEqual([]);
    expect(sent, 'the nudge was not sent').toHaveLength(1);
    expect(JSON.stringify(sent), 'no prompt_under was dispatched').not.toContain('prompt_under');
  });

  it('resolves no scope when two document scopes share the suffix', () => {
    const first = docScope('/unit-a/docs/unique-plan.md');
    const second = docScope('/unit-b/docs/unique-plan.md');
    addDraft(first, draft('u-a1'));
    addDraft(second, draft('u-b1'));
    try {
      expect(draftScopeFor('docs/unique-plan.md')).toBeNull();
    } finally {
      clearDrafts(first, ['u-a1']);
      clearDrafts(second, ['u-b1']);
    }
  });

  it('resolves a private scope for the path without its prefix', () => {
    const scope = docScope('/private/unit/proj/docs/unique-priv.md');
    addDraft(scope, draft('u-p1'));
    try {
      expect(draftScopeFor('/unit/proj/docs/unique-priv.md')).toBe(scope);
    } finally {
      clearDrafts(scope, ['u-p1']);
    }
  });

  it('still reports a filed review when the nudge throws', async () => {
    const scope = docScope('/unit/nudge.md');
    const { filed, sent, remaining } = await unitFiling(
      scope,
      { id: 'r7', number: 3 },
      { nudgeThrows: true },
    );

    expect(filed).toEqual({ ok: true, review: { reviewId: 'r7', number: 3 } });
    expect(remaining, 'the drafts cleared').toEqual([]);
    expect(JSON.stringify(sent), 'the nudge was attempted').toContain('prompt_under');
  });

  /** **Two concurrent filings of the same drafts share one submit.** The
   *  second caller joins the promise already on the wire and receives the
   *  same review, with one nudge between them. */
  it('shares one submit between two concurrent filings of the same drafts', async () => {
    const scope = docScope('/unit/share.md');
    const one = { id: 's1', line: 1, text: 'a note', context: ['line one'] };
    addDraft(scope, one);
    const sent: unknown[] = [];
    let release: () => void = () => {};
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    const connection = {
      dispatch: (command: unknown): Promise<unknown> => {
        sent.push(command);
        return gate.then(() => Promise.resolve({ id: 'r9', number: 4 }));
      },
    };
    try {
      const first = fileDocumentDrafts(connection, SLOT, scope, [one], 'first note');
      const second = fileDocumentDrafts(connection, SLOT, scope, [one], 'second note');
      release();
      expect(await first).toEqual({ ok: true, review: { reviewId: 'r9', number: 4 } });
      expect(await second).toEqual({ ok: true, review: { reviewId: 'r9', number: 4 } });
      const submits = sent.filter(
        (c): c is { submit_review: { summary: string | null } } =>
          typeof c === 'object' && c !== null && 'submit_review' in c,
      );
      expect(submits, 'one submit').toHaveLength(1);
      expect(
        submits[0]?.submit_review.summary,
        'the joining press inherits the in-flight submission summary',
      ).toBe('first note');
      expect(
        sent.filter((c) => typeof c === 'object' && c !== null && 'prompt_under' in c),
        'one nudge',
      ).toHaveLength(1);
    } finally {
      clearDrafts(scope, ['s1']);
      resetFilings();
    }
  });

  /** **The in-flight entry clears when its filing settles.** A later press
   *  naming the same draft dispatches its own round instead of joining the
   *  settled entry and answering its old review. */
  it('removes the in-flight entry when a filing settles', async () => {
    const scope = docScope('/unit/settle.md');
    const one = { id: 'e1', line: 1, text: 'one', context: ['line one'] };
    addDraft(scope, one);
    const sent: unknown[] = [];
    let submits = 0;
    const connection = {
      dispatch: (command: unknown): Promise<unknown> => {
        sent.push(command);
        if (typeof command === 'object' && command !== null && 'submit_review' in command) {
          submits += 1;
          return Promise.resolve(submits === 1 ? { id: 'r9', number: 4 } : { id: 'r2', number: 2 });
        }
        return Promise.resolve(null);
      },
    };
    try {
      expect(await fileDocumentDrafts(connection, SLOT, scope, [one], null)).toEqual({
        ok: true,
        review: { reviewId: 'r9', number: 4 },
      });
      addDraft(scope, one);
      expect(
        await fileDocumentDrafts(connection, SLOT, scope, [one], null),
        'the settled entry is not joined',
      ).toEqual({ ok: true, review: { reviewId: 'r2', number: 2 } });
      const submitsOf = sent
        .filter(
          (c): c is { submit_review: { thread_ids: string[] } } =>
            typeof c === 'object' && c !== null && 'submit_review' in c,
        )
        .map((c) => c.submit_review.thread_ids);
      expect(submitsOf, 'the second press dispatched fresh').toEqual([['e1'], ['e1']]);
    } finally {
      clearDrafts(scope, ['e1']);
      resetFilings();
    }
  });

  /** **A press carrying a fresh draft files only that draft.** The ids
   *  already on the wire stay with their filing, and the held draft is not
   *  cleared until its own filing resolves. */
  it('dispatches only the ids a held filing does not cover', async () => {
    const scope = docScope('/unit/uncovered.md');
    const first = { id: 'u1', line: 1, text: 'one', context: ['line one'] };
    const second = { id: 'u2', line: 2, text: 'two', context: ['line two'] };
    addDraft(scope, first);
    addDraft(scope, second);
    const sent: unknown[] = [];
    let release: () => void = () => {};
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    let hold = true;
    const connection = {
      dispatch: (command: unknown): Promise<unknown> => {
        sent.push(command);
        if (hold) {
          hold = false;
          return gate.then(() => Promise.resolve({ id: 'r1', number: 1 }));
        }
        return Promise.resolve({ id: 'r2', number: 2 });
      },
    };
    try {
      const one = fileDocumentDrafts(connection, SLOT, scope, [first], null);
      const two = fileDocumentDrafts(connection, SLOT, scope, [first, second], null);
      expect(await two).toEqual({ ok: true, review: { reviewId: 'r2', number: 2 } });
      const submits = sent
        .filter(
          (c): c is { submit_review: { thread_ids: string[] } } =>
            typeof c === 'object' && c !== null && 'submit_review' in c,
        )
        .map((c) => c.submit_review.thread_ids);
      expect(submits, 'the second dispatch carries only the uncovered id').toEqual([
        ['u1'],
        ['u2'],
      ]);
      expect(
        draftsFor(scope).map((d) => d.id),
        'the held draft stays until its filing settles',
      ).toEqual(['u1']);
      release();
      expect(await one).toEqual({ ok: true, review: { reviewId: 'r1', number: 1 } });
      expect(draftsFor(scope)).toEqual([]);
    } finally {
      clearDrafts(scope, ['u1', 'u2']);
      resetFilings();
    }
  });

  /** **A filed round clears only the ids it dispatched.** The fresh round's
   *  success clears its own draft while the held filing's later rejection
   *  keeps the draft it carried. */
  it('clears only the ids its own dispatch filed', async () => {
    const scope = docScope('/unit/clear-own.md');
    const first = { id: 'c1', line: 1, text: 'one', context: ['line one'] };
    const second = { id: 'c2', line: 2, text: 'two', context: ['line two'] };
    addDraft(scope, first);
    addDraft(scope, second);
    let release: () => void = () => {};
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    let hold = true;
    const connection = {
      dispatch: (command: unknown): Promise<unknown> => {
        if (typeof command === 'object' && command !== null && 'submit_review' in command && hold) {
          hold = false;
          return gate.then(() => Promise.reject(new Error('the store is not open')));
        }
        return Promise.resolve({ id: 'r2', number: 2 });
      },
    };
    try {
      const one = fileDocumentDrafts(connection, SLOT, scope, [first], null);
      const two = fileDocumentDrafts(connection, SLOT, scope, [first, second], null);
      expect(await two).toEqual({ ok: true, review: { reviewId: 'r2', number: 2 } });
      expect(
        draftsFor(scope).map((d) => d.id),
        'only c2 cleared',
      ).toEqual(['c1']);
      release();
      expect(await one).toEqual({ ok: false, why: 'the store is not open' });
      expect(
        draftsFor(scope).map((d) => d.id),
        'the refused filing keeps c1',
      ).toEqual(['c1']);
    } finally {
      clearDrafts(scope, ['c1', 'c2']);
      resetFilings();
    }
  });

  /** **A press naming ids across two held rounds waits for both and answers
   *  with the last covering round.** Joining only the first entry would
   *  answer with a review naming one draft while the other round is still on
   *  the wire. */
  it('joins every held filing a press names and answers with the last covering round', async () => {
    const scope = docScope('/unit/join-multi.md');
    const m1 = { id: 'm1', line: 1, text: 'one', context: ['line one'] };
    const m2 = { id: 'm2', line: 2, text: 'two', context: ['line two'] };
    addDraft(scope, m1);
    addDraft(scope, m2);
    const sent: unknown[] = [];
    const releases: (() => void)[] = [];
    const gates = [0, 1].map(
      () =>
        new Promise<void>((resolve) => {
          releases.push(resolve);
        }),
    );
    let submits = 0;
    const connection = {
      dispatch: (command: unknown): Promise<unknown> => {
        sent.push(command);
        if (typeof command === 'object' && command !== null && 'submit_review' in command) {
          const at = submits;
          submits += 1;
          const gate = gates[at];
          const body = at === 0 ? { id: 'r1', number: 1 } : { id: 'r2', number: 2 };
          return gate === undefined ? Promise.resolve(body) : gate.then(() => body);
        }
        return Promise.resolve(null);
      },
    };
    const submitsOf = (): string[][] =>
      sent
        .filter(
          (c): c is { submit_review: { thread_ids: string[] } } =>
            typeof c === 'object' && c !== null && 'submit_review' in c,
        )
        .map((c) => c.submit_review.thread_ids);
    try {
      const one = fileDocumentDrafts(connection, SLOT, scope, [m1], null);
      const two = fileDocumentDrafts(connection, SLOT, scope, [m1, m2], null);
      const third = fileDocumentDrafts(connection, SLOT, scope, [m1, m2], null);
      let thirdSettled = false;
      void third.then(() => {
        thirdSettled = true;
      });
      expect(submitsOf(), 'the second round files only the uncovered draft').toEqual([
        ['m1'],
        ['m2'],
      ]);
      // Release the later round first: the joined press still waits on the
      // earlier one.
      releases[1]?.();
      expect(await two, 'the fresh round answers its own review').toEqual({
        ok: true,
        review: { reviewId: 'r2', number: 2 },
      });
      expect(thirdSettled, 'the joined press waits for every covering round').toBe(false);
      releases[0]?.();
      expect(await third, 'the joined press names the last covering round').toEqual({
        ok: true,
        review: { reviewId: 'r2', number: 2 },
      });
      expect(await one).toEqual({ ok: true, review: { reviewId: 'r1', number: 1 } });
      expect(submitsOf(), 'two submits, no duplicate').toEqual([['m1'], ['m2']]);
      expect(draftsFor(scope)).toEqual([]);
    } finally {
      clearDrafts(scope, ['m1', 'm2']);
      resetFilings();
    }
  });

  /** **A covering failure fails the joined press.** A press naming ids on
   *  the wire answers with the failure it met rather than another round's
   *  success. */
  it('returns a covering failure from a joined press', async () => {
    const scope = docScope('/unit/join-fail.md');
    const m1 = { id: 'f1', line: 1, text: 'one', context: ['line one'] };
    const m2 = { id: 'f2', line: 2, text: 'two', context: ['line two'] };
    addDraft(scope, m1);
    addDraft(scope, m2);
    const releases: (() => void)[] = [];
    const gates = [0, 1].map(
      () =>
        new Promise<void>((resolve) => {
          releases.push(resolve);
        }),
    );
    let submits = 0;
    const connection = {
      dispatch: (command: unknown): Promise<unknown> => {
        if (typeof command === 'object' && command !== null && 'submit_review' in command) {
          const at = submits;
          submits += 1;
          const gate = gates[at] ?? Promise.resolve();
          if (at === 0) return gate.then(() => ({ id: 'r1', number: 1 }));
          return gate.then(() => {
            throw new Error('the store is not open');
          });
        }
        return Promise.resolve(null);
      },
    };
    try {
      const one = fileDocumentDrafts(connection, SLOT, scope, [m1], null);
      const two = fileDocumentDrafts(connection, SLOT, scope, [m1, m2], null);
      const third = fileDocumentDrafts(connection, SLOT, scope, [m1, m2], null);
      releases[0]?.();
      releases[1]?.();
      expect(await third, 'the failure from a covering round is returned').toEqual({
        ok: false,
        why: 'the store is not open',
      });
      expect(await one).toEqual({ ok: true, review: { reviewId: 'r1', number: 1 } });
      expect(await two).toEqual({ ok: false, why: 'the store is not open' });
    } finally {
      clearDrafts(scope, ['f1', 'f2']);
      resetFilings();
    }
  });
});
