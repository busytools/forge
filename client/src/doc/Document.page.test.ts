// @vitest-environment jsdom
import { readFileSync } from 'node:fs';

import { flushSync, mount, unmount } from 'svelte';
import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

/** The seat's read, as the page subscribes it for the take's own words: real
 *  enough to carry a record in, which is all this page takes one for. */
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

/** The dictation settings panel reads the models on mount; a page test's
 *  fake socket has no models subscription, so the read stands as empty. */
vi.mock('../models/live', () => ({
  watchModels: () => ({
    subscribe: (fn: (read: { wire: null; refused: null }) => void) => {
      fn({ wire: null, refused: null });
      return () => {};
    },
  }),
}));

/** Hand the page the record it would have folded out of a frame. */
function push(read: unknown): void {
  for (const fn of [...seat.listeners]) fn(read);
}

/** The pending document ask the route's id matches, as the record carries it. */
let pendingAsks: unknown[] = [];

function documentAsk(
  id = 'h-1',
  reason = 'Read the plan and approve it or send it back with what is off.',
  path = PATH,
): unknown {
  return {
    kind: 'document_hand_off',
    request: { id, path, reviewable: true, reason },
  };
}

/** Push a seat read carrying the parked document ask. */
function pushAsk(id = 'h-1', reason?: string, path = PATH): void {
  pendingAsks = [documentAsk(id, reason, path)];
  push({
    wire: { composer: DICTATE_IDLE, pending_asks: pendingAsks },
    refused: null,
  });
  flushSync();
}

/** The seat's record for the page's take: idle, a take running, or its words. */
function dictateSeat(composer: unknown): unknown {
  return { wire: { composer, pending_asks: pendingAsks }, refused: null };
}
const DICTATE_IDLE = {
  take: null,
  notice: null,
  machine: null,
  signIn: null,
  bind: 'right_cmd',
  mode: 'auto',
};
const DICTATE_TAKE = {
  ...DICTATE_IDLE,
  take: {
    phase: 'recording',
    levels: [],
    peakDb: -50,
    progress: { done: 0, total: null },
    elapsedMs: 900,
    floorDb: -50,
  },
};
const DICTATE_LANDED = {
  ...DICTATE_IDLE,
  notice: { kind: 'landed', text: 'the second line reads well', truncated: false, generation: 1 },
};
/** The record while the server transcribes a take the page let go. */
const DICTATE_TRANSCRIBING = {
  ...DICTATE_TAKE,
  take: { ...DICTATE_TAKE.take, phase: 'transcribing' },
};

const mic = vi.hoisted(() => ({
  open: (): Promise<unknown> =>
    Promise.resolve({
      onFrame: null as ((bytes: Uint8Array) => void) | null,
      resolved: undefined,
      flush: () => null,
      flushWorklet: () => undefined,
      stop: () => undefined,
    }),
}));

vi.mock('../composer/mic', () => ({
  Microphone: { open: mic.open },
  inputs: vi.fn((): Promise<unknown[]> => Promise.resolve([])),
  inputLine: (): string => 'the inputs could not be listed \u{b7} try again',
  micSilence: (): Promise<null> => Promise.resolve(null),
  silenceCause: (): null => null,
}));

import { currentRoute } from '../routes';
import { Microphone } from '../composer/mic';
import { anchorHash } from '../review/write';
import { boxed } from '../session/testing/props.svelte';
import {
  addDraft,
  clearDrafts,
  docScope,
  draftsFor,
  filedReviewFor,
  forgetFiledReview,
  noteFiledReview,
} from './comments';
import { resetFiledReviews } from './filed-reviews';
import { resetFilings } from './filing';
import { TRUNCATED } from '../composer/view';
import { fakeDoc, SLOT, type DocAnswer } from './testing';
import Document from './Document.svelte';
import { shadowAwareHtml, violationsOf } from '../testing/axe';

/** What the mocked `Microphone.open` resolves to. */
type OpenedMic = Awaited<ReturnType<typeof Microphone.open>>;

/**
 * The viewer's states, every one drawn: the read pending, the server's
 * refusal as its own line, each kind rendered as itself, an empty document,
 * and a PDF in the surface's own viewer.
 *
 * **The missing-document case is the one a stable address meets**: a thread
 * deep-links back to a document that moved, and the page draws the refusal
 * rather than a blank.
 */
let app: Record<string, unknown> | null = null;

const PATH = '/proj/docs/plan.md';
const HTML_PATH = '/proj/docs/spec.html';
const SVG_PATH = '/proj/docs/diagram.svg';

beforeEach(() => {
  // jsdom has no blob URLs; the page makes one for a PDF's embed.
  URL.createObjectURL = vi.fn(() => 'blob:doc');
  URL.revokeObjectURL = vi.fn();
});

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
  pendingAsks = [];
  vi.restoreAllMocks();
  // The filed-review map and its tombstones are page-wide by design and ask
  // ids are unique in production; tests reuse these ids, so each case starts
  // from none.
  resetFiledReviews();
  // The in-flight filing map is module-wide too; a held dispatch must not
  // answer the next case.
  resetFilings();
  // The draft map is module-wide by design (drafts outlive the viewer);
  // each test starts from an empty scope.
  for (const scopePath of [PATH, HTML_PATH, SVG_PATH]) {
    const scope = docScope(scopePath);
    clearDrafts(
      scope,
      draftsFor(scope).map((draft) => draft.id),
    );
  }
});

function draw(answer: DocAnswer, reviewable = false): void {
  const fake = fakeDoc(answer);
  app = mount(Document, {
    target: document.body,
    props: { slot: SLOT, path: PATH, reviewable, connection: fake.connection },
  });
  flushSync();
}

const text = (): string => document.body.textContent ?? '';

describe('the document viewer', () => {
  it('draws the pending line while the read is out', () => {
    draw({ kind: 'silent' });

    expect(text()).toContain(PATH);
    // The sheet's shared pending line, which every page's own states draw.
    expect(document.querySelector('.pending')).not.toBeNull();
  });

  it("draws the server's refusal as its own line", () => {
    draw({ kind: 'refused', why: 'no document at /proj/docs/plan.md' });

    const said = document.querySelector('.doc-said');
    expect(said?.textContent).toContain('no document at /proj/docs/plan.md');
  });

  /**
   * **A text kind that is not UTF-8 is refused at the read, and the page
   * draws that refusal - never half of the file**: decoding the bytes here
   * would draw replacement characters as if they were the document.
   */
  it('draws a non-UTF-8 refusal without half-drawing anything', () => {
    draw({ kind: 'refused', why: 'the document is not UTF-8 text: /proj/docs/bad.md' });

    expect(document.querySelector('.doc-said')?.textContent).toContain('not UTF-8');
    expect(document.querySelector('.prose')).toBeNull();
    expect(document.querySelector('.doc-block'), 'and no body either').toBeNull();
  });

  it('renders markdown as the chat renders prose, never as its own marks', () => {
    draw({ kind: 'landed', document_kind: 'markdown', bytes: enc('# hi\n\ntext') });

    const heading = document.querySelector('.doc-body h1');
    expect(heading?.textContent, 'the heading is an element').toBe('hi');
    expect(document.querySelector('.doc-body')?.textContent).toContain('text');
    expect(text(), 'no raw mark reaches the page').not.toContain('# hi');
  });

  it('renders plain text as text, not as markup', () => {
    draw({ kind: 'landed', document_kind: 'text', bytes: enc('<b>not bold</b>\nline') });

    const rows = [...document.querySelectorAll('.doc-body .doc-raw')].map((row) => row.textContent);
    expect(rows).toEqual(['<b>not bold</b>', 'line']);
    expect(document.querySelector('b'), 'no markup was parsed out of it').toBeNull();
  });

  it('draws an empty document as its own state', () => {
    draw({ kind: 'landed', document_kind: 'markdown', bytes: new Uint8Array() });

    expect(document.querySelector('.doc-empty')).not.toBeNull();
    expect(document.querySelector('.prose'), 'nothing half-drawn').toBeNull();
  });

  /**
   * A PDF rides the surface's own viewer: an embed over a blob of the
   * bytes, which is what WKWebView and every browser render natively.
   * (The Android WebView has no PDF viewer and takes the pdf.js branch,
   * pinned in `pdf.test.ts`.)
   */
  it('embeds a PDF for the platform viewer', () => {
    draw({ kind: 'landed', document_kind: 'pdf', bytes: enc('%PDF-1.4 fake') });

    const embed = document.querySelector('embed');
    expect(embed?.getAttribute('type')).toBe('application/pdf');
    expect(embed?.getAttribute('src')).toBe('blob:doc');
  });

  it("asks for the document with the route's own seat, path and flag", () => {
    const fake = fakeDoc({ kind: 'silent' });
    app = mount(Document, {
      target: document.body,
      props: { slot: SLOT, path: PATH, reviewable: true, connection: fake.connection },
    });
    flushSync();

    expect(fake.reads).toEqual([{ slot: SLOT, path: PATH, reviewable: true }]);
  });
});

/**
 * **The door belongs to the document, not to how the page was reached.** A
 * reader the app opens cold on its last address, keeps a link to, or
 * reloads asks for the document with no hand-off behind it, and the read
 * answers what the DOCUMENT is: a readable markdown or text document is
 * reviewable, so the page draws its blocks and the comments it already
 * carries exactly as a hand-off's Open does. The parked call is the only
 * thing a hand-off adds, and it is the answer row - approve or send feedback
 * - that releases it; a cold open keeps the one done.
 */
describe('the cold open', () => {
  /** A comment the document already carries, and where the read put it. */
  const held = {
    id: 'd-1',
    anchor: {
      path: PATH,
      side: 'New',
      line: 2,
      content_hash: '42',
      context: ['line two'],
      base_ref: `doc:${PATH}`,
    },
    comments: [{ author: 'User', text: 'from an earlier read', at: 'x', review_id: null }],
    status: 'Open',
    created_at: 'x',
    updated_at: 'x',
    commit: null,
    resolution: { state: 'placed', line: 2, moved_from: null },
  };

  it("draws the door and the document's own comments with no hand-off behind it", () => {
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      content_hash: '42',
      threads: [held],
    });
    app = mount(Document, {
      target: document.body,
      props: { slot: SLOT, path: PATH, reviewable: false, connection: page.connection },
    });
    flushSync();

    expect(page.reads, 'the cold open asks with the route it was handed').toEqual([
      { slot: SLOT, path: PATH, reviewable: false },
    ]);
    expect(blockTarget('line two'), 'the comment target is here with no hand-off').toBeDefined();
    expect(
      document.querySelector('.doc-note')?.textContent,
      'and the comment the document already carries is drawn',
    ).toContain('from an earlier read');
    expect(buttonByText('done'), 'with the one door every state carries').toBeDefined();
  });

  it('answers the parked call on the same door when a hand-off did raise it', async () => {
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      content_hash: '42',
      threads: [held],
    });
    app = mount(Document, {
      target: document.body,
      props: {
        slot: SLOT,
        path: PATH,
        reviewable: true,
        handoff: 'h-1',
        connection: page.connection,
      },
    });
    flushSync();
    pushAsk('h-1');

    expect(blockTarget('line two'), 'the same door a cold open draws').toBeDefined();
    buttonByText('Approve').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.doc-left')).not.toBeNull();
    });
    const answered = (page.sent as Record<string, Record<string, unknown>>[]).find(
      (command) => 'answer_document_hand_off' in command,
    )?.['answer_document_hand_off'] as { id?: unknown; answer?: unknown } | undefined;
    expect(answered?.id, 'and the parked call the hand-off added is answered').toBe('h-1');
    expect(answered?.answer, 'with the explicit approval, not a bare done').toEqual({
      approve: { review_id: null, note: null },
    });
  });
});

/**
 * The comment affordance: a readable document draws as its own lines,
 * each one a target; a comment anchors to the raw file's numbering and is
 * upserted the moment it is written; the finish files the drafts as one
 * review, through the same commands a code review rides.
 */
let fake: ReturnType<typeof fakeDoc> | null = null;

function drawReviewable(
  answer: Parameters<typeof fakeDoc>[0] = {
    kind: 'landed',
    document_kind: 'markdown',
    bytes: enc('# hi\nline two\nline three'),
    reviewable: true,
    content_hash: '42',
  },
  handoff: string | null = 'h-1',
): ReturnType<typeof fakeDoc> {
  fake = fakeDoc(answer);
  app = mount(Document, {
    target: document.body,
    props: {
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff,
      connection: fake.connection,
    },
  });
  flushSync();
  if (handoff !== null) pushAsk(handoff);
  return fake;
}

/** The comment target whose rendered text contains `text`. */
function blockTarget(text: string): HTMLElement {
  const found = [...document.querySelectorAll('.doc-block')].find((block) =>
    block.textContent?.includes(text),
  );
  if (!(found instanceof HTMLElement)) throw new Error(`no block reads "${text}"`);
  return found;
}

function buttonByText(text: string): HTMLButtonElement {
  const found = [...document.querySelectorAll('button')].find(
    (button) => button.textContent?.trim() === text,
  );
  if (!(found instanceof HTMLButtonElement)) throw new Error(`no button reads "${text}"`);
  return found;
}

/** The bar's comments control: its count names the comments on the page. */
function commentsControl(): HTMLButtonElement | null {
  return document.querySelector<HTMLButtonElement>('.hf-bar .hf-btn.sm');
}

describe('the reviewable document', () => {
  it('renders the document as its blocks, each one a comment target', () => {
    drawReviewable();

    const blocks = document.querySelectorAll('.doc-block');
    expect(blocks.length, 'a heading, a paragraph - one row each').toBeGreaterThanOrEqual(2);
    expect(blocks[0]?.querySelector('h1'), 'the markdown rendered, not raw').not.toBeNull();
    expect(
      blocks[0]?.getAttribute('aria-label'),
      'the row itself is the target, named for what it does',
    ).toBe('comment on this part of the document');
    expect(
      [...blocks].every((block) => block.classList.contains('prose')),
      'each block carries the chat prose rules, so its marks draw as the chat draws them',
    ).toBe(true);
    // The hover target: one `+` per block, aligned with the block's own
    // source line and named for it.
    const adds = [...document.querySelectorAll<HTMLButtonElement>('button.doc-add')];
    expect(adds.map((add) => add.getAttribute('aria-label'))).toEqual([
      'comment on line 1',
      'comment on line 2',
    ]);
    // The always-visible source-line numbers are gone.
    expect(document.querySelectorAll('button.doc-lnum')).toHaveLength(0);
    expect(document.querySelectorAll('.doc-lines')).toHaveLength(0);
  });

  /**
   * **A list is one target per item.** A markdown chunk that draws ten
   * bullets is ten things a reader may comment on, so each item renders on
   * its own line and anchors at its own source line.
   */
  it('draws one target per list item, each anchored at its own line', () => {
    const page = drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\n\n- one\n- two\n- three\n'),
      reviewable: true,
      content_hash: '42',
    });

    const items = [...document.querySelectorAll<HTMLElement>('.doc-block')].filter(
      (block) => block.querySelector('.doc-block-body > ul') !== null,
    );
    expect(
      items.map((item) => item.querySelector('.doc-block-body')?.textContent?.trim()),
      'one row per bullet',
    ).toEqual(['one', 'two', 'three']);
    expect(
      items.map((item) => item.querySelector('.doc-add')?.getAttribute('aria-label')),
      'each item carries its own line target',
    ).toEqual(['comment on line 3', 'comment on line 4', 'comment on line 5']);

    items[1]?.click();
    flushSync();
    const composer = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    if (composer === null) throw new Error('no composer');
    composer.value = 'on the second bullet';
    composer.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    const sent = (page.sent as Record<string, Record<string, Record<string, unknown>>>[])[0];
    const anchor = sent?.['upsert_review_thread']?.['thread'] as
      { anchor?: { line?: number } } | undefined;
    expect(anchor?.anchor?.line, 'the second bullet anchors at line 4').toBe(4);
  });

  /** **A quote's paragraphs are targets too**, not one target for the whole
   *  quote. */
  it('splits a quote into one target per paragraph', () => {
    drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('> one\n>\n> two\n'),
      reviewable: true,
      content_hash: '42',
    });

    const quotes = [...document.querySelectorAll('.doc-block')].filter(
      (block) => block.querySelector('.doc-block-body > blockquote') !== null,
    );
    expect(
      quotes.map((quote) => quote.querySelector('.doc-block-body')?.textContent?.trim()),
    ).toEqual(['one', 'two']);
    expect(
      quotes.map((quote) => quote.querySelector('.doc-add')?.getAttribute('aria-label')),
    ).toEqual(['comment on line 1', 'comment on line 3']);
  });

  /** **A leaf inside a quote is a target of its own.** A fence opens
   *  nothing, so it must not be run through the closer search - a quote
   *  ending in a fence would drop it and draw the raw markers. */
  it('draws a fenced code block at the end of a quote', () => {
    drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('> intro\n>\n> ```\n> const x = 1;\n> ```\n'),
      reviewable: true,
      content_hash: '42',
    });

    const quotes = [...document.querySelectorAll('.doc-block')].filter(
      (block) => block.querySelector('.doc-block-body > blockquote') !== null,
    );
    expect(quotes).toHaveLength(2);
    const code = quotes[1]?.querySelector('.doc-block-body .code pre');
    expect(code?.textContent, 'the fence is rendered as code').toContain('const x = 1;');
    expect(
      document.querySelector('.doc-body')?.textContent,
      'no raw markdown markers reach the page',
    ).not.toContain('```');
    expect(
      quotes[1]?.querySelector('.doc-add')?.getAttribute('aria-label'),
      'and the fence keeps its own line',
    ).toBe('comment on line 3');
  });

  /** **A quote's fence does not swallow the paragraph after it.** The leaf
   *  is one target and the paragraph another, each anchored at its own line. */
  it('keeps a quoted fence and its following paragraph as separate targets', () => {
    drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('> ```\n> const x = 1;\n> ```\n>\n> after the code\n'),
      reviewable: true,
      content_hash: '42',
    });

    const quotes = [...document.querySelectorAll('.doc-block')].filter(
      (block) => block.querySelector('.doc-block-body > blockquote') !== null,
    );
    expect(quotes).toHaveLength(2);
    const code = quotes[0]?.querySelector('.doc-block-body .code pre');
    expect(code?.textContent, 'the fence renders first').toContain('const x = 1;');
    const after = quotes[1]?.querySelector('.doc-block-body');
    expect(after?.textContent?.trim(), 'the paragraph is its own target').toBe('after the code');
    expect(
      quotes[1]?.querySelector('.doc-add')?.getAttribute('aria-label'),
      'and anchors at its own line',
    ).toBe('comment on line 5');
  });

  /**
   * **The hover target and the block are two anchors.** A press on the
   * rendered block is a comment on the section; a press on its `+` is a
   * comment on the block's own source line, the line first in its captured
   * context.
   */
  it('opens the composer at a block and at its line', () => {
    drawReviewable();

    blockTarget('line two').click();
    flushSync();
    expect(
      document.querySelector('.doc-compose textarea')?.getAttribute('aria-label'),
      'the block press anchors at the section',
    ).toBe('comment on this part of the document');
    buttonByText('cancel').click();
    flushSync();

    const line = blockTarget('line two').querySelector<HTMLButtonElement>('button.doc-add');
    expect(line, "the block's own line carries the `+`").not.toBeNull();
    line?.click();
    flushSync();
    expect(
      document.querySelector('.doc-compose textarea')?.getAttribute('aria-label'),
      "the `+` anchors at the block's line",
    ).toBe('comment on line 2');
  });

  /**
   * **One feedback box.** The answer's note and the round's description are
   * the same words in the same box - no separate summary field beside it -
   * and both the submit and the answer carry them.
   */
  it('draws one feedback box for the note and the round description', async () => {
    const page = drawReviewable();

    blockTarget('line two').click();
    flushSync();
    const composer = document.querySelector('textarea');
    if (!(composer instanceof HTMLTextAreaElement)) throw new Error('no composer');
    composer.value = 'hello';
    composer.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    expect(
      document.querySelectorAll('textarea[placeholder^="feedback on the document"]').length,
      'exactly one feedback box',
    ).toBe(1);
    expect(
      document.querySelector('textarea[placeholder="summary (optional)"]'),
      'no separate summary box',
    ).toBeNull();
    expect(
      document.querySelector('textarea[placeholder="note (optional)"]'),
      'no separate note box',
    ).toBeNull();
    const box = document.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder="feedback on the document..."]',
    );
    expect(box, 'the one box is the feedback box').not.toBeNull();
    if (box === null) return;
    box.value = 'the one: the second paragraph';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    page.submitAnswer = { body: { id: 'r9', number: 4, summary: null, created_at: 'x' } };
    buttonByText('Approve').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.doc-left')?.textContent).toContain('approved');
    });

    const submit = (page.sent as Record<string, unknown>[]).find(
      (command) => 'submit_review' in command,
    ) as { submit_review: { summary: string | null } } | undefined;
    expect(submit?.submit_review.summary, 'the box describes the round').toBe(
      'the one: the second paragraph',
    );
    const answered = (page.sent as Record<string, unknown>[]).find(
      (command) => 'answer_document_hand_off' in command,
    )?.['answer_document_hand_off'] as
      { answer?: { approve?: { note: string | null } } } | undefined;
    expect(answered?.answer?.approve?.note, 'and the note rides the answer').toBe(
      'the one: the second paragraph',
    );
  });

  /**
   * **The second answer is "send feedback", and it needs words.** The
   * requirement is said in the row rather than by disabling the button: a
   * disabled control leaves the tab order and explains nothing, so an empty
   * press draws the requirement and sends nothing.
   */
  it('names the second answer send feedback and says what it needs', () => {
    const page = drawReviewable();

    expect(
      [...document.querySelectorAll('button')].some(
        (button) => button.textContent?.trim() === 'something is off',
      ),
      'the old wording is gone',
    ).toBe(false);
    const send = buttonByText('send feedback');
    expect(send.disabled, 'the button stays in the tab order').toBe(false);
    expect(
      document.querySelector('.hf-ask .hf-hint')?.textContent,
      'the requirement is visible before the press',
    ).toContain('send feedback needs words');

    send.click();
    flushSync();
    expect(
      document.querySelector('.hf-hint.warn')?.textContent,
      'an empty press draws the requirement',
    ).toContain('write what is off');
    expect(
      (page.sent as Record<string, unknown>[]).some(
        (command) => 'answer_document_hand_off' in command,
      ),
      'and answers nothing',
    ).toBe(false);

    const box = document.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder="feedback on the document..."]',
    );
    if (box === null) throw new Error('no feedback box');
    box.value = 'the second paragraph is stale';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    expect(document.querySelector('.hf-hint.warn'), 'words clear the warning').toBeNull();
    expect(buttonByText('Approve').disabled, 'approve never needed them').toBe(false);
  });

  /**
   * **The reader resolves a thread; the agent never does.** Every open
   * thread carries a resolve control beside its delete, and the write is the
   * same status command every surface's resolve rides.
   */
  it('resolves an open thread, writing Resolved', () => {
    const page = drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [
        {
          ...placedThread('d9', 2, { state: 'placed', line: 2, moved_from: null }, ['line two']),
          comments: [
            { author: 'User', text: 'from before', at: 'x', review_id: null },
            {
              author: { Agent: { label: 'implementer' } },
              text: 'addressed it',
              at: 'x',
              review_id: null,
            },
          ],
        },
      ],
    });

    const resolve = [...document.querySelectorAll<HTMLButtonElement>('.doc-note .rv-a')].find(
      (button) => button.textContent?.trim() === 'resolve',
    );
    expect(resolve, 'an open thread draws the resolve act').toBeDefined();
    resolve?.click();
    flushSync();

    const status = (page.sent as Record<string, Record<string, unknown>>[])
      .filter((command) => 'set_review_thread_status' in command)
      .map((command) => command['set_review_thread_status']);
    expect(status).toEqual([
      { project: SLOT.project, branch: `doc:${PATH}`, thread_id: 'd9', status: 'Resolved' },
    ]);
    expect(
      document.querySelector('.doc-note')?.textContent,
      "the agent's reply stays a reply",
    ).toContain('addressed it');
  });

  it('comments on a block: the upsert carries the block anchor', () => {
    const page = drawReviewable();

    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'one line, please';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    const [sent] = page.sent as Record<string, Record<string, Record<string, unknown>>>[];
    const thread = sent?.['upsert_review_thread']?.['thread'] as Record<string, unknown>;
    expect(sent?.['upsert_review_thread']?.['branch']).toBe(`doc:${PATH}`);
    expect(thread['commit']).toBeNull();
    expect(thread['anchor']).toEqual({
      path: PATH,
      side: 'New',
      line: 2,
      content_hash: anchorHash('line two').toString(),
      context: ['line two', 'line three'],
      base_ref: `doc:${PATH}`,
    });
    expect((thread['comments'] as { text: string }[])[0]?.text).toBe('one line, please');
    expect(document.querySelector('.doc-draft')?.textContent).toContain('drafted');
  });

  /**
   * **A press on a block's `+` comments on THAT line**, with the line first
   * in its captured context - the line a revision re-finds the thread by.
   * The block's own press still captures the whole section, so both kinds
   * of comment are one store shape with a different anchor.
   */
  it('comments on a line: the upsert anchors at the line, line first', () => {
    const page = drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      // The paragraph's own line is 3, after the heading and the blank.
      bytes: enc('# one\n\ntwo\nthree\n'),
      reviewable: true,
      content_hash: '42',
    });

    const second = blockTarget('two').querySelector<HTMLButtonElement>('button.doc-add');
    expect(second, "the block draws its line's hover target").toBeDefined();
    second?.click();
    flushSync();

    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'on this line';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    const [sent] = page.sent as Record<string, Record<string, Record<string, unknown>>>[];
    const thread = sent?.['upsert_review_thread']?.['thread'] as Record<string, unknown>;
    expect(thread['anchor']).toEqual({
      path: PATH,
      side: 'New',
      line: 3,
      content_hash: anchorHash('two').toString(),
      context: ['two', 'three'],
      base_ref: `doc:${PATH}`,
    });
    // The draft is drawn under the block that owns the line, named for the
    // line it will file against.
    const draft = document.querySelector('.doc-draft');
    expect(draft?.textContent, 'the draft draws').toContain('on this line');
    expect(draft?.textContent, 'and says which line it is on').toContain('line 3');
  });

  /** **Cancel closes the box.** A line composer cancelled at the block's
   *  own press would reopen as a section comment at line 1, so cancel is a
   *  close, not a press. */
  it('closes a line composer on cancel', () => {
    const page = drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('one\ntwo\nthree\n'),
      reviewable: true,
      content_hash: '42',
    });

    blockTarget('two').querySelector<HTMLButtonElement>('button.doc-add')?.click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'never mind';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    buttonByText('cancel').click();
    flushSync();

    expect(document.querySelector('.doc-compose'), 'the box closed').toBeNull();
    expect(page.sent, 'and nothing was written').toHaveLength(0);
  });

  /**
   * **Done files the round and releases the hand-off.** The parked call's
   * answer carries the review the finish minted, so the agent hears what
   * the reading produced - and the review id it named is the same one the
   * submit answered with.
   */
  it('files the drafts on approve and answers the hand-off with the review', async () => {
    const page = drawReviewable();

    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'hello';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    // The one box above the door is the round's description and the answer's
    // note, so the same words ride both.
    const feedback = document.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder="feedback on the document..."]',
    );
    if (feedback === null) throw new Error('no feedback box');
    feedback.value = 'the doc reads well, one note';
    feedback.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    page.submitAnswer = { body: { id: 'r9', number: 4, summary: null, created_at: 'x' } };
    buttonByText('Approve').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.doc-left')?.textContent).toContain('review left (R4)');
    });

    const submit = (page.sent as Record<string, unknown>[]).find(
      (command) => 'submit_review' in command,
    ) as
      | { submit_review: { branch: string; thread_ids: string[]; summary: string | null } }
      | undefined;
    expect(submit?.submit_review.branch).toBe(`doc:${PATH}`);
    expect(submit?.submit_review.thread_ids).toHaveLength(1);
    expect(submit?.submit_review.summary, 'the description is the round summary').toBe(
      'the doc reads well, one note',
    );

    const answered = (page.sent as Record<string, unknown>[]).find(
      (command) => 'answer_document_hand_off' in command,
    ) as
      | {
          answer_document_hand_off: {
            id: string;
            answer: { approve: { review_id: string; note: string | null } };
          };
        }
      | undefined;
    expect(answered?.answer_document_hand_off.id).toBe('h-1');
    expect(
      answered?.answer_document_hand_off.answer.approve.review_id,
      'the answer carries the review the finish minted',
    ).toBe('r9');
    expect(answered?.answer_document_hand_off.answer.approve.note, 'the box is the note too').toBe(
      'the doc reads well, one note',
    );
    expect(document.querySelector('.doc-left')?.textContent, 'approved, not merely done').toContain(
      'approved',
    );
    expect(document.querySelector('.doc-draft'), 'the drafts were filed').toBeNull();
  });

  /**
   * **A comment written here is editable and retractable, like every other
   * surface's** (the maintainer, 2026-10-17): the draft's edit opens the page's own box
   * over its text and save rewrites the stored thread, and delete takes the
   * draft off the shelf and out of the store.
   */
  it("edits and retracts a draft's words", () => {
    const page = drawReviewable();

    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'the first words';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    const edit = [...document.querySelectorAll<HTMLButtonElement>('.doc-draft .rv-a')].find(
      (button) => button.textContent?.trim() === 'edit',
    );
    expect(edit, 'a draft draws the edit act').toBeDefined();
    edit?.click();
    flushSync();

    const field = document.querySelector<HTMLTextAreaElement>('.doc-editbox .rv-txarea');
    expect(field, 'the box opens over the draft').not.toBeNull();
    expect(field?.value, "and it holds the draft's words").toBe('the first words');
    if (field !== null) {
      field.value = 'the better words';
      field.dispatchEvent(new Event('input', { bubbles: true }));
      flushSync();
    }
    [...document.querySelectorAll<HTMLButtonElement>('.doc-editbox .rv-acts button')]
      .find((button) => button.textContent?.trim() === 'save')
      ?.click();
    flushSync();

    // The LAST upsert: writing the comment was the first, and the edit is
    // the one this press made.
    const upsert = (page.sent as Record<string, unknown>[])
      .filter((command) => 'upsert_review_thread' in command)
      .at(-1) as { upsert_review_thread: { thread: { comments: { text: string }[] } } } | undefined;
    expect(upsert?.upsert_review_thread.thread.comments[0]?.text, 'save rewrites the store').toBe(
      'the better words',
    );
    expect(
      document.querySelector('.doc-draft')?.textContent,
      'and the draft row reads the new words',
    ).toContain('the better words');

    const del = [...document.querySelectorAll<HTMLButtonElement>('.doc-draft .rv-a')].find(
      (button) => button.textContent?.trim() === 'delete',
    );
    del?.click();
    flushSync();
    const go = [...document.querySelectorAll<HTMLButtonElement>('.rv-delask .rv-a')].find(
      (button) => button.textContent?.trim() === 'delete',
    );
    expect(go, 'the retraction asks first').toBeDefined();
    go?.click();
    flushSync();

    expect(document.querySelector('.doc-draft'), 'the draft went with the confirm').toBeNull();
    const cut = (page.sent as Record<string, unknown>[]).find(
      (command) => 'delete_review_thread' in command,
    ) as { delete_review_thread: { thread_id: string } } | undefined;
    expect(cut?.delete_review_thread.thread_id, 'and the store heard about it').toBeTruthy();
  });

  /**
   * **A written comment draws once.** The store echoes the draft back on the
   * next read, so the thread it answers with carries the draft's own id; the
   * shelf is the truth while the comment is unfiled, and the echo must not
   * draw a second row beside it. The first and last lines are the anchors a
   * boundary slip would duplicate first, so both are carried here.
   */
  it('draws a written comment once when the store echoes it back', () => {
    addDraft(docScope(PATH), { id: 't-1', line: 1, text: 'the first words', context: ['# hi'] });
    addDraft(docScope(PATH), {
      id: 't-3',
      line: 3,
      text: 'the last words',
      context: ['line three'],
    });
    const first = {
      ...placedThread('t-1', 1, { state: 'placed', line: 1, moved_from: null }, ['# hi']),
      comments: [{ author: 'User', text: 'the first words', at: 'x', review_id: null }],
    };
    const last = {
      ...placedThread('t-3', 3, { state: 'placed', line: 2, moved_from: 3 }, ['line three']),
      comments: [{ author: 'User', text: 'the last words', at: 'x', review_id: null }],
    };
    drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      // The last line's text now sits at line 2, so the echo's move is the
      // placement the server's re-anchor would produce.
      bytes: enc('# hi\nline three\nline two'),
      reviewable: true,
      content_hash: '42',
      threads: [first, last],
    });

    const rows = [...document.querySelectorAll('.doc-note')];
    expect(rows.length, 'no store echo draws beside either draft').toBe(2);
    expect(
      rows.every((row) => row.classList.contains('doc-draft')),
      'both rows are the shelf rows',
    ).toBe(true);
    const words = rows.map((row) => row.textContent ?? '');
    expect(
      words.some((text) => text.includes('the first words')),
      'the line 1 draft draws',
    ).toBe(true);
    expect(
      words.some((text) => text.includes('the last words')),
      'the last-line draft draws',
    ).toBe(true);
  });

  /**
   * **The page ages the echoes it draws, never one a shelf row covers.** A
   * suppressed echo's stale landing must not reach the store behind the
   * reader's back; every other drifted thread still ages, including a draft
   * whose own line is past the document and can only draw as its echo.
   */
  it('ages every drifted echo except one its draft row covers', () => {
    addDraft(docScope(PATH), {
      id: 't-1',
      line: 2,
      text: 'the words',
      context: ['line two'],
    });
    addDraft(docScope(PATH), {
      id: 't-5',
      line: 7,
      text: 'past the document',
      context: ['^ old line'],
    });
    const suppressed = {
      ...placedThread('t-1', 2, { state: 'outdated', reason: 'gone' }, ['line two']),
      comments: [{ author: 'User', text: 'the words', at: 'x', review_id: null }],
    };
    const drifted = placedThread('d-9', 2, { state: 'outdated', reason: 'gone' }, ['line two']);
    const past = {
      ...placedThread('t-5', 7, { state: 'outdated', reason: 'gone' }, ['^ old line']),
      comments: [{ author: 'User', text: 'past the document', at: 'x', review_id: null }],
    };
    const page = drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three\n\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [suppressed, drifted, past],
    });

    const aged = (page.sent as Record<string, Record<string, unknown>>[])
      .filter((command) => 'set_review_thread_status' in command)
      .map((command) => command['set_review_thread_status']);
    expect(aged, 'only the echoes the page draws are aged').toEqual([
      { project: SLOT.project, branch: `doc:${PATH}`, thread_id: 'd-9', status: 'Outdated' },
      { project: SLOT.project, branch: `doc:${PATH}`, thread_id: 't-5', status: 'Outdated' },
    ]);
  });

  /**
   * **A draft past this version's last line is the store's row to draw.**
   * The draft row only draws inside the document's rows, so a comment
   * written at line 5 of a document now three lines long has no shelf row;
   * the store re-found its content at line 2, and dropping that echo would
   * leave the comment with no row at all while the finish still files it.
   */
  it('draws the stored thread when a draft line is past the document', () => {
    addDraft(docScope(PATH), {
      id: 't-2',
      line: 5,
      text: 'the moved words',
      context: ['line two'],
    });
    const echo = {
      ...placedThread('t-2', 5, { state: 'placed', line: 2, moved_from: 5 }, ['line two']),
      comments: [{ author: 'User', text: 'the moved words', at: 'x', review_id: null }],
    };
    drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [echo],
    });

    const rows = [...document.querySelectorAll('.doc-note')].filter((row) =>
      row.textContent?.includes('the moved words'),
    );
    expect(rows.length, 'the stored thread is the only row').toBe(1);
    expect(rows[0]?.classList.contains('doc-draft'), 'the shelf has no row to draw').toBe(false);
  });

  /** **The nudge the view this client replaced sent on its own drop.** The
   *  finish pushes the review-ready line into the session, so the chat shows
   *  the review to the reader and reaches the agent - with the document's
   *  scope named. */
  it('pushes the review-ready line into the session on the answer', async () => {
    const page = drawReviewable();

    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'hello';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    page.submitAnswer = { body: { id: 'r9', number: 4, summary: null, created_at: 'x' } };
    buttonByText('Approve').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.doc-left')?.textContent).toContain('review left (R4)');
    });

    const nudge = (page.sent as Record<string, Record<string, unknown>>[]).find(
      (command) => 'prompt_under' in command,
    )?.['prompt_under'] as { text?: unknown } | undefined;
    expect(nudge?.text, 'the line names the review and the document scope').toContain(
      'Review #4 ready on the document',
    );
    expect(nudge?.text).toContain(`doc:${PATH}`);
    expect(nudge?.text, 'and names no review tool at all').not.toContain('review__');
  });

  /** **A reload of the address mounts the viewer with no hand-off**, and
   *  the read still answers reviewable, so a review can be filed with no
   *  parked call behind it. The line must stand alone: nothing that follows
   *  will tell the agent how to read the review back. */
  it('files a review with no hand-off and sends a self-contained line', async () => {
    const page = drawReviewable(undefined, null);

    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'hello';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    page.submitAnswer = { body: { id: 'r9', number: 4, summary: null, created_at: 'x' } };
    buttonByText('done (1)').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.doc-left')?.textContent).toContain('review left (R4)');
    });

    const nudge = (page.sent as Record<string, Record<string, unknown>>[]).find(
      (command) => 'prompt_under' in command,
    )?.['prompt_under'] as { text?: unknown } | undefined;
    expect(nudge?.text, 'the line names the review and the scope').toContain(
      'Review #4 ready on the document',
    );
    expect(nudge?.text).toContain(`doc:${PATH}`);
    expect(nudge?.text).toContain('Read it back under that scope');
    expect(nudge?.text, 'and never hands the scope away: every seat has the tools').not.toContain(
      'or hand the scope to your orchestrator',
    );
    expect(nudge?.text, 'and promises no hand-off answer that never comes').not.toContain(
      'hand-off answer',
    );
    const submit = (page.sent as Record<string, Record<string, unknown>>[]).find(
      (command) => 'submit_review' in command,
    )?.['submit_review'] as { summary?: unknown } | undefined;
    expect(submit?.summary, 'an empty box sends no summary').toBeNull();
    const answered = (page.sent as Record<string, Record<string, unknown>>[]).find(
      (command) => 'answer_document_hand_off' in command,
    );
    expect(answered, 'no parked call exists to answer').toBeUndefined();
  });

  /** **A link inside the block is the link's.** A click landing on an anchor
   *  navigates; it must not also open the composer under the navigation. */
  it('leaves a link inside a block alone', () => {
    drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\n\nsee [the plan](./plan.md) for more\n'),
      reviewable: true,
      content_hash: '42',
    });

    const link = document.querySelector('.doc-block a');
    expect(link, 'the markdown link rendered').not.toBeNull();
    link?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'the block did not open its composer over the link',
    ).toBeNull();
  });

  /** **The keyboard half of the link rule.** A reader tabbed onto a link
   *  inside a block is on the link: Enter must reach it (not be swallowed
   *  by the block) and open no composer - while Enter ON the block still
   *  opens its composer, which is the block's own affordance. */
  it('gives a focused link its Enter, and the block its own', () => {
    drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\n\nsee [the plan](./plan.md) for more\n'),
      reviewable: true,
      content_hash: '42',
    });

    const link = document.querySelector('.doc-block a');
    expect(link, 'the markdown link rendered').not.toBeNull();
    const onLink = new KeyboardEvent('keydown', {
      key: 'Enter',
      bubbles: true,
      cancelable: true,
    });
    link?.dispatchEvent(onLink);
    flushSync();
    expect(onLink.defaultPrevented, "the link's Enter was not swallowed").toBe(false);
    expect(
      document.querySelector('.doc-compose'),
      'and the block did not open its composer over the link',
    ).toBeNull();

    const block = blockTarget('see');
    const onBlock = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true });
    block.dispatchEvent(onBlock);
    flushSync();
    expect(onBlock.defaultPrevented, 'the block still answers its own Enter').toBe(true);
    expect(document.querySelector('.doc-compose'), 'and opens its composer').not.toBeNull();
  });

  /** **A PDF has no comments to write, but it still parked a call**: the two
   *  answers draw and each carries the optional note - the same door every
   *  state carries, with the PDF opening read-only above it. */
  it('draws both answers on a PDF hand-off', () => {
    drawReviewable({
      kind: 'landed',
      document_kind: 'pdf',
      bytes: enc('%PDF-1.4 fake'),
      reviewable: false,
      content_hash: '42',
    });

    expect(document.querySelector('embed'), 'the PDF itself is drawn').not.toBeNull();
    expect(buttonByText('Approve'), 'a PDF answers the parked hand-off').toBeDefined();
    expect(buttonByText('send feedback'), 'with the explicit other answer').toBeDefined();
    expect(
      document.querySelector('textarea[placeholder="feedback on the document..."]'),
      'and the one feedback box rides with either',
    ).not.toBeNull();
    expect(
      document.querySelector('button.doc-comment-btn'),
      'read-only: no comment affordance',
    ).toBeNull();
  });

  /** **The door opens even when the document never did.** A refused read
   *  has no path and no drafts; the two answers still return the reader -
   *  and release the parked hand-off - rather than standing there inert. */
  it('returns from a refused read, answering the parked hand-off', async () => {
    const fake = fakeDoc({ kind: 'refused', why: 'no document at /proj/docs/gone.md' });
    app = mount(Document, {
      target: document.body,
      props: {
        slot: SLOT,
        path: PATH,
        reviewable: true,
        handoff: 'h-1',
        connection: fake.connection,
      },
    });
    flushSync();
    pushAsk('h-1');
    expect(document.querySelector('.doc-said')?.textContent, 'the refusal is drawn').toContain(
      'no document at',
    );

    const box = document.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder="feedback on the document..."]',
    );
    if (box === null) throw new Error('no feedback box');
    box.value = 'the document is gone, re-hand it';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    buttonByText('send feedback').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.doc-left')).not.toBeNull();
    });
    const answered = (fake.sent as Record<string, Record<string, unknown>>[]).find(
      (command) => 'answer_document_hand_off' in command,
    )?.['answer_document_hand_off'] as { id?: unknown; answer?: unknown } | undefined;
    expect(answered?.id, 'the parked call is answered, not left held').toBe('h-1');
    expect(answered?.answer, 'with the explicit feedback ending').toEqual({
      feedback: { review_id: null, note: 'the document is gone, re-hand it' },
    });
    await vi.waitFor(
      () => {
        expect(get(currentRoute)).toEqual({ name: 'session', slot: SLOT });
      },
      { timeout: 3000 },
    );
  });

  /** **The feedback box draws only when it has a job.** A parked call always
   *  carries it as the answer note; a deep link has no call, so the box is
   *  the review's description and appears only once a draft needs one. */
  it('draws the feedback box on a deep link only when there is a review to describe', () => {
    const fake = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      content_hash: '42',
    });
    app = mount(Document, {
      target: document.body,
      props: { slot: SLOT, path: PATH, reviewable: false, connection: fake.connection },
    });
    flushSync();
    expect(document.querySelector('.hf-ask'), 'a bare deep link has no deck').toBeNull();
    expect(
      document.querySelector('textarea[placeholder^="feedback on the document"]'),
      'a bare deep link has no box',
    ).toBeNull();
    expect(buttonByText('done'), 'the done row is drawn').toBeDefined();
    expect(
      [...document.querySelectorAll('button')].some(
        (button) => button.textContent?.trim() === 'done (0)',
      ),
      'the done row carries no count without drafts',
    ).toBe(false);

    blockTarget('line two').click();
    flushSync();
    const composer = document.querySelector('textarea');
    if (!(composer instanceof HTMLTextAreaElement)) throw new Error('no composer');
    composer.value = 'hello';
    composer.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    expect(
      document.querySelector('textarea[placeholder^="feedback on the document"]'),
      'a draft gives the description a box',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-bottom .hf-hint'),
      'no hint line in the deep-link bottom slot',
    ).toBeNull();
    expect(document.querySelector('.doc-bottom .doc-hint'), 'nor the old hint class').toBeNull();
    expect(
      [...document.querySelectorAll('.doc-bottom button')].some((button) => {
        const label = button.textContent?.trim();
        return label === 'send feedback' || label === 'Approve';
      }),
      'no send-feedback or Approve buttons on a deep link',
    ).toBe(false);
    expect(buttonByText('done (1)'), 'the done row names the draft').toBeDefined();
    expect(document.querySelector('.hf-ask'), 'still no deck after a draft').toBeNull();
  });

  /** **The box's words are the round's description.** A deep link has no
   *  parked call to note, so what the reader writes in the box rides the
   *  filed review's summary, and nothing answers a call that does not exist. */
  it("files the deep-link round with the feedback box's words as its summary", async () => {
    const fake = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      content_hash: '42',
    });
    app = mount(Document, {
      target: document.body,
      props: { slot: SLOT, path: PATH, reviewable: false, connection: fake.connection },
    });
    flushSync();

    blockTarget('line two').click();
    flushSync();
    const composer = document.querySelector('textarea');
    if (!(composer instanceof HTMLTextAreaElement)) throw new Error('no composer');
    composer.value = 'hello';
    composer.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    const box = document.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder^="feedback on the document"]',
    );
    if (box === null) throw new Error('no feedback box');
    box.value = 'the second paragraph is stale';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    fake.submitAnswer = { body: { id: 'r9', number: 4, summary: null, created_at: 'x' } };
    buttonByText('done (1)').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.doc-left')?.textContent).toContain('review left (R4)');
    });

    const submit = (fake.sent as Record<string, Record<string, unknown>>[]).find(
      (command) => 'submit_review' in command,
    )?.['submit_review'] as
      { summary?: unknown; branch?: unknown; thread_ids?: unknown[] } | undefined;
    expect(submit?.summary, "the box's words ride the summary").toBe(
      'the second paragraph is stale',
    );
    expect(submit?.branch, 'filed under the document scope').toBe(`doc:${PATH}`);
    expect(submit?.thread_ids, 'one draft threads the review').toHaveLength(1);
    const nudge = (fake.sent as Record<string, Record<string, unknown>>[]).find(
      (command) => 'prompt_under' in command,
    )?.['prompt_under'] as { text?: unknown } | undefined;
    expect(nudge?.text, 'the nudge names the review and the scope').toContain(
      'Review #4 ready on the document',
    );
    expect(nudge?.text).toContain(`doc:${PATH}`);
    const answered = (fake.sent as Record<string, Record<string, unknown>>[]).find(
      (command) => 'answer_document_hand_off' in command,
    );
    expect(answered, 'a deep link answers nothing').toBeUndefined();
  });

  /** Nothing to release (a deep link): the one door is still the way back,
   *  answering nothing and filing nothing. */
  it('returns from a bare viewer without dispatching anything', async () => {
    const fake = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi'),
      reviewable: false,
      content_hash: '42',
    });
    app = mount(Document, {
      target: document.body,
      props: { slot: SLOT, path: PATH, reviewable: false, connection: fake.connection },
    });
    flushSync();

    buttonByText('done').click();
    await vi.waitFor(
      () => {
        expect(get(currentRoute)).toEqual({ name: 'session', slot: SLOT });
      },
      { timeout: 3000 },
    );
    expect(fake.sent, 'a viewer with nothing to release sends nothing').toEqual([]);
  });

  /** **The door opens even when the document never did.** A deep link to a
   *  missing document has no path to file but still has its way back. */
  it('draws the done door after a refused deep-link read', async () => {
    currentRoute.set({ name: 'doc', slot: SLOT, path: PATH, reviewable: false });
    const fake = fakeDoc({ kind: 'refused', why: 'no document at /proj/docs/gone.md' });
    app = mount(Document, {
      target: document.body,
      props: { slot: SLOT, path: PATH, reviewable: false, connection: fake.connection },
    });
    flushSync();
    expect(document.querySelector('.doc-said')?.textContent).toContain('no document at');
    const done = document.querySelector<HTMLButtonElement>('.doc-bottom .hf-btn');
    expect(done, 'the done door draws on a refused read').not.toBeNull();
    done?.click();
    await vi.waitFor(
      () => {
        expect(get(currentRoute)).toEqual({ name: 'session', slot: SLOT });
      },
      { timeout: 3000 },
    );
    expect(fake.sent, 'a refused read has nothing to file').toEqual([]);
  });

  /** **A refused read files the drafts still held in its scope.** The refusal
   *  does not strand them: the feedback box, done row and mic draw, and done
   *  files the stored threads under the route's `doc:<path>` scope. */
  it('files drafts held under a refused deep-link read under the route scope', async () => {
    currentRoute.set({ name: 'doc', slot: SLOT, path: PATH, reviewable: false });
    addDraft(docScope(PATH), {
      id: 'd-refused-read',
      line: 2,
      text: 'a note to file',
      context: ['line two'],
    });
    const page = fakeDoc({ kind: 'refused', why: 'no document at /proj/docs/gone.md' });
    app = mount(Document, {
      target: document.body,
      props: {
        slot: SLOT,
        path: PATH,
        reviewable: false,
        connection: page.connection,
        dictation: true,
      },
    });
    flushSync();
    expect(document.querySelector('.doc-said')?.textContent).toContain('no document at');
    expect(
      document.querySelector('.doc-bottom.doc-deep'),
      'the deep-link box layout draws',
    ).not.toBeNull();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-bottom textarea');
    if (box === null) throw new Error('the refused read drew no feedback box');
    expect(buttonByText('done (1)'), 'the done row names the held draft').toBeDefined();
    expect(document.querySelector('.doc-bottom .mic'), 'the feedback mic draws').not.toBeNull();
    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the refused read drew no feedback mic');
    mic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.doc-bottom .hf-line')?.textContent ?? '',
        'the refused read draws its failed mic in the feedback box',
      ).toContain('the mic is gone');
    });
    box.value = 'file the note on the gone document';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    page.submitAnswer = { reject: 'the store is not open' };
    buttonByText('done (1)').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.doc-bottom .doc-said')?.textContent).toContain(
        'the store is not open',
      );
    });
    expect(
      draftsFor(docScope(PATH)).map((draft) => draft.id),
      'the refused filing keeps the draft',
    ).toEqual(['d-refused-read']);

    page.submitAnswer = { body: { id: 'r9', number: 4 } };
    buttonByText('done (1)').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.doc-left')?.textContent).toContain(
        'done - review left (R4).',
      );
    });
    const submit = (page.sent as Record<string, Record<string, unknown>>[])
      .filter((command) => 'submit_review' in command)
      .at(-1)?.['submit_review'] as
      { branch?: unknown; thread_ids?: unknown[]; summary?: unknown } | undefined;
    expect(submit?.branch).toBe(`doc:${PATH}`);
    expect(submit?.thread_ids).toEqual(['d-refused-read']);
    expect(submit?.summary).toBe('file the note on the gone document');
    expect(draftsFor(docScope(PATH)), 'the filed draft cleared').toEqual([]);
  });

  /** **A refused deep-link filing draws its sentence and keeps the drafts.**
   *  A deep link has no deck to carry the refusal line, so the bottom slot
   *  states it beside the done row rather than going silent. */
  it('draws the deep-link filing refusal and keeps the drafts', async () => {
    currentRoute.set({ name: 'doc', slot: SLOT, path: PATH, reviewable: false });
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      content_hash: '42',
    });
    app = mount(Document, {
      target: document.body,
      props: { slot: SLOT, path: PATH, reviewable: false, connection: page.connection },
    });
    flushSync();

    blockTarget('line two').click();
    flushSync();
    const composer = document.querySelector('textarea');
    if (!(composer instanceof HTMLTextAreaElement)) throw new Error('no composer');
    composer.value = 'a note to file';
    composer.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    const feedbackWords = 'the second paragraph is stale';
    const feedback = document.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder="feedback on the document..."]',
    );
    if (feedback === null) throw new Error('the deep-link feedback box did not draw');
    feedback.value = feedbackWords;
    feedback.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    page.submitAnswer = { reject: 'the store is not open' };
    buttonByText('done (1)').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.doc-bottom .doc-said')?.textContent).toContain(
        'the store is not open',
      );
    });
    expect(document.querySelector('.doc-draft'), 'nothing was cleared').not.toBeNull();
    expect(buttonByText('done (1)'), 'the done row still names the draft').toBeDefined();
    expect(document.querySelector('.hf-ask'), 'no deck on a deep link').toBeNull();
    expect(
      document.querySelector<HTMLTextAreaElement>(
        'textarea[placeholder="feedback on the document..."]',
      )?.value,
      'the box keeps the words that did not file',
    ).toBe(feedbackWords);

    page.submitAnswer = { body: { id: 'r9', number: 4, summary: null, created_at: 'x' } };
    buttonByText('done (1)').click();
    await vi.waitFor(() => {
      expect(JSON.stringify(page.sent), 'the retry filed the review').toContain('submit_review');
    });
    const submit = (page.sent as Record<string, Record<string, unknown>>[]).find(
      (command) => 'submit_review' in command,
    )?.['submit_review'] as { summary?: unknown } | undefined;
    expect(submit?.summary, 'the box words ride the filed review as its summary').toBe(
      feedbackWords,
    );
  });

  /** **The deep-link done draws its finish line before it leaves.** The
   *  confirmation beat is the reader's proof the review landed. */
  it('draws the deep-link finish line and leaves after its beat', async () => {
    currentRoute.set({ name: 'doc', slot: SLOT, path: PATH, reviewable: false });
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      content_hash: '42',
    });
    app = mount(Document, {
      target: document.body,
      props: { slot: SLOT, path: PATH, reviewable: false, connection: page.connection },
    });
    flushSync();
    blockTarget('line two').click();
    flushSync();
    const composer = document.querySelector('textarea');
    if (!(composer instanceof HTMLTextAreaElement)) throw new Error('no composer');
    composer.value = 'a note to file';
    composer.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    page.submitAnswer = { body: { id: 'r9', number: 4, summary: null, created_at: 'x' } };
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      buttonByText('done (1)').click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      expect(document.querySelector('.doc-left')?.textContent).toBe('done - review left (R4).');
      await vi.advanceTimersByTimeAsync(1300);
      flushSync();
      expect(get(currentRoute), 'the beat leaves for the seat').toEqual({
        name: 'session',
        slot: SLOT,
      });
    } finally {
      vi.useRealTimers();
    }
  });

  it('draws the bare deep-link done line before its beat', async () => {
    currentRoute.set({ name: 'doc', slot: SLOT, path: PATH, reviewable: false });
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi'),
      reviewable: false,
      content_hash: '42',
    });
    app = mount(Document, {
      target: document.body,
      props: { slot: SLOT, path: PATH, reviewable: false, connection: page.connection },
    });
    flushSync();
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      buttonByText('done').click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      expect(document.querySelector('.doc-left')?.textContent).toBe('done.');
      await vi.advanceTimersByTimeAsync(1300);
      flushSync();
      expect(get(currentRoute)).toEqual({ name: 'session', slot: SLOT });
    } finally {
      vi.useRealTimers();
    }
  });

  /** One thread with a landing, for the revision tests below. */
  function placedThread(
    id: string,
    line: number,
    resolution: Record<string, unknown> | null,
    context: string[] = ['line two'],
  ): Record<string, unknown> {
    return {
      id,
      anchor: {
        path: PATH,
        side: 'New',
        line,
        content_hash: anchorHash(context[0] ?? '').toString(),
        context,
        base_ref: `doc:${PATH}`,
      },
      comments: [{ author: 'User', text: 'from before', at: 'x', review_id: null }],
      status: 'Open',
      created_at: 'x',
      updated_at: 'x',
      commit: null,
      resolution,
    };
  }

  const revision = (threads: Record<string, unknown>[]) =>
    drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
      threads,
    });

  /**
   * **A thread the landing moved draws at its new line, not at the bottom.**
   * The revision re-found its first captured line, and the old line is named
   * beside it so the reader can see what moved.
   */
  it('keeps a moved thread inline at the line its content moved to', () => {
    // The anchor was the heading block on line 1; the landing is the
    // paragraph block on line 3, so the thread has to draw under a DIFFERENT
    // row than the one it was written on.
    const moved = placedThread('d9', 1, { state: 'placed', line: 3, moved_from: 1 }, ['line one']);
    moved['comments'] = [
      { author: 'User', text: 'from before', at: 'x', review_id: null },
      {
        author: { Agent: { label: 'implementer' } },
        text: 'addressed it',
        at: 'x',
        review_id: null,
      },
    ];
    revision([moved]);

    const note = document.querySelector('.doc-note:not(.doc-quoted)');
    expect(note?.textContent, 'the thread draws under its block').toContain('from before');
    expect(note?.textContent, 'and names where it came from').toContain('moved from 1');
    expect(note?.textContent, "the agent's reply reads beside it").toContain('addressed it');
    // **The ROW is what places it**: the anchor was the heading block on line
    // 1, so a thread drawn by `anchor.line` would sit after `# hi`, not after
    // the paragraph whose line 3 carried the landing.
    expect(
      blockTarget('line three').nextElementSibling?.classList.contains('doc-note'),
      'the thread is the next sibling of the block that holds its landing',
    ).toBe(true);
    expect(document.querySelector('.doc-stale'), 'nothing collects at the bottom').toBeNull();
  });

  /**
   * **An agent edit keeps the thread on its block.** The captured wording is
   * gone, so no row matches by content and the positional fallback holds the
   * recorded line: the thread draws at that block with the reply, not marked
   * outdated, and the store is not aged.
   */
  it('re-anchors an edited markdown thread without drawing it outdated or aging the store', () => {
    const edited = {
      ...placedThread('d9', 2, { state: 'outdated', reason: 'gone' }, ['^ the old wording']),
      comments: [
        { author: 'User', text: 'from before', at: 'x', review_id: null },
        {
          author: { Agent: { label: 'implementer' } },
          text: 'rewrote this block',
          at: 'x',
          review_id: null,
        },
      ],
    };
    const page = drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two, rewritten\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [edited],
    });

    const note = document.querySelector('.doc-note:not(.doc-quoted)');
    expect(note?.textContent, 'the thread draws under the edited block').toContain('from before');
    expect(note?.textContent, "the agent's reply reads beside it").toContain('rewrote this block');
    expect(note?.textContent, 'no outdated tag is drawn').not.toContain('outdated');
    expect(note?.classList.contains('doc-outdated'), 'no stale card mark').toBe(false);
    expect(
      blockTarget('line two, rewritten').nextElementSibling?.classList.contains('doc-note'),
      'the thread is the next sibling of the edited block',
    ).toBe(true);
    expect(document.querySelector('.doc-stale'), 'nothing collects at the bottom').toBeNull();
    const aged = (page.sent as Record<string, Record<string, unknown>>[]).filter(
      (command) => 'set_review_thread_status' in command,
    );
    expect(aged, 'no Outdated status command leaves').toEqual([]);
  });

  /** **Only a captured line the document no longer reaches has no place**:
   *  that thread reads in the bottom section, its captured lines kept and
   *  the reason said in words. */
  it('collects a thread whose captured line is past the document', () => {
    revision([placedThread('d9', 42, { state: 'outdated', reason: 'gone' }, ['^ old line'])]);

    const stale = document.querySelector('.doc-stale');
    expect(stale?.textContent, 'the thread reads in the bottom section').toContain('from before');
    expect(stale?.textContent, 'with its captured lines kept').toContain('^ old line');
    expect(stale?.textContent, 'and the reason said in words').toContain(
      'line 42 is past this version',
    );
    expect(document.querySelector('.doc-note:not(.doc-quoted)'), 'nothing draws inline').toBeNull();
  });

  /** **A thread with no place is still the reader's to resolve.** The
   *  bottom section draws the same act as the inline cards. */
  it('resolves a thread with no place in this version', () => {
    const page = revision([
      placedThread('d9', 42, { state: 'outdated', reason: 'gone' }, ['^ old line']),
    ]);

    const resolve = [...document.querySelectorAll<HTMLButtonElement>('.doc-quoted .rv-a')].find(
      (button) => button.textContent?.trim() === 'resolve',
    );
    expect(resolve, 'the bottom section draws the resolve act').toBeDefined();
    resolve?.click();
    flushSync();

    const status = (page.sent as Record<string, Record<string, unknown>>[])
      .filter((command) => 'set_review_thread_status' in command)
      .map((command) => command['set_review_thread_status']);
    // The drift ages the thread to Outdated on the way in; the press is the
    // write this test is about.
    expect(status.at(-1)).toEqual({
      project: SLOT.project,
      branch: `doc:${PATH}`,
      thread_id: 'd9',
      status: 'Resolved',
    });
  });

  /** **A resolved thread with no place keeps a reopen**: the bottom section
   *  must not be a one-way door. */
  it('reopens a resolved thread with no place in this version', () => {
    const page = revision([
      {
        ...placedThread('d9', 42, { state: 'outdated', reason: 'gone' }, ['^ old line']),
        status: 'Resolved',
      },
    ]);

    const reopen = [...document.querySelectorAll<HTMLButtonElement>('.doc-quoted .rv-a')].find(
      (button) => button.textContent?.trim() === 'reopen',
    );
    expect(reopen, 'a resolved bottom-section thread draws reopen').toBeDefined();
    reopen?.click();
    flushSync();

    const wrote = (page.sent as Record<string, Record<string, unknown>>[])
      .filter((command) => 'set_review_thread_status' in command)
      .map((command) => command['set_review_thread_status']);
    expect(wrote).toEqual([
      { project: SLOT.project, branch: `doc:${PATH}`, thread_id: 'd9', status: 'Open' },
    ]);
  });

  /** **The blank lines before the first block are rows too.** A thread placed
   *  on one draws inline; with no row for the gap it was drawn nowhere. */
  it('draws a thread placed on the blank line before the first block', () => {
    drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('\n# hi\n'),
      reviewable: true,
      content_hash: '42',
      threads: [placedThread('d9', 1, { state: 'placed', line: 1, moved_from: null }, [''])],
    });

    const note = document.querySelector('.doc-note:not(.doc-quoted)');
    expect(note?.textContent, 'the thread draws under the orchestrator row').toContain(
      'from before',
    );
    expect(document.querySelector('.doc-stale'), 'and not at the bottom').toBeNull();
  });

  /** **A read with no landing is an older server, not drift.** Nothing ages
   *  when the server never placed the thread; otherwise a new client beside
   *  an older server writes Outdated into the store for every thread. */
  it('does not age a thread the read gave no landing', () => {
    const page = drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [placedThread('d9', 2, null, ['line two'])],
    });

    const aged = (page.sent as Record<string, Record<string, unknown>>[]).filter(
      (command) => 'set_review_thread_status' in command,
    );
    expect(aged).toEqual([]);
  });

  /** **An open markdown composer follows its row across a revision.** Its
   *  captured line text resolves the row that moved, and submitting there
   *  anchors at the moved line with that row's context. */
  it('moves an open markdown composer to the row its line moved to across a revision', () => {
    const page = drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    if (box === null) throw new Error('the composer did not open');
    box.value = 'a note on line two';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\ninserted paragraph\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();

    expect(
      blockTarget('line two').classList.contains('target'),
      'the composer followed the row to its new line',
    ).toBe(true);
    expect(
      blockTarget('inserted paragraph').classList.contains('target'),
      'the inserted row above does not hold the composer',
    ).toBe(false);
    expect(document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value).toBe(
      'a note on line two',
    );
    buttonByText('comment').click();
    flushSync();
    const thread = (page.sent as Record<string, Record<string, Record<string, unknown>>>[])
      .map((command) => command['upsert_review_thread']?.['thread'])
      .find((candidate) => candidate !== undefined);
    expect(thread?.['anchor']).toMatchObject({
      path: PATH,
      side: 'New',
      line: 5,
      context: ['line two'],
      base_ref: `doc:${PATH}`,
    });
  });

  /** **A revision that removes the row closes the composer.** There is no
   *  target left to resolve to, so the box goes rather than pointing at the
   *  wrong row. */
  it('closes an open markdown composer when a revision removes its row', () => {
    const page = drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    blockTarget('line two').click();
    flushSync();
    expect(document.querySelector('.doc-compose'), 'precondition: the box is open').not.toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(document.querySelector('.doc-compose'), 'the composer closed with its row').toBeNull();
    expect(
      [...document.querySelectorAll('.doc-block')].some((block) =>
        block.classList.contains('target'),
      ),
      'no row stays marked as the composer target',
    ).toBe(false);

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '44',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'restoring the row does not resurrect the closed composer',
    ).toBeNull();
  });

  /** **A refused reread leaves the open markdown composer and its draft
   *  alone.** The reader's words survive the refusal and the composer
   *  re-resolves onto the row the recovery revision moved them to. */
  it('keeps an open markdown composer and its draft across a refused reread', () => {
    const page = drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    if (box === null) throw new Error('the composer did not open');
    box.value = 'a draft on line two';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    page.emit({
      kind: 'error',
      what: 'document_read',
      why: 'the file is gone',
      seat: SLOT,
    });
    flushSync();
    expect(document.querySelector('.doc-said')?.textContent, 'the refusal draws').toContain(
      'the file is gone',
    );

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\ninserted paragraph\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      blockTarget('line two').classList.contains('target'),
      'the composer re-resolves onto the moved row',
    ).toBe(true);
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value,
      'the typed draft survived the refusal',
    ).toBe('a draft on line two');
  });

  it('focuses the markdown composer field on a deliberate open', () => {
    drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    blockTarget('line two').click();
    flushSync();
    expect(document.activeElement, 'the composer field takes the caret').toBe(
      document.querySelector('.doc-compose textarea'),
    );
  });

  /** **A revision that moves the composer's row keeps the caret with it.** The
   *  new row's field takes the caret the old field held. */
  it('keeps the caret in the markdown composer when a revision moves its row', () => {
    const page = drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    if (box === null) throw new Error('the composer did not open');
    box.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the field holds the caret').toBe(box);

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\ninserted paragraph\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    const moved = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    expect(moved, 'the composer drew its field on the moved row').not.toBeNull();
    expect(moved, 'the field was replaced with the moved row').not.toBe(box);
    expect(document.activeElement, 'the caret stays in the moved textarea').toBe(moved);
    expect(blockTarget('line two').classList.contains('target')).toBe(true);
  });

  /** **A revision that moves the composer's row does not steal focus from a
   *  control outside it.** Only a field that held the caret takes it back. */
  it('keeps focus outside the markdown composer when a revision moves its row', () => {
    const page = drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    blockTarget('line two').click();
    flushSync();
    const outside = document.querySelector<HTMLElement>('.doc-block');
    if (outside === null) throw new Error('no block to hold focus');
    outside.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the block holds focus').toBe(outside);

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\ninserted paragraph\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-compose textarea'),
      'the composer followed the moved row',
    ).not.toBeNull();
    expect(document.activeElement, 'focus stays on the block outside the composer').toBe(outside);
  });

  /** **A field the reader blurred deliberately does not claim the caret back
   *  on a later remount.** Clicking onto the page body leaves the field, and
   *  a revision that moves the composer's row then keeps focus out rather
   *  than pulling it back into the moved textarea. */
  it('does not steal focus on a row move after the field was blurred to the body', () => {
    const page = drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    if (box === null) throw new Error('the composer did not open');
    box.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the field holds the caret').toBe(box);
    box.blur();
    flushSync();
    expect(document.activeElement, 'precondition: the blur left the field').toBe(document.body);

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\ninserted paragraph\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    const moved = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    expect(moved, 'the composer followed the moved row').not.toBeNull();
    expect(moved, 'the field is a fresh node').not.toBe(box);
    expect(document.activeElement, 'the blurred field does not claim the caret back').toBe(
      document.body,
    );
  });

  /** **A window that lost focus takes the caret claim with it.** Returning to
   *  the window after a revision moved the composer's row does not pull focus
   *  into the moved textarea. */
  it('does not steal focus on a row move after the window lost focus', () => {
    const page = drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    if (box === null) throw new Error('the composer did not open');
    box.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the field holds the caret').toBe(box);
    window.dispatchEvent(new Event('blur'));
    flushSync();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\ninserted paragraph\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    const moved = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    expect(moved, 'the composer followed the moved row').not.toBeNull();
    expect(moved, 'the field is a fresh node').not.toBe(box);
    expect(document.activeElement, 'the window blur drops the caret claim').toBe(document.body);
  });

  /** **A same-row target switch puts the caret in the mounted field at once.**
   *  Pressing the row's `+` on an open block composer moves the box to its
   *  line target without remounting the field; the click focuses the mounted
   *  field directly, and no caret request is left behind to pull a later row
   *  move back into the moved box. */
  it('focuses the mounted field at once on a same-row target switch', () => {
    const page = drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    if (box === null) throw new Error('the composer did not open');
    expect(document.activeElement, 'precondition: the opened box holds the caret').toBe(box);
    const outside = blockTarget('hi');
    outside.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the block outside holds focus').toBe(outside);

    const add = blockTarget('line two').querySelector<HTMLButtonElement>('button.doc-add');
    if (add === null) throw new Error('the row drew no line target');
    add.click();
    expect(document.activeElement, 'the switched box takes the caret at the click').toBe(box);
    flushSync();
    expect(
      box.getAttribute('aria-label'),
      'precondition: the same row switched to its line target',
    ).toBe('comment on line 3');
    expect(
      document.querySelector('.doc-compose textarea'),
      'precondition: the same-row switch did not remount the field',
    ).toBe(box);

    outside.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the block outside holds focus').toBe(outside);

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\ninserted paragraph\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    const moved = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    expect(moved, 'the composer followed the moved row').not.toBeNull();
    expect(moved, 'the field remounted on the moved row').not.toBe(box);
    expect(
      document.activeElement,
      'the moved field does not take a caret the reader left outside',
    ).toBe(outside);
  });

  /** **A row move whose old row key disappears keeps the caret in the box.**
   *  The old field unmounts with its row, and the field that mounts on the
   *  row the composer moved to takes the caret the old one held. */
  it('keeps the caret in the markdown composer when a revision removes its old row', () => {
    const page = drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\n\nline two\n\nother\n\nline two'),
      reviewable: true,
      content_hash: '42',
    });
    const blocks = [...document.querySelectorAll<HTMLElement>('.doc-block')];
    const last = blocks.at(-1);
    if (last === undefined) throw new Error('no paragraph blocks');
    last.click();
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    if (box === null) throw new Error('the composer did not open');
    box.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the field holds the caret').toBe(box);

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    const moved = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    expect(moved, 'the composer drew its field on the moved row').not.toBeNull();
    expect(moved, 'the field was replaced with the moved row').not.toBe(box);
    expect(document.activeElement, 'the caret follows into the moved textarea').toBe(moved);
    expect(
      [...document.querySelectorAll<HTMLElement>('.doc-block')]
        .at(-1)
        ?.classList.contains('target'),
      'the composer moved to the row holding the taken line text',
    ).toBe(true);
  });

  /** **A refused reread returns the caret to the remounted field.** The field
   *  unmounts with the rows; when the landed read draws them again, the new
   *  field takes the caret the old one held. */
  it('returns the caret to the markdown composer field after a refused reread', () => {
    const page = drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    if (box === null) throw new Error('the composer did not open');
    box.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the field holds the caret').toBe(box);

    page.emit({ kind: 'error', what: 'document_read', why: 'the file is gone', seat: SLOT });
    flushSync();
    expect(document.querySelector('.doc-compose'), 'the refusal unmounts the field').toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\ninserted paragraph\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    const restored = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    expect(restored, 'the composer redrew its field').not.toBeNull();
    expect(restored, 'on a fresh node').not.toBe(box);
    expect(document.activeElement, 'the caret returns to the remounted textarea').toBe(restored);
    expect(blockTarget('line two').classList.contains('target')).toBe(true);
  });

  /**
   * **The comment words render as the chat does.** A comment is markdown
   * wherever it is read: the review page's turns go through the chat's own
   * `Prose` with the author's lines kept, and the viewer's notes read the
   * same - a backtick or an emphasis in a comment arrives as the element,
   * never as the character. Every note surface is checked: a comment placed
   * under its block, a draft waiting for the done, and a comment written
   * against another version.
   */
  it('renders comment words as the chat does, marks and lines alike', () => {
    addDraft(docScope(PATH), {
      id: 'dr-1',
      line: 2,
      text: 'a `code` span and **emphasis**\nkept on its own line',
      context: ['line two'],
    });
    const words = 'a `code` span and **emphasis**\nkept on its own line';
    const before = {
      ...placedThread('d9', 42, { state: 'outdated', reason: 'gone' }, ['^ old line', 'old words']),
      comments: [{ author: 'User', text: words, at: 'x', review_id: null }],
    };
    const here = {
      ...placedThread('d8', 2, { state: 'placed', line: 2, moved_from: null }, ['line two']),
      comments: [{ author: 'User', text: words, at: 'x', review_id: null }],
    };
    drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [before, here],
    });

    const surfaces: [string, string][] = [
      ['a comment under its block', '.doc-note:not(.doc-quoted):not(.doc-draft)'],
      ['a draft waiting for the answer', '.doc-draft'],
      ['a comment with no place at all', '.doc-quoted'],
    ];
    for (const [where, selector] of surfaces) {
      const words = document.querySelector(`${selector} .prose`);
      expect(words?.querySelector('code')?.textContent, `${where}: the code mark`).toBe('code');
      expect(words?.querySelector('strong')?.textContent, `${where}: the emphasis`).toBe(
        'emphasis',
      );
      expect(words?.querySelector('br'), `${where}: the author's newline is kept`).not.toBeNull();
      expect(
        words?.textContent ?? '',
        `${where}: no mark reaches the page as a character`,
      ).not.toContain('`');
    }
  });

  /**
   * **The drift is written back where it is drawn.** A diff's overlay ages
   * its drifted threads in the store as it re-anchors them; a document has
   * no overlay, so the viewer is the view that does it - the review record
   * must read what the reader sees. Resolved and already-outdated comments
   * stay as they are, the same guard the overlay keeps.
   */
  it('ages a drifted thread in the store while drawing it', () => {
    const drifted = (id: string, status: string, resolution: Record<string, unknown>) => ({
      ...placedThread(id, 2, resolution, ['line two']),
      status,
    });
    const page = drawReviewable({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three\n\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [
        drifted('d1', 'Open', { state: 'outdated', reason: 'gone' }),
        drifted('d2', 'Addressed', { state: 'outdated', reason: 'gone' }),
        drifted('d3', 'Resolved', { state: 'placed', line: 2, moved_from: null }),
        drifted('d4', 'Outdated', { state: 'outdated', reason: 'gone' }),
      ],
    });

    const aged = (page.sent as Record<string, Record<string, unknown>>[])
      .filter((command) => 'set_review_thread_status' in command)
      .map((command) => command['set_review_thread_status']);
    expect(aged).toEqual([
      { project: SLOT.project, branch: `doc:${PATH}`, thread_id: 'd1', status: 'Outdated' },
      { project: SLOT.project, branch: `doc:${PATH}`, thread_id: 'd2', status: 'Outdated' },
    ]);
    const card = document.querySelector<HTMLElement>('.doc-note:not(.doc-quoted)');
    expect(card?.classList.contains('doc-outdated'), 'the tied thread draws marked outdated').toBe(
      true,
    );
    expect(card?.textContent, 'and names the drift in words').toContain('outdated');
  });

  /** The rendered document with a composer open, through axe: every block
   *  target carries its own name, and the field is labelled. */
  it('draws the comment affordance with no axe violations', async () => {
    drawReviewable();
    blockTarget('line two').click();
    flushSync();

    const found = await violationsOf(document.body.innerHTML);

    expect(found.map((violation) => violation.id)).toEqual([]);
  });

  /** A second hand-off moves the viewer; the first document's unsent
   *  comments wait in their scope. This is case 5's draft half, at the
   *  viewer's own level. */
  it('keeps a draft when the viewer leaves the document and comes back', async () => {
    const page = drawReviewable();
    blockTarget('line three').click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'unsent';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();
    expect(page.sent).toHaveLength(1);

    // Away and back: the route rebuilds the page, and the scope's drafts
    // are the module map's, not the component's.
    if (app !== null) await unmount(app);
    app = null;
    document.body.innerHTML = '';
    drawReviewable();

    expect(document.querySelector('.doc-draft')?.textContent).toContain('unsent');
  });
});

/**
 * The two answers a parked hand-off takes: approve, or send feedback.
 * Each draws idle, sending and its refusal in place, and the one feedback
 * box reaches the agent verbatim with whichever one is chosen. Neither
 * leaves the call answered until the review has landed.
 */
describe('the hand-off answers', () => {
  const feedbackBox = (): HTMLTextAreaElement => {
    const found = document.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder="feedback on the document..."]',
    );
    if (found === null) throw new Error('no feedback box');
    return found;
  };

  it('sends feedback with its words verbatim and draws sending, then sent back', async () => {
    const page = drawReviewable();

    expect(feedbackBox().getAttribute('aria-label'), 'the feedback box is named').toBe(
      'feedback on the document',
    );
    feedbackBox().value = 'the second paragraph is stale';
    feedbackBox().dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    buttonByText('send feedback').click();
    flushSync();
    expect(
      buttonByText('sending...'),
      'the press is drawn while the answer is in flight',
    ).toBeDefined();

    await vi.waitFor(() => {
      expect(
        document.querySelector('.doc-left')?.textContent,
        'the full finish line names the agent',
      ).toBe('sent back - the agent has it.');
    });
    const answered = (page.sent as Record<string, Record<string, unknown>>[]).find(
      (command) => 'answer_document_hand_off' in command,
    )?.['answer_document_hand_off'] as
      { answer?: { feedback?: { review_id: string | null; note: string } } } | undefined;
    expect(answered?.answer?.feedback).toEqual({
      review_id: null,
      note: 'the second paragraph is stale',
    });
  });

  /** **Approval carries its note too**, and the review with it. */
  it('sends approval with its note verbatim and the review', async () => {
    const page = drawReviewable();

    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'a note to file';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    feedbackBox().value = 'the measure is clear now';
    feedbackBox().dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    page.submitAnswer = { body: { id: 'r9', number: 4, summary: null, created_at: 'x' } };
    buttonByText('Approve').click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.doc-left')?.textContent,
        'the full finish line names the review and the agent',
      ).toBe('approved - review left (R4) - the agent has it.');
    });
    const answered = (page.sent as Record<string, Record<string, unknown>>[]).find(
      (command) => 'answer_document_hand_off' in command,
    )?.['answer_document_hand_off'] as
      { answer?: { approve?: { review_id: string | null; note: string } } } | undefined;
    expect(answered?.answer?.approve).toEqual({
      review_id: 'r9',
      note: 'the measure is clear now',
    });
  });

  /** **A refused answer keeps the review it already filed.** The drafts are
   *  gone with the filing, so a retry must answer with the same review id
   *  rather than telling the agent a review exists with no id. */
  it('keeps the filed review id across a refused answer', async () => {
    const page = drawReviewable();

    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'a note to file';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    page.submitAnswer = { body: { id: 'r9', number: 4, summary: null, created_at: 'x' } };
    page.answerReject = 'the call is gone';
    buttonByText('Approve').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain('the call is gone');
    });

    buttonByText('Approve').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.doc-left')?.textContent).toContain('approved');
    });
    const answers = (page.sent as Record<string, Record<string, unknown>>[])
      .filter((command) => 'answer_document_hand_off' in command)
      .map(
        (command) =>
          (
            command['answer_document_hand_off'] as {
              answer: { approve: { review_id: string | null } };
            }
          ).answer.approve.review_id,
      );
    expect(answers, 'both presses name the review the first one filed').toEqual(['r9', 'r9']);
  });

  /** **A refused seat read is not the ask leaving.** The wire goes null on
   *  the refusal; the parked ask's filed review must survive it so the fresh
   *  read re-delivers the ask with its review still on record and the Approve
   *  retry answers with that review rather than a null id. */
  it('keeps the filed review across a refused seat read', async () => {
    const id = 'h-refused-read';
    const page = drawReviewable(undefined, id);
    try {
      noteFiledReview(id, { reviewId: 'r9', number: 4 });
      expect(filedReviewFor(id), 'precondition: the review is on record').not.toBeNull();

      push({ wire: null, refused: 'the seat could not be read' });
      flushSync();
      expect(filedReviewFor(id), 'the refused read forgot the still-parked ask').not.toBeNull();

      pushAsk(id);
      flushSync();
      expect(filedReviewFor(id), 'the fresh ask lost its filed review').not.toBeNull();

      page.submitAnswer = { body: { id: 'r9', number: 4, summary: null, created_at: 'x' } };
      buttonByText('Approve').click();
      await vi.waitFor(() => {
        expect(
          (page.sent as Record<string, Record<string, unknown>>[]).some(
            (command) => 'answer_document_hand_off' in command,
          ),
          'the deck answered',
        ).toBe(true);
      });
      const answered = (page.sent as Record<string, Record<string, unknown>>[]).find(
        (command) => 'answer_document_hand_off' in command,
      )?.['answer_document_hand_off'];
      expect(answered, 'the retry names the review filed before the refusal').toEqual({
        key: SLOT,
        id,
        answer: { approve: { review_id: 'r9', note: null } },
      });
    } finally {
      forgetFiledReview(id);
    }
  });

  /** **A route hand-off change during a refused seat read does not forget the
   *  still-parked ask's review.** The refusal publishes a null wire, so the
   *  pending list is unreadable; the ask is unknown rather than gone, and the
   *  fresh record re-delivers it with the review still on record so the deck's
   *  Approve retry names it. */
  it('keeps the filed review when the route handoff changes during a refused seat read', async () => {
    const id = 'h-refuse-route';
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: id,
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk(id);
    noteFiledReview(id, { reviewId: 'r9', number: 4 });
    expect(filedReviewFor(id), 'precondition: the review is on record').not.toBeNull();
    try {
      push({ wire: null, refused: 'the seat could not be read' });
      flushSync();
      props.handoff = null;
      flushSync();
      expect(
        filedReviewFor(id),
        'a route change during a refused read forgot the still-parked ask',
      ).not.toBeNull();

      props.handoff = id;
      pushAsk(id);
      flushSync();
      page.submitAnswer = { body: { id: 'r9', number: 4, summary: null, created_at: 'x' } };
      buttonByText('Approve').click();
      await vi.waitFor(() => {
        expect(
          (page.sent as Record<string, Record<string, unknown>>[]).some(
            (command) => 'answer_document_hand_off' in command,
          ),
          'the deck answered',
        ).toBe(true);
      });
      const answered = (page.sent as Record<string, Record<string, unknown>>[]).find(
        (command) => 'answer_document_hand_off' in command,
      )?.['answer_document_hand_off'];
      expect(answered, 'the retry names the review filed before the refusal').toEqual({
        key: SLOT,
        id,
        answer: { approve: { review_id: 'r9', note: null } },
      });
    } finally {
      forgetFiledReview(id);
    }
  });

  /** **A remounted viewer names the review its first mount filed.** The map
   *  is the only memory of a filing whose answer was refused, so a fresh
   *  mount with no drafts answers with that review rather than a null id. */
  it('remembers the filed review across a viewer remount for the same parked ask', async () => {
    const first = drawReviewable(undefined, 'h-viewer-remount');

    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'a note to file';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    first.submitAnswer = { body: { id: 'r9', number: 4, summary: null, created_at: 'x' } };
    first.answerReject = 'the call is gone';
    try {
      buttonByText('Approve').click();
      await vi.waitFor(() => {
        expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain(
          'the call is gone',
        );
      });
      expect(draftsFor(docScope(PATH)), 'the filing cleared the drafts').toEqual([]);
      expect(filedReviewFor('h-viewer-remount')?.reviewId, 'the filing recorded its review').toBe(
        'r9',
      );

      if (app !== null) await unmount(app);
      app = null;
      document.body.innerHTML = '';

      const second = drawReviewable(undefined, 'h-viewer-remount');
      buttonByText('Approve').click();
      await vi.waitFor(() => {
        expect(
          (second.sent as Record<string, Record<string, unknown>>[]).some(
            (command) => 'answer_document_hand_off' in command,
          ),
          'the remounted deck answers',
        ).toBe(true);
      });
      const answered = (second.sent as Record<string, Record<string, unknown>>[]).find(
        (command) => 'answer_document_hand_off' in command,
      )?.['answer_document_hand_off'];
      expect(answered, 'the remounted answer names the map review').toEqual({
        key: SLOT,
        id: 'h-viewer-remount',
        answer: { approve: { review_id: 'r9', note: null } },
      });
      expect(
        (second.sent as Record<string, Record<string, unknown>>[]).some(
          (command) => 'submit_review' in command,
        ),
        'the remounted deck files nothing again',
      ).toBe(false);
    } finally {
      forgetFiledReview('h-viewer-remount');
    }
  });

  /** **A filing that lands after the ask moved still records its review.** The
   *  press aimed at the hand-off the route named before its ask parked; the
   *  deck reset bumped the ask's generation, yet the review it filed is
   *  remembered under that id for the deck's answer. */
  it('records the filed review when the filing lands after the ask moves', async () => {
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-moved-review',
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    push({ wire: { composer: DICTATE_IDLE, pending_asks: [] }, refused: null });
    flushSync();

    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'a note to file';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    let release: () => void = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    let heldDone: Promise<unknown> = Promise.resolve();
    const send = page.connection.dispatch.bind(page.connection);
    page.connection.dispatch = (command, seat) => {
      if (typeof command === 'object' && command !== null && 'submit_review' in command) {
        heldDone = held.then(() => send(command, seat));
        return heldDone;
      }
      return send(command, seat);
    };
    page.submitAnswer = { body: { id: 'r9', number: 4 } };

    try {
      buttonByText('done (1)').click();
      flushSync();

      // The ask the route was opened for parks while the filing is in flight:
      // the deck reset bumps the ask's generation.
      pendingAsks = [documentAsk('h-moved-review')];
      push({ wire: { composer: DICTATE_IDLE, pending_asks: pendingAsks }, refused: null });
      flushSync();

      release();
      await heldDone;
      await vi.waitFor(() => {
        expect(
          filedReviewFor('h-moved-review')?.reviewId,
          'the filing recorded its review under the captured ask',
        ).toBe('r9');
      });
    } finally {
      forgetFiledReview('h-moved-review');
    }
  });

  /** **A new parked ask starts with no answer state.** A refused answer
   *  leaves the previous round's refusal and filed review behind; the next
   *  ask parked in the same viewer must draw neither sentence nor review. */
  it('resets the answer state when a new ask parks after a refused answer', async () => {
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');

    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'a note to file';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    page.submitAnswer = { body: { id: 'r9', number: 4, summary: null, created_at: 'x' } };
    page.answerReject = 'the call is gone';
    buttonByText('Approve').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain('the call is gone');
    });

    props.handoff = 'h-2';
    pushAsk('h-2', 'a second look at the plan');
    flushSync();

    expect(
      document.querySelector('.hf-ask .hf-line'),
      "the new ask draws no sentence from the old one's refusal",
    ).toBeNull();

    buttonByText('Approve').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.doc-left')?.textContent).toContain('approved');
    });
    const answered = (page.sent as Record<string, Record<string, unknown>>[])
      .filter((command) => 'answer_document_hand_off' in command)
      .map(
        (command) =>
          command['answer_document_hand_off'] as {
            id?: unknown;
            answer?: { approve?: { review_id: unknown } };
          },
      )
      .at(-1);
    expect(answered?.id, 'the new ask is answered').toBe('h-2');
    expect(
      answered?.answer?.approve?.review_id,
      "the new ask carries none of the old round's review",
    ).toBeNull();
  });

  /** **A new ask's deck is live the moment it parks.** An answer still
   *  crossing for the old ask has its state reset, so the new ask's answers
   *  can be pressed at once - and the old press draws no confirmation over it. */
  it('keeps a new ask answerable when it parks during an answer', async () => {
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');

    let release: () => void = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    let crossed: () => void = () => {};
    const crossing = new Promise<void>((resolve) => {
      crossed = resolve;
    });
    const send = page.connection.dispatch.bind(page.connection);
    page.connection.dispatch = (command, seat) => {
      if (
        typeof command === 'object' &&
        command !== null &&
        'answer_document_hand_off' in command
      ) {
        crossed();
        return held.then(() => send(command, seat));
      }
      return send(command, seat);
    };

    buttonByText('Approve').click();
    await crossing;
    flushSync();
    expect(
      buttonByText('approving...').disabled,
      'the approval holds the deck while it crosses',
    ).toBe(true);

    props.handoff = 'h-2';
    pushAsk('h-2', 'a second look at the plan');
    flushSync();

    expect(buttonByText('Approve').disabled, "the new ask's answers are live").toBe(false);
    expect(buttonByText('Not now').disabled, 'including its Not now').toBe(false);

    release();
    await vi.waitFor(() => {
      expect(
        (page.sent as Record<string, Record<string, unknown>>[]).some(
          (command) => 'answer_document_hand_off' in command,
        ),
      ).toBe(true);
    });
    flushSync();
    expect(document.querySelector('.doc-left'), 'the old answer draws no confirmation').toBeNull();
    expect(buttonByText('Approve').disabled, "and the new ask's deck stays live").toBe(false);
    const answers = (page.sent as Record<string, Record<string, unknown>>[])
      .filter((command) => 'answer_document_hand_off' in command)
      .map((command) => (command['answer_document_hand_off'] as { id?: unknown }).id);
    expect(answers, 'only the ask the press was for is answered').toEqual(['h-1']);
  });

  /** **A new ask takes the Not now beat with it.** The beat the old ask was
   *  leaving on is cut: the new ask's answers are live and the old beat
   *  cannot walk off the new ask. */
  it('cancels the Not now beat when a new ask parks', async () => {
    currentRoute.set({ name: 'doc', slot: SLOT, path: PATH, reviewable: true });
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      buttonByText('Not now').click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      expect(buttonByText('Not now').disabled, 'the Not now press holds the answers').toBe(true);

      // Part of the old ask's beat has already run when the new one parks.
      await vi.advanceTimersByTimeAsync(300);
      flushSync();
      props.handoff = 'h-2';
      pushAsk('h-2', 'a second look at the plan');
      flushSync();
      expect(buttonByText('Approve').disabled, "the new ask's answers are live").toBe(false);
      expect(buttonByText('Not now').disabled, 'including its Not now').toBe(false);

      // The new ask's own Not now starts a beat of its own; the old ask's
      // beat must not fire inside it and walk the page away early.
      buttonByText('Not now').click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      expect(buttonByText('Not now').disabled, "the new ask's Not now holds its beat").toBe(true);
      await vi.advanceTimersByTimeAsync(1000);
      flushSync();
      expect(get(currentRoute), 'the old beat does not walk off the new ask').toMatchObject({
        name: 'doc',
      });
      expect(buttonByText('Not now'), "the new ask's deck is still drawn").toBeDefined();
      await vi.advanceTimersByTimeAsync(300);
      flushSync();
      expect(get(currentRoute), "the new ask's own beat still leaves").toEqual({
        name: 'session',
        slot: SLOT,
      });
    } finally {
      vi.useRealTimers();
    }
  });

  /** **A continuation from the old ask never answers the new one, while the
   *  filing the old press already sealed still lands.** An answer still
   *  crossing when a new ask parks in the same viewer must not resume and
   *  send the old outcome, note and review under the new ask's id - but the
   *  drafts went with the review the store holds, so the new ask's press
   *  files nothing a second time. */
  it('drops an answer continuation when a new ask parks', async () => {
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');

    // Hold ask A's review submit, so its continuation is still crossing when
    // ask B parks in the same viewer.
    let release: () => void = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    let heldDone: Promise<unknown> = Promise.resolve();
    const send = page.connection.dispatch.bind(page.connection);
    page.connection.dispatch = (command, seat) => {
      if (typeof command === 'object' && command !== null && 'submit_review' in command) {
        heldDone = held.then(() => send(command, seat));
        return heldDone;
      }
      return send(command, seat);
    };

    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'a note to file';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    page.submitAnswer = { body: { id: 'r9', number: 4, summary: null, created_at: 'x' } };
    buttonByText('Approve').click();
    flushSync();

    props.handoff = 'h-2';
    pushAsk('h-2', 'a second look at the plan');
    flushSync();
    release();
    await heldDone;
    await vi.waitFor(() => {
      expect(
        (page.sent as Record<string, Record<string, unknown>>[]).some(
          (command) => 'prompt_under' in command,
        ),
      ).toBe(true);
    });
    flushSync();

    const answers = (page.sent as Record<string, Record<string, unknown>>[])
      .filter((command) => 'answer_document_hand_off' in command)
      .map((command) => command['answer_document_hand_off']);
    expect(answers, "ask A's continuation answers nobody").toEqual([]);
    expect(draftsFor(docScope(PATH)), 'the filed drafts went with the sealed review').toEqual([]);
    expect(document.querySelector('.doc-draft'), 'and no draft row is left').toBeNull();
    const nudges = (page.sent as Record<string, Record<string, unknown>>[]).filter(
      (command) => 'prompt_under' in command,
    );
    expect(nudges, 'the review-ready line still leaves for the filed review').toHaveLength(1);
    expect(buttonByText('Approve').disabled, "the new ask's answers are live").toBe(false);
    expect(buttonByText('Not now').disabled, 'and its other answer too').toBe(false);

    // The new ask's own press answers the new ask, not the one that was left,
    // and files nothing again: there is no second review to mint.
    buttonByText('Approve').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.doc-left')?.textContent).toContain('approved');
    });
    const submits = (page.sent as Record<string, Record<string, unknown>>[]).filter(
      (command) => 'submit_review' in command,
    );
    expect(submits, 'the new ask submits no second review').toHaveLength(1);
    const fresh = (page.sent as Record<string, Record<string, unknown>>[])
      .filter((command) => 'answer_document_hand_off' in command)
      .map(
        (command) =>
          command['answer_document_hand_off'] as {
            id?: unknown;
            answer?: { approve?: { review_id: unknown } };
          },
      );
    expect(fresh).toHaveLength(1);
    expect(fresh[0]?.id, 'the new ask is the one answered').toBe('h-2');
    expect(
      fresh[0]?.answer?.approve?.review_id,
      "and the new ask's press filed nothing",
    ).toBeNull();
  });

  /** **A pending answer beat belongs to the ask it was pressed for.** The
   *  route can hand the viewer another hand-off id whose ask has not parked
   *  yet, so no new deck resets the beat; the old beat must not walk the
   *  reader off the new hand-off route. */
  it('keeps the answer beat from leaving when the route hands another hand-off', async () => {
    currentRoute.set({ name: 'doc', slot: SLOT, path: PATH, reviewable: true });
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      buttonByText('Approve').click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      expect(
        document.querySelector('.doc-left'),
        'the confirmation beat is running',
      ).not.toBeNull();

      // The next hand-off is handed to the viewer before its ask parks.
      props.handoff = 'h-2';
      flushSync();
      await vi.advanceTimersByTimeAsync(1400);
      flushSync();
      expect(get(currentRoute), 'the old beat does not walk off the new route').toMatchObject({
        name: 'doc',
      });
    } finally {
      vi.useRealTimers();
    }
  });

  /** **A refused filing from the old ask never draws over the new deck.**
   *  The old press's submit can reject after another ask parked; the new
   *  ask's deck stands with no refusal from the ask that left, and the
   *  unfiled draft is kept to file again. */
  it('draws no old filing refusal over a new ask parked during the submit', async () => {
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');

    // Hold ask A's review submit, then reject it once ask B has parked.
    let rejectSubmit: (why: Error) => void = () => {};
    const held = new Promise<never>((_resolve, reject) => {
      rejectSubmit = reject;
    });
    const send = page.connection.dispatch.bind(page.connection);
    page.connection.dispatch = (command, seat) => {
      if (typeof command === 'object' && command !== null && 'submit_review' in command) {
        return held;
      }
      return send(command, seat);
    };

    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      blockTarget('line two').click();
      flushSync();
      const box = document.querySelector('textarea');
      if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
      box.value = 'a note to file';
      box.dispatchEvent(new Event('input', { bubbles: true }));
      flushSync();
      buttonByText('comment').click();
      flushSync();

      buttonByText('Approve').click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();

      props.handoff = 'h-2';
      pushAsk('h-2', 'a second look at the plan');
      flushSync();

      rejectSubmit(new Error('the store is not open'));
      await vi.advanceTimersByTimeAsync(0);
      flushSync();

      expect(
        document.querySelector('.hf-ask .hf-line'),
        "the new deck draws none of the old ask's refusal",
      ).toBeNull();
      expect(document.body.textContent, 'the old refusal is nowhere on the page').not.toContain(
        'the store is not open',
      );
      expect(buttonByText('Approve').disabled, "the new ask's answers are live").toBe(false);
      expect(document.querySelector('.doc-draft'), 'the unfiled draft is kept').not.toBeNull();
      const answered = (page.sent as Record<string, Record<string, unknown>>[]).filter(
        (command) => 'answer_document_hand_off' in command,
      );
      expect(answered, 'the old press answers nothing').toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  /** **A moved filing's refusal answer never draws over the new deck.** The
   *  review submit can resolve with a refusal sentence or with no review at
   *  all after another ask parked; the new ask's deck stands with neither
   *  line and the old press answers nothing. */
  it.each([
    ['a refusal sentence', 'the store refused the review'],
    ['null', null],
  ])(
    'draws no old filing refusal over a new ask when the submit resolves %s',
    async (_label, body) => {
      const page = fakeDoc({
        kind: 'landed',
        document_kind: 'markdown',
        bytes: enc('# hi\nline two\nline three'),
        reviewable: true,
        content_hash: '42',
      });
      const props = boxed({
        slot: SLOT,
        path: PATH,
        reviewable: true,
        handoff: 'h-1',
        connection: page.connection,
      });
      app = mount(Document, { target: document.body, props });
      flushSync();
      pushAsk('h-1');

      // Hold ask A's review submit, so it resolves after ask B parks.
      let release: () => void = () => {};
      const held = new Promise<void>((resolve) => {
        release = resolve;
      });
      let heldDone: Promise<unknown> = Promise.resolve();
      const send = page.connection.dispatch.bind(page.connection);
      page.connection.dispatch = (command, seat) => {
        if (typeof command === 'object' && command !== null && 'submit_review' in command) {
          heldDone = held.then(() => send(command, seat));
          return heldDone;
        }
        return send(command, seat);
      };

      vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
      try {
        blockTarget('line two').click();
        flushSync();
        const box = document.querySelector('textarea');
        if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
        box.value = 'a note to file';
        box.dispatchEvent(new Event('input', { bubbles: true }));
        flushSync();
        buttonByText('comment').click();
        flushSync();

        page.submitAnswer = { body };
        buttonByText('Approve').click();
        flushSync();

        props.handoff = 'h-2';
        pushAsk('h-2', 'a second look at the plan');
        flushSync();

        release();
        await heldDone;
        // The async timer advance drains the microtasks the component's wrapped await defers, so the absence assertion is not vacuous.
        await vi.advanceTimersByTimeAsync(0);
        flushSync();

        const submits = (page.sent as Record<string, Record<string, unknown>>[]).filter(
          (command) => 'submit_review' in command,
        );
        expect(submits, 'the held promise belonged to a real submit_review dispatch').toHaveLength(
          1,
        );
        expect(
          document.querySelector('.hf-ask .hf-line'),
          "the new deck draws none of the old filing's refusal",
        ).toBeNull();
        expect(document.body.textContent, 'the old refusal is nowhere on the page').not.toContain(
          typeof body === 'string' ? body : 'the review could not be filed',
        );
        expect(buttonByText('Approve').disabled, "the new ask's answers are live").toBe(false);
        const answered = (page.sent as Record<string, Record<string, unknown>>[]).filter(
          (command) => 'answer_document_hand_off' in command,
        );
        expect(answered, 'the old press answers nothing').toEqual([]);
      } finally {
        vi.useRealTimers();
      }
    },
  );

  /** **A moved filing's review-ready nudge belongs to the seat the press
   *  started on.** The submit crosses after the route hands the viewer
   *  another seat and ask; the nudge that leaves for the filed review still
   *  addresses the pressed seat, not the one on screen now. */
  it('sends the moved review nudge to the pressed seat', async () => {
    const SLOT2 = { ...SLOT, label: 'reviewer' };
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');

    // Hold ask A's review submit, recording the seat every dispatch rides.
    const calls: { command: unknown; seat: unknown }[] = [];
    let release: () => void = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    let heldDone: Promise<unknown> = Promise.resolve();
    const send = page.connection.dispatch.bind(page.connection);
    page.connection.dispatch = (command, seat) => {
      calls.push({ command, seat });
      if (typeof command === 'object' && command !== null && 'submit_review' in command) {
        heldDone = held.then(() => send(command, seat));
        return heldDone;
      }
      return send(command, seat);
    };

    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'a note to file';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    page.submitAnswer = { body: { id: 'r1', number: 1, summary: null, created_at: 'x' } };
    buttonByText('Approve').click();
    flushSync();

    props.slot = SLOT2;
    props.handoff = 'h-2';
    pushAsk('h-2');
    flushSync();

    release();
    await heldDone;
    await vi.waitFor(() => {
      expect(
        (page.sent as Record<string, Record<string, unknown>>[]).some(
          (command) => 'prompt_under' in command,
        ),
      ).toBe(true);
    });
    flushSync();

    const nudged = calls.find(
      (call) =>
        typeof call.command === 'object' && call.command !== null && 'prompt_under' in call.command,
    );
    const nudge = nudged?.command as { prompt_under?: { key?: unknown } } | undefined;
    expect(
      nudge?.prompt_under?.key,
      'the nudge addresses the pressed seat, not the new one',
    ).toEqual(SLOT);
    expect(nudge?.prompt_under?.key, 'and never the seat now on screen').not.toEqual(SLOT2);
    expect(nudged?.seat, 'the dispatch seat is the pressed seat too').toEqual(SLOT);
    expect(nudged?.seat, 'and not the seat now on screen').not.toEqual(SLOT2);
  });

  /** **An old submit landing does not clear the review a newer ask filed.**
   *  Ask A's held filing resolves after ask B filed its own review and had
   *  its answer refused; ask B's retry still names the review it filed. */
  it("keeps a newer ask's filed review when an old submit lands", async () => {
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');

    // Hold ask A's review submit, so it resolves after ask B has filed and
    // had its answer refused.
    let release: () => void = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    let heldDone: Promise<unknown> = Promise.resolve();
    let submits = 0;
    const send = page.connection.dispatch.bind(page.connection);
    page.connection.dispatch = (command, seat) => {
      if (typeof command === 'object' && command !== null && 'submit_review' in command) {
        submits += 1;
        if (submits === 1) {
          heldDone = held.then(() => send(command, seat));
          return heldDone;
        }
      }
      return send(command, seat);
    };

    blockTarget('line two').click();
    flushSync();
    const first = document.querySelector('textarea');
    if (!(first instanceof HTMLTextAreaElement)) throw new Error('no composer');
    first.value = 'a note to file';
    first.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    buttonByText('Approve').click();
    flushSync();

    props.handoff = 'h-2';
    pushAsk('h-2', 'a second look at the plan');
    flushSync();

    blockTarget('line two').click();
    flushSync();
    const second = document.querySelector('textarea');
    if (!(second instanceof HTMLTextAreaElement)) throw new Error('no composer');
    second.value = 'the second note';
    second.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    page.submitAnswer = { body: { id: 'r2', number: 2, summary: null, created_at: 'x' } };
    page.answerRefusal = 'the call is gone';
    buttonByText('Approve').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain('the call is gone');
    });
    flushSync();

    page.submitAnswer = { body: { id: 'r1', number: 1, summary: null, created_at: 'x' } };
    release();
    await heldDone;
    await vi.waitFor(() => {
      expect(
        (page.sent as Record<string, Record<string, unknown>>[]).some((command) => {
          const nudge = command['prompt_under'] as { text?: unknown } | undefined;
          return typeof nudge?.text === 'string' && nudge.text.includes('Review #1');
        }),
        'the moved filing lands and announces Review #1',
      ).toBe(true);
    });
    flushSync();

    buttonByText('Approve').click();
    await vi.waitFor(() => {
      expect(
        (page.sent as Record<string, Record<string, unknown>>[]).filter(
          (command) => 'answer_document_hand_off' in command,
        ),
      ).toHaveLength(2);
    });
    const answers = (page.sent as Record<string, Record<string, unknown>>[])
      .filter((command) => 'answer_document_hand_off' in command)
      .map(
        (command) =>
          command['answer_document_hand_off'] as {
            id?: unknown;
            answer?: { approve?: { review_id?: unknown } };
          },
      );
    expect(
      answers.map((answer) => answer.id),
      'the newer ask is the only one answered',
    ).toEqual(['h-2', 'h-2']);
    expect(
      answers[1]?.answer?.approve?.review_id,
      'the retry names the review the newer ask filed',
    ).toBe('r2');
  });

  /** **A press on the new ask joins the filing the old ask already put on
   *  the wire.** The drafts are module-wide, so an ask change mid-filing
   *  leaves the first press's submit in flight with the drafts still held;
   *  the new ask's Approve answers with the review that filing lands instead
   *  of filing the same drafts a second time. */
  it('answers the new ask with the filed review when the first filing is held', async () => {
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');

    // Hold ask A's review submit, so ask B's Approve presses before it lands.
    let release: () => void = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    let heldDone: Promise<unknown> = Promise.resolve();
    const send = page.connection.dispatch.bind(page.connection);
    page.connection.dispatch = (command, seat) => {
      if (typeof command === 'object' && command !== null && 'submit_review' in command) {
        heldDone = held.then(() => send(command, seat));
        return heldDone;
      }
      return send(command, seat);
    };

    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'a note to file';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();
    const draftId = draftsFor(docScope(PATH))[0]?.id;
    if (draftId === undefined) throw new Error('the draft is not held');

    page.submitAnswer = { body: { id: 'r9', number: 4, summary: null, created_at: 'x' } };
    buttonByText('Approve').click();
    flushSync();

    props.handoff = 'h-2';
    pushAsk('h-2', 'a second look');
    flushSync();
    buttonByText('Approve').click();
    flushSync();

    release();
    await heldDone;
    await vi.waitFor(() => {
      expect(
        (page.sent as Record<string, Record<string, unknown>>[]).some(
          (command) => 'answer_document_hand_off' in command,
        ),
      ).toBe(true);
    });
    flushSync();

    const sent = page.sent as Record<string, Record<string, unknown>>[];
    const submits = sent.filter((command) => 'submit_review' in command);
    expect(submits, 'one submit_review').toHaveLength(1);
    expect(submits[0]?.['submit_review']).toEqual({
      project: SLOT.project,
      branch: `doc:${PATH}`,
      summary: null,
      thread_ids: [draftId],
      origin: SLOT,
    });
    const nudges = sent.filter((command) => 'prompt_under' in command);
    expect(nudges, 'one prompt_under').toHaveLength(1);
    const answers = sent
      .filter((command) => 'answer_document_hand_off' in command)
      .map((command) => command['answer_document_hand_off']);
    expect(answers).toEqual([
      { key: SLOT, id: 'h-2', answer: { approve: { review_id: 'r9', note: null } } },
    ]);
    expect(draftsFor(docScope(PATH)), 'the filed drafts cleared').toEqual([]);
  });

  /** **A retry answers with the review its ask already knows while another
   *  ask's filing holds the scope's other draft.** Joining that foreign
   *  round would overwrite the ask's review with a round naming the held
   *  draft, or draw a refusal the ask never met. */
  it("keeps the known review when a retry meets another ask's held filing", async () => {
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');

    // Hold ask h-1's review submit: it resolves only at the end of the test.
    let release: () => void = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    let heldDone: Promise<unknown> = Promise.resolve();
    let submits = 0;
    const submittedIds: unknown[][] = [];
    const send = page.connection.dispatch.bind(page.connection);
    page.connection.dispatch = (command, seat) => {
      if (typeof command === 'object' && command !== null && 'submit_review' in command) {
        submits += 1;
        const asked = (command as { submit_review?: { thread_ids?: unknown[] } }).submit_review;
        if (asked?.thread_ids !== undefined) submittedIds.push(asked.thread_ids);
        if (submits === 1) {
          heldDone = held.then(() => send(command, seat));
          return heldDone;
        }
      }
      return send(command, seat);
    };

    // Draft a: ask h-1's Approve holds it on the wire.
    blockTarget('line two').click();
    flushSync();
    const first = document.querySelector('textarea');
    if (!(first instanceof HTMLTextAreaElement)) throw new Error('no composer');
    first.value = 'the first note';
    first.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();
    const draftA = draftsFor(docScope(PATH))[0]?.id;
    if (draftA === undefined) throw new Error('the first draft is not held');

    buttonByText('Approve').click();
    flushSync();

    // A second ask parks; its draft b files as r2 and its answer is refused.
    props.handoff = 'h-2';
    pushAsk('h-2', 'a second look');
    flushSync();

    blockTarget('line two').click();
    flushSync();
    const second = document.querySelector('textarea');
    if (!(second instanceof HTMLTextAreaElement)) throw new Error('no composer');
    second.value = 'the second note';
    second.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();
    const draftB = draftsFor(docScope(PATH)).find((draft) => draft.id !== draftA)?.id;
    if (draftB === undefined) throw new Error('the second draft is not held');

    page.submitAnswer = { body: { id: 'r2', number: 2, summary: null, created_at: 'x' } };
    page.answerRefusal = 'the call is gone';
    buttonByText('Approve').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain('the call is gone');
    });
    flushSync();
    expect(filedReviewFor('h-2')?.reviewId, 'the newer ask recorded its review').toBe('r2');
    expect(
      draftsFor(docScope(PATH)).map((draft) => draft.id),
      "only h-2's draft cleared; h-1's stays held",
    ).toEqual([draftA]);

    // The retry answers with r2 without joining h-1's held filing.
    page.submitAnswer = { body: { id: 'r1', number: 1, summary: null, created_at: 'x' } };
    buttonByText('Approve').click();
    flushSync();
    release();
    await heldDone;

    await vi.waitFor(() => {
      expect(
        (page.sent as Record<string, Record<string, unknown>>[]).filter(
          (command) => 'answer_document_hand_off' in command,
        ),
        'both h-2 answers left',
      ).toHaveLength(2);
    });
    flushSync();

    const sent = page.sent as Record<string, Record<string, unknown>>[];
    expect(submittedIds, 'two submits, one per draft').toEqual([[draftA], [draftB]]);
    expect(
      sent.filter((command) => 'submit_review' in command),
      'no third submit was sent',
    ).toHaveLength(2);
    const answers = sent
      .filter((command) => 'answer_document_hand_off' in command)
      .map(
        (command) =>
          command['answer_document_hand_off'] as {
            id?: unknown;
            answer?: { approve?: { review_id?: unknown } };
          },
      );
    expect(
      answers.map((answer) => answer.id),
      'no h-1 answer left',
    ).toEqual(['h-2', 'h-2']);
    expect(
      answers.map((answer) => answer.answer?.approve?.review_id),
      'both h-2 answers carry the review h-2 filed',
    ).toEqual(['r2', 'r2']);
    expect(draftsFor(docScope(PATH)), 'both drafts cleared at the end').toEqual([]);
  });

  /** **A Done press that crosses a park keeps its leave from the new ask.**
   *  With nothing to file the Done press still yields once before joining
   *  its beat; an ask parking in that gap keeps its deck and draws no old
   *  finish line. */
  it('drops a Done press when a new ask parks before its leave', async () => {
    currentRoute.set({ name: 'doc', slot: SLOT, path: PATH, reviewable: false });
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: PATH,
      reviewable: false,
      handoff: null as string | null,
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();

    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      buttonByText('done').click();
      // The ask parks before the Done press's awaited filing resumes.
      props.handoff = 'h-2';
      pushAsk('h-2', 'a second look at the plan');
      await vi.advanceTimersByTimeAsync(0);
      flushSync();

      expect(document.querySelector('.doc-left'), 'the old done draws no finish line').toBeNull();
      expect(document.querySelector('.hf-ask'), 'the new ask deck is drawn').not.toBeNull();
      expect(buttonByText('Approve').disabled, "the new ask's answers are live").toBe(false);
      await vi.advanceTimersByTimeAsync(1400);
      flushSync();
      expect(get(currentRoute), 'the old done does not walk off the new ask').toMatchObject({
        name: 'doc',
      });
    } finally {
      vi.useRealTimers();
    }
  });

  /** **A stale answer is refused where it was pressed.** The answer command
   *  is fire-and-forget, so the socket's own error frame is what says the
   *  call was gone; the page must draw it and stay rather than leave as
   *  though the answer had landed. */
  it('draws a socket-refused answer and stays on the viewer', async () => {
    // The route is the harness's marker: the page only ever moves it on a
    // successful answer, so a stale 'session' left by an earlier test is not
    // this page's doing.
    currentRoute.set({ name: 'doc', slot: SLOT, path: PATH, reviewable: true });
    const page = drawReviewable();
    page.answerRefusal = 'that document hand-off is no longer waiting';

    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      buttonByText('Approve').click();
      await vi.waitFor(() => {
        expect(
          document.querySelector('.hf-ask .hf-line')?.textContent,
          'the refusal draws where the answer was pressed',
        ).toContain('no longer waiting');
      });

      await vi.advanceTimersByTimeAsync(1400);
      flushSync();
      expect(get(currentRoute), 'the viewer stays where the refusal was drawn').toMatchObject({
        name: 'doc',
      });
    } finally {
      vi.useRealTimers();
    }
  });

  /** **A refusal that lands after the write resolved still draws.** The
   *  answer command is fire-and-forget, so its dispatch resolves before the
   *  socket's error frame arrives; the confirmation beat must keep listening
   *  and withdraw the confirmation when the frame says the call refused. */
  it('draws a socket refusal that lands after the answer beat starts', async () => {
    currentRoute.set({ name: 'doc', slot: SLOT, path: PATH, reviewable: true });
    const page = drawReviewable();
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      buttonByText('Approve').click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      expect(document.querySelector('.doc-left'), 'the confirmation beat starts').not.toBeNull();
      page.emit({
        kind: 'error',
        what: 'respond_document_hand_off',
        why: 'that document hand-off is no longer waiting',
        seat: SLOT,
      });
      flushSync();

      expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain(
        'no longer waiting',
      );
      expect(document.querySelector('.doc-left'), 'the confirmation is withdrawn').toBeNull();
      expect(buttonByText('Approve'), 'the deck draws the parked ask again').toBeDefined();
      await vi.advanceTimersByTimeAsync(1400);
      flushSync();
      expect(get(currentRoute), 'the viewer stays on the refusal').toMatchObject({ name: 'doc' });
    } finally {
      vi.useRealTimers();
    }
  });

  /** **Not now waits while an approval is in flight.** Filing the drafts is
   *  an awaited review submit; Not now meanwhile would answer the call twice
   *  and leave before the review landed. */
  it('disables Not now while an approval with drafts is in flight', async () => {
    const page = drawReviewable();
    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'a note to file';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    page.submitAnswer = { body: { id: 'r9', number: 4, summary: null, created_at: 'x' } };
    buttonByText('Approve').click();
    flushSync();
    const notNow = buttonByText('Not now');
    expect(notNow.disabled, 'Not now is held while the review is filing').toBe(true);
    notNow.click();
    flushSync();

    await vi.waitFor(() => {
      expect(document.querySelector('.doc-left')?.textContent).toContain('approved');
    });
    const sent = page.sent as Record<string, Record<string, unknown>>[];
    const answers = sent
      .filter((command) => 'answer_document_hand_off' in command)
      .map(
        (command) =>
          (command['answer_document_hand_off'] as { answer?: unknown } | undefined)?.answer,
      );
    expect(answers, 'the call is answered once, with the approval only').toEqual([
      { approve: { review_id: 'r9', note: null } },
    ]);
  });

  /** **No outcome chosen is no answer**: writing a comment files nothing
   *  and releases nothing, and the two answers stay the only doors out. */
  it('leaves the parked call held when no answer is chosen', () => {
    const page = drawReviewable();

    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'still thinking';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    const answered = (page.sent as Record<string, Record<string, unknown>>[]).find(
      (command) => 'answer_document_hand_off' in command,
    );
    expect(answered, 'the call is still parked').toBeUndefined();
    expect(buttonByText('Approve'), 'both answers are still drawn').toBeDefined();
    expect(buttonByText('send feedback')).toBeDefined();
  });

  /** **The pressed button says what it is doing**, a refusal draws where the
   *  buttons are with both able to be pressed again, and the core's own words
   *  leave the drafts in place with nothing answered. */
  it("draws a refused answer's words in place and leaves both buttons live", async () => {
    const page = drawReviewable();

    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'a note to file';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    feedbackBox().value = 'a word to send';
    feedbackBox().dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    page.submitAnswer = { reject: 'the store is not open' };
    buttonByText('Approve').click();
    flushSync();
    expect(buttonByText('approving...'), 'the approval is drawn in flight').toBeDefined();

    await vi.waitFor(() => {
      expect(
        document.querySelector('.hf-ask .hf-line')?.textContent,
        "draws a refused answer in the core's own words",
      ).toContain('the store is not open');
      expect(document.body.textContent, "draws a refused answer in the core's own words").toContain(
        'the store is not open',
      );
    });
    expect(document.querySelector('.doc-draft'), 'nothing was cleared').not.toBeNull();
    expect(buttonByText('Approve').disabled, 'approve is live again').toBe(false);
    expect(buttonByText('send feedback').disabled, 'and so is the other answer').toBe(false);

    const answered = (page.sent as Record<string, unknown>[]).find(
      (command) => 'answer_document_hand_off' in command,
    );
    expect(answered, 'a refused review answers nothing - the call stays parked').toBeUndefined();
  });

  /** **A Not now refused after the ask has gone still says so.** The deck
   *  leaves with the ask, so the refusal draws in the persistent bottom slot
   *  and the page stays where the reader pressed. */
  it('draws the Not now refusal after the ask leaves and stays', async () => {
    currentRoute.set({ name: 'doc', slot: SLOT, path: PATH, reviewable: true });
    const page = drawReviewable();
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      buttonByText('Not now').click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      push({ wire: { composer: DICTATE_IDLE, pending_asks: [] }, refused: null });
      flushSync();
      expect(document.querySelector('.hf-ask'), 'the deck left with the ask').toBeNull();

      page.emit({
        kind: 'error',
        what: 'respond_document_hand_off',
        why: 'that document hand-off is no longer waiting',
        seat: SLOT,
      });
      flushSync();

      expect(document.querySelector('.doc-bottom .doc-said')?.textContent).toContain(
        'no longer waiting',
      );
      await vi.advanceTimersByTimeAsync(1400);
      flushSync();
      expect(get(currentRoute), 'the refusal does not walk off the page').toMatchObject({
        name: 'doc',
      });
    } finally {
      vi.useRealTimers();
    }
  });

  /** **Not now says it is working.** The press holds the buttons for the
   *  write and the beat, and the deck's status line names what is happening. */
  it('draws a working line while Not now is sent', async () => {
    currentRoute.set({ name: 'doc', slot: SLOT, path: PATH, reviewable: true });
    drawReviewable();
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      buttonByText('Not now').click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      const line = document.querySelector('.hf-ask .hf-line');
      expect(line?.textContent ?? '', 'the deck says the press is working').toContain('sending...');
      expect(line?.classList.contains('muted'), 'in the quiet working tone').toBe(true);
      expect(buttonByText('Not now').disabled, 'and the press is held').toBe(true);

      await vi.advanceTimersByTimeAsync(1300);
      flushSync();
      expect(get(currentRoute), 'the notice walks off after its beat').toEqual({
        name: 'session',
        slot: SLOT,
      });
    } finally {
      vi.useRealTimers();
    }
  });

  /** **No deep-link door opens during the Not now beat.** The server can
   *  drop the ask inside the beat; the viewer is still on its way out and
   *  must not offer the deep link's done door in the meantime. */
  it('hides the deep-link done door during the Not now beat', async () => {
    currentRoute.set({ name: 'doc', slot: SLOT, path: PATH, reviewable: true });
    drawReviewable();
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      buttonByText('Not now').click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      push({ wire: { composer: DICTATE_IDLE, pending_asks: [] }, refused: null });
      flushSync();
      expect(document.querySelector('.hf-ask'), 'the deck left with the ask').toBeNull();
      expect(
        document.querySelector('.doc-bottom'),
        'no deep-link done door during the beat',
      ).toBeNull();

      await vi.advanceTimersByTimeAsync(1300);
      flushSync();
      expect(get(currentRoute), 'the beat still leaves for the seat').toEqual({
        name: 'session',
        slot: SLOT,
      });
    } finally {
      vi.useRealTimers();
    }
  });

  /** **A retried answer owns its own beat.** The beat of a refused press
   *  must not fire under the next press and walk the page away from it. */
  it('does not cut a retry short with the previous answer beat', async () => {
    currentRoute.set({ name: 'doc', slot: SLOT, path: PATH, reviewable: true });
    const page = drawReviewable();
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      buttonByText('Approve').click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      expect(
        document.querySelector('.doc-left'),
        'the first confirmation beat starts',
      ).not.toBeNull();

      page.emit({
        kind: 'error',
        what: 'respond_document_hand_off',
        why: 'that document hand-off is no longer waiting',
        seat: SLOT,
      });
      flushSync();
      expect(
        document.querySelector('.doc-left'),
        'the refusal withdraws the confirmation',
      ).toBeNull();
      expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain(
        'no longer waiting',
      );

      await vi.advanceTimersByTimeAsync(500);
      buttonByText('Approve').click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      expect(document.querySelector('.doc-left')?.textContent, 'the retry confirms').toContain(
        'approved',
      );

      // Past the first beat, inside the retry's own.
      await vi.advanceTimersByTimeAsync(800);
      flushSync();
      expect(get(currentRoute), 'the first beat does not fire under the retry').toMatchObject({
        name: 'doc',
      });
      expect(document.querySelector('.doc-left')?.textContent).toContain('approved');

      await vi.advanceTimersByTimeAsync(1200);
      flushSync();
      expect(get(currentRoute), "the retry's own beat still lands").toEqual({
        name: 'session',
        slot: SLOT,
      });
    } finally {
      vi.useRealTimers();
    }
  });

  /** **A refusal sentence belongs to the press that earned it.** An answer
   *  after a Not now refusal draws its own words instead of the old line. */
  it("draws the answer's refusal over an earlier Not now refusal", async () => {
    const page = drawReviewable();
    page.answerReject = 'the call is gone';
    buttonByText('Not now').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain(
        'Not sent - the connection is down.',
      );
    });

    page.answerReject = 'the store is not open';
    buttonByText('Approve').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain(
        'the store is not open',
      );
    });
    expect(
      document.querySelector('.hf-ask .hf-line')?.textContent ?? '',
      'the Not now refusal is gone',
    ).not.toContain('Not sent');
  });

  /** **Not now clears the refusal an earlier answer drew.** A stale answer
   *  refusal must not reappear under the next press. */
  it('clears an earlier answer refusal when Not now is pressed', async () => {
    const page = drawReviewable();
    page.answerReject = 'the store is not open';
    buttonByText('Approve').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain(
        'the store is not open',
      );
    });

    page.answerReject = 'the call is gone';
    buttonByText('Not now').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain(
        'Not sent - the connection is down.',
      );
    });
    const field = document.querySelector<HTMLTextAreaElement>('.hf-ask textarea');
    if (field === null) throw new Error('no note field');
    field.value = 'a note';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    expect(document.querySelector('.hf-ask .hf-line'), 'the old answer refusal is gone').toBeNull();
  });

  /** **Not now sends the words that changed.** A refusal keeps the note, and
   *  editing it before the retry sends the edited words under the answer. */
  it('sends edited Not now words on a retry', async () => {
    currentRoute.set({ name: 'doc', slot: SLOT, path: PATH, reviewable: true });
    const page = drawReviewable();
    const field = document.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder="feedback on the document..."]',
    );
    if (field === null) throw new Error('no feedback box');
    field.value = 'not this one, wait for the next';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    page.answerReject = 'the call is gone';
    buttonByText('Not now').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain(
        'Not sent - the connection is down.',
      );
    });

    field.value = 'actually, wait for the release';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('Not now').click();
    await vi.waitFor(
      () => {
        expect(get(currentRoute)).toEqual({ name: 'session', slot: SLOT });
      },
      { timeout: 3000 },
    );

    const prompts = (page.sent as Record<string, Record<string, unknown>>[])
      .filter((command) => 'prompt_under' in command)
      .map((command) => command['prompt_under']);
    expect(prompts, 'both notes crossed as prompts').toEqual([
      expect.objectContaining({ text: 'not this one, wait for the next' }),
      expect.objectContaining({ text: 'actually, wait for the release' }),
    ]);
  });

  /** **A refusal during the confirmation beat keeps the filed review.** The
   *  drafts left with the filing, so the retry must name the same review id
   *  rather than telling the agent a review exists with none. */
  it('keeps the filed review id across a refusal during the beat', async () => {
    currentRoute.set({ name: 'doc', slot: SLOT, path: PATH, reviewable: true });
    const page = drawReviewable();
    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'a note to file';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    page.submitAnswer = { body: { id: 'r9', number: 4, summary: null, created_at: 'x' } };
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      buttonByText('Approve').click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      expect(document.querySelector('.doc-left'), 'the confirmation beat starts').not.toBeNull();

      page.emit({
        kind: 'error',
        what: 'respond_document_hand_off',
        why: 'that document hand-off is no longer waiting',
        seat: SLOT,
      });
      flushSync();
      expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain(
        'no longer waiting',
      );

      buttonByText('Approve').click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      await vi.advanceTimersByTimeAsync(1400);

      const answers = (page.sent as Record<string, Record<string, unknown>>[])
        .filter((command) => 'answer_document_hand_off' in command)
        .map(
          (command) =>
            (
              command['answer_document_hand_off'] as {
                answer: { approve: { review_id: string | null } };
              }
            ).answer.approve.review_id,
        );
      expect(answers, 'both presses name the review the first one filed').toEqual(['r9', 'r9']);
    } finally {
      vi.useRealTimers();
    }
  });
});

/**
 * **The block's box dictates the way the composer's does.** A landed take's
 * words go into the box that was open when it settled, and the take's bar
 * takes that box's own line while it runs - the same bargain the review page
 * strikes, over this page's one box.
 */
describe("the block's own take", () => {
  /** The landed notice a truncated deep-link feedback take leaves on the seat. */
  const TRUNCATED_LANDED = {
    kind: 'landed',
    text: 'the second line reads well',
    truncated: true,
    generation: 1,
  };

  /** Land a truncated take in the deep-link feedback box, its warning drawn. */
  async function landTruncatedFeedback(): Promise<void> {
    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the deep-link feedback box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-bottom .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();
    push(dictateSeat({ ...DICTATE_IDLE, notice: TRUNCATED_LANDED }));
    flushSync();
    expect(
      document.querySelector('.doc-bottom .hf-line.warn')?.textContent,
      'precondition: the truncated feedback take warns in the box',
    ).toContain(TRUNCATED);
    // Let the submitted capture finish draining, so the next press starts a
    // fresh take rather than being absorbed by the one still closing.
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-bottom .mic')?.getAttribute('aria-label'),
          'the feedback take has ended',
        ).toBe('dictate');
      },
      { timeout: 2000 },
    );
  }

  /** The viewer with the dictation offer on, which every mic is gated by. A
   *  null hand-off is a deep link: no parked call, only the route's own read. */
  function drawWithDictation(handoff: string | null = 'h-1'): ReturnType<typeof fakeDoc> {
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    app = mount(Document, {
      target: document.body,
      props:
        handoff === null
          ? {
              slot: SLOT,
              path: PATH,
              reviewable: false,
              connection: page.connection,
              dictation: true,
            }
          : {
              slot: SLOT,
              path: PATH,
              reviewable: true,
              handoff,
              connection: page.connection,
              dictation: true,
            },
    });
    flushSync();
    if (handoff !== null) pushAsk(handoff);
    return page;
  }

  function composeMic(): HTMLButtonElement {
    const found = document.querySelector<HTMLButtonElement>('.doc-compose .mic');
    if (found === null) throw new Error("the block's box drew no mic");
    return found;
  }

  /** A viewer on a custom document with dictation on, for takes in a
   *  document shape the shared fixture does not draw. */
  function drawTakeDoc(
    bytes: string,
    kind: 'markdown' | 'text' = 'markdown',
  ): ReturnType<typeof fakeDoc> {
    const page = fakeDoc({
      kind: 'landed',
      document_kind: kind,
      bytes: enc(bytes),
      reviewable: true,
      content_hash: '42',
    });
    app = mount(Document, {
      target: document.body,
      props: {
        slot: SLOT,
        path: PATH,
        reviewable: true,
        handoff: 'h-1',
        connection: page.connection,
        dictation: true,
      },
    });
    flushSync();
    pushAsk('h-1');
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    return page;
  }

  /** Begin a take in the open markdown box and let the record show it running. */
  async function startComposerTake(): Promise<void> {
    composeMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-compose .takeline'), "the take's bar").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
  }

  /** Release the take to the server, which transcribes it. */
  function submitComposerTake(): void {
    composeMic().click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();
  }

  /** Close the open markdown box without ending its submitted take. */
  function cancelComposer(): void {
    const cancel = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-compose-acts button'),
    ].find((button) => button.textContent?.trim() === 'cancel');
    if (cancel === undefined) throw new Error('the box drew no cancel');
    cancel.click();
    flushSync();
  }

  /** Land the submitted take's words on the seat. */
  function landWords(): void {
    push(dictateSeat(DICTATE_LANDED));
    flushSync();
  }

  /** The op thread a submit of the open box wrote, if any. */
  function filedThread(
    page: ReturnType<typeof fakeDoc>,
  ): { anchor: Record<string, unknown>; comments: { text: string }[] } | undefined {
    return (page.sent as Record<string, Record<string, Record<string, unknown>>>[])
      .map((command) => command['upsert_review_thread']?.['thread'])
      .find((candidate) => candidate !== undefined) as
      { anchor: Record<string, unknown>; comments: { text: string }[] } | undefined;
  }

  it('lands the words in the box that was open, with the bar taking its line', async () => {
    const page = drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));
    blockTarget('line two').click();
    flushSync();

    composeMic().click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-compose .takeline'),
          "the take's bar, in the box's own line",
        ).not.toBeNull();
        expect(document.querySelector('.doc-compose textarea'), 'and not the field').toBeNull();
      },
      { timeout: 2000 },
    );
    const start = (page.sent as Record<string, Record<string, unknown>>[]).find(
      (command) => command['dictate_stream'] !== undefined,
    );
    expect(
      start?.['dictate_stream'],
      'the take names this page, so the record hands its words back here',
    ).toMatchObject({ surface: 'doc' });

    // The server registers the take where the record can see it, then the
    // release lands the words - the order the frames really arrive in.
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    push(dictateSeat(DICTATE_LANDED));
    flushSync();

    // The reader's release: the take ends and the field comes back with the
    // words in it.
    composeMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-compose .takeline'), 'the bar goes').toBeNull();
      },
      { timeout: 2000 },
    );
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value,
      'the words, at the end of the box that was open',
    ).toBe('the second line reads well');
  });

  /** **The feedback box takes dictation too.** Its mic is the box's own,
   *  and the words land there and ride the answer the reader sends. */
  it('lands the words in the feedback box and carries them with the answer', async () => {
    const page = drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));

    const feedbackMic = (): HTMLButtonElement => {
      const found = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
      if (found === null) throw new Error('the feedback box drew no mic');
      return found;
    };
    feedbackMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.hf-ask .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    feedbackMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.hf-ask .tc'), 'the card goes').toBeNull();
      },
      { timeout: 2000 },
    );

    const feedback = document.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder="feedback on the document..."]',
    );
    expect(feedback?.value, 'the words land in the feedback box').toBe(
      'the second line reads well',
    );

    buttonByText('Approve').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.doc-left')?.textContent).toContain('approved');
    });
    const answered = (page.sent as Record<string, Record<string, unknown>>[]).find(
      (command) => 'answer_document_hand_off' in command,
    )?.['answer_document_hand_off'] as
      { answer?: { approve?: { note: string | null } } } | undefined;
    expect(answered?.answer?.approve?.note, 'and the note rides the answer').toBe(
      'the second line reads well',
    );
  });

  /** **A deep link's feedback box takes dictation too.** The box draws its
   *  mic once drafts wait on the document, and the landed words ride the
   *  review's summary with no parked call to answer. */
  it('lands the words in the deep-link feedback box and carries them as the summary', async () => {
    const page = drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));

    blockTarget('line two').click();
    flushSync();
    const composer = document.querySelector('textarea');
    if (!(composer instanceof HTMLTextAreaElement)) throw new Error('no composer');
    composer.value = 'hello';
    composer.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    const feedbackMic = (): HTMLButtonElement => {
      const found = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
      if (found === null) throw new Error('the deep-link feedback box drew no mic');
      return found;
    };
    feedbackMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    feedbackMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), 'the card goes').toBeNull();
      },
      { timeout: 2000 },
    );

    const feedback = document.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder="feedback on the document..."]',
    );
    expect(feedback?.value, 'the words land in the deep-link feedback box').toBe(
      'the second line reads well',
    );

    page.submitAnswer = { body: { id: 'r9', number: 4 } };
    buttonByText('done (1)').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.doc-left')?.textContent).toContain('review left (R4)');
    });
    const submit = (page.sent as Record<string, Record<string, unknown>>[]).find(
      (command) => 'submit_review' in command,
    )?.['submit_review'] as { summary?: unknown } | undefined;
    expect(submit?.summary, 'the landed words ride the summary').toBe('the second line reads well');
  });

  /** **A feedback take owns the deep-link box**, so the done door stands
   *  down while a take runs: a press mid-take would file the pre-take words
   *  and abandon the recording. */
  it('stands the deep-link done down while a feedback take owns the box', async () => {
    const page = drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));

    blockTarget('line two').click();
    flushSync();
    const composer = document.querySelector('textarea');
    if (!(composer instanceof HTMLTextAreaElement)) throw new Error('no composer');
    composer.value = 'hello';
    composer.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    const feedbackMic = (): HTMLButtonElement => {
      const found = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
      if (found === null) throw new Error('the deep-link feedback box drew no mic');
      return found;
    };
    feedbackMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();

    const done = buttonByText('done (1)');
    expect(done.disabled, 'done stands down while the take owns the box').toBe(true);
    const sentBefore = page.sent.length;
    done.click();
    flushSync();
    expect(page.sent.slice(sentBefore), 'the disabled done files nothing').toEqual([]);
    expect(JSON.stringify(page.sent), 'no review was filed mid-take').not.toContain(
      'submit_review',
    );
    expect(JSON.stringify(page.sent), 'the take was not abandoned by the done press').not.toContain(
      'dictate_stop',
    );

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    feedbackMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), 'the card goes').toBeNull();
      },
      { timeout: 2000 },
    );
    const ready = buttonByText('done (1)');
    expect(ready.disabled, 'done comes back once the take has ended').toBe(false);
    page.submitAnswer = { body: { id: 'r9', number: 4 } };
    ready.click();
    await vi.waitFor(() => {
      expect(JSON.stringify(page.sent), 'the done files the review').toContain('submit_review');
    });
  });

  /** **The opening window is a take too.** The card is not drawn yet and the
   *  open has not outlasted the drawn delay, but the microphone is opening:
   *  a press on done there would file the pre-take words and leave the open
   *  capture behind. */
  it('holds the deep-link done down while the feedback mic is opening', async () => {
    const page = drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();

    let release: (value: OpenedMic) => void = () => {};
    const opened = new Promise<OpenedMic>((resolve) => {
      release = resolve;
    });
    vi.spyOn(Microphone, 'open').mockReturnValue(opened);
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
      if (mic === null) throw new Error('the deep-link feedback box drew no mic');
      mic.click();
      flushSync();
      const done = buttonByText('done (1)');
      expect(done.disabled, 'done stands down while the microphone opens').toBe(true);
      done.click();
      flushSync();

      await vi.advanceTimersByTimeAsync(260);
      flushSync();
      expect(buttonByText('done (1)').disabled, 'and stays down past the drawn delay').toBe(true);
      buttonByText('done (1)').click();
      flushSync();

      expect(JSON.stringify(page.sent), 'no review was filed mid-open').not.toContain(
        'submit_review',
      );
      expect(JSON.stringify(page.sent), 'the opening take was not abandoned').not.toContain(
        'dictate_stop',
      );
    } finally {
      release({
        onFrame: null,
        resolved: undefined,
        flush: () => null,
        flushWorklet: () => undefined,
        stop: () => undefined,
      } as unknown as OpenedMic);
      await Promise.resolve();
      await Promise.resolve();
      flushSync();
      vi.useRealTimers();
    }
  });

  it('keeps the truncated deep-link feedback warning in the bottom box', async () => {
    drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();
    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the deep-link feedback box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-bottom .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();
    push(
      dictateSeat({
        ...DICTATE_IDLE,
        notice: {
          kind: 'landed',
          text: 'the second line reads well',
          truncated: true,
          generation: 1,
        },
      }),
    );
    flushSync();
    expect(document.querySelector<HTMLTextAreaElement>('.doc-bottom textarea')?.value).toBe(
      'the second line reads well',
    );
    const warn = document.querySelector('.doc-bottom .hf-line.warn');
    expect(warn?.textContent, 'the truncated take warns in the box').toContain(TRUNCATED);
  });

  /** **The deep-link status line speaks the deck's tone vocabulary.** A line
   *  notice's raw default tone draws as the shared muted tone, the same
   *  class the deck gives it. */
  it('narrows the deep-link status line tone like the deck', async () => {
    drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();
    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the deep-link feedback box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(
      dictateSeat({
        ...DICTATE_IDLE,
        notice: { kind: 'line', tone: 'q', text: 'nothing above -60 dBFS in 4s' },
      }),
    );
    flushSync();
    expect(
      document.querySelector('.doc-bottom .hf-line.q'),
      'the raw line tone is not a class the box draws',
    ).toBeNull();
    expect(
      document.querySelector('.doc-bottom .hf-line.muted')?.textContent,
      'the deep-link box speaks the deck tone vocabulary',
    ).toContain('nothing above -60 dBFS in 4s');
  });

  it('draws the deep-link feedback opening line in the bottom box', async () => {
    const pending = new Promise<never>(() => {});
    vi.spyOn(Microphone, 'open').mockReturnValue(pending);
    drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
      if (mic === null) throw new Error('the deep-link feedback box drew no mic');
      mic.click();
      flushSync();
      expect(document.querySelector('.doc-bottom .hf-line')?.textContent ?? '').not.toContain(
        'opening the microphone',
      );
      await vi.advanceTimersByTimeAsync(260);
      flushSync();
      const status = document.querySelector('.doc-bottom .hf-line');
      expect(status?.textContent).toContain('opening the microphone...');
      expect(status?.classList.contains('muted'), 'the opening line uses muted').toBe(true);
      expect(document.querySelector('.doc-bottom .hf-line .hf-ring')).not.toBeNull();
      const line = document.querySelector('.doc-bottom .line');
      expect(
        status !== null &&
          line !== null &&
          (status.compareDocumentPosition(line) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0,
        'the status line stands above the box row',
      ).toBe(true);
      expect(buttonByText('done (1)').disabled, 'and the done row stands down').toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  /** **A refused done outranks the feedback take's line.** A failed feedback
   *  mic leaves its line in the deep-link box, but a refused filing draws its
   *  own sentence there instead of stacking both. */
  it('draws a refused done filing instead of the feedback status line', async () => {
    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    const page = drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();
    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the deep-link feedback box drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.doc-bottom .hf-line')?.textContent,
        'the failed feedback take draws its line in the box',
      ).toContain('the mic is gone');
    });

    page.submitAnswer = { reject: 'the store is not open' };
    buttonByText('done (1)').click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.doc-bottom .doc-said')?.textContent,
        'the refused filing draws its sentence',
      ).toContain('the store is not open');
    });
    expect(
      document.querySelector('.doc-bottom .hf-line'),
      'the refusal sentence outranks the take line',
    ).toBeNull();
    expect(draftsFor(docScope(PATH)), 'the refused filing keeps the draft').toHaveLength(1);
  });

  it('keeps an edit take line in the edit box', async () => {
    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    addDraft(docScope(PATH), {
      id: 'd-edit-line',
      line: 2,
      text: 'a note to fix',
      context: ['line two'],
    });
    drawWithDictation('h-1');
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    blockTarget('line two').click();
    flushSync();
    const edit = [...document.querySelectorAll<HTMLButtonElement>('.doc-draft .rv-a')].find(
      (button) => button.textContent?.trim() === 'edit',
    );
    if (edit === undefined) throw new Error('the draft drew no edit act');
    edit.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-editbox .mic');
    if (mic === null) throw new Error('the edit box drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.doc-editbox .rv-dictateline')?.textContent,
        'the failed edit take draws its line in the edit box',
      ).toContain('the mic is gone');
    });
    expect(
      document.querySelector('.doc-compose .doc-dictateline'),
      'the composer does not draw it',
    ).toBeNull();
    expect(
      document.querySelector('.hf-ask .hf-line'),
      'the parked deck does not draw it',
    ).toBeNull();
  });

  it('keeps a block take line out of the deep-link feedback box', async () => {
    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();
    blockTarget('line two').click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(document.querySelector('.doc-compose .doc-dictateline')?.textContent).toContain(
        'the mic is gone',
      );
    });
    expect(
      document.querySelector('.doc-bottom .hf-line'),
      'the deep-link box does not repeat it',
    ).toBeNull();
  });

  /** **A failed composer take line goes with its closed box.** Closing the
   *  box drops the stale failure line, so reopening the same row shows it
   *  nowhere and the deep-link feedback warning draws again. */
  it('clears a failed composer take line when its box closes', async () => {
    drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();
    await landTruncatedFeedback();

    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    blockTarget('line two').click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.doc-compose .doc-dictateline')?.textContent ?? '',
        'the failed composer take draws its line',
      ).toContain('the mic is gone');
    });

    const cancel = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-compose-acts button'),
    ].find((button) => button.textContent?.trim() === 'cancel');
    if (cancel === undefined) throw new Error('the box drew no cancel');
    cancel.click();
    flushSync();
    expect(document.querySelector('.doc-compose'), 'precondition: the box closed').toBeNull();
    expect(
      document.querySelector('.doc-bottom .hf-line.warn')?.textContent,
      'the feedback warning draws once the composer failure line is gone',
    ).toContain(TRUNCATED);

    blockTarget('line two').click();
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: the box is open on the same row',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-compose .doc-dictateline'),
      'the closed box took its failure line with it',
    ).toBeNull();
    expect(
      document.querySelector('.doc-bottom .hf-line.warn')?.textContent,
      'and the feedback warning is not hidden by a stale line',
    ).toContain(TRUNCATED);
  });

  /** **An edit take binding goes when its take lands and its box closes.**
   *  Once the truncated edit take has landed in the draft and its box is
   *  closed, reopening the box shows no stale warning and the stale binding
   *  hides no feedback notice. */
  it('clears an edit take binding when its box closes and keeps feedback notices visible', async () => {
    addDraft(docScope(PATH), {
      id: 'd-edit-binding',
      line: 2,
      text: 'a note to fix',
      context: ['line two'],
    });
    drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    await landTruncatedFeedback();

    const closeEdit = (): void => {
      const cancel = [
        ...document.querySelectorAll<HTMLButtonElement>('.doc-editbox .rv-acts button'),
      ].find((button) => button.textContent?.trim() === 'cancel');
      if (cancel === undefined) throw new Error('the edit box drew no cancel');
      cancel.click();
      flushSync();
    };
    const edit = [...document.querySelectorAll<HTMLButtonElement>('.doc-draft .rv-a')].find(
      (button) => button.textContent?.trim() === 'edit',
    );
    if (edit === undefined) throw new Error('the draft drew no edit act');
    edit.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-editbox .mic');
    if (mic === null) throw new Error('the edit box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-editbox .takeline'),
          "the take's bar takes the edit box line",
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-editbox .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();
    push(
      dictateSeat({
        ...DICTATE_IDLE,
        notice: {
          kind: 'landed',
          text: 'the edit words',
          truncated: true,
          generation: 2,
        },
      }),
    );
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.doc-editbox .rv-txarea')?.value ?? '',
          'the edit take lands in the edit draft',
        ).toBe('a note to fix the edit words');
      },
      { timeout: 2000 },
    );
    expect(
      document.querySelector('.doc-editbox .rv-dictateline')?.textContent,
      'the truncated edit take warns in its box',
    ).toContain(TRUNCATED);

    closeEdit();
    expect(document.querySelector('.doc-editbox'), 'precondition: the edit box closed').toBeNull();
    expect(
      document.querySelector('.doc-bottom .hf-line')?.textContent ?? '',
      'the closed edit box takes its landed warning with it',
    ).not.toContain(TRUNCATED);

    const editAgain = [...document.querySelectorAll<HTMLButtonElement>('.doc-draft .rv-a')].find(
      (button) => button.textContent?.trim() === 'edit',
    );
    if (editAgain === undefined) throw new Error('the draft drew no edit act');
    editAgain.click();
    flushSync();
    expect(
      document.querySelector('.doc-editbox'),
      'precondition: the edit box reopened on the same draft',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-editbox .rv-dictateline'),
      'the closed edit box cleared its landed warning',
    ).toBeNull();
    closeEdit();

    // A fresh feedback take landing draws its own warning: the closed edit
    // binding neither captures feedback's landing nor hides its warning.
    const feedbackMic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (feedbackMic === null) throw new Error('the deep-link feedback box drew no mic');
    feedbackMic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-bottom .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();
    push(
      dictateSeat({
        ...DICTATE_IDLE,
        notice: {
          kind: 'landed',
          text: 'the fresh feedback words',
          truncated: true,
          generation: 3,
        },
      }),
    );
    flushSync();
    expect(
      document.querySelector('.doc-bottom .hf-line.warn')?.textContent,
      'the fresh feedback warning draws in the feedback box',
    ).toContain(TRUNCATED);
  });

  /** **An edit take's landed warning stays in the edit box.** The binding
   *  outlives the landing while the box is open, so a truncated take's landed
   *  notice draws in the box that received its words and not in the feedback
   *  box beside it. */
  it('keeps an edit take landed warning in its edit box', async () => {
    addDraft(docScope(PATH), {
      id: 'd-edit-truncated',
      line: 2,
      text: 'a note to fix',
      context: ['line two'],
    });
    drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const edit = [...document.querySelectorAll<HTMLButtonElement>('.doc-draft .rv-a')].find(
      (button) => button.textContent?.trim() === 'edit',
    );
    if (edit === undefined) throw new Error('the draft drew no edit act');
    edit.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-editbox .mic');
    if (mic === null) throw new Error('the edit box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-editbox .takeline'), "the take's bar").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-editbox .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();
    push(
      dictateSeat({
        ...DICTATE_IDLE,
        notice: {
          kind: 'landed',
          text: 'the edit words',
          truncated: true,
          generation: 2,
        },
      }),
    );
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.doc-editbox .rv-txarea')?.value ?? '',
          'the truncated edit take lands in the edit draft',
        ).toBe('a note to fix the edit words');
      },
      { timeout: 2000 },
    );

    expect(
      document.querySelector('.doc-editbox .rv-dictateline')?.textContent,
      'the truncated warning draws in the edit box',
    ).toContain(TRUNCATED);
    expect(
      document.querySelector('.doc-bottom .hf-line.warn')?.textContent ?? '',
      'the feedback box does not draw the edit take warning',
    ).not.toContain(TRUNCATED);

    const cancel = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-editbox .rv-acts button'),
    ].find((button) => button.textContent?.trim() === 'cancel');
    if (cancel === undefined) throw new Error('the edit box drew no cancel');
    cancel.click();
    flushSync();
    expect(document.querySelector('.doc-editbox'), 'precondition: the edit box closed').toBeNull();
    expect(
      document.querySelector('.doc-bottom .hf-line')?.textContent ?? '',
      'the closed edit box takes its landed warning with it',
    ).not.toContain(TRUNCATED);
  });

  /** **The truncated warning survives a repeat feedback take.** The repeat
   *  take is cancelled while its microphone open is still pending. In this
   *  page test the mocked seat record still carries the landed notice (no
   *  take frame is delivered), so the warning returns while the record
   *  carries it once the cancel settles; a real take start clears the
   *  record notice. The opening line owns the status slot while it opens. */
  it('keeps the truncated warning through a repeat feedback take', async () => {
    drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();
    await landTruncatedFeedback();

    let release: (value: OpenedMic) => void = () => {};
    const opened = new Promise<OpenedMic>((resolve) => {
      release = resolve;
    });
    vi.spyOn(Microphone, 'open').mockReturnValue(opened);
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
      if (mic === null) throw new Error('the deep-link feedback box drew no mic');
      mic.click();
      flushSync();
      expect(
        document.querySelector('.doc-bottom .hf-line')?.textContent ?? '',
        'a quick press flashes nothing over the landed warning',
      ).toBe('');
      await vi.advanceTimersByTimeAsync(260);
      flushSync();
      const status = document.querySelector('.doc-bottom .hf-line');
      expect(status?.textContent, 'the opening line owns the status slot').toContain(
        'opening the microphone...',
      );
      expect(status?.classList.contains('muted'), 'the opening line uses muted').toBe(true);
      expect(document.querySelector('.doc-bottom .hf-line .hf-ring')).not.toBeNull();
      expect(status?.textContent, 'the landed warning waits').not.toContain(TRUNCATED);

      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
      );
      flushSync();
      release({
        onFrame: null,
        resolved: undefined,
        flush: () => null,
        flushWorklet: () => undefined,
        stop: () => undefined,
      } as unknown as OpenedMic);
      await vi.waitFor(
        () => {
          expect(
            document.querySelector('.doc-bottom .hf-line.warn')?.textContent,
            'the warning returns once the repeat take is cancelled',
          ).toContain(TRUNCATED);
        },
        { timeout: 2000 },
      );
      flushSync();
      vi.useRealTimers();

      expect(
        document.querySelector<HTMLTextAreaElement>('.doc-bottom textarea')?.value,
        'and the landed words stay in the box',
      ).toBe('the second line reads well');
    } finally {
      vi.useRealTimers();
    }
  });

  /** **The deck's landed warning survives its repeat take too.** The repeat
   *  take is cancelled while its microphone open is still pending. In this
   *  page test the mocked seat record still carries the landed notice (no
   *  take frame is delivered), so the warning returns while the record
   *  carries it once the cancel settles; a real take start clears the
   *  record notice. The opening line owns the deck's status slot while it
   *  opens. */
  it('keeps the truncated warning through a repeat deck feedback take', async () => {
    drawWithDictation('h-1');
    push(dictateSeat(DICTATE_IDLE));
    const deckMic = (): HTMLButtonElement => {
      const found = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
      if (found === null) throw new Error('the deck drew no mic');
      return found;
    };
    deckMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.hf-ask .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    deckMic().click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();
    push(dictateSeat({ ...DICTATE_IDLE, notice: TRUNCATED_LANDED }));
    flushSync();
    expect(
      document.querySelector('.hf-ask .hf-line.warn')?.textContent,
      'precondition: the truncated deck take warns in the deck',
    ).toContain(TRUNCATED);
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.hf-ask .mic')?.getAttribute('aria-label'),
          'the deck feedback take has ended',
        ).toBe('dictate');
      },
      { timeout: 2000 },
    );

    let release: (value: OpenedMic) => void = () => {};
    const opened = new Promise<OpenedMic>((resolve) => {
      release = resolve;
    });
    vi.spyOn(Microphone, 'open').mockReturnValue(opened);
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      deckMic().click();
      flushSync();
      expect(
        document.querySelector('.hf-ask .hf-line')?.textContent ?? '',
        'a quick press flashes nothing over the landed warning',
      ).toBe('');
      await vi.advanceTimersByTimeAsync(260);
      flushSync();
      const status = document.querySelector('.hf-ask .hf-line');
      expect(status?.textContent, 'the deck opening line owns the status slot').toContain(
        'opening the microphone...',
      );
      expect(status?.classList.contains('muted'), 'the opening line uses muted').toBe(true);
      expect(document.querySelector('.hf-ask .hf-line .hf-ring')).not.toBeNull();
      expect(status?.textContent, 'the landed warning waits').not.toContain(TRUNCATED);

      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
      );
      flushSync();
      release({
        onFrame: null,
        resolved: undefined,
        flush: () => null,
        flushWorklet: () => undefined,
        stop: () => undefined,
      } as unknown as OpenedMic);
      await vi.waitFor(
        () => {
          expect(
            document.querySelector('.hf-ask .hf-line.warn')?.textContent,
            'the deck warning returns once the repeat take is cancelled',
          ).toContain(TRUNCATED);
        },
        { timeout: 2000 },
      );
      flushSync();
      vi.useRealTimers();

      expect(
        document.querySelector<HTMLTextAreaElement>('.hf-ask textarea')?.value,
        'and the landed words stay in the deck',
      ).toBe('the second line reads well');
    } finally {
      vi.useRealTimers();
    }
  });

  /** **The deck's own line outranks a feedback status line.** A failed
   *  feedback take draws its line in the deck until a refused Not now sets
   *  the deck's refusal line over it. */
  it('keeps the deck refusal line over a failed feedback take line', async () => {
    const page = drawWithDictation('h-1');
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.hf-ask .hf-line')?.textContent,
        'the failed feedback take draws its line in the deck',
      ).toContain('the mic is gone');
    });

    page.answerReject = 'the call is gone';
    buttonByText('Not now').click();
    await vi.waitFor(
      () => {
        const line = document.querySelector('.hf-ask .hf-line')?.textContent ?? '';
        expect(line, 'the refused Not now draws its own line').toContain('Not sent');
        expect(line, 'the deck line outranks the failed take line').not.toContain(
          'the mic is gone',
        );
      },
      { timeout: 2000 },
    );
  });

  /** **A truncated composer take's warning goes with its composer.** Bound to
   *  the box that received the landing, it never falls into the feedback box
   *  once the composer closes - even over a landed feedback warning. */
  it('does not show a composer take truncated warning in the feedback box', async () => {
    drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();
    await landTruncatedFeedback();
    blockTarget('line two').click();
    flushSync();
    composeMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-compose .takeline'), "the take's bar").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    composeMic().click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();
    push(
      dictateSeat({
        ...DICTATE_IDLE,
        notice: {
          kind: 'landed',
          text: 'the comment words',
          truncated: true,
          generation: 3,
        },
      }),
    );
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value ?? '',
          'the truncated composer take lands in the box',
        ).toBe('the comment words');
      },
      { timeout: 2000 },
    );
    expect(
      document.querySelector('.doc-compose .doc-dictateline')?.textContent,
      'the truncated warning draws in the composer',
    ).toContain(TRUNCATED);

    cancelComposer();
    expect(document.querySelector('.doc-compose'), 'precondition: composer closed').toBeNull();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-bottom .mic')?.getAttribute('aria-label'),
          'the composer take has ended',
        ).toBe('dictate');
      },
      { timeout: 2000 },
    );
    expect(
      document.querySelector('.doc-bottom .hf-line')?.textContent ?? '',
      'the composer warning never draws in the feedback box',
    ).not.toContain(TRUNCATED);
  });

  /** **A feedback warning stays out of another box's take line.** A composer
   *  opened and recording over a landed feedback warning draws the record
   *  notice only in the feedback box that received it. */
  it('keeps a landed feedback warning out of the composer take', async () => {
    drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();
    await landTruncatedFeedback();

    blockTarget('line two').click();
    flushSync();
    expect(
      document.querySelector('.doc-compose .doc-dictateline'),
      'opening the composer draws no feedback warning in it',
    ).toBeNull();
    expect(
      document.querySelector('.doc-bottom .hf-line.warn')?.textContent,
      'the feedback warning stays in the feedback box',
    ).toContain(TRUNCATED);

    composeMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-compose .takeline'), "the take's bar").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat({ ...DICTATE_TAKE, notice: TRUNCATED_LANDED }));
    flushSync();
    expect(
      document.querySelector('.doc-compose .doc-dictateline'),
      'the composer take does not draw the feedback warning',
    ).toBeNull();
    expect(
      document.querySelector('.doc-bottom .hf-line.warn')?.textContent,
      'the feedback warning stays in the feedback box',
    ).toContain(TRUNCATED);
  });

  /** **A composer's landed warning stays with its box while another box's
   *  microphone opens.** The warning belongs to the composer that received
   *  it, not to the take binding the next press overwrites. */
  it('keeps a composer landed warning while another box microphone opens', async () => {
    const page = drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();
    blockTarget('line two').click();
    flushSync();
    await startComposerTake();
    submitComposerTake();
    push(
      dictateSeat({
        ...DICTATE_IDLE,
        notice: {
          kind: 'landed',
          text: 'the comment words',
          truncated: true,
          generation: 3,
        },
      }),
    );
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value ?? '',
          'the truncated composer take lands in the box',
        ).toBe('the comment words');
      },
      { timeout: 2000 },
    );
    expect(
      document.querySelector('.doc-compose .doc-dictateline.warn')?.textContent,
      'precondition: the truncated warning draws in the composer',
    ).toContain(TRUNCATED);
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-bottom .mic')?.getAttribute('aria-label'),
          'the composer take has ended',
        ).toBe('dictate');
      },
      { timeout: 2000 },
    );

    let release: (value: OpenedMic) => void = () => {};
    const opened = new Promise<OpenedMic>((resolve) => {
      release = resolve;
    });
    vi.spyOn(Microphone, 'open').mockReturnValue(opened);
    const bottomMic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (bottomMic === null) throw new Error('the deep-link feedback box drew no mic');
    bottomMic.click();
    flushSync();
    expect(
      document.querySelector('.doc-compose .doc-dictateline.warn')?.textContent,
      "the composer warning stays while the other box's microphone opens",
    ).toContain(TRUNCATED);
    expect(
      document.querySelector('.doc-bottom .hf-line')?.textContent ?? '',
      'the other box draws none of the composer warning',
    ).not.toContain(TRUNCATED);

    window.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
    );
    flushSync();
    release({
      onFrame: null,
      resolved: undefined,
      flush: () => null,
      flushWorklet: () => undefined,
      stop: () => undefined,
    } as unknown as OpenedMic);
    await vi.waitFor(
      () => {
        expect(page.sent).toContainEqual({ dictate_stop: { key: SLOT, submit: false } });
      },
      { timeout: 2000 },
    );
    flushSync();
    expect(
      document.querySelector('.doc-compose .doc-dictateline.warn')?.textContent,
      'the composer warning survives the cancelled other microphone open',
    ).toContain(TRUNCATED);

    cancelComposer();
    expect(document.querySelector('.doc-compose'), 'precondition: the composer closed').toBeNull();
    expect(
      document.querySelector('.doc-bottom .hf-line')?.textContent ?? '',
      'the closed composer takes its warning with it',
    ).not.toContain(TRUNCATED);
  });

  /** **A moved composer takes no stale landed warning with it.** Another
   *  box's failed press leaves the compose binding free, and moving to
   *  another block starts a fresh box without the old box's warning. */
  it('does not show a moved composer the old landed warning', async () => {
    drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();
    blockTarget('line two').click();
    flushSync();
    await startComposerTake();
    submitComposerTake();
    push(
      dictateSeat({
        ...DICTATE_IDLE,
        notice: {
          kind: 'landed',
          text: 'the comment words',
          truncated: true,
          generation: 3,
        },
      }),
    );
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value ?? '',
          'the truncated composer take lands in the box',
        ).toBe('the comment words');
      },
      { timeout: 2000 },
    );
    expect(
      document.querySelector('.doc-compose .doc-dictateline.warn')?.textContent,
      'precondition: the truncated warning draws in the composer',
    ).toContain(TRUNCATED);
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-bottom .mic')?.getAttribute('aria-label'),
          'the composer take has ended',
        ).toBe('dictate');
      },
      { timeout: 2000 },
    );

    const openSpy = vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    const bottomMic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (bottomMic === null) throw new Error('the deep-link feedback box drew no mic');
    bottomMic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.doc-bottom .hf-line')?.textContent,
        'the failed feedback press draws its line',
      ).toContain('the mic is gone');
    });

    blockTarget('hi').click();
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: the composer moved to another block',
    ).not.toBeNull();
    openSpy.mockResolvedValue({
      onFrame: null,
      resolved: undefined,
      flush: () => null,
      flushWorklet: () => undefined,
      stop: () => undefined,
    } as unknown as OpenedMic);
    composeMic().click();
    flushSync();
    expect(
      document.querySelector('.doc-compose .doc-dictateline')?.textContent ?? '',
      'the moved composer draws none of the old warning',
    ).not.toContain(TRUNCATED);
  });

  /** **A record line notice belongs to the box whose take spent the arm.**
   *  An empty feedback take draws its line in the feedback box, and starting
   *  a composer take leaves the line there rather than moving it. */
  it('keeps a record line notice in the feedback box when a composer take starts', async () => {
    drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();
    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the deep-link feedback box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-bottom .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();
    const line = { kind: 'line', tone: 'q', text: 'nothing above -60 dBFS in 4s' };
    push(dictateSeat({ ...DICTATE_IDLE, notice: line }));
    flushSync();
    expect(
      document.querySelector('.doc-bottom .hf-line')?.textContent,
      'precondition: the empty feedback take draws its line in the feedback box',
    ).toContain(line.text);
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-bottom .mic')?.getAttribute('aria-label'),
          'the feedback take has ended',
        ).toBe('dictate');
      },
      { timeout: 2000 },
    );

    blockTarget('line two').click();
    flushSync();
    composeMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-compose .takeline'), "the take's bar").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat({ ...DICTATE_TAKE, notice: line }));
    flushSync();
    expect(
      document.querySelector('.doc-compose .doc-dictateline'),
      'starting the composer take does not move the feedback line into it',
    ).toBeNull();
    expect(
      document.querySelector('.doc-bottom .hf-line')?.textContent,
      'the feedback line stays in the feedback box',
    ).toContain(line.text);
  });

  /** **A composer take owns the record line that spent its arm.** A line
   *  notice arriving while the composer take is bound draws in the composer
   *  and not in the feedback box beside it. */
  it('gives a composer take its record line notice', async () => {
    drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();
    await landTruncatedFeedback();
    blockTarget('line two').click();
    flushSync();
    composeMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-compose .takeline'), "the take's bar").not.toBeNull();
      },
      { timeout: 2000 },
    );
    const filler = { kind: 'line', tone: 'q', text: 'that was all filler · nothing to insert' };
    push(dictateSeat({ ...DICTATE_TAKE, notice: filler }));
    flushSync();
    expect(
      document.querySelector('.doc-compose .doc-dictateline')?.textContent,
      'the line draws in the composer that began the take',
    ).toContain(filler.text);
    expect(
      document.querySelector('.doc-bottom .hf-line')?.textContent ?? '',
      'the feedback box does not draw the composer line',
    ).not.toContain(filler.text);
  });

  /** **An edit take's record line belongs to the edit box.** It draws there
   *  and closing the box drops it instead of showing it in the feedback box. */
  it('gives an edit take its record line notice', async () => {
    addDraft(docScope(PATH), {
      id: 'd-edit-line-notice',
      line: 2,
      text: 'a note to fix',
      context: ['line two'],
    });
    drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    await landTruncatedFeedback();
    const edit = [...document.querySelectorAll<HTMLButtonElement>('.doc-draft .rv-a')].find(
      (button) => button.textContent?.trim() === 'edit',
    );
    if (edit === undefined) throw new Error('the draft drew no edit act');
    edit.click();
    flushSync();
    const editMic = document.querySelector<HTMLButtonElement>('.doc-editbox .mic');
    if (editMic === null) throw new Error('the edit box drew no mic');
    editMic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-editbox .takeline'), "the take's bar").not.toBeNull();
      },
      { timeout: 2000 },
    );
    const filler = { kind: 'line', tone: 'q', text: 'that was all filler · nothing to insert' };
    push(dictateSeat({ ...DICTATE_TAKE, notice: filler }));
    flushSync();
    expect(
      document.querySelector('.doc-editbox .rv-dictateline')?.textContent,
      'the line draws in the edit box that began the take',
    ).toContain(filler.text);
    expect(
      document.querySelector('.doc-bottom .hf-line')?.textContent ?? '',
      'the feedback box does not draw the edit take line',
    ).not.toContain(filler.text);

    const cancel = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-editbox .rv-acts button'),
    ].find((button) => button.textContent?.trim() === 'cancel');
    if (cancel === undefined) throw new Error('the edit box drew no cancel');
    cancel.click();
    flushSync();
    expect(document.querySelector('.doc-editbox'), 'precondition: the edit box closed').toBeNull();
    expect(
      document.querySelector('.doc-bottom .hf-line')?.textContent ?? '',
      'the closed edit box drops its line instead of showing it in the feedback box',
    ).not.toContain(filler.text);
  });

  /** **A refused composer press line goes with its box when it moves or
   *  toggles.** The busy line stamped by the refused press draws only in the
   *  composer that was pressed, never in a later one. */
  it('clears a refused composer press line when its box moves or toggles', async () => {
    const SLOT2 = { ...SLOT, label: 'reviewer' };
    addDraft(docScope(PATH), {
      id: 'd-refused-move',
      line: 2,
      text: 'a note to file',
      context: ['line two'],
    });
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: null,
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();

    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the deep-link feedback box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    push(dictateSeat(DICTATE_LANDED));
    flushSync();

    props.slot = SLOT2;
    flushSync();
    blockTarget('line two').click();
    flushSync();
    const composerMic = document.querySelector<HTMLButtonElement>('.doc-compose .mic');
    if (composerMic === null) throw new Error('the block composer drew no mic');
    composerMic.click();
    flushSync();
    expect(
      document.querySelector('.doc-compose .doc-dictateline')?.textContent,
      'precondition: the refused press draws in the composer',
    ).toContain('the microphone is in use by session');

    blockTarget('hi').click();
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: the composer moved to another block',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-compose .doc-dictateline'),
      'the moved composer draws no stale busy line',
    ).toBeNull();

    blockTarget('hi').click();
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: the composer toggled closed',
    ).toBeNull();
    blockTarget('line two').click();
    flushSync();
    expect(
      document.querySelector('.doc-compose .doc-dictateline'),
      'a reopened composer draws no stale busy line',
    ).toBeNull();
  });

  /** **A refused composer press line does not survive closing the box while
   *  another box's take is still on its way back.** The submitted feedback
   *  take is left to finish (not cancelled) while the page forgets its
   *  binding on the route change, and the composer line still goes with its
   *  box. */
  it('clears a refused composer press line when closed over a submitted take', async () => {
    const SLOT2 = { ...SLOT, label: 'reviewer' };
    addDraft(docScope(PATH), {
      id: 'd-refused-close',
      line: 2,
      text: 'a note to file',
      context: ['line two'],
    });
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: null,
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();

    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the deep-link feedback box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();

    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      document.querySelector<HTMLButtonElement>('.doc-bottom .mic')?.click();
      flushSync();
      props.slot = SLOT2;
      flushSync();
      blockTarget('line two').click();
      flushSync();
      const composerMic = document.querySelector<HTMLButtonElement>('.doc-compose .mic');
      if (composerMic === null) throw new Error('the block composer drew no mic');
      composerMic.click();
      flushSync();
      expect(
        document.querySelector('.doc-compose .doc-dictateline')?.textContent,
        'precondition: the refused press draws in the composer',
      ).toContain('the microphone is in use by session');

      const cancel = [
        ...document.querySelectorAll<HTMLButtonElement>('.doc-compose-acts button'),
      ].find((button) => button.textContent?.trim() === 'cancel');
      if (cancel === undefined) throw new Error('the composer drew no cancel');
      cancel.click();
      flushSync();
      expect(
        document.querySelector('.doc-compose'),
        'precondition: the composer closed',
      ).toBeNull();

      blockTarget('line two').click();
      flushSync();
      expect(
        document.querySelector('.doc-compose .doc-dictateline'),
        'the reopened composer draws no stale busy line',
      ).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  /** **An edit box whose draft is filed away closes its state.** The
   *  unmounted editor takes its failed line with it, so the deck's own box
   *  is the one a push-to-talk press and a record line belong to. */
  it('clears the edit box state when its draft is filed away', async () => {
    addDraft(docScope(PATH), {
      id: 'd-edit-filed',
      line: 2,
      text: 'a note to fix',
      context: ['line two'],
    });
    const page = drawWithDictation('h-1');
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const edit = [...document.querySelectorAll<HTMLButtonElement>('.doc-draft .rv-a')].find(
      (button) => button.textContent?.trim() === 'edit',
    );
    if (edit === undefined) throw new Error('the draft drew no edit act');
    edit.click();
    flushSync();
    expect(
      document.querySelector('.doc-editbox'),
      'precondition: the edit box is open',
    ).not.toBeNull();
    const openSpy = vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    const editMic = document.querySelector<HTMLButtonElement>('.doc-editbox .mic');
    if (editMic === null) throw new Error('the edit box drew no mic');
    editMic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.doc-editbox .rv-dictateline')?.textContent,
        'the failed edit take draws its line in the edit box',
      ).toContain('the mic is gone');
    });

    page.submitAnswer = { body: { id: 'r9', number: 4 } };
    page.answerReject = 'the call is gone';
    buttonByText('Approve').click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.hf-ask .hf-line')?.textContent,
          'the refused answer draws in the deck',
        ).toContain('the call is gone');
      },
      { timeout: 2000 },
    );
    flushSync();
    expect(
      document.querySelector('.doc-editbox'),
      'precondition: the unmounted box is gone',
    ).toBeNull();
    expect(draftsFor(docScope(PATH)), 'the filing cleared the draft').toHaveLength(0);

    openSpy.mockResolvedValue({
      onFrame: null,
      resolved: undefined,
      flush: () => null,
      flushWorklet: () => undefined,
      stop: () => undefined,
    } as unknown as OpenedMic);
    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    window.dispatchEvent(
      new KeyboardEvent('keyup', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.hf-ask .mic')?.getAttribute('aria-label'),
          'the push-to-talk press opened the microphone',
        ).toBe('stop dictating');
      },
      { timeout: 2000 },
    );
    flushSync();
    const filler = { kind: 'line', tone: 'q', text: 'that was all filler · nothing to insert' };
    push(dictateSeat({ ...DICTATE_TAKE, notice: filler }));
    flushSync();
    expect(
      document.querySelector('.hf-ask .hf-line')?.textContent,
      'the push-to-talk press belongs to the deck box, not the stale edit box',
    ).toContain(filler.text);
  });

  /** **An edit box whose thread is resolved by a re-read closes its state.**
   *  The collapsed card leaves no stale edit line hiding the feedback box's
   *  landed warning. */
  it('clears the edit box state when a reread resolves its thread', async () => {
    const thread = {
      id: 't-edit-reread',
      anchor: {
        path: PATH,
        side: 'New',
        line: 2,
        content_hash: anchorHash('line two').toString(),
        context: ['line two'],
        base_ref: `doc:${PATH}`,
      },
      comments: [{ author: 'User', text: 'from before', at: 'x', review_id: null }],
      status: 'Open',
      created_at: 'x',
      updated_at: 'x',
      commit: null,
      resolution: { state: 'placed', line: 2, moved_from: null },
    };
    addDraft(docScope(PATH), {
      id: 'd-thread-reread',
      line: 3,
      text: 'a note to file',
      context: ['line three'],
    });
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [thread],
    });
    app = mount(Document, {
      target: document.body,
      props: {
        slot: SLOT,
        path: PATH,
        reviewable: true,
        handoff: null,
        connection: page.connection,
        dictation: true,
      },
    });
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    await landTruncatedFeedback();

    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    const edit = document.querySelector<HTMLButtonElement>('.doc-note button.rv-edit');
    if (edit === null) throw new Error('the thread turn drew no edit act');
    edit.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.rv-turnedit .mic');
    if (mic === null) throw new Error('the thread edit box drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.rv-turnedit .rv-dictateline')?.textContent,
        'the failed thread edit take draws its line in the box',
      ).toContain('the mic is gone');
    });
    expect(
      document.querySelector('.doc-bottom .hf-line'),
      'the edit failure line hides the feedback warning while the box stands',
    ).toBeNull();

    thread.status = 'Resolved';
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [thread],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.rv-turnedit'),
      'precondition: the unmounted box is gone',
    ).toBeNull();
    expect(
      document.querySelector('.doc-bottom .hf-line.warn')?.textContent,
      'the feedback warning draws again once the resolved card collapsed',
    ).toContain(TRUNCATED);
  });

  /** **Deleting the draft whose edit box is open clears the box's state.**
   *  The unmounted editor leaves no stale edit binding hiding the feedback
   *  box's landed warning. */
  it('clears the edit box state when its draft is deleted', async () => {
    addDraft(docScope(PATH), {
      id: 'd-edit-delete',
      line: 3,
      text: 'a note to fix',
      context: ['line three'],
    });
    drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();
    await landTruncatedFeedback();
    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');

    const card = (): HTMLElement => {
      const found = [...document.querySelectorAll<HTMLElement>('.doc-draft')].find((node) =>
        node.textContent?.includes('a note to fix'),
      );
      if (found === undefined) throw new Error('the edited draft card drew');
      return found;
    };
    const edit = [...card().querySelectorAll<HTMLButtonElement>('.rv-a')].find(
      (button) => button.textContent?.trim() === 'edit',
    );
    if (edit === undefined) throw new Error('the draft drew no edit act');
    edit.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-editbox .mic');
    if (mic === null) throw new Error('the edit box drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.doc-editbox .rv-dictateline')?.textContent,
        'the failed edit take draws its line in the edit box',
      ).toContain('the mic is gone');
    });
    expect(
      document.querySelector('.doc-bottom .hf-line'),
      'the edit failure line hides the feedback warning while the box stands',
    ).toBeNull();

    const del = [...card().querySelectorAll<HTMLButtonElement>('.rv-a')].find(
      (button) => button.textContent?.trim() === 'delete',
    );
    if (del === undefined) throw new Error('the draft drew no delete act');
    del.click();
    flushSync();
    const go = [...document.querySelectorAll<HTMLButtonElement>('.rv-delask .rv-a')].find(
      (button) => button.textContent?.trim() === 'delete',
    );
    if (go === undefined) throw new Error('the delete did not ask');
    go.click();
    flushSync();

    expect(document.querySelector('.doc-editbox'), 'the edit box went with its draft').toBeNull();
    expect(
      document.querySelector('.doc-compose .doc-dictateline'),
      'the block composer draws no failure line',
    ).toBeNull();
    expect(
      document.querySelector('.doc-bottom .hf-line.warn')?.textContent,
      'the feedback warning draws again once the edit box is gone',
    ).toContain(TRUNCATED);
  });

  /** **Resolving the thread whose edit box is open clears the edit box
   *  state.** The collapsed card leaves no stale edit binding hiding the
   *  feedback box's landed warning. */
  it('clears the edit box state when its thread is resolved', async () => {
    const thread = {
      id: 't-edit-resolve',
      anchor: {
        path: PATH,
        side: 'New',
        line: 2,
        content_hash: anchorHash('line two').toString(),
        context: ['line two'],
        base_ref: `doc:${PATH}`,
      },
      comments: [{ author: 'User', text: 'from before', at: 'x', review_id: null }],
      status: 'Open',
      created_at: 'x',
      updated_at: 'x',
      commit: null,
      resolution: { state: 'placed', line: 2, moved_from: null },
    };
    addDraft(docScope(PATH), {
      id: 'd-thread-resolve',
      line: 3,
      text: 'a note to file',
      context: ['line three'],
    });
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [thread],
    });
    app = mount(Document, {
      target: document.body,
      props: {
        slot: SLOT,
        path: PATH,
        reviewable: true,
        handoff: null,
        connection: page.connection,
        dictation: true,
      },
    });
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();

    const fbMic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (fbMic === null) throw new Error('the deep-link feedback box drew no mic');
    fbMic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-bottom .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();
    push(dictateSeat({ ...DICTATE_IDLE, notice: TRUNCATED_LANDED }));
    flushSync();
    expect(
      document.querySelector('.doc-bottom .hf-line.warn')?.textContent,
      'precondition: the feedback warning draws',
    ).toContain(TRUNCATED);
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-bottom .mic')?.getAttribute('aria-label'),
          'the feedback take has ended',
        ).toBe('dictate');
      },
      { timeout: 2000 },
    );

    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    const edit = document.querySelector<HTMLButtonElement>('.doc-note button.rv-edit');
    if (edit === null) throw new Error('the thread turn drew no edit act');
    edit.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.rv-turnedit .mic');
    if (mic === null) throw new Error('the thread edit box drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.rv-turnedit .rv-dictateline')?.textContent,
        'the failed thread edit take draws its line in the box',
      ).toContain('the mic is gone');
    });
    expect(
      document.querySelector('.doc-bottom .hf-line'),
      'the edit failure line hides the feedback warning while the box stands',
    ).toBeNull();

    // The store's re-read lands the thread resolved, collapsing the card.
    thread.status = 'Resolved';
    const resolve = [...document.querySelectorAll<HTMLButtonElement>('.doc-note .rv-a')].find(
      (button) => button.textContent?.trim() === 'resolve',
    );
    if (resolve === undefined) throw new Error('the thread drew no resolve act');
    resolve.click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.rv-turnedit'),
          'the edit box went with the card',
        ).toBeNull();
      },
      { timeout: 2000 },
    );
    flushSync();
    expect(
      document.querySelector('.doc-bottom .hf-line.warn')?.textContent,
      'the feedback warning draws again once the resolved card collapsed',
    ).toContain(TRUNCATED);
  });

  /** **Deleting the thread whose edit box is open clears the edit box
   *  state.** The removed card leaves no stale edit binding hiding the
   *  feedback box's landed warning. */
  it('clears the edit box state when its thread is deleted', async () => {
    const thread = {
      id: 't-edit-delete',
      anchor: {
        path: PATH,
        side: 'New',
        line: 2,
        content_hash: anchorHash('line two').toString(),
        context: ['line two'],
        base_ref: `doc:${PATH}`,
      },
      comments: [{ author: 'User', text: 'from before', at: 'x', review_id: null }],
      status: 'Open',
      created_at: 'x',
      updated_at: 'x',
      commit: null,
      resolution: { state: 'placed', line: 2, moved_from: null },
    };
    addDraft(docScope(PATH), {
      id: 'd-thread-delete',
      line: 3,
      text: 'a note to file',
      context: ['line three'],
    });
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [thread],
    });
    app = mount(Document, {
      target: document.body,
      props: {
        slot: SLOT,
        path: PATH,
        reviewable: true,
        handoff: null,
        connection: page.connection,
        dictation: true,
      },
    });
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    await landTruncatedFeedback();

    // Hold the delete's re-read until the cleared edit box is observed, then
    // emit the store's answer below with the thread gone.
    let heldReread = false;
    const read = page.connection.readDocument.bind(page.connection);
    page.connection.readDocument = (slot, asked, reviewable) => {
      if (!heldReread) {
        heldReread = true;
        return true;
      }
      return read(slot, asked, reviewable);
    };

    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    const edit = document.querySelector<HTMLButtonElement>('.doc-note button.rv-edit');
    if (edit === null) throw new Error('the thread turn drew no edit act');
    edit.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.rv-turnedit .mic');
    if (mic === null) throw new Error('the thread edit box drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.rv-turnedit .rv-dictateline')?.textContent,
        'the failed thread edit take draws its line in the box',
      ).toContain('the mic is gone');
    });
    expect(
      document.querySelector('.doc-bottom .hf-line'),
      'the edit failure line hides the feedback warning while the box stands',
    ).toBeNull();

    const card = document.querySelector<HTMLElement>('.doc-note:not(.doc-draft)');
    if (card === null) throw new Error('the thread card drew');
    const del = card.querySelector<HTMLButtonElement>('button[aria-label="delete this comment"]');
    if (del === null) throw new Error('the thread card drew no delete act');
    del.click();
    flushSync();
    const go = [...document.querySelectorAll<HTMLButtonElement>('.rv-delask .rv-a')].find(
      (button) => button.textContent?.trim() === 'delete',
    );
    if (go === undefined) throw new Error('the delete did not ask');
    go.click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.rv-turnedit'),
          'the edit box went with the deleted thread',
        ).toBeNull();
      },
      { timeout: 2000 },
    );

    // The store's re-read follows the delete, dropping the thread from the page.
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-note:not(.doc-draft)'),
          'the deleted thread card is gone',
        ).toBeNull();
      },
      { timeout: 2000 },
    );
    flushSync();
    expect(
      document.querySelector('.doc-bottom .hf-line.warn')?.textContent,
      'the feedback warning draws again once the deleted card collapsed',
    ).toContain(TRUNCATED);
  });

  /** **Cancelling the edit box's take card drops its landing arm.** The
   *  closed edit box keeps no binding, so a later landed notice is not
   *  appended to a box nothing draws. */
  it('drops the landing arm when the edit take card is cancelled', async () => {
    addDraft(docScope(PATH), {
      id: 'd-edit-abandon',
      line: 2,
      text: 'a note to fix',
      context: ['line two'],
    });
    drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const edit = [...document.querySelectorAll<HTMLButtonElement>('.doc-draft .rv-a')].find(
      (button) => button.textContent?.trim() === 'edit',
    );
    if (edit === undefined) throw new Error('the draft drew no edit act');
    edit.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-editbox .mic');
    if (mic === null) throw new Error('the edit box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-editbox .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    const abandon = document.querySelector<HTMLButtonElement>(
      '.doc-editbox [aria-label="abandon the take"]',
    );
    if (abandon === null) throw new Error('the take card drew no abandon act');
    abandon.click();
    flushSync();

    const cancel = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-editbox .rv-acts button'),
    ].find((button) => button.textContent?.trim() === 'cancel');
    if (cancel === undefined) throw new Error('the edit box drew no cancel');
    cancel.click();
    flushSync();
    expect(document.querySelector('.doc-editbox'), 'precondition: the edit box closed').toBeNull();

    // The closed box reopened before the landing flushes: a stranded arm would
    // place the landed words into the newly opened box's draft.
    push(dictateSeat(DICTATE_LANDED));
    const reopened = [...document.querySelectorAll<HTMLButtonElement>('.doc-draft .rv-a')].find(
      (button) => button.textContent?.trim() === 'edit',
    );
    if (reopened === undefined) throw new Error('the draft drew no edit act');
    reopened.click();
    flushSync();
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-editbox .rv-txarea')?.value,
      'the abandoned take did not append the landed words to the draft',
    ).toBe('a note to fix');
  });

  /** **A refused write keeps the edit box open.** The resolve guard returns
   *  on a failed write before clearing the box, so its words and line stand. */
  it('keeps the edit box open when its write is refused', async () => {
    const thread = {
      id: 't-edit-refused',
      anchor: {
        path: PATH,
        side: 'New',
        line: 2,
        content_hash: anchorHash('line two').toString(),
        context: ['line two'],
        base_ref: `doc:${PATH}`,
      },
      comments: [{ author: 'User', text: 'from before', at: 'x', review_id: null }],
      status: 'Open',
      created_at: 'x',
      updated_at: 'x',
      commit: null,
      resolution: { state: 'placed', line: 2, moved_from: null },
    };
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [thread],
    });
    app = mount(Document, {
      target: document.body,
      props: {
        slot: SLOT,
        path: PATH,
        reviewable: true,
        handoff: null,
        connection: page.connection,
        dictation: true,
      },
    });
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();

    const edit = document.querySelector<HTMLButtonElement>('.doc-note button.rv-edit');
    if (edit === null) throw new Error('the thread turn drew no edit act');
    edit.click();
    flushSync();
    expect(
      document.querySelector('.rv-turnedit'),
      'precondition: the edit box is open',
    ).not.toBeNull();
    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    const mic = document.querySelector<HTMLButtonElement>('.rv-turnedit .mic');
    if (mic === null) throw new Error('the thread edit box drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.rv-turnedit .rv-dictateline')?.textContent,
        'the failed thread edit take draws its line in the box',
      ).toContain('the mic is gone');
    });

    const send = page.connection.dispatch.bind(page.connection);
    page.connection.dispatch = (command, seat) => {
      if (
        typeof command === 'object' &&
        command !== null &&
        'set_review_thread_status' in command
      ) {
        return Promise.reject(new Error('the call is gone'));
      }
      return send(command, seat);
    };
    const resolve = [...document.querySelectorAll<HTMLButtonElement>('.doc-note .rv-a')].find(
      (button) => button.textContent?.trim() === 'resolve',
    );
    if (resolve === undefined) throw new Error('the thread drew no resolve act');
    resolve.click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-said')?.textContent,
          'the refused status write draws its sentence',
        ).toContain('the call is gone');
      },
      { timeout: 2000 },
    );
    flushSync();
    expect(
      document.querySelector('.rv-turnedit'),
      'the edit box stays open after the refusal',
    ).not.toBeNull();
    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-turnedit .rv-txarea')?.value,
      'the edit box keeps its words',
    ).toBe('from before');
    expect(
      document.querySelector('.rv-turnedit .rv-dictateline')?.textContent,
      'the edit box keeps its line',
    ).toContain('the mic is gone');
  });

  /** **Closing the edit box while its microphone is still opening cancels
   *  the pending capture and drops its landing arm.** Reopened on the draft,
   *  the box takes no late landed words and draws no late failure line. */
  it('cancels an edit take that is still opening when its box closes', async () => {
    addDraft(docScope(PATH), {
      id: 'd-edit-opening-cancel',
      line: 2,
      text: 'a note to fix',
      context: ['line two'],
    });
    const page = drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const edit = [...document.querySelectorAll<HTMLButtonElement>('.doc-draft .rv-a')].find(
      (button) => button.textContent?.trim() === 'edit',
    );
    if (edit === undefined) throw new Error('the draft drew no edit act');
    edit.click();
    flushSync();
    expect(
      document.querySelector('.doc-editbox'),
      'precondition: the edit box is open',
    ).not.toBeNull();

    let release: (value: OpenedMic) => void = () => {};
    const opened = new Promise<OpenedMic>((resolve) => {
      release = resolve;
    });
    vi.spyOn(Microphone, 'open').mockReturnValue(opened);
    const mic = document.querySelector<HTMLButtonElement>('.doc-editbox .mic');
    if (mic === null) throw new Error('the edit box drew no mic');
    mic.click();
    flushSync();
    const cancel = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-editbox .rv-acts button'),
    ].find((button) => button.textContent?.trim() === 'cancel');
    if (cancel === undefined) throw new Error('the edit box drew no cancel');
    cancel.click();
    flushSync();
    expect(document.querySelector('.doc-editbox'), 'precondition: the edit box closed').toBeNull();

    release({
      onFrame: null,
      resolved: undefined,
      flush: () => null,
      flushWorklet: () => undefined,
      stop: () => undefined,
    } as unknown as OpenedMic);
    await vi.waitFor(
      () => {
        const stops = (page.sent as Record<string, unknown>[])
          .map((command) => command['dictate_stop'])
          .filter((stop) => typeof stop === 'object' && stop !== null);
        expect(stops, 'the pending open is cancelled at the source').toContainEqual(
          expect.objectContaining({ submit: false }),
        );
      },
      { timeout: 2000 },
    );
    flushSync();

    const reopen = [...document.querySelectorAll<HTMLButtonElement>('.doc-draft .rv-a')].find(
      (button) => button.textContent?.trim() === 'edit',
    );
    if (reopen === undefined) throw new Error('the draft drew no edit act');
    reopen.click();
    flushSync();
    expect(
      document.querySelector('.doc-editbox'),
      'precondition: the edit box reopened on the draft',
    ).not.toBeNull();
    expect(
      document.querySelector<HTMLButtonElement>('.doc-editbox .mic')?.getAttribute('aria-label'),
      'the cancelled open left no live take',
    ).toBe('dictate');
    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-editbox .rv-txarea')?.value,
      'the landed notice appends nothing to the reopened box',
    ).toBe('a note to fix');
    expect(
      document.querySelector('.doc-editbox .rv-dictateline'),
      'the landed notice draws no failure line in the reopened box',
    ).toBeNull();
  });

  /** Write one draft through the page's own comment box. */
  function draftOneComment(): void {
    blockTarget('line two').click();
    flushSync();
    const composer = document.querySelector('textarea');
    if (!(composer instanceof HTMLTextAreaElement)) throw new Error('no composer');
    composer.value = 'a note to file';
    composer.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();
  }

  /** Delete the only draft through the draft card's own confirm flow. */
  function deleteTheDraft(): void {
    const del = [...document.querySelectorAll<HTMLButtonElement>('.doc-draft .rv-a')].find(
      (button) => button.textContent?.trim() === 'delete',
    );
    if (del === undefined) throw new Error('the draft drew no delete act');
    del.click();
    flushSync();
    const go = [...document.querySelectorAll<HTMLButtonElement>('.rv-delask .rv-a')].find(
      (button) => button.textContent?.trim() === 'delete',
    );
    if (go === undefined) throw new Error('the delete did not ask');
    go.click();
    flushSync();
  }

  it('cancels a feedback take and drops the panel when the last draft is deleted', async () => {
    const page = drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();

    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the deep-link feedback box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    mic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(document.querySelector('.doc-bottom .pop'), 'precondition: panel open').not.toBeNull();

    deleteTheDraft();

    expect(page.sent, 'the unsubmitted take was cancelled when its box left').toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });
    expect(document.querySelector('.doc-bottom .mic'), 'the box is gone').toBeNull();
    expect(document.querySelector('.doc-bottom .pop'), 'no feedback panel remains').toBeNull();
    expect(document.querySelector('.doc-bottom .tc'), "the take's card is gone").toBeNull();
  });

  it('drops the deck panel and feedback state when the parked ask leaves', async () => {
    const page = drawWithDictation('h-deck-leave');
    push(dictateSeat(DICTATE_IDLE));
    noteFiledReview('h-deck-leave', { reviewId: 'r9', number: 4 });
    expect(filedReviewFor('h-deck-leave'), 'precondition: the review is on record').not.toBeNull();

    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.hf-ask .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();

    mic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(document.querySelector('.hf-ask .pop'), 'precondition: deck panel open').not.toBeNull();
    page.sent.length = 0;

    pendingAsks = [];
    push({ wire: { composer: DICTATE_IDLE, pending_asks: [] }, refused: null });
    flushSync();

    expect(document.querySelector('.hf-ask'), 'the deck left').toBeNull();
    expect(page.sent, 'the unsubmitted take was cancelled with the ask').toEqual([
      { dictate_stop: { key: SLOT, submit: false } },
    ]);
    expect(document.querySelector('.doc-bottom .pop'), 'no panel in the deep-link slot').toBeNull();
    expect(document.querySelector('.doc-bottom .tc'), 'no take card survives').toBeNull();
    expect(filedReviewFor('h-deck-leave'), 'the old ask filed-review entry is gone').toBeNull();

    const before = page.sent.length;
    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    window.dispatchEvent(
      new KeyboardEvent('keyup', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    flushSync();
    await Promise.resolve();
    await Promise.resolve();
    flushSync();
    expect(
      (page.sent.slice(before) as Record<string, unknown>[]).some(
        (command) => command['dictate_stream'] !== undefined,
      ),
      'a push-to-talk hold starts no take after the ask left',
    ).toBe(false);
    expect(document.querySelector('.doc-bottom .tc'), 'no take card appears').toBeNull();

    const press = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(press);
    flushSync();
    expect(press.defaultPrevented, 'no stale panel state takes the Escape').toBe(false);
  });

  /** **A hand-off route that leaves forgets the review filed for it**, even
   *  when no ask was parked, so the module record does not outlive the route. */
  it('forgets the filed review when the route hand-off leaves with no parked ask', () => {
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-route-leave',
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    push({ wire: { composer: DICTATE_IDLE, pending_asks: [] }, refused: null });
    flushSync();
    noteFiledReview('h-route-leave', { reviewId: 'r9', number: 4 });
    expect(filedReviewFor('h-route-leave'), 'precondition: the review is on record').not.toBeNull();

    props.handoff = null;
    flushSync();

    expect(
      filedReviewFor('h-route-leave'),
      'the filed review for the left hand-off is forgotten',
    ).toBeNull();
  });

  /** **A route hand-off change does not forget a still-parked ask.** A
   *  popstate to another doc URL reuses the component; the previous id's
   *  review must stay while its ask is still in the seat's pending asks, so
   *  the dock retry or a reopened viewer still names it. */
  it('keeps the filed review when the route hand-off changes while its ask is still parked', () => {
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-route-stays',
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pendingAsks = [documentAsk('h-route-stays')];
    push({ wire: { composer: DICTATE_IDLE, pending_asks: pendingAsks }, refused: null });
    flushSync();
    noteFiledReview('h-route-stays', { reviewId: 'r9', number: 4 });
    expect(filedReviewFor('h-route-stays'), 'precondition: the review is on record').not.toBeNull();
    try {
      props.handoff = null;
      flushSync();

      expect(
        filedReviewFor('h-route-stays'),
        'the still-parked ask lost its filed review on a route change',
      ).not.toBeNull();
    } finally {
      forgetFiledReview('h-route-stays');
    }
  });

  /** **A seat read after a route hand-off change does not cancel an answer in
   *  flight.** The route effect reads the previous ask's pending state
   *  untracked, so a fresh record does not re-run it, bump the ask generation
   *  and drop the press; the Approve still dispatches and draws its finish
   *  line. */
  it('answers an in-flight press when a seat read lands after a route handoff change', async () => {
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-probe',
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pendingAsks = [documentAsk('h-probe'), documentAsk('h-other')];
    push({ wire: { composer: DICTATE_IDLE, pending_asks: pendingAsks }, refused: null });
    flushSync();

    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector('textarea');
    if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
    box.value = 'a note to file';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    // Hand the route to the other parked ask: the route effect reads the
    // previous ask's pending state here and must hold no dependency on the
    // seat record that a later read would re-run it on.
    props.handoff = 'h-other';
    flushSync();

    let release: () => void = () => {};
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    let heldDone: Promise<unknown> = Promise.resolve();
    const send = page.connection.dispatch.bind(page.connection);
    page.connection.dispatch = (command, seat) => {
      if (typeof command === 'object' && command !== null && 'submit_review' in command) {
        heldDone = held.then(() => send(command, seat));
        return heldDone;
      }
      return send(command, seat);
    };
    page.submitAnswer = { body: { id: 'r9', number: 4, summary: null, created_at: 'x' } };

    buttonByText('Approve').click();
    flushSync();

    // A seat read lands while the review is still filing.
    push({ wire: { composer: DICTATE_IDLE, pending_asks: pendingAsks }, refused: null });
    flushSync();

    release();
    await heldDone;
    await vi.waitFor(() => {
      expect(
        (page.sent as Record<string, Record<string, unknown>>[]).some(
          (command) => 'answer_document_hand_off' in command,
        ),
        'the deck answered',
      ).toBe(true);
      expect(document.querySelector('.doc-left')?.textContent, 'the finish line draws').toContain(
        'approved - review left (R4) - the agent has it.',
      );
    });
  });

  /** **A panel belongs to the box that opened it.** A feedback mic pressed
   *  once and its panel closed must leave no flag behind that closes an edit
   *  box's settings panel when the parked ask later resets. */
  it('keeps an edit box panel open when the ask resets after a closed feedback panel', () => {
    drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));

    const feedbackMic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (feedbackMic === null) throw new Error('the deck drew no mic');
    feedbackMic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(
      document.querySelector('.hf-ask .pop'),
      'precondition: feedback panel open',
    ).not.toBeNull();
    const close = document.querySelector<HTMLButtonElement>(
      '.hf-ask .pop button[aria-label="close dictation settings"]',
    );
    if (close === null) throw new Error('the feedback panel drew no close button');
    close.click();
    flushSync();
    expect(document.querySelector('.hf-ask .pop'), 'the feedback panel closed').toBeNull();

    draftOneComment();
    const edit = [...document.querySelectorAll<HTMLButtonElement>('.doc-draft .rv-a')].find(
      (button) => button.textContent?.trim() === 'edit',
    );
    if (edit === undefined) throw new Error('the draft drew no edit act');
    edit.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-editbox .mic');
    if (mic === null) throw new Error('the edit box drew no mic');
    mic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(
      document.querySelector('.doc-editbox .pop'),
      'precondition: edit panel open',
    ).not.toBeNull();

    pendingAsks = [];
    push({ wire: { composer: DICTATE_IDLE, pending_asks: [] }, refused: null });
    flushSync();

    expect(
      document.querySelector('.doc-editbox .pop'),
      "the edit box's panel stays open when the parked ask leaves",
    ).not.toBeNull();
  });

  /** **Submitting a comment closes the box's settings panel for good.** A
   *  panel flag left standing after the box went would swallow the next
   *  Escape on its own stale branch. */
  it('closes the composer panel state when a block comment is submitted', () => {
    drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));
    blockTarget('line two').click();
    flushSync();
    const mic = composeMic();
    mic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(document.querySelector('.doc-compose .pop'), 'precondition: panel open').not.toBeNull();

    const box = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    if (box === null) throw new Error('no composer');
    box.value = 'a note to file';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    // Focus the button so the keyboard-in-composer check runs on the box's
    // own control rather than the field it opened on.
    const comment = buttonByText('comment');
    comment.focus();
    comment.click();
    flushSync();

    expect(document.querySelector('.doc-compose'), 'the composer closed').toBeNull();
    const press = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(press);
    flushSync();
    expect(press.defaultPrevented, 'no stale panel state takes the Escape').toBe(false);
    expect(document.activeElement, 'focus does not fall to the page body').not.toBe(document.body);
  });

  /** **A block submit closes the composer's own panel, not an edit box's.**
   *  Only the composer that owns the panel may close it; the edit box's
   *  settings panel stays open with its box. */
  it('keeps the edit box panel open when a block comment is submitted', () => {
    drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();
    blockTarget('line two').click();
    flushSync();

    const edit = [...document.querySelectorAll<HTMLButtonElement>('.doc-draft .rv-a')].find(
      (button) => button.textContent?.trim() === 'edit',
    );
    if (edit === undefined) throw new Error('the draft drew no edit act');
    edit.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-editbox .mic');
    if (mic === null) throw new Error('the edit box drew no mic');
    mic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(
      document.querySelector('.doc-editbox .pop'),
      'precondition: edit panel open',
    ).not.toBeNull();

    const box = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    if (box === null) throw new Error('no composer');
    box.value = 'a second note to file';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    expect(document.querySelector('.doc-compose'), 'the composer closed').toBeNull();
    expect(
      document.querySelector('.doc-editbox .pop'),
      "submitting the block comment closed the edit box's panel",
    ).not.toBeNull();
  });

  /** **A block submit keeps the deck's open feedback panel.** The deck's
   *  settings panel is anchored to the deck, so a block comment submit closes
   *  only the composer's own panel; the feedback press keeps the deck's. */
  it('keeps the deck feedback panel open when a block comment is submitted', () => {
    drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));
    blockTarget('line two').click();
    flushSync();

    const deckMic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (deckMic === null) throw new Error('the deck drew no mic');
    deckMic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(document.querySelector('.hf-ask .pop'), 'precondition: deck panel open').not.toBeNull();

    const box = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    if (box === null) throw new Error('no composer');
    box.value = 'a note to file';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('comment').click();
    flushSync();

    expect(document.querySelector('.doc-compose'), 'the composer closed').toBeNull();
    expect(
      document.querySelector('.hf-ask .pop'),
      "submitting the block comment closed the deck's panel",
    ).not.toBeNull();
  });

  it('keeps focus off the page body when the panel loses its deep-link box', () => {
    drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();

    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the deep-link feedback box drew no mic');
    mic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(document.querySelector('.doc-bottom .pop'), 'precondition: panel open').not.toBeNull();

    deleteTheDraft();
    window.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
    );
    flushSync();

    expect(document.activeElement, 'focus does not fall to the page body').not.toBe(document.body);
  });

  it('starts a feedback take on a deep link when the push-to-talk key is held', async () => {
    const page = drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();

    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    window.dispatchEvent(
      new KeyboardEvent('keyup', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    const start = (page.sent as Record<string, Record<string, unknown>>[]).find(
      (command) => command['dictate_stream'] !== undefined,
    );
    expect(start?.['dictate_stream'], 'the take names this page').toMatchObject({
      surface: 'doc',
    });

    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the deep-link feedback box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), 'the card goes').toBeNull();
      },
      { timeout: 2000 },
    );
    const feedback = document.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder="feedback on the document..."]',
    );
    expect(feedback?.value, 'the words land in the deep-link box').toBe(
      'the second line reads well',
    );
  });

  /** **A landed take leaves no binding behind once its box is gone.** Hold
   *  push-to-talk after the last draft is deleted and nothing hidden starts. */
  it('starts no hidden take from the push-to-talk key after a feedback take landed and its box left', async () => {
    const page = drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();

    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the deep-link feedback box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    mic.click();
    await vi.waitFor(
      () => {
        expect(
          (page.sent as Record<string, unknown>[]).some((command) => {
            const stop = command['dictate_stop'] as { submit?: boolean } | undefined;
            return stop?.submit === true;
          }),
          'the take was submitted',
        ).toBe(true);
      },
      { timeout: 2000 },
    );
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), 'the card goes').toBeNull();
      },
      { timeout: 2000 },
    );

    deleteTheDraft();
    expect(
      document.querySelector('.doc-bottom .mic'),
      'the box left with the last draft',
    ).toBeNull();
    const before = page.sent.length;
    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    window.dispatchEvent(
      new KeyboardEvent('keyup', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    flushSync();
    await Promise.resolve();
    await Promise.resolve();
    flushSync();

    expect(
      (page.sent.slice(before) as Record<string, unknown>[]).some(
        (command) => command['dictate_stream'] !== undefined,
      ),
      'no hidden take was started from the push-to-talk key',
    ).toBe(false);
    expect(document.querySelector('.doc-bottom .tc'), 'no take card appears').toBeNull();
    expect(document.querySelector('.doc-bottom .pop'), 'no panel appears').toBeNull();
  });

  it('opens and closes the deep-link dictation panel on a held mic', () => {
    drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();

    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the deep-link feedback box drew no mic');
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      mic.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0 }));
      vi.advanceTimersByTime(451);
      flushSync();
      mic.dispatchEvent(new MouseEvent('pointerup', { bubbles: true, button: 0 }));
      flushSync();
      expect(
        document.querySelector('.doc-bottom .pop'),
        'the panel opens on a hold',
      ).not.toBeNull();

      const close = document.querySelector<HTMLButtonElement>(
        '.doc-bottom .pop button[aria-label="close dictation settings"]',
      );
      if (close === null) throw new Error('the panel drew no close button');
      close.click();
      flushSync();

      expect(document.querySelector('.doc-bottom .pop'), 'the panel closes').toBeNull();
      const feedback = document.querySelector<HTMLTextAreaElement>(
        'textarea[placeholder="feedback on the document..."]',
      );
      expect(document.activeElement, 'focus returns to the feedback box').toBe(feedback);
    } finally {
      vi.useRealTimers();
    }
  });

  /** **A live take owns the first Escape, the panel the second.** The panel
   *  may be open while a take records: one Escape cancels the take and leaves
   *  the panel drawn, the next closes the panel and returns the caret to the
   *  feedback box the take was spoken into. */
  it('cancels a live take before closing the dictation panel on Escape', async () => {
    const page = drawWithDictation(null);
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();

    const feedbackMic = (): HTMLButtonElement => {
      const found = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
      if (found === null) throw new Error('the deep-link feedback box drew no mic');
      return found;
    };
    feedbackMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );

    const mic = feedbackMic();
    mic.focus();
    mic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(document.querySelector('.doc-bottom .pop'), 'precondition: panel open').not.toBeNull();

    const close = document.querySelector<HTMLButtonElement>(
      '.doc-bottom .pop button[aria-label="close dictation settings"]',
    );
    if (close === null) throw new Error('the panel drew no close button');
    close.focus();

    const first = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
    close.dispatchEvent(first);
    flushSync();

    expect(page.sent, 'the first Escape cancels the unsubmitted take').toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });
    expect(document.querySelector('.doc-bottom .tc'), "the take's card is gone").toBeNull();
    expect(
      document.querySelector('.doc-bottom .pop'),
      'the take owns the first Escape, so the panel stays open',
    ).not.toBeNull();

    const second = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
    close.dispatchEvent(second);
    flushSync();

    expect(
      document.querySelector('.doc-bottom .pop'),
      'the second Escape closes the panel',
    ).toBeNull();
    const feedback = document.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder="feedback on the document..."]',
    );
    expect(feedback, 'the feedback box remounts once the take is cancelled').not.toBeNull();
    expect(document.activeElement, 'focus returns to the feedback box').toBe(feedback);
  });

  /** **The deck's feedback take says its own line.** A refused answer must
   *  not hold the deck's line through the next take: the opening line and
   *  the failed open's line both belong to the take the reader just began. */
  it('draws the feedback take line over a refused answer', async () => {
    const page = drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));

    page.answerReject = 'the call is gone';
    buttonByText('Approve').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain('the call is gone');
    });

    let rejectOpen: (why: unknown) => void = () => {};
    const opened = new Promise<never>((_resolve, reject) => {
      rejectOpen = reject;
    });
    const openSpy = vi.spyOn(Microphone, 'open').mockReturnValue(opened);
    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.click();

    await vi.waitFor(() => {
      expect(
        document.querySelector('.hf-ask .hf-line')?.textContent ?? '',
        'the opening line replaces the old refusal',
      ).toContain('opening the microphone...');
    });
    expect(
      document.querySelector('.hf-ask .hf-line')?.textContent ?? '',
      'and the old refusal is gone',
    ).not.toContain('the call is gone');

    rejectOpen('the mic is gone');
    await vi.waitFor(() => {
      expect(
        document.querySelector('.hf-ask .hf-line')?.textContent ?? '',
        'the failed open draws its own line',
      ).toContain('the mic is gone');
    });

    // A Not now refusal draws the deck's own line instead of a refused
    // answer; the next take's opening line must replace that one too.
    page.answerReject = 'the call is gone';
    buttonByText('Not now').click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.hf-ask .hf-line')?.textContent ?? '',
        'the Not now refusal draws its own line',
      ).toContain('Not sent - the connection is down.');
    });

    openSpy.mockReturnValue(new Promise<never>(() => {}));
    const micAgain = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (micAgain === null) throw new Error('the deck drew no mic');
    micAgain.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.hf-ask .hf-line')?.textContent ?? '',
        'the opening line replaces the Not now line',
      ).toContain('opening the microphone...');
    });
    expect(
      document.querySelector('.hf-ask .hf-line')?.textContent ?? '',
      'and the Not now line is gone',
    ).not.toContain('Not sent');
  });

  /** **The deck's answers wait while its own take runs.** The buttons sit
   *  beside the one box whose words they would send, so they must not answer
   *  with words still being spoken. */
  it('withdraws the deck answers while its feedback take runs', async () => {
    drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));

    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.hf-ask .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();

    expect(
      document.querySelector('.hf-ask .hf-acts-row'),
      'the deck answers stand down while its take runs',
    ).toBeNull();
    expect(
      [...document.querySelectorAll('button')].some(
        (button) => button.textContent?.trim() === 'Approve',
      ),
      'and Approve is not pressable mid-take',
    ).toBe(false);
  });

  /** **The deck's answers wait for its microphone open too.** Before the
   *  drawn delay the opening line is not shown and the take's card is not
   *  drawn, but the microphone is opening: a press there would answer with
   *  the pre-take words and leave the capture behind. */
  it('withdraws the deck answers while its microphone opens', async () => {
    const page = drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));

    let release: (value: OpenedMic) => void = () => {};
    const opened = new Promise<OpenedMic>((resolve) => {
      release = resolve;
    });
    vi.spyOn(Microphone, 'open').mockReturnValue(opened);
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
      if (mic === null) throw new Error('the deck drew no mic');
      mic.click();
      flushSync();

      expect(
        document.querySelector('.hf-ask .hf-acts-row'),
        'the deck answers stand down the moment the microphone opens',
      ).toBeNull();
      expect(
        [...document.querySelectorAll('button')].some(
          (button) => button.textContent?.trim() === 'Approve',
        ),
        'and Approve is not drawn while the microphone opens',
      ).toBe(false);
      expect(JSON.stringify(page.sent), 'no answer was dispatched mid-open').not.toContain(
        'answer_document_hand_off',
      );

      await vi.advanceTimersByTimeAsync(260);
      flushSync();
      expect(
        document.querySelector('.hf-ask .hf-acts-row'),
        'the answers stay down past the drawn delay',
      ).toBeNull();
      expect(JSON.stringify(page.sent), 'and no answer was dispatched after it').not.toContain(
        'answer_document_hand_off',
      );
    } finally {
      release({
        onFrame: null,
        resolved: undefined,
        flush: () => null,
        flushWorklet: () => undefined,
        stop: () => undefined,
      } as unknown as OpenedMic);
      await Promise.resolve();
      await Promise.resolve();
      flushSync();
      vi.useRealTimers();
    }
  });

  /** **The deck's opening line is its own take's.** A block composer opening
   *  its microphone past the delay must not make the parked deck say the
   *  microphone is opening or drop its answers. */
  it('keeps the deck answers when a block take opens', async () => {
    const pending = new Promise<never>(() => {});
    vi.spyOn(Microphone, 'open').mockReturnValue(pending);
    drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));
    blockTarget('line two').click();
    flushSync();

    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      composeMic().click();
      flushSync();
      await vi.advanceTimersByTimeAsync(260);
      flushSync();

      expect(
        document.querySelector('.hf-ask .hf-line')?.textContent ?? '',
        'the deck does not borrow the block box opening',
      ).not.toContain('opening the microphone');
      expect(
        document.querySelector('.hf-ask .hf-acts-row'),
        'and the deck answers stay up',
      ).not.toBeNull();
      expect(buttonByText('Approve'), 'with Approve still pressable').toBeDefined();
    } finally {
      vi.useRealTimers();
    }
  });

  /** **A block take's line stays with its box.** The deck draws no copy of
   *  a line that belongs to the block composer's microphone. */
  it('keeps a block take line out of the deck', async () => {
    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));
    blockTarget('line two').click();
    flushSync();
    composeMic().click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.doc-compose .doc-dictateline')?.textContent,
        'the block box says why its take failed',
      ).toContain('the mic is gone');
    });
    expect(document.querySelector('.hf-ask .hf-line'), 'the deck does not repeat it').toBeNull();
  });

  /** **A truncated feedback landing keeps its warning.** The landing ends the
   *  box's binding and fills its note, but the deck's line still says what the
   *  take lost until another box takes the floor or the ask resets. */
  it('keeps the truncated feedback warning after the take lands', async () => {
    drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));

    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.hf-ask .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    mic.click();
    flushSync();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();

    push(
      dictateSeat({
        ...DICTATE_IDLE,
        notice: {
          kind: 'landed',
          text: 'the second line reads well',
          truncated: true,
          generation: 1,
        },
      }),
    );
    flushSync();

    expect(
      document.querySelector<HTMLTextAreaElement>('.hf-ask textarea')?.value,
      'the landed words fill the deck note',
    ).toBe('the second line reads well');
    const warn = document.querySelector('.hf-ask .hf-line.warn');
    expect(warn?.textContent, 'the truncated take still warns in the deck').toContain(TRUNCATED);
  });

  /**
   * **The seat's carried words are the composer's to place, not this page's**
   * (#1360), even after this page has had a take of its own: the guard reads
   * whether a take is in flight, not the last box the page began - a stale
   * box must not be re-opened for words that are the composer's, nor draw the
   * truncated warn row about them.
   */
  it('draws nothing for a carried notice after this page has had a take', async () => {
    drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));
    blockTarget('line two').click();
    flushSync();
    composeMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-compose .takeline'), "the take's bar").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    composeMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-compose .takeline'), 'the bar goes').toBeNull();
      },
      { timeout: 2000 },
    );

    push(
      dictateSeat({
        ...DICTATE_IDLE,
        notice: {
          kind: 'landed',
          text: 'the unsent words',
          truncated: true,
          carried: true,
          generation: 4,
        },
      }),
    );
    flushSync();

    expect(
      document.body.textContent,
      'no warn row about words this page cannot hold',
    ).not.toContain(TRUNCATED);
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value ?? '',
      'and the stale box was not opened with words the composer owns',
    ).not.toContain('the unsent words');
  });

  /**
   * **A quick take the record never showed still lands.** The record a page
   * reads is written once per painted frame, so a press and a release can fold
   * into one write with no take in it at all: the arm is the press's own, and
   * the words land in the box that began the take all the same (the composer's
   * own quick-release case, the maintainer, 2026-10-15).
   */
  it('lands a take the record never showed, after a quick release', async () => {
    drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));
    blockTarget('line two').click();
    flushSync();

    composeMic().click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-compose .takeline'),
          "the take's bar, in the box's own line",
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );

    // The words land with the record never having shown a take: only the
    // press knows this take exists on the page's side.
    push(dictateSeat(DICTATE_LANDED));
    flushSync();

    // The reader's release: the take ends and the field comes back with the
    // words in it.
    composeMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-compose .takeline'), 'the bar goes').toBeNull();
      },
      { timeout: 2000 },
    );
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value,
      'the words of a take the record never showed',
    ).toBe('the second line reads well');
  });

  /**
   * **A take goes with its box, and a cancelled take leaves no arm behind.**
   * Closing the composer mid-take ends the take - without it the microphone
   * keeps capturing into a box nothing draws, and the words land where the
   * reader cannot see them - and produces no notice: an arm left standing
   * would ride the next landing on the seat, words this page's own take
   * never produced (the gate's F3, 2026-10-15).
   */
  it('ends the take when its box closes and places nothing from a later landing', async () => {
    const page = drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));
    blockTarget('line two').click();
    flushSync();

    composeMic().click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-compose .takeline'),
          "the take's bar, in the box's own line",
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();

    // The reader closes the box: the take is cancelled, and no notice is
    // coming for it.
    const cancel = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-compose-acts button'),
    ].find((button) => button.textContent?.trim() === 'cancel');
    if (cancel === undefined) throw new Error("the block's box drew no cancel");
    page.sent.length = 0;
    cancel.click();
    flushSync();

    expect(page.sent, 'a take outlived the box that closed').toEqual([
      { dictate_stop: { key: SLOT, submit: false } },
    ]);

    // A landing arrives on the seat all the same, and nothing places it: the
    // box stays closed, and no text of those words is anywhere.
    push(dictateSeat(DICTATE_LANDED));
    flushSync();

    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value ?? '',
      'words from a landing whose take was cancelled',
    ).toBe('');
  });

  /**
   * **A submitted take's words are never dropped silently here either.** The
   * reader finishes in the block's box, closes it while the record still
   * transcribes, and the words land afterwards: the box is opened again at
   * the row that began the take rather than the words going nowhere.
   */
  it('opens the box again when the words land after it closed', async () => {
    drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));
    blockTarget('line two').click();
    flushSync();

    composeMic().click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-compose .takeline'),
          "the take's bar, in the box's own line",
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    composeMic().click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();

    const cancel = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-compose-acts button'),
    ].find((button) => button.textContent?.trim() === 'cancel');
    if (cancel === undefined) throw new Error("the block's box drew no cancel");
    cancel.click();
    flushSync();

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value,
          'the words landed after the box closed and went nowhere the reader can see',
        ).toBe('the second line reads well');
      },
      { timeout: 2000 },
    );
  });

  /** **A landed take that reopens a closed box takes the caret.** The field
   *  the reopened box mounts takes focus with the landed words, even though
   *  focus was elsewhere when the notice arrived. */
  it('focuses the reopened markdown box when a closed-box take lands', async () => {
    drawTakeDoc('# hi\n\nline two\n\nline three');
    blockTarget('line two').click();
    flushSync();
    await startComposerTake();
    submitComposerTake();
    cancelComposer();
    expect(document.querySelector('.doc-compose'), 'precondition: the box closed').toBeNull();
    const outside = blockTarget('hi');
    outside.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the block outside holds focus').toBe(outside);

    landWords();
    await vi.waitFor(
      () => {
        const field = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
        expect(field?.value, 'the reopened box holds the landed words').toBe(
          'the second line reads well',
        );
      },
      { timeout: 2000 },
    );
    expect(document.activeElement, 'the reopened composer takes the caret').toBe(
      document.querySelector('.doc-compose textarea'),
    );
  });

  /** **A press on another line is another box.** The take goes with the
   *  exact target it began on, not merely the row: the hover target is live
   *  while it runs, and words aimed at line 2 must not land in line 1's
   *  composer. */
  it('cancels the take when the reader moves to another line mid-take', async () => {
    drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));

    const add = (line: string): HTMLButtonElement => {
      const found = [...document.querySelectorAll<HTMLButtonElement>('button.doc-add')].find(
        (button) => button.getAttribute('aria-label') === `comment on line ${line}`,
      );
      if (found === undefined) throw new Error(`no hover target for line ${line}`);
      return found;
    };

    add('2').click();
    flushSync();
    composeMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-compose .takeline'), "the take's bar").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();

    add('1').click();
    flushSync();
    // The server ends the cancelled take, as it does on the wire; the bar is
    // the record's, so the record is what says the take is over.
    push(dictateSeat(DICTATE_IDLE));
    flushSync();

    expect(
      document.querySelector('.doc-compose .takeline'),
      'the take ended with the box it belonged to',
    ).toBeNull();
    expect(
      document
        .querySelector<HTMLTextAreaElement>('.doc-compose textarea')
        ?.getAttribute('aria-label'),
      'and the box is the line the reader pressed',
    ).toBe('comment on line 1');

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value ?? '',
      'the cancelled take put no words in the new box',
    ).toBe('');
  });

  /** **A line composer reopens on its own line after a take.** The rows share
   *  one block here, so a reopen that kept only the row would come back as a
   *  section comment at line 2's block start, not at line 2's number. */
  it('reopens a line composer on the line it began, not the block', async () => {
    drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));

    blockTarget('line two').querySelector<HTMLButtonElement>('button.doc-add')?.click();
    flushSync();

    composeMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-compose .takeline'), "the take's bar").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    composeMic().click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();

    const cancel = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-compose-acts button'),
    ].find((button) => button.textContent?.trim() === 'cancel');
    if (cancel === undefined) throw new Error("the line's box drew no cancel");
    cancel.click();
    flushSync();

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    await vi.waitFor(
      () => {
        const field = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
        expect(field?.getAttribute('aria-label'), 'the box reopens on its own line').toBe(
          'comment on line 2',
        );
        expect(field?.value, 'with the words in it').toBe('the second line reads well');
      },
      { timeout: 2000 },
    );
  });

  it('reopens the line box when the same row switched to its block mid-take', async () => {
    const page = drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));

    blockTarget('hi').querySelector<HTMLButtonElement>('button.doc-add')?.click();
    flushSync();
    composeMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-compose .takeline'), "the take's bar").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    composeMic().click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();

    // The reader presses the block itself while the submitted take is on its
    // way back: same row, another target.
    blockTarget('hi').click();
    flushSync();
    expect(
      blockTarget('hi').classList.contains('target'),
      'precondition: the block box is open on the row',
    ).toBe(true);

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    await vi.waitFor(
      () => {
        const field = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
        expect(field?.getAttribute('aria-label'), 'the box returns to the line target').toBe(
          'comment on line 1',
        );
        expect(field?.value, 'with the landed words').toBe('the second line reads well');
      },
      { timeout: 2000 },
    );

    buttonByText('comment').click();
    flushSync();
    const sent = (page.sent as Record<string, Record<string, Record<string, unknown>>>[]).find(
      (command) => command['upsert_review_thread'] !== undefined,
    );
    const thread = sent?.['upsert_review_thread']?.['thread'];
    expect(thread?.['anchor']).toMatchObject({
      path: PATH,
      side: 'New',
      line: 1,
      context: ['# hi', 'line two', 'line three'],
      base_ref: `doc:${PATH}`,
    });
  });

  it('reopens a markdown composer under the row now holding the take line after a revision', async () => {
    const page = drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));
    blockTarget('line two').click();
    flushSync();

    composeMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-compose .takeline'), "the take's bar").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    composeMic().click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();

    const cancel = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-compose-acts button'),
    ].find((button) => button.textContent?.trim() === 'cancel');
    if (cancel === undefined) throw new Error("the block's box drew no cancel");
    cancel.click();
    flushSync();
    expect(document.querySelector('.doc-compose'), 'precondition: the box closed').toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\ninserted paragraph\n\nline two\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    await vi.waitFor(
      () => {
        const field = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
        expect(field?.value, 'the landed words are in the composer').toBe(
          'the second line reads well',
        );
      },
      { timeout: 2000 },
    );
    const opened = document.querySelector<HTMLElement>('.doc-block.target');
    expect(opened?.textContent, 'the box reopens under the row that now holds line two').toContain(
      'line two',
    );
    expect(opened?.textContent, 'not under the inserted row').not.toContain('inserted paragraph');
  });

  /** **A repeated line lands on the row that was taken, not the first row
   *  that happens to carry the same words.** */
  it('lands a text take on its own repeated line, not the first match', async () => {
    const page = drawTakeDoc('alpha\nalpha', 'text');
    const target = [...document.querySelectorAll<HTMLButtonElement>('button.doc-add')].find(
      (button) => button.getAttribute('aria-label') === 'comment on line 2',
    );
    if (target === undefined) throw new Error('no line 2 target');
    target.click();
    flushSync();
    await startComposerTake();
    submitComposerTake();
    cancelComposer();
    landWords();
    await vi.waitFor(
      () => {
        const field = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
        expect(field?.getAttribute('aria-label'), 'the box reopens on line 2').toBe(
          'comment on line 2',
        );
        expect(field?.value, 'with the landed words').toBe('the second line reads well');
      },
      { timeout: 2000 },
    );
    const rows = [...document.querySelectorAll('.doc-block')];
    expect(rows[1]?.classList.contains('target'), 'the second row holds the box').toBe(true);
    expect(rows[0]?.classList.contains('target'), 'the first repeated row does not').toBe(false);

    buttonByText('comment').click();
    flushSync();
    expect(filedThread(page)?.anchor).toMatchObject({
      path: PATH,
      side: 'New',
      line: 2,
      context: ['alpha'],
      base_ref: `doc:${PATH}`,
    });
  });

  /** **A repeated fence lands on the later row it was taken on.** Both
   *  blocks share the fence opener's text; the row covering the taken line
   *  wins over the first row carrying it. */
  it('lands a repeated fenced block take on the later block', async () => {
    const page = drawTakeDoc('```ts\nlet a = 1;\n```\n\n```ts\nlet a = 1;\n```');
    const blocks = [...document.querySelectorAll<HTMLElement>('.doc-block')];
    const last = blocks.at(-1);
    if (last === undefined) throw new Error('no fenced blocks');
    last.click();
    flushSync();
    await startComposerTake();
    submitComposerTake();
    cancelComposer();
    landWords();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value,
          'the landed words are in the reopened box',
        ).toBe('the second line reads well');
      },
      { timeout: 2000 },
    );
    const after = [...document.querySelectorAll<HTMLElement>('.doc-block')];
    expect(after.at(-1)?.classList.contains('target'), 'the later block holds the box').toBe(true);
    expect(after[0]?.classList.contains('target'), 'the first block does not').toBe(false);

    buttonByText('comment').click();
    flushSync();
    expect(filedThread(page)?.anchor).toMatchObject({
      line: 5,
      context: ['```ts', 'let a = 1;', '```'],
    });
  });

  /** **A row covering the taken line wins on normalized text:** an earlier
   *  row differs from the captured line in case and spacing, while the row
   *  covering the taken line carries the exact words; the composer stays on
   *  the row it was opened on. */
  it('keeps a take on the row covering its line when the normalized text matches', async () => {
    const page = drawTakeDoc('# hi\n\nFirst   line\n\nfirst line');
    const blocks = [...document.querySelectorAll<HTMLElement>('.doc-block')];
    const last = blocks.at(-1);
    if (last === undefined) throw new Error('no paragraph blocks');
    last.click();
    flushSync();
    await startComposerTake();
    submitComposerTake();
    cancelComposer();
    landWords();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value,
          'the landed words are in the reopened box',
        ).toBe('the second line reads well');
      },
      { timeout: 2000 },
    );
    const after = [...document.querySelectorAll<HTMLElement>('.doc-block')];
    expect(after.at(-1)?.classList.contains('target'), 'the later row holds the box').toBe(true);
    expect(after[1]?.classList.contains('target'), 'the earlier repeated row does not').toBe(false);

    buttonByText('comment').click();
    flushSync();
    expect(filedThread(page)?.anchor).toMatchObject({ line: 5, context: ['first line'] });
  });

  /** **A displaced markdown composer loses its typed draft, and the landed
   *  take's reopened box takes the caret like a deliberate open.** The box
   *  moves to the block that began the take, only the take's words remain,
   *  and the fresh field it mounts with takes focus. */
  it('discards a displaced markdown composer draft when the take lands', async () => {
    const page = drawTakeDoc('# hi\n\nline two\n\nline three');
    blockTarget('line two').click();
    flushSync();
    await startComposerTake();
    submitComposerTake();
    blockTarget('line three').click();
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.doc-compose textarea'),
          'the displaced composer draws its field',
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );
    const box = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    if (box === null) throw new Error('the displaced composer drew no field');
    box.value = 'a draft on line three';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    const outside = document.querySelector<HTMLElement>('.doc-block');
    if (outside === null) throw new Error('no block to hold focus');
    outside.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the block holds focus').toBe(outside);

    landWords();
    await vi.waitFor(
      () => {
        const field = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
        expect(field?.value, "the take's words replace the displaced draft").toBe(
          'the second line reads well',
        );
      },
      { timeout: 2000 },
    );
    expect(
      document.querySelector('.doc-block.target')?.textContent,
      'the box moved to the block that began the take',
    ).toContain('line two');
    expect(document.activeElement, 'the reopened composer takes the caret').toBe(
      document.querySelector('.doc-compose textarea'),
    );
    buttonByText('comment').click();
    flushSync();
    const thread = filedThread(page);
    expect(thread?.anchor).toMatchObject({ line: 3, context: ['line two'] });
    expect(thread?.comments[0]?.text, "the filed comment carries only the take's words").toBe(
      'the second line reads well',
    );
  });

  /** **A row move under a take card leaves no focus request behind.** With no
   *  field drawn, a composer control holding focus does not arm the caret for
   *  a field that mounts later. */
  it('leaves no pending composer focus when a revision moves a row under a take card', async () => {
    const page = drawTakeDoc('# hi\n\nline two\n\nline three');
    blockTarget('line two').click();
    flushSync();
    await startComposerTake();
    const mic = document.querySelector<HTMLButtonElement>('.doc-compose .mic');
    if (mic === null) throw new Error('the take box drew no mic');
    mic.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the mic holds focus').toBe(mic);

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\ninserted paragraph\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-compose .takeline'),
      'the take card moved with its row',
    ).not.toBeNull();

    const escape = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(escape);
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-compose textarea'),
          'the field mounts once the take ends',
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );
    expect(
      document.activeElement,
      'the later field does not take a caret nobody left in it',
    ).not.toBe(document.querySelector('.doc-compose textarea'));
  });

  /** **The deliberate open's caret request is spent once.** After the open
   *  focused its field and the reader moved focus outside, a later remount
   *  does not steal focus back into the textarea. */
  it('does not steal focus into a remounted markdown composer after a deliberate open', async () => {
    drawTakeDoc('# hi\n\nline two\n\nline three');
    blockTarget('line two').click();
    flushSync();
    const field = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    if (field === null) throw new Error('the composer did not open');
    expect(document.activeElement, 'precondition: the deliberate open focused the field').toBe(
      field,
    );
    const outside = document.querySelector<HTMLElement>('.doc-block');
    if (outside === null) throw new Error('no block to hold focus');
    outside.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the block holds focus').toBe(outside);

    await startComposerTake();
    const escape = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(escape);
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-compose textarea'),
          'the field remounts once the take ends',
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );
    expect(
      document.activeElement,
      'the spent open request does not refocus the remounted field',
    ).toBe(outside);
  });

  /** **A same-row landing that arrives while the take card replaces the
   *  field arms no caret request.** The landing replaces the line-target box
   *  on the same row with the take's block target while the field is
   *  unmounted; when the card ends and the field returns, the reader's focus
   *  outside stays outside. */
  it('does not steal focus when a same-row landing returns the box after the take card ends', async () => {
    drawTakeDoc('# hi\n\nline two\n\nline three');
    blockTarget('line two').click();
    flushSync();
    await startComposerTake();
    submitComposerTake();
    expect(
      document.querySelector('.doc-compose .takeline'),
      'precondition: the submitted take is still running',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-compose textarea'),
      'precondition: the take card replaces the field',
    ).toBeNull();

    const add = blockTarget('line two').querySelector<HTMLButtonElement>('button.doc-add');
    if (add === null) throw new Error('the row drew no line target');
    add.click();
    flushSync();
    expect(
      document.querySelector('.doc-compose textarea'),
      'precondition: the same-row switch did not bring the field back under the card',
    ).toBeNull();

    const outside = blockTarget('hi');
    outside.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the block outside holds focus').toBe(outside);

    landWords();
    flushSync();
    expect(
      document.querySelector('.doc-compose textarea'),
      'precondition: the take card still replaces the field when the landing arrives',
    ).toBeNull();
    expect(
      document.querySelector('.doc-compose .takeline'),
      'precondition: the take is still running at the landing',
    ).not.toBeNull();

    await vi.waitFor(
      () => {
        const field = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
        expect(field?.getAttribute('aria-label'), 'the landing returned the box to the block').toBe(
          'comment on this part of the document',
        );
        expect(field?.value, 'with the landed words').toBe('the second line reads well');
      },
      { timeout: 2000 },
    );
    expect(
      document.activeElement,
      'the returned field does not take a caret the reader left outside',
    ).toBe(outside);
  });

  /** **A row inserted at the taken line's number does not capture a landing.**
   *  The take resolves by its captured text, so the composer moves to the
   *  block that moved and the draft on the inserted row is discarded. */
  it('moves a markdown landing off a same-line revision insert onto the taken row', async () => {
    const page = drawTakeDoc('# hi\n\nline two\n\nline three');
    blockTarget('line two').click();
    flushSync();
    await startComposerTake();
    submitComposerTake();
    cancelComposer();
    expect(document.querySelector('.doc-compose'), 'precondition: the box closed').toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\ninserted line\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    blockTarget('inserted line').click();
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.doc-compose textarea'),
          'the inserted row draws its composer field',
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );
    const box = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    if (box === null) throw new Error('no composer field on the inserted row');
    box.value = 'a draft on the inserted row';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    landWords();
    await vi.waitFor(
      () => {
        const field = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
        expect(field?.value, "the take's words replace the inserted row's draft").toBe(
          'the second line reads well',
        );
      },
      { timeout: 2000 },
    );
    expect(
      document.querySelector('.doc-block.target')?.textContent,
      'the composer moved to the row that moved',
    ).toContain('line two');
    expect(
      blockTarget('inserted line').classList.contains('target'),
      'the inserted row does not keep the composer',
    ).toBe(false);
    buttonByText('comment').click();
    flushSync();
    const thread = filedThread(page);
    expect(thread?.anchor).toMatchObject({ line: 5, context: ['line two'] });
    expect(thread?.comments[0]?.text).toBe('the second line reads well');
  });

  /** **A re-hand's reading gap leaves the markdown composer, its draft and a
   *  live take alone.** The read resets to reading before the re-handed
   *  document lands, and the box re-resolves on the landed revision with the
   *  draft still in it. */
  it('keeps a markdown composer, its draft and its live take across a re-hand reading gap', async () => {
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();

    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    if (box === null) throw new Error('the composer did not open');
    box.value = 'a draft on line two';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    await startComposerTake();
    expect(
      document.querySelector('.doc-compose .takeline'),
      'precondition: the take is running',
    ).not.toBeNull();

    // A re-hand carries a new id: the read goes back to reading before it
    // lands, and the composer is not open on an empty document meanwhile.
    props.handoff = 'h-2';
    flushSync();
    expect(
      document.querySelector('.pending'),
      'precondition: the read is in flight',
    ).not.toBeNull();
    expect(page.sent, 'the reading gap did not cancel the live take').not.toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\ninserted paragraph\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      blockTarget('line two').classList.contains('target'),
      'the composer re-resolves onto the moved row',
    ).toBe(true);
    expect(blockTarget('inserted paragraph').classList.contains('target')).toBe(false);
    expect(
      document.querySelector('.doc-compose .takeline'),
      'the live take still runs after the re-hand',
    ).not.toBeNull();

    submitComposerTake();
    landWords();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value,
          'the draft survived the gap and the words landed after it',
        ).toBe('a draft on line two the second line reads well');
      },
      { timeout: 2000 },
    );
  });

  /** **A re-hand's reading gap leaves a thread edit box, its typed draft and
   *  its live take alone.** The read resets to reading before the re-handed
   *  document lands, and the box re-resolves on the landed revision with the
   *  draft still in it and the take still running. */
  it('keeps a thread edit box, its draft and its live take across a re-hand reading gap', async () => {
    const thread = {
      id: 't-edit-gap',
      anchor: {
        path: PATH,
        side: 'New',
        line: 2,
        content_hash: anchorHash('line two').toString(),
        context: ['line two'],
        base_ref: `doc:${PATH}`,
      },
      comments: [{ author: 'User', text: 'from before', at: 'x', review_id: null }],
      status: 'Open',
      created_at: 'x',
      updated_at: 'x',
      commit: null,
      resolution: { state: 'placed', line: 2, moved_from: null },
    };
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [thread],
      reviews: [],
    });
    flushSync();

    const edit = document.querySelector<HTMLButtonElement>('.doc-note button.rv-edit');
    if (edit === null) throw new Error('the thread turn drew no edit act');
    edit.click();
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.rv-turnedit .rv-txarea');
    if (box === null) throw new Error('the thread edit box did not open');
    box.value = 'a draft edit on the thread';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    vi.spyOn(Microphone, 'open').mockResolvedValue({
      onFrame: null,
      resolved: undefined,
      flush: () => null,
      flushWorklet: () => undefined,
      stop: () => undefined,
    } as unknown as OpenedMic);
    const mic = document.querySelector<HTMLButtonElement>('.rv-turnedit .mic');
    if (mic === null) throw new Error('the thread edit box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.rv-turnedit .takeline'),
          'precondition: the edit take is running',
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );

    props.handoff = 'h-2';
    flushSync();
    expect(
      document.querySelector('.pending'),
      'precondition: the read is in flight',
    ).not.toBeNull();
    expect(page.sent, 'the reading gap did not cancel the live edit take').not.toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [thread],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.rv-turnedit'),
      'the thread edit box is drawn again after the re-hand',
    ).not.toBeNull();
    expect(
      document.querySelector('.rv-turnedit .takeline'),
      'the live edit take still runs after the re-hand',
    ).not.toBeNull();
    const abandon = document.querySelector<HTMLButtonElement>(
      '.rv-turnedit [aria-label="abandon the take"]',
    );
    if (abandon === null) throw new Error('the take card drew no abandon act');
    abandon.click();
    flushSync();
    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-turnedit .rv-txarea')?.value,
      'the typed draft survived the reading gap',
    ).toBe('a draft edit on the thread');
    const cancel = [
      ...document.querySelectorAll<HTMLButtonElement>('.rv-turnedit .rv-acts button'),
    ].find((button) => button.textContent?.trim() === 'cancel');
    if (cancel === undefined) throw new Error('the edit box drew no cancel');
    cancel.click();
    flushSync();
  });

  /** **A landing that arrives while the read is in a re-hand's reading gap
   *  waits for the landed read.** The arm is not spent and the take is not
   *  forgotten on a reading state that holds no row for it: the words settle
   *  on the row the landed revision holds for the take. */
  it('reopens a markdown take on its row when its notice lands before the re-handed read', async () => {
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();

    blockTarget('line two').click();
    flushSync();
    await startComposerTake();
    submitComposerTake();
    cancelComposer();
    expect(document.querySelector('.doc-compose'), 'precondition: the box closed').toBeNull();

    props.handoff = 'h-2';
    flushSync();
    expect(
      document.querySelector('.pending'),
      'precondition: the read is in flight',
    ).not.toBeNull();
    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    expect(document.querySelector('.doc-compose'), 'the reading gap opens no box').toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\ninserted paragraph\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value,
          'the landed words settle in the reopened box',
        ).toBe('the second line reads well');
      },
      { timeout: 2000 },
    );
    expect(
      blockTarget('line two').classList.contains('target'),
      'the box reopens on the row the landed revision holds for the take',
    ).toBe(true);
    expect(blockTarget('inserted paragraph').classList.contains('target')).toBe(false);
  });

  /** **An edit take lands in its edit draft even while the read is a
   *  re-hand's gap.** The edit take's words belong to the edit draft
   *  (`edit.draft`) rather than a row target, so they are not deferred to the
   *  landed read: the reopened box still holds them after the record has
   *  moved past the notice. The edit box itself draws under the row holding
   *  the draft and unmounts with the rows. */
  it('lands an edit take into its draft during a re-hand reading gap', async () => {
    addDraft(docScope(PATH), {
      id: 'd-edit-gap',
      line: 2,
      text: 'a note to fix',
      context: ['line two'],
    });
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();

    const edit = [...document.querySelectorAll<HTMLButtonElement>('.doc-draft .rv-a')].find(
      (button) => button.textContent?.trim() === 'edit',
    );
    if (edit === undefined) throw new Error('the draft drew no edit act');
    edit.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-editbox .mic');
    if (mic === null) throw new Error('the edit box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-editbox .takeline'),
          "the take's bar takes the edit box line",
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    mic.click();
    flushSync();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();

    props.handoff = 'h-2';
    flushSync();
    expect(
      document.querySelector('.pending'),
      'precondition: the read is in flight',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-editbox'),
      'precondition: the edit box unmounted with the rows',
    ).toBeNull();

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    // The record moves past the notice while the read is still out.
    push(dictateSeat(DICTATE_IDLE));
    flushSync();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.doc-editbox .rv-txarea')?.value,
          'the words land in the edit draft despite the gap',
        ).toBe('a note to fix the second line reads well');
      },
      { timeout: 2000 },
    );
  });

  /** **A vanished composer closes only its own box's take.** A submitted take
   *  bound to another row keeps its binding while the open composer's row is
   *  removed, and its words land and reopen on the row it was spoken into. */
  it('lands a submitted take on its own row when another row the composer sat on vanishes', async () => {
    const page = drawTakeDoc('# hi\n\nline two\n\nline three');
    blockTarget('line two').click();
    flushSync();
    await startComposerTake();
    submitComposerTake();
    cancelComposer();
    expect(document.querySelector('.doc-compose'), 'precondition: the box closed').toBeNull();

    blockTarget('line three').click();
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: the box is open on the row that will vanish',
    ).not.toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(document.querySelector('.doc-compose'), 'the vanished row closed its box').toBeNull();

    landWords();
    await vi.waitFor(
      () => {
        const field = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
        expect(field?.value, 'the submitted words are in the reopened box').toBe(
          'the second line reads well',
        );
      },
      { timeout: 2000 },
    );
    expect(
      blockTarget('line two').classList.contains('target'),
      'the box reopens on the row the take was spoken into',
    ).toBe(true);
    buttonByText('comment').click();
    flushSync();
    expect(filedThread(page)?.anchor).toMatchObject({ line: 3, context: ['line two'] });
  });

  /** **A vanished foreign composer's row leaves another box's take bound.**
   *  The take's binding follows its own line, not a composer at the take's
   *  stale ordinal: when that composer's row vanishes, the submitted take is
   *  neither cancelled nor forgotten, and the landing reopens on the row its
   *  line resolves to. */
  it('keeps a submitted take bound when a foreign composer row vanishes', async () => {
    const page = drawTakeDoc('# hi\n\nline two\n\nline three');
    blockTarget('line two').click();
    flushSync();
    await startComposerTake();
    submitComposerTake();
    cancelComposer();
    expect(document.querySelector('.doc-compose'), 'precondition: the box closed').toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\ninserted\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    blockTarget('inserted').click();
    flushSync();
    expect(
      blockTarget('inserted').classList.contains('target'),
      'precondition: the foreign composer is open at the take old row',
    ).toBe(true);

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('line two\n\n'),
      reviewable: true,
      content_hash: '44',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(document.querySelector('.doc-compose'), 'the vanished row closed its box').toBeNull();

    landWords();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value,
          'the take still lands after the foreign row vanished',
        ).toBe('the second line reads well');
      },
      { timeout: 2000 },
    );
    expect(
      blockTarget('line two').classList.contains('target'),
      'the box reopens on the row the take was spoken into',
    ).toBe(true);
    buttonByText('comment').click();
    flushSync();
    expect(filedThread(page)?.anchor).toMatchObject({ line: 1, context: ['line two'] });
  });

  /** **A vanished markdown composer's row leaves another box's take and panel
   *  alone.** The deck's live feedback take stays on its card with its
   *  settings panel open, is not cancelled, and its words reach its box. */
  it('keeps a live feedback take and its panel when an unrelated markdown composer row vanishes', async () => {
    const page = drawTakeDoc('# hi\nline two\nline three');
    blockTarget('line two').click();
    flushSync();
    const deckMic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (deckMic === null) throw new Error('the deck drew no mic');
    deckMic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    deckMic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.hf-ask .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    expect(document.querySelector('.hf-ask .pop'), 'precondition: deck panel open').not.toBeNull();
    page.sent.length = 0;

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'the markdown composer closed with its row',
    ).toBeNull();
    expect(document.querySelector('.hf-ask .tc'), "the deck's take card survives").not.toBeNull();
    expect(document.querySelector('.hf-ask .pop'), "the deck's panel stays open").not.toBeNull();
    expect(page.sent, 'the feedback take was not cancelled').not.toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });

    landWords();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.hf-ask textarea')?.value,
          'the feedback words land in the deck box',
        ).toBe('the second line reads well');
      },
      { timeout: 2000 },
    );
  });

  /** **A foreign composer at a stale take ordinal never inherits the take.**
   *  The take's binding follows its own row by identity: after the first
   *  insertion moves the taken row off its ordinal and a second moves a
   *  foreign composer opened at the take's old ordinal, the words still
   *  land and file against the taken row, not the inserted row. */
  it('keeps a submitted take bound to its own line after a foreign composer moves', async () => {
    const page = drawTakeDoc('# hi\n\nline two\n\nline three');
    blockTarget('line two').click();
    flushSync();
    await startComposerTake();
    submitComposerTake();
    cancelComposer();
    expect(document.querySelector('.doc-compose'), 'precondition: the box closed').toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\ninserted\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    blockTarget('inserted').click();
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.doc-compose textarea'),
          'the inserted row draws its composer field',
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );
    const box = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    if (box === null) throw new Error('the inserted row drew no composer field');
    box.value = 'a draft on the inserted row';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nnew top\n\ninserted\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '44',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      blockTarget('inserted').classList.contains('target'),
      'precondition: the foreign composer followed the inserted row',
    ).toBe(true);

    landWords();
    await vi.waitFor(
      () => {
        const field = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
        expect(field?.value, "the take's words replaced the foreign draft").toBe(
          'the second line reads well',
        );
      },
      { timeout: 2000 },
    );
    expect(
      blockTarget('line two').classList.contains('target'),
      'the box reopens on the row the take was spoken into',
    ).toBe(true);
    expect(
      blockTarget('inserted').classList.contains('target'),
      'the inserted row does not keep the box',
    ).toBe(false);
    buttonByText('comment').click();
    flushSync();
    expect(filedThread(page)?.anchor).toMatchObject({ line: 7, context: ['line two'] });
  });

  /** **A live take follows its markdown row across a revision and Escape
   *  cancels it.** The moved row keeps the take bound (not cancelled), and
   *  Escape on the box cancels the composer's own take. */
  it('keeps a live markdown take across a revision that moves its row and cancels it on Escape', async () => {
    const page = drawTakeDoc('# hi\n\nline two\n\nline three');
    blockTarget('line two').click();
    flushSync();
    await startComposerTake();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\ninserted paragraph\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      JSON.stringify(page.sent),
      'the live take was not cancelled by the revision',
    ).not.toContain('dictate_stop');
    expect(
      document.querySelector('.doc-compose .takeline'),
      'the live take still runs in the moved box',
    ).not.toBeNull();
    expect(
      blockTarget('line two').classList.contains('target'),
      'the box follows the moved row',
    ).toBe(true);
    expect(
      blockTarget('inserted paragraph').classList.contains('target'),
      'the inserted row does not hold the box',
    ).toBe(false);

    const escape = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(escape);
    flushSync();
    expect(escape.defaultPrevented, 'the composer own take claims Escape').toBe(true);
    expect(page.sent, 'Escape cancels the composer own take').toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });
  });

  /** **A live take follows its line when the line is edited in place and
   *  then moved.** The row binding keeps the take's captured line text in
   *  step, so the insertion above the edited row moves the box and the
   *  landing with it rather than cancelling the take or resolving the stale
   *  words. */
  it('keeps a live markdown take bound across an in-place edit and a row move', async () => {
    const page = drawTakeDoc('# hi\n\nline two\n\nline three');
    blockTarget('line two').click();
    flushSync();
    await startComposerTake();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two edited\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      JSON.stringify(page.sent),
      'the in-place edit did not cancel the live take',
    ).not.toContain('dictate_stop');
    expect(
      blockTarget('line two edited').classList.contains('target'),
      'the box stays on the edited row',
    ).toBe(true);

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\ninserted paragraph\n\nline two edited\n\nline three'),
      reviewable: true,
      content_hash: '44',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      JSON.stringify(page.sent),
      'the insertion above did not cancel the live take',
    ).not.toContain('dictate_stop');
    expect(
      document.querySelector('.doc-compose .takeline'),
      'the live take still runs in the moved box',
    ).not.toBeNull();
    expect(
      blockTarget('line two edited').classList.contains('target'),
      'the box follows the edited row to its new line',
    ).toBe(true);
    expect(
      blockTarget('inserted paragraph').classList.contains('target'),
      'the inserted row does not hold the box',
    ).toBe(false);

    submitComposerTake();
    cancelComposer();
    landWords();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value,
          'the landed words reopen on the edited row',
        ).toBe('the second line reads well');
      },
      { timeout: 2000 },
    );
    buttonByText('comment').click();
    flushSync();
    expect(filedThread(page)?.anchor).toMatchObject({
      line: 5,
      context: ['line two edited'],
    });
  });

  /** **Escape keys the take to the open composer's own box, not a stale
   *  ordinal.** A foreign composer opened at the take's old row does not own
   *  the submitted take: Escape closes its settings panel instead of
   *  cancelling the take, and the landing still reopens on the taken row. */
  it('closes a foreign markdown composer panel on Escape without cancelling the submitted take', async () => {
    const page = drawTakeDoc('# hi\n\nline two\n\nline three');
    blockTarget('line two').click();
    flushSync();
    await startComposerTake();
    submitComposerTake();
    cancelComposer();
    expect(document.querySelector('.doc-compose'), 'precondition: the box closed').toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\ninserted\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    blockTarget('inserted').click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-compose .mic');
    if (mic === null) throw new Error('the foreign composer drew no mic');
    mic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(
      document.querySelector('.doc-compose .pop'),
      'precondition: the foreign composer panel is open',
    ).not.toBeNull();

    const before = page.sent.length;
    const escape = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(escape);
    flushSync();
    expect(escape.defaultPrevented, 'Escape closes the panel').toBe(true);
    expect(document.querySelector('.doc-compose .pop'), 'the panel closes').toBeNull();
    expect(document.querySelector('.doc-compose'), 'the composer stays open').not.toBeNull();
    expect(
      page.sent.slice(before),
      'the foreign composer does not cancel the submitted take',
    ).toEqual([]);

    landWords();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value,
          'the landed words reopen on the taken row',
        ).toBe('the second line reads well');
      },
      { timeout: 2000 },
    );
    expect(
      blockTarget('line two').classList.contains('target'),
      'the composer moved to the row the take was spoken into',
    ).toBe(true);
    expect(
      blockTarget('inserted').classList.contains('target'),
      'the inserted row does not keep the box',
    ).toBe(false);
  });

  /** **A submitted markdown take whose row is removed is not cancelled.**
   *  The stop would read as an abandon and drop the kept words; the binding
   *  is dropped instead so nothing lands even if the row returns. */
  it('does not cancel a submitted take when a revision removes its row', async () => {
    const page = drawTakeDoc('# hi\n\nline two\n\nline three');
    blockTarget('line two').click();
    flushSync();
    await startComposerTake();
    submitComposerTake();
    expect(
      document.querySelector('.doc-compose .takeline'),
      'precondition: the submitted take draws its card',
    ).not.toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(page.sent, 'a submitted take is not cancelled').not.toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });
    expect(document.querySelector('.doc-compose'), 'the composer closed with its row').toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '44',
      threads: [],
      reviews: [],
    });
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    landWords();
    expect(
      document.querySelector('.doc-compose'),
      'the dropped binding does not reopen a box when the row returns',
    ).toBeNull();
  });

  /** **A microphone-opening turn in a removed row is cancelled.** The box has
   *  gone, so the queued abandon stops the take as it starts. */
  it('cancels a mic-opening take when a revision removes its row', async () => {
    const page = drawTakeDoc('# hi\n\nline two\n\nline three');
    blockTarget('line two').click();
    flushSync();
    let release: (value: OpenedMic) => void = () => {};
    const opened = new Promise<OpenedMic>((resolve) => {
      release = resolve;
    });
    const spy = vi.spyOn(Microphone, 'open').mockReturnValue(opened);
    try {
      composeMic().click();
      flushSync();
      page.emit({
        kind: 'document_read',
        session: SLOT,
        path: PATH,
        document_kind: 'markdown',
        bytes: btoa('# hi'),
        reviewable: true,
        content_hash: '43',
        threads: [],
        reviews: [],
      });
      flushSync();
      expect(document.querySelector('.doc-compose'), 'the composer closed with its row').toBeNull();

      release({
        onFrame: null,
        resolved: undefined,
        flush: () => null,
        flushWorklet: () => undefined,
        stop: () => undefined,
      } as unknown as OpenedMic);
      await Promise.resolve();
      await Promise.resolve();
      flushSync();
      await vi.waitFor(
        () => {
          expect(page.sent, 'the opening take was cancelled').toContainEqual({
            dictate_stop: { key: SLOT, submit: false },
          });
        },
        { timeout: 2000 },
      );
    } finally {
      spy.mockRestore();
    }
  });

  /** **A markdown take whose row is gone at landing drops its words.** No
   *  composer reopens, nothing is appended, and a fresh press opens empty. */
  it('drops a landed markdown take whose row a revision removed', async () => {
    const page = drawTakeDoc('# hi\n\nline two\n\nline three');
    blockTarget('line three').click();
    flushSync();
    await startComposerTake();
    submitComposerTake();
    cancelComposer();
    expect(document.querySelector('.doc-compose'), 'precondition: the box closed').toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();

    landWords();
    expect(document.querySelector('.doc-compose'), 'nothing reopens').toBeNull();
    expect(
      [...document.querySelectorAll('.doc-block')].some((block) =>
        block.classList.contains('target'),
      ),
      'no row is marked',
    ).toBe(false);
    expect(
      [...document.querySelectorAll<HTMLTextAreaElement>('textarea')].some((field) =>
        field.value.includes('the second line reads well'),
      ),
      'the words are not appended to any field',
    ).toBe(false);
    expect(
      (page.sent as Record<string, Record<string, unknown>>[]).some(
        (command) => 'upsert_review_thread' in command,
      ),
      'no comment is filed with the dropped words',
    ).toBe(false);

    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    blockTarget('line two').click();
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value,
          'a fresh composer opens empty',
        ).toBe('');
      },
      { timeout: 2000 },
    );
  });

  /** **A dropped landing leaves no take binding behind.** With the row gone,
   *  the push-to-talk key offers no box and starts nothing: no hidden
   *  composing take survives the dropped words. */
  it('leaves no take binding after a landed take whose row is gone', async () => {
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    app = mount(Document, {
      target: document.body,
      props: {
        slot: SLOT,
        path: PATH,
        reviewable: true,
        handoff: null,
        connection: page.connection,
        dictation: true,
      },
    });
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    blockTarget('line three').click();
    flushSync();
    await startComposerTake();
    submitComposerTake();
    cancelComposer();
    expect(document.querySelector('.doc-compose'), 'precondition: the box closed').toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    landWords();
    expect(document.querySelector('.doc-compose'), 'nothing reopens').toBeNull();
    // End this page's own capture so the push-to-talk key could begin a new
    // take if any box were bound.
    window.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
    );
    flushSync();

    const before = page.sent.length;
    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    window.dispatchEvent(
      new KeyboardEvent('keyup', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    flushSync();
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    flushSync();
    expect(
      (page.sent.slice(before) as Record<string, unknown>[]).some(
        (command) => command['dictate_stream'] !== undefined,
      ),
      'push-to-talk starts no take when no box is bound',
    ).toBe(false);
    expect(document.querySelector('.doc-compose'), 'no composer appears').toBeNull();
  });

  /** **A revision closes the composer and cancels its live take when the row
   *  is gone**, leaving no binding for a later landing to place words into. */
  it('closes the composer and cancels its live take when a revision removes the row', async () => {
    const page = drawTakeDoc('# hi\nline two\nline three');
    blockTarget('line two').click();
    flushSync();
    await startComposerTake();
    expect(
      document.querySelector('.doc-compose .takeline'),
      'precondition: the take is running',
    ).not.toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(page.sent, 'the live take was cancelled with the box').toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });
    expect(document.querySelector('.doc-compose'), 'the composer closed with its row').toBeNull();

    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    landWords();
    expect(document.querySelector('.doc-compose'), 'a later landing reopens nothing').toBeNull();
  });

  /** **When the taken row no longer carries the words, the nearest row
   *  carrying them takes the box** - not the first one in the document. */
  it('lands a repeated-row take on the carrying row nearest its taken line', async () => {
    const page = drawTakeDoc('# hi\n\nline two\n\nline two\n\nline two');
    const blocks = [...document.querySelectorAll<HTMLElement>('.doc-block')];
    const last = blocks.at(-1);
    if (last === undefined) throw new Error('no paragraphs');
    last.click();
    flushSync();
    await startComposerTake();
    submitComposerTake();
    cancelComposer();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline two\n\nchanged'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    landWords();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value,
          'the landed words are in the reopened box',
        ).toBe('the second line reads well');
      },
      { timeout: 2000 },
    );
    const after = [...document.querySelectorAll<HTMLElement>('.doc-block')];
    expect(after[2]?.classList.contains('target'), 'the nearest carrying row holds the box').toBe(
      true,
    );
    expect(after[1]?.classList.contains('target'), 'the first carrying row does not').toBe(false);
    expect(after[3]?.classList.contains('target'), 'the changed row does not').toBe(false);

    buttonByText('comment').click();
    flushSync();
    expect(filedThread(page)?.anchor).toMatchObject({ line: 5, context: ['line two'] });
  });

  /** **A feedback take goes with the ask it was spoken into.** A new parked
   *  ask replaces the deck's box, so an unsubmitted capture must not outlive
   *  it and record into a box nothing draws. */
  it('cancels a feedback take when the parked ask changes', async () => {
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();

    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.hf-ask .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    page.sent.length = 0;

    props.handoff = 'h-2';
    pushAsk('h-2', 'a second look at the plan');
    push({ wire: { composer: DICTATE_TAKE, pending_asks: pendingAsks }, refused: null });
    flushSync();

    expect(
      document.querySelector('.hf-ask .tc'),
      "the old ask's lingering take draws no card under the new ask's deck",
    ).toBeNull();
    expect(page.sent, 'a take outlived the ask it was spoken into').toEqual([
      { dictate_stop: { key: SLOT, submit: false } },
    ]);
  });

  /** **The ask leaving clears the deck's take binding even with a deep-link
   *  box drawn.** A draft keeps the bottom feedback box on the page, and the
   *  record's lingering take must not draw a card there after the ask left. */
  it('draws no take card for the deck take once the ask leaves with drafts on the page', async () => {
    drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();

    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.hf-ask .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();

    pendingAsks = [];
    push({ wire: { composer: DICTATE_TAKE, pending_asks: [] }, refused: null });
    flushSync();

    expect(document.querySelector('.hf-ask'), 'the deck left with the ask').toBeNull();
    expect(
      document.querySelector('.doc-bottom .tc'),
      'the old take draws no card in the deep-link box',
    ).toBeNull();
  });

  /** **A feedback take goes with the deck.** The ask leaving unmounts the
   *  deck even while the viewer stays, and the capture must end with it. */
  it('cancels a feedback take when the deck leaves with the ask', async () => {
    const page = drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));

    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.hf-ask .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    page.sent.length = 0;

    push({ wire: { composer: DICTATE_TAKE, pending_asks: [] }, refused: null });
    flushSync();
    expect(document.querySelector('.hf-ask'), 'the deck left with the ask').toBeNull();
    expect(page.sent, 'a take outlived the deck it was spoken into').toEqual([
      { dictate_stop: { key: SLOT, submit: false } },
    ]);
  });

  /** **The ask leaving is the deck's reset, not a block take's.** The block
   *  composer keeps its take and its landing when the parked hand-off leaves;
   *  clearing the page's take binding would consume the words and drop them. */
  it('keeps a block-comment take when the parked ask leaves, so its words land', async () => {
    drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));
    blockTarget('line two').click();
    flushSync();
    composeMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-compose .takeline'), "the take's bar").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();

    pendingAsks = [];
    push({ wire: { composer: DICTATE_TAKE, pending_asks: [] }, refused: null });
    flushSync();
    expect(document.querySelector('.hf-ask'), 'the deck left with the ask').toBeNull();

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    composeMic().click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-compose .takeline'), 'the bar goes').toBeNull();
      },
      { timeout: 2000 },
    );
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-compose textarea')?.value,
      'the words still land in the block box that began the take',
    ).toBe('the second line reads well');
  });

  /** **A submitted feedback take is left to land when the ask leaves.** Its
   *  words are already on their way back to the box; the deck reset keeps the
   *  binding so they reach it. */
  it('lets a submitted feedback take land in its box when the ask leaves', async () => {
    const page = drawWithDictation();
    push(dictateSeat(DICTATE_IDLE));
    draftOneComment();

    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.hf-ask .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();

    // Finish the take so it is submitted and still draining when the ask goes.
    mic.click();
    flushSync();
    pendingAsks = [];
    push({ wire: { composer: DICTATE_TAKE, pending_asks: [] }, refused: null });
    flushSync();
    expect(document.querySelector('.hf-ask'), 'the deck left with the ask').toBeNull();
    expect(page.sent, 'a submitted take is not cancelled').not.toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>(
            'textarea[placeholder="feedback on the document..."]',
          )?.value,
          'the submitted words land in the box once the deck is gone',
        ).toBe('the second line reads well');
      },
      { timeout: 2000 },
    );
  });

  /** **A submitted feedback take belongs to the ask it was spoken into.**
   *  When the route and deck move to the next ask while A's take is still
   *  transcribing, neither its card nor its landed words reach B's box. */
  it('drops a submitted feedback take when the route moves to another ask', async () => {
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    push(dictateSeat(DICTATE_IDLE));

    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.hf-ask .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();

    // Finish the take so it is submitted and still transcribing when B parks.
    mic.click();
    flushSync();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();

    props.handoff = 'h-2';
    pushAsk('h-2', 'a second look at the plan');
    flushSync();

    expect(
      document.querySelector('.hf-ask .tc'),
      "ask A's transcribing card is not drawn under B's deck",
    ).toBeNull();

    push(dictateSeat(DICTATE_LANDED));
    flushSync();

    expect(
      document.querySelector<HTMLTextAreaElement>('.hf-ask textarea')?.value,
      "ask A's landed words do not fill B's feedback box",
    ).toBe('');
  });

  /** **A deck feedback take lands even when the document read is refused.**
   *  The deck draws with no document, so its feedback landing does not wait
   *  for a landed read: the note takes the words, and the record handing the
   *  same notice over again does not append them twice. */
  it('lands a feedback take in the deck note when the document read is refused', async () => {
    const page = fakeDoc({ kind: 'refused', why: 'the file is gone' });
    app = mount(Document, {
      target: document.body,
      props: {
        slot: SLOT,
        path: PATH,
        reviewable: true,
        handoff: 'h-1',
        connection: page.connection,
        dictation: true,
      },
    });
    flushSync();
    pushAsk('h-1');
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    expect(
      document.querySelector('.doc-said')?.textContent,
      'precondition: the read is refused',
    ).toContain('the file is gone');
    expect(document.querySelector('.hf-ask'), 'precondition: the deck is drawn').not.toBeNull();

    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.hf-ask .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    mic.click();
    flushSync();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();
    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    const note = (): HTMLTextAreaElement => {
      const found = document.querySelector<HTMLTextAreaElement>('.hf-ask textarea');
      if (found === null) throw new Error('the deck drew no note field');
      return found;
    };
    expect(note().value, 'the words fill the deck note').toBe('the second line reads well');

    // The record hands the same notice over on every write; it places once.
    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    expect(note().value, 'the same notice does not append twice').toBe(
      'the second line reads well',
    );
  });
});

function enc(text: string): Uint8Array {
  return new TextEncoder().encode(text);
}

describe('the HTML and SVG document viewer', () => {
  beforeEach(() => {
    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 1024,
    });
  });

  interface HtmlAnchorLike {
    key: string | null;
    quote: string;
    prefix: string;
    suffix: string;
    occurrence: number;
    label: string;
    path: string;
  }

  function anchorFor(key: string | null, quote: string, label = 'Document · p'): HtmlAnchorLike {
    return {
      key,
      quote,
      prefix: '',
      suffix: '',
      occurrence: 1,
      label,
      path: 'p:nth-of-type(1)',
    };
  }

  function htmlThread(
    id: string,
    html: HtmlAnchorLike,
    options: {
      line?: number;
      status?: string;
      text?: string;
      path?: string;
    } = {},
  ): Record<string, unknown> {
    const path = options.path ?? HTML_PATH;
    return {
      id,
      anchor: {
        path,
        side: 'New',
        line: options.line ?? 1,
        content_hash: anchorHash(html.key ?? html.quote).toString(),
        context: [html.quote],
        base_ref: `doc:${path}`,
        html,
      },
      comments: [{ author: 'User', text: options.text ?? 'from before', at: 'x', review_id: null }],
      status: options.status ?? 'Open',
      created_at: 'x',
      updated_at: 'x',
      commit: null,
      resolution: null,
    };
  }

  function mountHtml(
    body: string,
    options: {
      kind?: 'html' | 'svg';
      path?: string;
      reviewable?: boolean;
      threads?: unknown[];
      handoff?: string | null;
      dictation?: boolean;
      wide?: boolean;
    } = {},
  ): ReturnType<typeof fakeDoc> {
    if (options.wide === true) {
      Object.defineProperty(window, 'innerWidth', {
        configurable: true,
        writable: true,
        value: 1600,
      });
    }
    const path = options.path ?? HTML_PATH;
    const reviewable = options.reviewable ?? true;
    const page = fakeDoc({
      kind: 'landed',
      document_kind: options.kind ?? 'html',
      bytes: enc(body),
      reviewable,
      content_hash: '42',
      threads: options.threads ?? [],
    });
    app = mount(Document, {
      target: document.body,
      props: {
        slot: SLOT,
        path,
        reviewable,
        handoff: options.handoff ?? null,
        connection: page.connection,
        dictation: options.dictation ?? false,
      },
    });
    flushSync();
    if ((options.handoff ?? null) !== null) pushAsk(options.handoff ?? 'h-1', undefined, path);
    return page;
  }

  /** The stripped notice draws before the shadow host inside the body. */
  function expectNoticeBeforeHost(): void {
    const body = document.querySelector('.doc-body');
    const notice = body?.querySelector('.doc-html-notice') ?? null;
    const host = body?.querySelector('.doc-html-host') ?? null;
    expect(notice, 'the notice draws inside the body').not.toBeNull();
    expect(host, 'the host draws inside the body').not.toBeNull();
    if (notice === null || host === null) return;
    expect(
      (notice.compareDocumentPosition(host) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0,
      'the notice precedes the host in DOM order',
    ).toBe(true);
  }

  function shadowRoot(): ShadowRoot {
    const host = document.querySelector<HTMLElement>('.doc-html-host');
    if (host?.shadowRoot == null) throw new Error('no HTML shadow host was mounted');
    return host.shadowRoot;
  }

  function domRect(top: number, left: number, width: number, height: number): DOMRect {
    return {
      top,
      left,
      width,
      height,
      right: left + width,
      bottom: top + height,
      x: left,
      y: top,
      toJSON: () => ({}),
    };
  }

  function stubRect(element: Element, rect: DOMRect): void {
    Object.defineProperty(element, 'getBoundingClientRect', {
      configurable: true,
      value: () => rect,
    });
  }

  const SAMPLE_HTML =
    '<article><h1 data-anchor="title">Pricing</h1>' +
    '<p data-anchor="pricing-model">The model bills per seat.</p></article>';

  const TWO_BLOCK_HTML =
    '<article><h1 data-anchor="title">Pricing</h1>' +
    '<p data-anchor="pricing-model">The model bills per seat.</p>' +
    '<h2 data-anchor="support-heading">Support</h2>' +
    '<p data-anchor="support">Support is extra.</p></article>';

  it('draws the HTML viewer states with their notices and no stray chrome', async () => {
    const cases: {
      name: string;
      body: string;
      reviewable: boolean;
      texts: [string, string][];
      noNotice?: string;
      notice?: string[];
      beforeHost?: boolean;
      scriptStripped?: boolean;
      absent: string[];
    }[] = [
      {
        name: 'draws a read-only HTML document sanitized with no comment chrome',
        body: SAMPLE_HTML,
        reviewable: false,
        texts: [
          ['h1', 'Pricing'],
          ['p', 'The model bills per seat.'],
        ],
        noNotice: 'clean HTML has no notice',
        absent: [
          '.doc-html-track',
          '.doc-inline-layer',
          '.doc-html-add',
          '.doc-html-pill',
          '.doc-compose',
        ],
      },
      {
        name: 'draws a read-only HTML document with its stripped notice and no chrome',
        body: '<article><p>ok</p><script>alert(1)</script></article>',
        reviewable: false,
        texts: [],
        notice: ['viewed as a static document; scripts removed'],
        beforeHost: true,
        scriptStripped: true,
        absent: [
          '.doc-html-track',
          '.doc-inline-layer',
          '.doc-html-add',
          '.doc-html-pill',
          '.doc-compose',
        ],
      },
      {
        name: 'shows a sanitized notice when a script was removed',
        body: '<article><p>safe</p><script>alert(1)</script></article>',
        reviewable: true,
        texts: [],
        notice: ['viewed as a static document', 'scripts removed'],
        beforeHost: true,
        scriptStripped: true,
        absent: [],
      },
    ];
    for (const c of cases) {
      if (app !== null) await unmount(app);
      app = null;
      document.body.innerHTML = '';
      mountHtml(c.body, { reviewable: c.reviewable });
      const root = shadowRoot();
      for (const [selector, text] of c.texts) {
        expect(root.querySelector(selector)?.textContent, `${c.name}: ${selector}`).toBe(text);
      }
      if (c.noNotice !== undefined) {
        expect(document.querySelector('.doc-html-notice'), `${c.name}: ${c.noNotice}`).toBeNull();
      } else {
        const notice = document.querySelector('.doc-html-notice');
        for (const text of c.notice ?? []) {
          expect(notice?.textContent, `${c.name}: ${text}`).toContain(text);
        }
      }
      if (c.beforeHost === true) expectNoticeBeforeHost();
      if (c.scriptStripped === true) {
        expect(root.querySelector('script'), `${c.name}: script stripped`).toBeNull();
      }
      for (const selector of c.absent) {
        expect(document.querySelector(selector), `${c.name}: ${selector}`).toBeNull();
      }
    }
  });

  it('draws the SVG viewer states with their notices and no stray chrome', async () => {
    const scriptedSvg =
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 50">' +
      '<script>alert(1)</script>' +
      '<text data-anchor="n" x="5" y="20">Flow</text></svg>';
    const cases: {
      name: string;
      body: string;
      reviewable: boolean;
      svgRoot?: string;
      text?: string;
      noNotice?: string;
      notice?: string[];
      beforeHost?: boolean;
      stripScript?: boolean;
      scriptMessage?: string;
      absent: string[];
    }[] = [
      {
        name: 'draws a read-only SVG document sanitized with no comment chrome',
        body:
          '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 50">' +
          '<g><text data-anchor="n" x="5" y="20">Flow</text></g></svg>',
        reviewable: false,
        svgRoot: 'the SVG root renders',
        text: 'Flow',
        noNotice: 'clean SVG has no notice',
        absent: [
          '.doc-html-track',
          '.doc-inline-layer',
          '.doc-html-add',
          '.doc-html-pill',
          '.doc-compose',
        ],
      },
      {
        name: 'draws a read-only SVG document with its stripped notice and no chrome',
        body: scriptedSvg,
        reviewable: false,
        svgRoot: 'the SVG still renders',
        text: 'Flow',
        notice: ['viewed as a static document', 'scripts removed'],
        beforeHost: true,
        stripScript: true,
        absent: [
          '.doc-html-track',
          '.doc-inline-layer',
          '.doc-html-add',
          '.doc-html-pill',
          '.doc-compose',
        ],
      },
      {
        name: 'sanitizes a script-bearing reviewable SVG and draws the notice',
        body: scriptedSvg,
        reviewable: true,
        text: 'Flow',
        notice: ['viewed as a static document', 'scripts removed'],
        beforeHost: true,
        stripScript: true,
        scriptMessage: 'the script payload is stripped',
        absent: [],
      },
    ];
    for (const c of cases) {
      if (app !== null) await unmount(app);
      app = null;
      document.body.innerHTML = '';
      mountHtml(c.body, { kind: 'svg', path: SVG_PATH, reviewable: c.reviewable });
      const root = shadowRoot();
      if (c.svgRoot !== undefined) {
        expect(root.querySelector('svg'), `${c.name}: ${c.svgRoot}`).not.toBeNull();
      }
      if (c.text !== undefined) {
        expect(root.querySelector('text')?.textContent, `${c.name}: text`).toBe(c.text);
      }
      if (c.noNotice !== undefined) {
        expect(document.querySelector('.doc-html-notice'), `${c.name}: ${c.noNotice}`).toBeNull();
      } else {
        const notice = document.querySelector('.doc-html-notice');
        for (const text of c.notice ?? []) {
          expect(notice?.textContent, `${c.name}: ${text}`).toContain(text);
        }
      }
      if (c.beforeHost === true) expectNoticeBeforeHost();
      if (c.stripScript === true) {
        expect(
          root.querySelector('script'),
          `${c.name}: ${c.scriptMessage ?? 'script stripped'}`,
        ).toBeNull();
      }
      for (const selector of c.absent) {
        expect(document.querySelector(selector), `${c.name}: ${selector}`).toBeNull();
      }
    }
  });

  it('attaches no highlight or press handling to a read-only HTML document', () => {
    mountHtml(SAMPLE_HTML, { reviewable: false });
    const para = shadowRoot().querySelector('p');
    expect(para, 'the document draws').not.toBeNull();

    para?.dispatchEvent(new Event('pointerover', { bubbles: true, composed: true }));
    para?.dispatchEvent(new Event('focusin', { bubbles: true, composed: true }));
    para?.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();

    expect(para?.hasAttribute('data-forge-active'), 'no hover mark on a read-only document').toBe(
      false,
    );
    expect(document.querySelector('.doc-compose'), 'no composer opens').toBeNull();
    expect(document.querySelector('.doc-html-add')).toBeNull();
    expect(document.querySelector('.doc-html-track')).toBeNull();
  });

  it('draws a reviewable HTML document with its targets and comment doors', () => {
    mountHtml(SAMPLE_HTML);

    const root = shadowRoot();
    expect(root.querySelector('h1')?.getAttribute('data-anchor')).toBe('title');
    expect(root.querySelector('p')?.textContent).toBe('The model bills per seat.');
    expect(
      document.querySelector('.doc-html-layout'),
      'the HTML layout wraps the host',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-body .doc-html-host'),
      'the shadow host nests inside the document body',
    ).not.toBeNull();
    const doors = [...document.querySelectorAll<HTMLButtonElement>('.doc-html-add')];
    expect(doors.map((door) => door.getAttribute('aria-label'))).toEqual([
      'comment on Document · h1',
      'comment on Pricing · p',
    ]);
  });

  it('hides an empty rail and takes the full sheet width at the wide layout', () => {
    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 1600,
    });
    mountHtml(SAMPLE_HTML);

    expect(document.querySelector('.doc-html-track'), 'no empty track column').toBeNull();
    expect(
      document.querySelector('aside[aria-label="document comments"]'),
      'no empty landmark',
    ).toBeNull();
    const layout = document.querySelector<HTMLElement>('.doc-html-layout');
    expect(layout?.classList.contains('no-rail'), 'the grid takes the one-column state').toBe(true);
    expect(layout?.children, 'only the main column remains in the layout').toHaveLength(1);
    expect(document.querySelector('.doc-html-main .doc-html-host')).not.toBeNull();
  });

  it('draws a reviewable SVG document with one svg root and its targets', () => {
    const anchor = anchorFor('n', 'Flow', 'Document · text');
    mountHtml(
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 50">' +
        '<g><text data-anchor="n" x="5" y="20">Flow</text></g></svg>',
      {
        kind: 'svg',
        path: SVG_PATH,
        threads: [htmlThread('s-1', anchor, { path: SVG_PATH })],
        wide: true,
      },
    );

    const root = shadowRoot();
    expect(root.querySelectorAll('svg')).toHaveLength(1);
    expect(root.querySelector('text')?.textContent).toBe('Flow');
    expect(root.querySelector('.doc-forge-pad'), 'an SVG root document draws no spacer').toBeNull();
    expect(
      document.querySelector('.doc-html-add')?.getAttribute('aria-label'),
      'the margin marker names its target',
    ).toBe('comment on Document · text');
    expect(document.querySelector('.doc-html-card')?.textContent).toContain('from before');
  });

  it('shows a relative-asset notice when a sibling image was blocked', () => {
    mountHtml('<article><img src="relative.png" alt="diagram"></article>');

    const notice = document.querySelector('.doc-html-notice');
    expect(notice?.textContent).toContain('relative asset blocked');
    expectNoticeBeforeHost();
    expect(shadowRoot().querySelector('img')?.getAttribute('src')).toBeNull();
  });

  it('refuses an SVG it cannot draw with the sheet refusal line and no host', async () => {
    const cases: {
      name: string;
      source: string;
      said: string;
    }[] = [
      {
        name: 'refuses a rootless .svg with the sheet refusal line and draws no host',
        source: '<div><p>not svg</p></div>',
        said: 'has no <svg> root, so it cannot be drawn',
      },
      {
        name: 'refuses malformed SVG markup without throwing or painting',
        source: '<svg xmlns="http://www.w3.org/2000/svg"><g></svg>',
        said: 'could not be parsed, so it cannot be drawn',
      },
    ];
    for (const c of cases) {
      if (app !== null) await unmount(app);
      app = null;
      document.body.innerHTML = '';
      mountHtml(c.source, { kind: 'svg', path: SVG_PATH });
      expect(document.querySelector('.doc-said')?.textContent, c.name).toContain(c.said);
      expect(document.querySelector('.doc-html-host'), c.name).toBeNull();
    }
  });

  it('draws a thread re-attached by its kept key at the moved ordinal', () => {
    const anchor = anchorFor('pricing-model', 'Old wording.', 'Pricing · p');
    mountHtml(
      '<h1 data-anchor="title">Pricing</h1><p data-anchor="intro">Intro.</p>' +
        '<p data-anchor="pricing-model">The model bills per seat.</p>',
      { threads: [htmlThread('m-1', anchor, { line: 1 })], wide: true },
    );

    const card = document.querySelector('.doc-html-card');
    expect(card?.textContent).toContain('from before');
    expect(card?.textContent, 'the old ordinal is named').toContain('moved from 1');
    expect(
      document.querySelector('.doc-html-add[aria-label="comment on Pricing · p"]'),
      'the moved target keeps its margin marker',
    ).not.toBeNull();
    expect(document.querySelector('.doc-stale'), 'nothing was unplaceable').toBeNull();
  });

  it('collects a gone and an ambiguous thread in the end section with their quotes', () => {
    const gone = anchorFor('gone-key', 'Not in document.', 'Document · p');
    const ambiguous = {
      ...anchorFor('old-key', 'Same words.', 'Document · p'),
      occurrence: 3,
    };
    mountHtml('<p>Same words.</p><p>Same words.</p>', {
      threads: [htmlThread('gone', gone), htmlThread('ambiguous', ambiguous)],
    });

    const stale = document.querySelector('.doc-stale');
    expect(stale?.textContent).toContain('Not in document.');
    expect(stale?.textContent).toContain('text not found');
    expect(stale?.textContent).toContain('Same words.');
    expect(stale?.textContent).toContain('matches 2 places');
    expect(document.querySelector('.doc-html-card'), 'neither draws in the rail').toBeNull();
    expect(
      commentsControl()?.textContent?.trim(),
      'the bar count includes both unplaced threads',
    ).toBe('2 comments');
  });

  it('opens the edit box on a resolved unplaceable thread', () => {
    const gone = anchorFor('gone-key', 'Vanished words.', 'Document · p');
    mountHtml('<p data-anchor="keep">Kept words.</p>', {
      threads: [htmlThread('gone', gone, { line: 1, status: 'Resolved' })],
    });
    const edit = document.querySelector<HTMLButtonElement>('.doc-stale .doc-note button.rv-edit');
    if (edit === null) throw new Error('the unplaceable resolved turn drew no edit act');
    edit.click();
    flushSync();
    expect(
      document.querySelector('.rv-turnedit'),
      'the edit box opens on the unplaceable resolved thread',
    ).not.toBeNull();
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-stale .rv-turnedit .rv-txarea')?.value,
      'the box holds the turn words',
    ).toBe('from before');
  });

  it('draws the HTML anchor quote for an unplaceable thread with empty context', () => {
    const gone = anchorFor('gone-key', 'Not in document.', 'Document · p');
    const thread = htmlThread('gone', gone);
    const anchor = thread['anchor'] as Record<string, unknown>;
    anchor['context'] = [];
    mountHtml('<p>Other words.</p>', { threads: [thread] });

    const quote = document.querySelector('.doc-stale .doc-quote');
    expect(quote?.textContent, 'the anchor html quote stands in for missing context').toContain(
      'Not in document.',
    );
  });

  it('orders rail cards by ordinal then creation and highlights a target on card press', () => {
    const model = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    const support = anchorFor('support', 'Support is extra.', 'Pricing · p');
    const later = {
      ...htmlThread('t-model-2', model, { line: 2, text: 'model later' }),
      created_at: '2026-01-02',
    };
    const earlier = {
      ...htmlThread('t-model-1', model, { line: 2, text: 'model earlier' }),
      created_at: '2026-01-01',
    };
    const other = {
      ...htmlThread('t-support', support, { line: 3, text: 'support note' }),
      created_at: '2026-01-01',
    };
    mountHtml(
      '<h2 data-anchor="pricing">Pricing</h2>' +
        '<p data-anchor="pricing-model">The model bills per seat.</p>' +
        '<p data-anchor="support">Support is extra.</p>',
      { threads: [other, later, earlier], wide: true },
    );

    const cards = [...document.querySelectorAll<HTMLElement>('.doc-html-track .doc-html-card')];
    expect(cards.map((card) => card.textContent ?? '')).toEqual([
      expect.stringContaining('model earlier'),
      expect.stringContaining('model later'),
      expect.stringContaining('support note'),
    ]);
    const supportCard = cards[2];
    const target = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'Support is extra.',
    );
    if (target === undefined) throw new Error('the support paragraph did not render');
    const scrolled = vi.fn();
    Object.defineProperty(target, 'scrollIntoView', { configurable: true, value: scrolled });
    supportCard?.click();
    flushSync();
    expect(target.hasAttribute('data-forge-active'), 'the pressed card marks its target').toBe(
      true,
    );
    expect(scrolled, 'the pressed card scrolls its target into view').toHaveBeenCalledTimes(1);
    expect(
      document.querySelectorAll('.doc-html-add.is-active'),
      'the pressed card activates the target marker',
    ).toHaveLength(1);
    expect(
      document.querySelector('.doc-html-add.is-active')?.getAttribute('aria-label'),
      'the active marker is the one for the pressed card',
    ).toBe('comment on Pricing · p');
  });

  it('names the bar count, opens the panel from it, and Escape closes to the control', () => {
    const model = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    const support = anchorFor('support', 'Support is extra.', 'Pricing · p');
    mountHtml(
      '<h2 data-anchor="pricing">Pricing</h2>' +
        '<p data-anchor="pricing-model">The model bills per seat.</p>' +
        '<p data-anchor="support">Support is extra.</p>',
      {
        threads: [
          htmlThread('t1', model, { line: 2 }),
          htmlThread('t2', model, { line: 2, text: 'second note' }),
          htmlThread('t3', support, { line: 3 }),
        ],
      },
    );

    const markers = [...document.querySelectorAll<HTMLButtonElement>('.doc-html-add')];
    expect(markers.map((marker) => marker.getAttribute('aria-label'))).toEqual([
      'comment on Document · h2',
      'comment on Pricing · p',
      'comment on Pricing · p',
    ]);
    expect(
      markers.every((marker) => marker.tagName === 'BUTTON' && marker.tabIndex >= 0),
      'every marker is a keyboard-reachable button',
    ).toBe(true);
    expect(document.querySelector('.doc-html-badge'), 'no numbered badges exist').toBeNull();
    expect(document.querySelector('.doc-inline-layer'), 'no inline layer exists').toBeNull();
    expect(document.querySelector('.doc-inline-card'), 'no inline card exists').toBeNull();
    expect(
      document.querySelector('.doc-html-card'),
      'no card draws before the sheet opens from the bar count',
    ).toBeNull();

    const control = commentsControl();
    expect(control?.textContent?.trim(), 'the bar count names every comment').toBe('3 comments');
    control?.click();
    flushSync();
    expect(document.querySelectorAll('.doc-html-panel .doc-html-card')).toHaveLength(3);
    expect(document.querySelector('.doc-html-panel')?.textContent).toContain('second note');
    document.querySelector<HTMLButtonElement>('.doc-html-panel-close')?.click();
    flushSync();
    expect(document.querySelector('.doc-html-panel')).toBeNull();

    control?.click();
    flushSync();
    const panel = document.querySelector('.doc-html-panel');
    expect(panel, 'the control opens the panel').not.toBeNull();
    expect(panel?.querySelectorAll('.doc-html-card')).toHaveLength(3);
    expect(
      panel?.querySelector('.doc-sheet-count')?.textContent?.trim(),
      'the sheet head counts every card in the sheet',
    ).toBe('3 comments');

    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'Escape closes the panel').toBeNull();
    expect(document.activeElement, 'and returns focus to the control').toBe(control);
  });

  it('counts a resolved thread in the bar comment count', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, {
      threads: [
        htmlThread('t-open', anchor, { line: 2, text: 'still open' }),
        htmlThread('t-resolved', anchor, { line: 2, status: 'Resolved', text: 'settled note' }),
      ],
    });

    expect(
      commentsControl()?.textContent?.trim(),
      'the bar count includes the resolved thread',
    ).toBe('2 comments');
  });

  /** **The comment count stays honest with nothing placeable.** An unplaced
   *  thread still counts, but with no card to show the count is a plain
   *  statement rather than a toggle over an absent track. */
  it('keeps the comment count honest when nothing is placed', () => {
    const gone = anchorFor('gone-key', 'Not in document.', 'Document · p');
    mountHtml('<p>Other words.</p>', {
      threads: [htmlThread('gone', gone)],
      wide: true,
    });

    const control = commentsControl();
    expect(control?.textContent?.trim(), 'the unplaced thread is counted').toBe('1 comment');
    expect(control?.getAttribute('aria-pressed'), 'with no pressed state').toBeNull();
    control?.click();
    flushSync();
    expect(control?.getAttribute('aria-pressed'), 'a press claims no state').toBeNull();
    expect(document.querySelector('.doc-html-track'), 'and no margin track draws').toBeNull();
    expect(document.querySelector('.doc-html-panel'), 'nor a narrow panel').toBeNull();
  });

  it('measures the wide layout on the content box, not the padded box', () => {
    const observers: { target: Element | null; callback: ResizeObserverCallback }[] = [];
    class StubObserver {
      private readonly record: (typeof observers)[number];
      constructor(callback: ResizeObserverCallback) {
        this.record = { target: null, callback };
        observers.push(this.record);
      }
      observe(target: Element): void {
        this.record.target = target;
      }
      disconnect(): void {}
      unobserve(): void {}
    }
    vi.stubGlobal('ResizeObserver', StubObserver);
    try {
      Object.defineProperty(window, 'innerWidth', {
        configurable: true,
        writable: true,
        value: 1600,
      });
      const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
      mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });
      expect(document.querySelector('.doc-html-track'), 'the fallback is wide').not.toBeNull();
      const bodyObserver = observers.find((record) =>
        record.target?.classList.contains('doc-html-body'),
      );
      expect(bodyObserver, 'the body observer is attached').toBeDefined();

      bodyObserver?.callback(
        [{ contentRect: { width: 1090 } } as ResizeObserverEntry],
        {} as ResizeObserver,
      );
      flushSync();
      expect(
        document.querySelector('.doc-html-track'),
        'a content box under 1100 takes the narrow layout',
      ).toBeNull();
      expect(document.querySelector('.doc-inline-layer'), 'no inline layer draws').toBeNull();
      expect(document.querySelector('.doc-html-panel'), 'the sheet stays closed').toBeNull();

      bodyObserver?.callback(
        [{ contentRect: { width: 1100 } } as ResizeObserverEntry],
        {} as ResizeObserver,
      );
      flushSync();
      expect(
        document.querySelector('.doc-html-track'),
        'a content box at 1100 takes the wide layout',
      ).not.toBeNull();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('does not re-measure the overlay when the page scrolls', () => {
    const frames: FrameRequestCallback[] = [];
    vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
      frames.push(callback);
      return frames.length;
    });
    try {
      mountHtml(SAMPLE_HTML);
      // Flush any frame queued while mounting before arming the spy.
      for (const callback of frames.splice(0)) callback(0);
      const para = shadowRoot().querySelector('p');
      if (para === null) throw new Error('the anchored paragraph did not render');
      const measured = vi.fn();
      vi.spyOn(para, 'getBoundingClientRect').mockImplementation(() => {
        measured();
        return {
          top: 0,
          left: 0,
          width: 0,
          height: 0,
          right: 0,
          bottom: 0,
          x: 0,
          y: 0,
          toJSON: () => ({}),
        };
      });

      // The overlay's coordinates are relative to the document body, so a
      // scroll moves nothing it measures and queues no frame.
      window.dispatchEvent(new Event('scroll'));
      const queued = frames.splice(0);
      for (const callback of queued) callback(0);
      expect(queued, 'a scroll queued no re-measure frame').toHaveLength(0);
      expect(measured, 'a scroll frame re-measured the overlay').not.toHaveBeenCalled();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('subtracts the body padding when no ResizeObserver content width is available', () => {
    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 1600,
    });
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });
    const body = document.querySelector<HTMLElement>('.doc-html-body');
    if (body === null) throw new Error('no document body');
    body.style.paddingLeft = '48px';
    body.style.paddingRight = '48px';
    Object.defineProperty(body, 'clientWidth', { configurable: true, value: 1180 });

    window.dispatchEvent(new Event('resize'));
    flushSync();
    expect(
      document.querySelector('.doc-html-track'),
      'padding box 1180 minus 96px padding is a 1084px content box',
    ).toBeNull();
  });

  it('draws a collapsed resolved marker in the comments list, naming its ordinal', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, {
      threads: [htmlThread('t1', anchor, { line: 2, status: 'Resolved' })],
    });
    commentsControl()?.click();
    flushSync();

    const marker = document.querySelector('.doc-html-panel')?.querySelector('.doc-html-resolved');
    expect(marker, 'the panel draws the collapsed marker').not.toBeNull();
    expect(marker?.getAttribute('data-ordinal')).toBe('2');
    expect(marker?.querySelector('.rv-marker')?.textContent).toContain('from before');
    marker?.querySelector<HTMLButtonElement>('.rv-marker')?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel')?.textContent,
      'opening the marker draws the resolved card',
    ).toContain('reopen');
  });

  it('reaches an HTML track card from the keyboard and highlights its target', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })], wide: true });
    const card = document.querySelector<HTMLElement>('.doc-html-track .doc-html-card');
    expect(card?.getAttribute('role')).toBe('group');
    expect(card?.getAttribute('tabindex')).toBe('0');
    expect(card?.getAttribute('aria-label')).toBe('Show Pricing · p on the page');
    card?.focus();
    card?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    flushSync();

    const target = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'The model bills per seat.',
    );
    expect(target?.hasAttribute('data-forge-active'), 'Enter marks the target').toBe(true);
    expect(card?.classList.contains('is-active'), 'and the card').toBe(true);

    card?.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', bubbles: true }));
    flushSync();
    expect(target?.hasAttribute('data-forge-active'), 'Space also activates the card').toBe(true);
  });

  it('toggles the margin track from the bar count on a wide sheet', () => {
    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 1600,
    });
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, {
      threads: [htmlThread('t1', anchor, { line: 2 })],
    });

    expect(document.querySelector('.doc-html-track'), 'the track draws at wide').not.toBeNull();
    const control = commentsControl();
    expect(control?.textContent?.trim()).toBe('1 comment');
    control?.click();
    flushSync();
    expect(document.querySelector('.doc-html-track'), 'the count hides the track').toBeNull();
    expect(
      document.querySelector('.doc-html-layout')?.classList.contains('no-rail'),
      'the layout takes the one-column state',
    ).toBe(true);
    expect(document.querySelector('.doc-html-panel'), 'no panel opens at wide').toBeNull();
    control?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-track'),
      'a second press brings it back',
    ).not.toBeNull();
  });

  it('resets a scrolled narrow sheet to its top when a block opens the composer', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });
    const control = commentsControl();
    if (control === null) throw new Error('no comments control');
    control.click();
    flushSync();
    const panel = document.querySelector<HTMLElement>('.doc-html-panel');
    if (panel === null) throw new Error('the sheet did not open');
    panel.scrollTop = 120;
    expect(panel.scrollTop, 'precondition: the sheet is scrolled').toBe(120);

    const target = shadowRoot().querySelector('p');
    if (target === null) throw new Error('no target');
    target.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'the sheet stays the same node').toBe(panel);
    expect(panel.scrollTop, 'the sheet resets to its top for the composer').toBe(0);
    expect(document.activeElement, 'and the composer at the top takes the caret').toBe(
      panel.querySelector('.doc-html-compose textarea'),
    );
  });

  it('opens the composer from an anchored element and carries the HTML anchor', () => {
    const page = mountHtml(SAMPLE_HTML);
    const target = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'The model bills per seat.',
    );
    expect(target, 'the anchored paragraph rendered').toBeDefined();
    target?.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();

    const box = document.querySelector<HTMLTextAreaElement>('.doc-html-compose textarea');
    expect(box, 'the composer opened on the target').not.toBeNull();
    if (box !== null) {
      box.value = 'per workspace?';
      box.dispatchEvent(new Event('input', { bubbles: true }));
      flushSync();
    }
    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-comment-btn')?.click();
    flushSync();

    const sent = (page.sent as Record<string, Record<string, Record<string, unknown>>>[])[0];
    expect(sent?.['upsert_review_thread']?.['branch']).toBe(`doc:${HTML_PATH}`);
    const anchor = sent?.['upsert_review_thread']?.['thread']?.['anchor'] as
      Record<string, unknown> | undefined;
    expect(anchor).toMatchObject({
      path: HTML_PATH,
      side: 'New',
      line: 2,
      content_hash: anchorHash('pricing-model').toString(),
      context: ['The model bills per seat.'],
      base_ref: `doc:${HTML_PATH}`,
    });
    expect(anchor?.['html']).toEqual({
      key: 'pricing-model',
      quote: 'The model bills per seat.',
      prefix: 'Pricing ',
      suffix: '',
      occurrence: 1,
      label: 'Pricing · p',
      path: 'article:nth-of-type(1) > p[data-anchor="pricing-model"]',
    });
    expect(
      document.querySelector('.doc-html-add[aria-label="comment on Pricing · p"]'),
      'the margin marker remains for the target',
    ).not.toBeNull();
  });

  it('keeps the narrow sheet open for the list after an HTML comment submit, and the next Escape closes it', () => {
    mountHtml(SAMPLE_HTML, { dictation: true });
    push(dictateSeat(DICTATE_IDLE));
    const target = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'The model bills per seat.',
    );
    expect(target, 'the anchored paragraph rendered').toBeDefined();
    target?.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();

    const mic = document.querySelector<HTMLButtonElement>('.doc-html-compose .mic');
    if (mic === null) throw new Error('the HTML composer drew no mic');
    mic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(
      document.querySelector('.doc-html-compose .pop'),
      'precondition: panel open',
    ).not.toBeNull();

    const box = document.querySelector<HTMLTextAreaElement>('.doc-html-compose textarea');
    if (box === null) throw new Error('no HTML composer');
    box.value = 'per workspace?';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    const comment = document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-comment-btn');
    if (comment === null) throw new Error('the HTML composer drew no comment button');
    expect(
      target?.hasAttribute('data-forge-active'),
      'precondition: the composer marks its target',
    ).toBe(true);
    comment.focus();
    comment.click();
    flushSync();

    expect(document.querySelector('.doc-html-compose'), 'the composer closed').toBeNull();
    expect(target?.hasAttribute('data-forge-active'), 'the submit clears the target mark').toBe(
      false,
    );
    expect(
      target instanceof HTMLElement ? target.style.getPropertyValue('background-color') : null,
      'the submit clears the inline band',
    ).toBe('');
    expect(
      document.querySelector('.doc-html-panel'),
      'the sheet stays open for the list',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-html-panel')?.textContent,
      'the list carries the submitted comment',
    ).toContain('per workspace?');
    expect(document.activeElement, 'focus lands on the sheet').toBe(
      document.querySelector('.doc-html-panel'),
    );

    const press = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(press);
    flushSync();
    expect(press.defaultPrevented, 'the sheet takes the first Escape').toBe(true);
    expect(document.querySelector('.doc-html-panel'), 'the sheet closed').toBeNull();
    expect(document.activeElement, 'focus does not fall to the page body').not.toBe(document.body);

    const second = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(second);
    flushSync();
    expect(second.defaultPrevented, 'no stale panel state takes a further Escape').toBe(false);
  });

  /** **An HTML comment submit closes the composer's own panel, not an edit
   *  box's.** Only the composer that owns the panel may close it; an edit
   *  box's settings panel stays open with its box. */
  it('keeps the edit box panel open when the HTML composer submits a comment', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    addDraft(docScope(HTML_PATH), {
      id: 'draft-html-keep-panel',
      line: 2,
      text: 'an existing note',
      context: [anchor.quote],
      html: anchor,
    });
    mountHtml(SAMPLE_HTML, { dictation: true, wide: true });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();

    const target = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'The model bills per seat.',
    );
    expect(target, 'the anchored paragraph rendered').toBeDefined();
    target?.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();

    const edit = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-html-track .doc-draft .rv-a'),
    ].find((button) => button.textContent?.trim() === 'edit');
    if (edit === undefined) throw new Error('the draft drew no edit act');
    edit.click();
    flushSync();
    const editMic = document.querySelector<HTMLButtonElement>('.doc-editbox .mic');
    if (editMic === null) throw new Error('the edit box drew no mic');
    editMic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(
      document.querySelector('.doc-editbox .pop'),
      'precondition: edit panel open',
    ).not.toBeNull();

    const box = document.querySelector<HTMLTextAreaElement>('.doc-html-compose textarea');
    if (box === null) throw new Error('no HTML composer');
    box.value = 'per workspace?';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    const comment = document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-comment-btn');
    if (comment === null) throw new Error('the HTML composer drew no comment button');
    comment.click();
    flushSync();

    expect(document.querySelector('.doc-html-compose'), 'the HTML composer closed').toBeNull();
    expect(
      document.querySelector('.doc-editbox .pop'),
      "submitting the HTML comment closed the edit box's panel",
    ).not.toBeNull();
  });

  it('lands dictation in the HTML composer opened from the + door', async () => {
    mountHtml(SAMPLE_HTML, { dictation: true });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();

    const door = document.querySelector<HTMLButtonElement>(
      '.doc-html-add[aria-label="comment on Pricing · p"]',
    );
    if (door === null) throw new Error('the + door did not draw');
    door.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-html-compose .mic');
    expect(mic, 'the HTML composer draws its mic').not.toBeNull();
    if (mic === null) throw new Error('the HTML composer drew no mic');

    mic.click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-html-compose .takeline'),
          "the take's bar takes the box's line",
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .mic')?.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-html-compose .takeline'), 'the bar goes').toBeNull();
      },
      { timeout: 2000 },
    );
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-html-compose textarea')?.value,
      'the landed words fill the HTML composer',
    ).toBe('the second line reads well');
  });

  it('lands dictation in an HTML draft edit box', async () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    addDraft(docScope(HTML_PATH), {
      id: 'draft-dictate',
      line: 2,
      text: 'an existing note',
      context: [anchor.quote],
      html: anchor,
    });
    mountHtml(SAMPLE_HTML, { dictation: true, wide: true });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();

    const edit = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-html-track .doc-draft .rv-a'),
    ].find((button) => button.textContent?.trim() === 'edit');
    if (edit === undefined) throw new Error('the draft drew no edit act');
    edit.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-editbox .mic');
    expect(mic, 'the draft edit box draws its mic').not.toBeNull();
    if (mic === null) throw new Error('the draft edit box drew no mic');

    mic.click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-editbox .takeline'),
          "the take's bar takes the edit box line",
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-editbox .mic')?.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-editbox .takeline'), 'the bar goes').toBeNull();
      },
      { timeout: 2000 },
    );
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-editbox .rv-txarea')?.value,
      'the landed words fill the edit box',
    ).toBe('an existing note the second line reads well');
  });

  it('reopens the wide composer on the block a landed take was spoken into', async () => {
    mountHtml(SAMPLE_HTML, { dictation: true, wide: true });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const target = shadowRoot().querySelector('p');
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (target === null || door === null) throw new Error('no target or marker');
    door.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-html-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-html-compose .takeline'),
          "the take's bar takes the composer's line",
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();

    const scrolled: { element: Element; options: unknown }[] = [];
    const original = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollIntoView');
    Object.defineProperty(Element.prototype, 'scrollIntoView', {
      configurable: true,
      value: function (this: Element, options?: ScrollIntoViewOptions): void {
        scrolled.push({ element: this, options });
      },
    });
    try {
      document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-cancel-btn')?.click();
      flushSync();
      expect(
        document.querySelector('.doc-html-compose'),
        'precondition: the composer closed',
      ).toBeNull();
      expect(target.hasAttribute('data-forge-active'), 'precondition: mark cleared').toBe(false);
      scrolled.length = 0;

      push(dictateSeat(DICTATE_LANDED));
      flushSync();
      await vi.waitFor(
        () => {
          const field = document.querySelector<HTMLTextAreaElement>(
            '.doc-html-overlay > .doc-html-compose textarea',
          );
          expect(field?.getAttribute('aria-label'), 'on the target that began the take').toBe(
            'comment on Pricing · p',
          );
          expect(field?.value, 'with the landed words').toBe('the second line reads well');
        },
        { timeout: 2000 },
      );
      expect(document.activeElement, 'the reopened composer takes the caret').toBe(
        document.querySelector<HTMLTextAreaElement>(
          '.doc-html-overlay > .doc-html-compose textarea',
        ),
      );
      const compose = document.querySelector<HTMLElement>('.doc-html-overlay > .doc-html-compose');
      expect(compose, 'the composer reopens at its target').not.toBeNull();
      expect(target.hasAttribute('data-forge-active'), 'the target is marked again').toBe(true);
      expect(scrolled, 'one nearest reveal scroll runs on the reopened composer').toEqual([
        { element: compose, options: { block: 'nearest' } },
      ]);
    } finally {
      if (original === undefined) Reflect.deleteProperty(Element.prototype, 'scrollIntoView');
      else Object.defineProperty(Element.prototype, 'scrollIntoView', original);
    }
  });

  it('reopens a landed take on its own block after another block opened the composer', async () => {
    const page = mountHtml(TWO_BLOCK_HTML, { dictation: true, wide: true });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const a = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'The model bills per seat.',
    );
    const b = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'Support is extra.',
    );
    if (a === undefined || b === undefined) throw new Error('no blocks');
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (door === null) throw new Error('no marker on A');
    door.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-html-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-html-compose .takeline'),
          "the take's bar takes the composer's line",
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();

    // Another block's composer opens while the take is still transcribing.
    b.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    expect(
      document.querySelector('.doc-html-add[data-ordinal="4"]')?.classList.contains('is-active'),
      'precondition: the composer moved to B',
    ).toBe(true);
    expect(
      document.querySelector('.doc-html-add[data-ordinal="2"]')?.classList.contains('is-active'),
      'precondition: the marker on A is cleared',
    ).toBe(false);

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    await vi.waitFor(
      () => {
        const field = document.querySelector<HTMLTextAreaElement>(
          '.doc-html-overlay > .doc-html-compose textarea',
        );
        expect(
          field?.getAttribute('aria-label'),
          'the composer reopens on the block that began the take',
        ).toBe('comment on Pricing · p');
        expect(field?.value, 'with the landed words').toBe('the second line reads well');
      },
      { timeout: 2000 },
    );
    expect(a.hasAttribute('data-forge-active'), 'block A is marked').toBe(true);
    expect(b.hasAttribute('data-forge-active'), 'block B is not marked').toBe(false);
    expect(
      document.querySelector('.doc-html-add[data-ordinal="2"]')?.classList.contains('is-active'),
      'the marker on A is active',
    ).toBe(true);
    expect(
      document.querySelector('.doc-html-add[data-ordinal="4"]')?.classList.contains('is-active'),
      'the marker on B is not active',
    ).toBe(false);

    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-comment-btn')?.click();
    flushSync();
    const written = (page.sent as Record<string, Record<string, Record<string, unknown>>>[])
      .filter((command) => 'upsert_review_thread' in command)
      .map((command) => command['upsert_review_thread'] ?? {});
    expect(written, 'one comment filed').toHaveLength(1);
    const thread = written[0]?.['thread'] as
      | {
          anchor: { line: number; html: Record<string, unknown> };
          comments: { text: string }[];
        }
      | undefined;
    expect(thread?.anchor.line, 'filed against block A').toBe(2);
    expect(thread?.anchor.html?.['key'], 'the anchor names block A').toBe('pricing-model');
    expect(thread?.anchor.html?.['quote'], "with block A's words").toBe(
      'The model bills per seat.',
    );
    expect(thread?.comments[0]?.text, 'with the landed words').toBe('the second line reads well');
  });

  it('discards a displaced HTML composer draft when the take lands', async () => {
    const page = mountHtml(TWO_BLOCK_HTML, { dictation: true, wide: true });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (door === null) throw new Error('no marker on A');
    door.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-html-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-html-compose .takeline')).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();

    const b = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'Support is extra.',
    );
    if (b === undefined) throw new Error('no block B');
    b.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document
            .querySelector<HTMLTextAreaElement>('.doc-html-overlay > .doc-html-compose textarea')
            ?.getAttribute('aria-label'),
          'precondition: the composer moved to B',
        ).toBe('comment on Support · p');
      },
      { timeout: 2000 },
    );
    const box = document.querySelector<HTMLTextAreaElement>(
      '.doc-html-overlay > .doc-html-compose textarea',
    );
    if (box === null) throw new Error('no composer field on B');
    box.value = 'a draft on B';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    await vi.waitFor(
      () => {
        const field = document.querySelector<HTMLTextAreaElement>(
          '.doc-html-overlay > .doc-html-compose textarea',
        );
        expect(field?.getAttribute('aria-label'), 'the composer reopens on A').toBe(
          'comment on Pricing · p',
        );
        expect(field?.value, "the take's words replace the displaced draft").toBe(
          'the second line reads well',
        );
      },
      { timeout: 2000 },
    );
    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-comment-btn')?.click();
    flushSync();
    const thread = (page.sent as Record<string, Record<string, Record<string, unknown>>>[])
      .map((command) => command['upsert_review_thread']?.['thread'])
      .find((candidate) => candidate !== undefined) as
      | {
          anchor: { line: number; html: Record<string, unknown> };
          comments: { text: string }[];
        }
      | undefined;
    expect(thread?.anchor.line, 'filed against block A').toBe(2);
    expect(thread?.anchor.html['key'], 'the anchor names block A').toBe('pricing-model');
    expect(thread?.comments[0]?.text, "the filed comment carries only the take's words").toBe(
      'the second line reads well',
    );
  });

  it('moves an HTML landing off a same-ordinal revision insert onto the taken block', async () => {
    const page = mountHtml(SAMPLE_HTML, { dictation: true, wide: true });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (door === null) throw new Error('no marker');
    door.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-html-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-html-compose .takeline')).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-cancel-btn')?.click();
    flushSync();
    expect(document.querySelector('.doc-html-compose'), 'precondition: the box closed').toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(
        '<article><h1 data-anchor="title">Pricing</h1>' +
          '<p data-anchor="inserted">Inserted above.</p>' +
          '<p data-anchor="pricing-model">The model bills per seat.</p></article>',
      ),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    const inserted = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (inserted === null) throw new Error('no marker on the inserted block');
    inserted.click();
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>(
            '.doc-html-overlay > .doc-html-compose textarea',
          ),
          'the inserted block draws its composer field',
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );
    const box = document.querySelector<HTMLTextAreaElement>(
      '.doc-html-overlay > .doc-html-compose textarea',
    );
    if (box === null) throw new Error('no composer field on the inserted block');
    box.value = 'a draft on the inserted block C';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    await vi.waitFor(
      () => {
        const field = document.querySelector<HTMLTextAreaElement>(
          '.doc-html-overlay > .doc-html-compose textarea',
        );
        expect(field?.getAttribute('aria-label'), 'the composer moves to the moved block').toBe(
          'comment on Pricing · p',
        );
        expect(field?.value, "the take's words replace the inserted block's draft").toBe(
          'the second line reads well',
        );
      },
      { timeout: 2000 },
    );
    expect(
      document.querySelector('.doc-html-add[data-ordinal="3"]')?.classList.contains('is-active'),
      'the moved block marker is active',
    ).toBe(true);
    expect(
      document.querySelector('.doc-html-add[data-ordinal="2"]')?.classList.contains('is-active'),
      'the inserted block marker is not active',
    ).toBe(false);

    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-comment-btn')?.click();
    flushSync();
    const thread = (page.sent as Record<string, Record<string, Record<string, unknown>>>[])
      .map((command) => command['upsert_review_thread']?.['thread'])
      .find((candidate) => candidate !== undefined) as
      | {
          anchor: { line: number; html: Record<string, unknown> };
          comments: { text: string }[];
        }
      | undefined;
    expect(thread?.anchor.line, 'filed against the moved block A, not the inserted C').toBe(3);
    expect(thread?.anchor.html['key'], 'the anchor names block A').toBe('pricing-model');
    expect(thread?.comments[0]?.text).toBe('the second line reads well');
  });

  it('drops a landed take when its duplicate-key anchor resolves tied', async () => {
    const page = mountHtml(
      '<article><p data-anchor="dup">Same words.</p>' +
        '<p data-anchor="dup">Same words.</p></article>',
      { dictation: true, wide: true },
    );
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="1"]');
    if (door === null) throw new Error('no marker on the first duplicate');
    door.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-html-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-html-compose .takeline')).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-cancel-btn')?.click();
    flushSync();
    expect(document.querySelector('.doc-html-compose'), 'precondition: the box closed').toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(
        '<article><p data-anchor="dup">Other words.</p>' +
          '<p data-anchor="dup">Changed words.</p></article>',
      ),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    expect(
      document.querySelector('.doc-html-compose'),
      'nothing reopens on a tied duplicate-key anchor',
    ).toBeNull();
    expect(
      [...document.querySelectorAll<HTMLTextAreaElement>('textarea')].some((field) =>
        field.value.includes('the second line reads well'),
      ),
      'the words are not in any composer field',
    ).toBe(false);
    expect(
      (page.sent as Record<string, Record<string, unknown>>[]).some(
        (command) => 'upsert_review_thread' in command,
      ),
      'no comment is filed with the dropped words',
    ).toBe(false);

    // End this page's own capture so the push-to-talk key could begin a new
    // take if the dropped take had left a box bound.
    window.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
    );
    flushSync();
    const before = page.sent.length;
    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    window.dispatchEvent(
      new KeyboardEvent('keyup', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    flushSync();
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    flushSync();
    expect(
      (page.sent.slice(before) as Record<string, unknown>[]).some(
        (command) => command['dictate_stream'] !== undefined,
      ),
      'push-to-talk starts no take when the tied landing left no box bound',
    ).toBe(false);

    // A fresh press opens an empty box: the tied landing left no take binding.
    const first = shadowRoot().querySelector('p');
    first?.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>(
            '.doc-html-overlay > .doc-html-compose textarea',
          )?.value,
          'a fresh composer opens empty',
        ).toBe('');
      },
      { timeout: 2000 },
    );
  });

  it('reopens the narrow sheet composer on the block a landed take was spoken into', async () => {
    const cases: { name: string; back: boolean }[] = [
      { name: 'close control', back: false },
      { name: 'hardware Back', back: true },
    ];
    for (const c of cases) {
      if (app !== null) {
        await unmount(app);
      }
      app = null;
      document.body.innerHTML = '';
      history.replaceState(null, '', location.href);
      const back = vi.spyOn(window.history, 'back').mockImplementation(() => {});
      try {
        mountHtml(SAMPLE_HTML, { dictation: true });
        push(dictateSeat(DICTATE_IDLE));
        flushSync();
        const target = shadowRoot().querySelector('p');
        const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
        if (target === null || door === null) throw new Error(`${c.name}: no target or marker`);
        door.click();
        flushSync();
        const mic = document.querySelector<HTMLButtonElement>('.doc-html-compose .mic');
        if (mic === null) throw new Error(`${c.name}: the composer drew no mic`);
        mic.click();
        await vi.waitFor(
          () => {
            expect(
              document.querySelector('.doc-html-compose .takeline'),
              `${c.name}: the take's bar takes the composer's line`,
            ).not.toBeNull();
          },
          { timeout: 2000 },
        );
        push(dictateSeat(DICTATE_TAKE));
        flushSync();
        document.querySelector<HTMLButtonElement>('.doc-html-compose .mic')?.click();
        push(dictateSeat(DICTATE_TRANSCRIBING));
        flushSync();

        if (c.back) {
          history.replaceState(null, '', location.href);
          window.dispatchEvent(new PopStateEvent('popstate'));
        } else {
          document.querySelector<HTMLButtonElement>('.doc-html-panel-close')?.click();
        }
        flushSync();
        expect(document.querySelector('.doc-html-panel'), `${c.name}: sheet closed`).toBeNull();
        expect(
          document.querySelector('.doc-html-compose'),
          `${c.name}: composer closed`,
        ).toBeNull();
        expect(target.hasAttribute('data-forge-active'), `${c.name}: mark cleared`).toBe(false);

        push(dictateSeat(DICTATE_LANDED));
        flushSync();
        await vi.waitFor(
          () => {
            expect(
              document.querySelector('.doc-html-panel'),
              `${c.name}: the sheet reopens`,
            ).not.toBeNull();
          },
          { timeout: 2000 },
        );
        await vi.waitFor(
          () => {
            const panel = document.querySelector<HTMLElement>('.doc-html-panel');
            const field =
              panel?.querySelector<HTMLTextAreaElement>('.doc-html-compose textarea') ?? null;
            expect(field, `${c.name}: the composer reopens in the sheet`).not.toBeNull();
            expect(
              field?.getAttribute('aria-label'),
              `${c.name}: on the block that began the take`,
            ).toBe('comment on Pricing · p');
            expect(field?.value, `${c.name}: with the landed words`).toBe(
              'the second line reads well',
            );
          },
          { timeout: 2000 },
        );
        expect(
          document.activeElement,
          `${c.name}: the reopened sheet composer takes the caret`,
        ).toBe(
          document.querySelector<HTMLTextAreaElement>('.doc-html-panel .doc-html-compose textarea'),
        );
        expect(target.hasAttribute('data-forge-active'), `${c.name}: the target is marked`).toBe(
          true,
        );
        expect(
          document
            .querySelector('.doc-html-add[data-ordinal="2"]')
            ?.classList.contains('is-active'),
          `${c.name}: the marker is active`,
        ).toBe(true);
      } finally {
        back.mockRestore();
      }
    }
  });

  it('reopens the wide composer on the block a revision moved the take to', async () => {
    const page = mountHtml(SAMPLE_HTML, { dictation: true, wide: true });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (door === null) throw new Error('no marker');
    door.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-html-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-html-compose .takeline')).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-cancel-btn')?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-compose'),
      'precondition: the composer closed',
    ).toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(
        '<article><h1 data-anchor="title">Pricing</h1>' +
          '<p data-anchor="inserted">Inserted above.</p>' +
          '<p data-anchor="pricing-model">The model bills per seat.</p></article>',
      ),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    await vi.waitFor(
      () => {
        const field = document.querySelector<HTMLTextAreaElement>(
          '.doc-html-overlay > .doc-html-compose textarea',
        );
        expect(field?.getAttribute('aria-label'), 'the composer names the moved block').toBe(
          'comment on Pricing · p',
        );
        expect(field?.value, 'the landed words are in the composer').toBe(
          'the second line reads well',
        );
      },
      { timeout: 2000 },
    );
    const moved = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'The model bills per seat.',
    );
    expect(moved?.hasAttribute('data-forge-active'), 'the moved target is marked').toBe(true);
    expect(
      document.querySelector('.doc-html-add[data-ordinal="3"]')?.classList.contains('is-active'),
      'the marker on the moved ordinal is active',
    ).toBe(true);
    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-comment-btn')?.click();
    flushSync();
    const thread = (page.sent as Record<string, Record<string, Record<string, unknown>>>[])
      .map((command) => command['upsert_review_thread']?.['thread'])
      .find((candidate) => candidate !== undefined) as
      | {
          anchor: { line: number; html: Record<string, unknown> };
          comments: { text: string }[];
        }
      | undefined;
    expect(thread?.anchor.line, 'the comment is filed on the moved block').toBe(3);
    expect(thread?.anchor.html['key'], 'the anchor names the moved block').toBe('pricing-model');
    expect(thread?.comments[0]?.text, 'with the landed words').toBe('the second line reads well');
  });

  it('keeps an open composer on the block a revision moved the take to', async () => {
    const page = mountHtml(SAMPLE_HTML, { dictation: true, wide: true });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (door === null) throw new Error('no marker');
    door.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-html-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-html-compose .takeline')).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(
        '<article><h1 data-anchor="title">Pricing</h1>' +
          '<p data-anchor="inserted">Inserted above.</p>' +
          '<p data-anchor="pricing-model">The model bills per seat.</p></article>',
      ),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    await vi.waitFor(
      () => {
        const field = document.querySelector<HTMLTextAreaElement>(
          '.doc-html-overlay > .doc-html-compose textarea',
        );
        expect(field?.getAttribute('aria-label'), 'the composer names the moved block').toBe(
          'comment on Pricing · p',
        );
        expect(field?.value, 'the landed words are in the open composer').toBe(
          'the second line reads well',
        );
      },
      { timeout: 2000 },
    );
    const moved = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'The model bills per seat.',
    );
    expect(moved?.hasAttribute('data-forge-active'), 'the re-resolved target is marked').toBe(true);
    expect(
      document.querySelector('.doc-html-add[data-ordinal="3"]')?.classList.contains('is-active'),
      'the marker on the moved ordinal is active',
    ).toBe(true);
  });

  it('keeps a live take across a revision that moves its block and cancels it on Escape', async () => {
    const page = mountHtml(SAMPLE_HTML, { dictation: true, wide: true });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (door === null) throw new Error('no marker');
    door.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-html-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-html-compose .takeline')).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(
        '<article><h1 data-anchor="title">Pricing</h1>' +
          '<p data-anchor="inserted">Inserted above.</p>' +
          '<p data-anchor="pricing-model">The model bills per seat.</p></article>',
      ),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      JSON.stringify(page.sent),
      'the live take was not cancelled by the revision',
    ).not.toContain('dictate_stop');
    expect(
      document.querySelector('.doc-html-compose .takeline'),
      'the live take still runs in the moved box',
    ).not.toBeNull();
    const moved = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'The model bills per seat.',
    );
    expect(moved?.hasAttribute('data-forge-active'), 'the box follows the moved block').toBe(true);
    expect(
      document.querySelector('.doc-html-add[data-ordinal="3"]')?.classList.contains('is-active'),
      'the marker on the moved ordinal is active',
    ).toBe(true);

    const escape = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(escape);
    flushSync();
    expect(escape.defaultPrevented, 'the composer own take claims Escape').toBe(true);
    expect(page.sent, 'Escape cancels the composer own take').toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });
  });

  /** **A foreign composer at the take's stale ordinal is not the take's
   *  box.** Escape on the moved composer closes it without cancelling the
   *  submitted take, and the landing reopens on the block the take was
   *  spoken into. */
  it('keeps a submitted HTML take on its own block after a foreign composer moves', async () => {
    const page = mountHtml(SAMPLE_HTML, { dictation: true });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (door === null) throw new Error('no marker');
    door.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-html-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-html-compose .takeline')).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-panel-close')?.click();
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'precondition: sheet closed').toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(
        '<article><h1 data-anchor="title">Pricing</h1>' +
          '<p data-anchor="inserted">Inserted above.</p>' +
          '<p data-anchor="pricing-model">The model bills per seat.</p></article>',
      ),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    const inserted = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (inserted === null) throw new Error('no marker on the inserted block');
    inserted.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel .doc-html-compose'),
      'precondition: the foreign composer is open in the sheet',
    ).not.toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(
        '<article><h1 data-anchor="title">Pricing</h1>' +
          '<h2 data-anchor="new">New</h2>' +
          '<p data-anchor="inserted">Inserted above.</p>' +
          '<p data-anchor="pricing-model">The model bills per seat.</p></article>',
      ),
      reviewable: true,
      content_hash: '44',
      threads: [],
      reviews: [],
    });
    flushSync();

    const escape = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(escape);
    flushSync();
    expect(escape.defaultPrevented, 'Escape closes the foreign composer').toBe(true);
    expect(
      document.querySelector('.doc-html-panel .doc-html-compose'),
      'the foreign composer closes with Escape',
    ).toBeNull();
    expect(
      JSON.stringify(page.sent),
      'the foreign box does not cancel the submitted take',
    ).not.toContain('dictate_stop');

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    await vi.waitFor(
      () => {
        const field = document.querySelector<HTMLTextAreaElement>(
          '.doc-html-panel .doc-html-compose textarea',
        );
        expect(field?.value, 'the landed words are in the reopened composer').toBe(
          'the second line reads well',
        );
      },
      { timeout: 2000 },
    );
    expect(
      document.querySelector('.doc-html-add[data-ordinal="4"]')?.classList.contains('is-active'),
      'the taken block marker is active',
    ).toBe(true);
    expect(
      document.querySelector('.doc-html-add[data-ordinal="3"]')?.classList.contains('is-active'),
      'the inserted block marker is not active',
    ).toBe(false);
    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-comment-btn')?.click();
    flushSync();
    const thread = (page.sent as Record<string, Record<string, Record<string, unknown>>>[])
      .map((command) => command['upsert_review_thread']?.['thread'])
      .find((candidate) => candidate !== undefined) as
      | {
          anchor: { line: number; html: Record<string, unknown> };
          comments: { text: string }[];
        }
      | undefined;
    expect(thread?.anchor.line, 'filed against the taken block').toBe(4);
    expect(thread?.anchor.html['key'], 'the anchor names the taken block').toBe('pricing-model');
    expect(thread?.comments[0]?.text).toBe('the second line reads well');
  });

  /** **Escape keys the take to the open composer's own target, not a stale
   *  ordinal.** A foreign composer opened on the block inserted at the take's
   *  old ordinal does not own the submitted take: Escape closes the sheet
   *  composer without cancelling the take, and the landing reopens on the
   *  block the take was spoken into. */
  it('closes a foreign HTML sheet composer on Escape without cancelling the submitted take', async () => {
    const page = mountHtml(SAMPLE_HTML, { dictation: true });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (door === null) throw new Error('no marker on the pricing block');
    door.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-html-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-html-compose .takeline')).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-panel-close')?.click();
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'precondition: sheet closed').toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(
        '<article><h1 data-anchor="title">Pricing</h1>' +
          '<h2 data-anchor="new">New</h2>' +
          '<p data-anchor="pricing-model">The model bills per seat.</p></article>',
      ),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    const inserted = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (inserted === null) throw new Error('no marker on the inserted block');
    inserted.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel .doc-html-compose'),
      'precondition: the foreign composer is open in the sheet',
    ).not.toBeNull();

    const before = page.sent.length;
    const escape = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(escape);
    flushSync();
    expect(escape.defaultPrevented, 'Escape closes the sheet composer').toBe(true);
    expect(
      document.querySelector('.doc-html-panel .doc-html-compose'),
      'the foreign composer closes with Escape',
    ).toBeNull();
    expect(page.sent.slice(before), 'the foreign box does not cancel the submitted take').toEqual(
      [],
    );

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    await vi.waitFor(
      () => {
        const field = document.querySelector<HTMLTextAreaElement>(
          '.doc-html-panel .doc-html-compose textarea',
        );
        expect(field?.value, 'the landed words are in the reopened composer').toBe(
          'the second line reads well',
        );
      },
      { timeout: 2000 },
    );
    expect(
      document.querySelector('.doc-html-add[data-ordinal="3"]')?.classList.contains('is-active'),
      'the taken block marker is active',
    ).toBe(true);
    expect(
      document.querySelector('.doc-html-add[data-ordinal="2"]')?.classList.contains('is-active'),
      'the inserted block marker is not active',
    ).toBe(false);
    document
      .querySelector<HTMLButtonElement>('.doc-html-panel .doc-html-compose .doc-comment-btn')
      ?.click();
    flushSync();
    const thread = (page.sent as Record<string, Record<string, Record<string, unknown>>>[])
      .map((command) => command['upsert_review_thread']?.['thread'])
      .find((candidate) => candidate !== undefined) as
      | {
          anchor: { line: number; html: Record<string, unknown> };
          comments: { text: string }[];
        }
      | undefined;
    expect(thread?.anchor.line, 'filed against the taken block').toBe(3);
    expect(thread?.anchor.html['key'], 'the anchor names the taken block').toBe('pricing-model');
    expect(thread?.comments[0]?.text).toBe('the second line reads well');
  });

  it('reopens the narrow sheet composer on the block a revision moved the take to', async () => {
    const back = vi.spyOn(window.history, 'back').mockImplementation(() => {});
    try {
      const page = mountHtml(SAMPLE_HTML, { dictation: true });
      push(dictateSeat(DICTATE_IDLE));
      flushSync();
      const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
      if (door === null) throw new Error('no marker');
      door.click();
      flushSync();
      const mic = document.querySelector<HTMLButtonElement>('.doc-html-compose .mic');
      if (mic === null) throw new Error('the sheet composer drew no mic');
      mic.click();
      await vi.waitFor(
        () => {
          expect(document.querySelector('.doc-html-compose .takeline')).not.toBeNull();
        },
        { timeout: 2000 },
      );
      push(dictateSeat(DICTATE_TAKE));
      flushSync();
      document.querySelector<HTMLButtonElement>('.doc-html-compose .mic')?.click();
      push(dictateSeat(DICTATE_TRANSCRIBING));
      flushSync();
      document.querySelector<HTMLButtonElement>('.doc-html-panel-close')?.click();
      flushSync();
      expect(document.querySelector('.doc-html-panel'), 'precondition: sheet closed').toBeNull();

      page.emit({
        kind: 'document_read',
        session: SLOT,
        path: HTML_PATH,
        document_kind: 'html',
        bytes: btoa(
          '<article><h1 data-anchor="title">Pricing</h1>' +
            '<p data-anchor="inserted">Inserted above.</p>' +
            '<p data-anchor="pricing-model">The model bills per seat.</p></article>',
        ),
        reviewable: true,
        content_hash: '43',
        threads: [],
        reviews: [],
      });
      flushSync();

      push(dictateSeat(DICTATE_LANDED));
      flushSync();
      await vi.waitFor(
        () => {
          const field = document.querySelector<HTMLTextAreaElement>(
            '.doc-html-panel .doc-html-compose textarea',
          );
          expect(
            field?.getAttribute('aria-label'),
            'the sheet composer names the moved block',
          ).toBe('comment on Pricing · p');
          expect(field?.value, 'the sheet composer reopens with the words').toBe(
            'the second line reads well',
          );
        },
        { timeout: 2000 },
      );
      const moved = [...shadowRoot().querySelectorAll('p')].find(
        (para) => para.textContent === 'The model bills per seat.',
      );
      expect(moved?.hasAttribute('data-forge-active'), 'the moved target is marked').toBe(true);
      expect(
        document.querySelector('.doc-html-add[data-ordinal="3"]')?.classList.contains('is-active'),
        'the marker on the moved ordinal is active',
      ).toBe(true);
    } finally {
      back.mockRestore();
    }
  });

  /** **A refused read leaves the HTML composer's draft to recover with the
   *  document.** Nothing closes it to come back empty: the composer reopens
   *  on the same block with the reader's words. */
  it('keeps an HTML composer draft across a refused read and reopens it on recovery', () => {
    const page = mountHtml(SAMPLE_HTML, { wide: true });
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (door === null) throw new Error('no marker on A');
    door.click();
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>(
      '.doc-html-overlay > .doc-html-compose textarea',
    );
    if (box === null) throw new Error('the composer drew no field');
    box.value = 'a draft on pricing';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    page.emit({ kind: 'error', what: 'document_read', why: 'the file is gone', seat: SLOT });
    flushSync();
    expect(document.querySelector('.doc-html-compose'), 'the refusal draws no composer').toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(SAMPLE_HTML),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    const field = document.querySelector<HTMLTextAreaElement>(
      '.doc-html-overlay > .doc-html-compose textarea',
    );
    expect(field?.getAttribute('aria-label'), 'the composer reopens on the same block').toBe(
      'comment on Pricing · p',
    );
    expect(field?.value, 'with the draft intact').toBe('a draft on pricing');
  });

  it('reopens an HTML take on its block when its notice lands during a refused read', async () => {
    const page = mountHtml(SAMPLE_HTML, { dictation: true });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (door === null) throw new Error('no marker on the pricing block');
    door.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-html-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-html-compose .takeline')).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-panel-close')?.click();
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'precondition: sheet closed').toBeNull();

    page.emit({ kind: 'error', what: 'document_read', why: 'the file is gone', seat: SLOT });
    flushSync();
    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    expect(document.querySelector('.doc-html-compose'), 'the refusal opens no box').toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(SAMPLE_HTML),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    await vi.waitFor(
      () => {
        const field = document.querySelector<HTMLTextAreaElement>(
          '.doc-html-panel .doc-html-compose textarea',
        );
        expect(field?.getAttribute('aria-label'), 'the sheet composer reopens on the block').toBe(
          'comment on Pricing · p',
        );
        expect(field?.value, 'with the landed words').toBe('the second line reads well');
      },
      { timeout: 2000 },
    );
    expect(
      document.querySelector('.doc-html-add[data-ordinal="2"]')?.classList.contains('is-active'),
      'the taken block marker is active',
    ).toBe(true);
  });

  /** **A document that takes over the viewer from an open HTML composer
   *  clears its state.** The route's path change drops the HTML composer and
   *  its draft before the multi-row markdown document lands: no markdown row
   *  holds the foreign state, and a later HTML read resolves nothing to
   *  reopen: no empty composer comes back to take the caret. */
  it('clears an open HTML composer state when the route moves to a markdown document', () => {
    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 1600,
    });
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
    }>({
      slot: SLOT,
      path: HTML_PATH,
      reviewable: true,
      handoff: null,
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(SAMPLE_HTML),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (door === null) throw new Error('no marker on A');
    door.click();
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>(
      '.doc-html-overlay > .doc-html-compose textarea',
    );
    if (box === null) throw new Error('the HTML composer drew no field');
    box.value = 'a draft on pricing';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    expect(
      document.querySelector('.doc-html-overlay > .doc-html-compose'),
      'precondition: the HTML composer is open with its draft',
    ).not.toBeNull();

    props.path = PATH;
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'no markdown row holds the HTML composer',
    ).toBeNull();
    expect(
      [...document.querySelectorAll('.doc-block')].some((block) =>
        block.classList.contains('target'),
      ),
      'no markdown row is marked as its target',
    ).toBe(false);
    expect(
      [...document.querySelectorAll<HTMLTextAreaElement>('textarea')].some((field) =>
        field.value.includes('a draft on pricing'),
      ),
      'the HTML draft does not reach any markdown composer',
    ).toBe(false);

    props.path = HTML_PATH;
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(SAMPLE_HTML),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-html-compose'),
      'no composer reopens on the HTML read',
    ).toBeNull();
  });

  /** **A landed markdown read clears an open HTML composer state on the
   *  same path.** The HTML/SVG composer state cannot be re-homed onto the
   *  markdown rows; no composer or draft survives, and a later HTML read
   *  resolves nothing to reopen. */
  it('clears an open HTML composer state when a markdown read lands on the same path', () => {
    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 1600,
    });
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
    }>({
      slot: SLOT,
      path: HTML_PATH,
      reviewable: true,
      handoff: null,
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(SAMPLE_HTML),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (door === null) throw new Error('no marker on the pricing block');
    door.click();
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>(
      '.doc-html-overlay > .doc-html-compose textarea',
    );
    if (box === null) throw new Error('the HTML composer drew no field');
    box.value = 'a draft on pricing';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'no markdown row holds the HTML composer',
    ).toBeNull();
    expect(
      [...document.querySelectorAll('.doc-block')].some((block) =>
        block.classList.contains('target'),
      ),
      'no markdown row is marked as its target',
    ).toBe(false);
    expect(
      [...document.querySelectorAll<HTMLTextAreaElement>('textarea')].some((field) =>
        field.value.includes('a draft on pricing'),
      ),
      'the HTML draft does not reach any markdown composer',
    ).toBe(false);

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(SAMPLE_HTML),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-html-compose'),
      'no composer reopens on the HTML read',
    ).toBeNull();
  });

  /** **A same-path read that changes the document kind resets what was
   *  captured on the old one even with no HTML composer open.** A live edit
   *  take running on an HTML draft's box is cancelled and the edit box
   *  cleared when the same path re-reads as text, so the take cannot keep
   *  capturing or land hidden on the new rows. */
  it('cancels a live edit take and clears the edit box when a same-path read switches to text', async () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    addDraft(docScope(HTML_PATH), {
      id: 'draft-edit-kind',
      line: 2,
      text: 'an existing note',
      context: [anchor.quote],
      html: anchor,
    });
    const page = mountHtml(SAMPLE_HTML, { dictation: true, wide: true });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const edit = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-html-track .doc-draft .rv-a'),
    ].find((button) => button.textContent?.trim() === 'edit');
    if (edit === undefined) throw new Error('the draft drew no edit act');
    edit.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-editbox .mic');
    if (mic === null) throw new Error('the edit box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-editbox .takeline'), "the take's bar").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    expect(
      document.querySelector('.doc-editbox'),
      'precondition: the edit box is open',
    ).not.toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'text',
      bytes: btoa('first line\nsecond line'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-raw')?.textContent,
      'precondition: the document is now text',
    ).toContain('first line');
    expect(page.sent, 'the live edit take was cancelled').toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });
    expect(
      document.querySelector('.doc-editbox'),
      'the old edit box does not reopen under the text rows',
    ).toBeNull();
    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    expect(
      [...document.querySelectorAll<HTMLTextAreaElement>('textarea')].some((field) =>
        field.value.includes('the second line reads well'),
      ),
      'nothing lands hidden on the text document',
    ).toBe(false);
  });

  /** **A take's landing branch follows the take's kind, not the read's.** An
   *  HTML take whose same-path read flips to text has no HTML targets to
   *  resolve against; it drops its binding instead of marking a text row with
   *  a box or filing the words. */
  it('drops an HTML take whose same-path read switched the document to text', async () => {
    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 1600,
    });
    const page = mountHtml(SAMPLE_HTML, { dictation: true, wide: true });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (door === null) throw new Error('no marker on the pricing block');
    door.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-html-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-html-compose .takeline')).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-cancel-btn')?.click();
    flushSync();
    expect(document.querySelector('.doc-html-compose'), 'precondition: the box closed').toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'text',
      bytes: btoa('first line\nsecond line'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-raw')?.textContent,
      'precondition: the document is now text',
    ).toContain('first line');

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'no composer opens on the text document',
    ).toBeNull();
    expect(
      [...document.querySelectorAll('.doc-block')].some((block) =>
        block.classList.contains('target'),
      ),
      'no text row is marked as target',
    ).toBe(false);
    expect(
      (page.sent as Record<string, Record<string, unknown>>[]).some(
        (command) => 'upsert_review_thread' in command,
      ),
      'no comment is filed with the dropped words',
    ).toBe(false);

    // End this page's own capture so the push-to-talk key could begin a new
    // take if the dropped take had left a box bound.
    window.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
    );
    flushSync();
    const before = page.sent.length;
    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    window.dispatchEvent(
      new KeyboardEvent('keyup', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    flushSync();
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    flushSync();
    expect(
      (page.sent.slice(before) as Record<string, unknown>[]).some(
        (command) => command['dictate_stream'] !== undefined,
      ),
      'push-to-talk starts no take when the dropped take left no box bound',
    ).toBe(false);
  });

  it('clears an HTML composer state when a text document replaces the document', () => {
    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 1600,
    });
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
    }>({
      slot: SLOT,
      path: HTML_PATH,
      reviewable: true,
      handoff: null,
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(SAMPLE_HTML),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (door === null) throw new Error('no marker on the pricing block');
    door.click();
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>(
      '.doc-html-overlay > .doc-html-compose textarea',
    );
    if (box === null) throw new Error('the HTML composer drew no field');
    box.value = 'a draft on pricing';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    props.path = '/proj/docs/notes.txt';
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: '/proj/docs/notes.txt',
      document_kind: 'text',
      bytes: btoa('first line\nsecond line\ntext line two'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'no text row holds the HTML composer',
    ).toBeNull();
    expect(
      [...document.querySelectorAll<HTMLTextAreaElement>('textarea')].some((field) =>
        field.value.includes('a draft on pricing'),
      ),
      'the HTML draft does not reach a text composer',
    ).toBe(false);
  });

  it('does not carry a markdown composer draft onto another document at the same line', () => {
    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 1600,
    });
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
    }>({
      slot: SLOT,
      path: '/proj/docs/a.md',
      reviewable: true,
      handoff: null,
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: '/proj/docs/a.md',
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    blockTarget('line two').click();
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-compose textarea');
    if (box === null) throw new Error('the markdown composer did not open');
    box.value = 'a draft on line two';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    props.path = '/proj/docs/b.md';
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: '/proj/docs/b.md',
      document_kind: 'markdown',
      bytes: btoa('# other\n\nline two\n\nmore words'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'the new document carries no composer at the old line',
    ).toBeNull();
    expect(
      [...document.querySelectorAll('.doc-block')].some((block) =>
        block.classList.contains('target'),
      ),
      'no row of the new document is marked as the composer target',
    ).toBe(false);
    expect(
      [...document.querySelectorAll<HTMLTextAreaElement>('textarea')].some((field) =>
        field.value.includes('a draft on line two'),
      ),
      'the old document draft is gone',
    ).toBe(false);
  });

  /** **A submitted markdown take's binding belongs to the document it was
   *  spoken on.** A path change forgets it without cancelling the submitted
   *  take, and its landing on the new document re-homes nothing: no box, no
   *  target, no filed comment. */
  it('drops a submitted markdown take across a document path change', async () => {
    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 1600,
    });
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: null,
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    blockTarget('line two').click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-compose .takeline')).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-compose .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();
    const cancel = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-compose-acts button'),
    ].find((button) => button.textContent?.trim() === 'cancel');
    if (cancel === undefined) throw new Error('the composer drew no cancel');
    cancel.click();
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: the box closed with the submitted take in flight',
    ).toBeNull();

    props.path = '/proj/docs/b.md';
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: '/proj/docs/b.md',
      document_kind: 'markdown',
      bytes: btoa('# other\n\nline two\n\nmore words'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(page.sent, 'a submitted take is not cancelled').not.toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'nothing reopens on the new document',
    ).toBeNull();
    expect(
      [...document.querySelectorAll('.doc-block')].some((block) =>
        block.classList.contains('target'),
      ),
      'no row of the new document is marked as target',
    ).toBe(false);
    expect(
      [...document.querySelectorAll<HTMLTextAreaElement>('textarea')].some((field) =>
        field.value.includes('the second line reads well'),
      ),
      'the words are not re-homed onto the new document',
    ).toBe(false);
    expect(
      (page.sent as Record<string, Record<string, unknown>>[]).some(
        (command) => 'upsert_review_thread' in command,
      ),
      'no comment is filed with the dropped words',
    ).toBe(false);
  });

  /** **A failed take's line belongs to the document it was spoken on.** The
   *  route moving to another document clears the old box's failure, so the
   *  new document's composer opens without the stale sentence. */
  it('clears a failed take line when the route moves to another document', async () => {
    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 1600,
    });
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: '/proj/docs/a.md',
      reviewable: true,
      handoff: null,
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: '/proj/docs/a.md',
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    blockTarget('line two').click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.doc-compose .doc-dictateline')?.textContent,
        'the failed take draws its line',
      ).toContain('the mic is gone');
    });

    props.path = '/proj/docs/b.md';
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: '/proj/docs/b.md',
      document_kind: 'markdown',
      bytes: btoa('# other\n\nline two\n\nmore words'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    blockTarget('line two').click();
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: the box is open on the new document',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-compose .doc-dictateline'),
      'the old document failure line is gone',
    ).toBeNull();
  });

  /** **An edit box and its take belong to the document they were opened on.**
   *  A path change cancels a live edit take, drops its binding and clears the
   *  edit box, so nothing captures invisibly or lands hidden on the new
   *  document, and returning to the old one draws no stale editor. */
  it('cancels a live edit take and clears the edit box on a document change', async () => {
    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 1600,
    });
    addDraft(docScope(PATH), {
      id: 'd-edit-move',
      line: 2,
      text: 'a note to edit',
      context: ['line two'],
    });
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: null,
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    const edit = [...document.querySelectorAll<HTMLButtonElement>('.doc-draft .rv-a')].find(
      (button) => button.textContent?.trim() === 'edit',
    );
    if (edit === undefined) throw new Error('the draft drew no edit act');
    edit.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-editbox .mic');
    if (mic === null) throw new Error('the edit box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-editbox .takeline'), "the take's bar").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();

    props.path = '/proj/docs/b.md';
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: '/proj/docs/b.md',
      document_kind: 'markdown',
      bytes: btoa('# other\n\nline two\n\nmore words'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(page.sent, 'the live edit take was cancelled').toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });
    expect(
      document.querySelector('.doc-editbox'),
      'no edit box draws on the new document',
    ).toBeNull();
    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    expect(
      [...document.querySelectorAll<HTMLTextAreaElement>('textarea')].some((field) =>
        field.value.includes('the second line reads well'),
      ),
      'nothing lands hidden on the new document',
    ).toBe(false);

    props.path = PATH;
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '44',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-editbox'),
      'the old edit box does not reopen on return',
    ).toBeNull();
  });

  /** **The deck's feedback settings panel stays with the deck across a
   *  document change.** A parked feedback take keeps its binding and its
   *  open dictation settings panel when the route moves to another document. */
  it('keeps the parked feedback take and its settings panel across a document address change', async () => {
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(
      document.querySelector('.hf-ask .pop'),
      'precondition: the deck feedback settings panel is open',
    ).not.toBeNull();
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.hf-ask .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();

    props.path = '/proj/docs/b.md';
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: '/proj/docs/b.md',
      document_kind: 'markdown',
      bytes: btoa('# other\n\nline two\n\nmore words'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(page.sent, 'the feedback take was not cancelled').not.toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });
    expect(
      document.querySelector('.hf-ask .tc'),
      "the deck's take card stays drawn",
    ).not.toBeNull();
    expect(
      document.querySelector('.hf-ask .pop'),
      "the deck's settings panel stays open with its take",
    ).not.toBeNull();

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.hf-ask textarea')?.value,
          'the feedback words land in the deck note',
        ).toBe('the second line reads well');
      },
      { timeout: 2000 },
    );
  });

  /** **The deck's settings panel belongs to the deck box, not a running
   *  take.** A panel opened from the deck's mic with no take stays open when
   *  the route moves to another document while the ask stays parked. */
  it('keeps the deck settings panel open across a document address change with no take running', () => {
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(
      document.querySelector('.hf-ask .pop'),
      'precondition: the deck feedback settings panel is open',
    ).not.toBeNull();
    expect(document.querySelector('.hf-ask .tc'), 'precondition: no take is running').toBeNull();

    props.path = '/proj/docs/b.md';
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: '/proj/docs/b.md',
      document_kind: 'markdown',
      bytes: btoa('# other\n\nline two\n\nmore words'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(document.querySelector('.hf-ask'), 'the deck stays drawn').not.toBeNull();
    expect(
      document.querySelector('.hf-ask .pop'),
      "the deck's settings panel stays open without a take",
    ).not.toBeNull();
  });

  /** **A refused seat read is not the ask leaving.** The refusal publishes a
   *  null wire, so the parked ask cannot be read and the deck cannot draw; a
   *  document change in that window must keep the deck's submitted feedback
   *  take and its settings panel rather than forgetting them, and the words
   *  reach the deck note once the seat recovers. */
  it('keeps a parked feedback take and its panel across a document change during a refused seat read', async () => {
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(
      document.querySelector('.hf-ask .pop'),
      'precondition: the deck feedback settings panel is open',
    ).not.toBeNull();
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.hf-ask .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    const submit = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (submit === null) throw new Error('the deck mic went away mid-take');
    submit.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();

    push({ wire: null, refused: 'the seat could not be read' });
    flushSync();
    expect(
      document.querySelector('.hf-ask'),
      'precondition: a refused seat read leaves no parked ask to draw',
    ).toBeNull();

    props.path = '/proj/docs/b.md';
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: '/proj/docs/b.md',
      document_kind: 'markdown',
      bytes: btoa('# other\n\nline two\n\nmore words'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();

    pushAsk('h-1');
    flushSync();
    expect(
      document.querySelector('.hf-ask'),
      'the deck draws with the recovered seat',
    ).not.toBeNull();
    expect(
      document.querySelector('.hf-ask .pop'),
      "the deck's settings panel survived the refused read and document change",
    ).not.toBeNull();
    expect(page.sent, 'the submitted feedback take was not cancelled').not.toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>('.hf-ask textarea')?.value,
          'the feedback words land in the deck note',
        ).toBe('the second line reads well');
      },
      { timeout: 2000 },
    );
  });

  /** **A refused seat read does not hold the deck for an ask the route
   *  never parked.** An unparked hand-off route's bottom box belongs to the
   *  document: the refusal leaves the note where the reader typed it, and a
   *  document change drops the note and a live feedback take with the old
   *  document. */
  it('keeps an unparked hand-off route note across a refused seat read and drops it on a document change', async () => {
    addDraft(docScope(PATH), {
      id: 'd-unparked-note-a',
      line: 2,
      text: 'a note on A',
      context: ['line two'],
    });
    addDraft(docScope(HTML_PATH), {
      id: 'd-unparked-note-b',
      line: 2,
      text: 'a note on B',
      context: ['line two'],
    });
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-unparked',
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    push({ wire: { composer: DICTATE_IDLE, pending_asks: [] }, refused: null });
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    const note = document.querySelector<HTMLTextAreaElement>('.doc-bottom textarea');
    if (note === null) throw new Error('the unparked hand-off route drew no bottom-box note field');
    note.value = 'note from A';
    note.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    expect(note.value, 'precondition: the note is typed').toBe('note from A');

    push({ wire: null, refused: 'the seat could not be read' });
    flushSync();
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-bottom textarea')?.value,
      'the refusal did not wipe the bottom-box note',
    ).toBe('note from A');

    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the unparked bottom box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );

    props.path = HTML_PATH;
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'markdown',
      bytes: btoa('# other\n\nline two\n\nmore words'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(page.sent, 'the live bottom-box feedback take was cancelled').toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });
    expect(
      document.querySelector('.doc-bottom .tc'),
      "the old take's card did not stay bound to the new document",
    ).toBeNull();
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-bottom textarea')?.value,
      'the new document draws an empty feedback box',
    ).toBe('');
  });

  /** **A held hand-off id does not outlive the route that named it.** The
   *  route moves to h-2 and a readable empty asks read clears the hold; a
   *  note is typed in the bottom box, a refusal lands, and the route names
   *  h-1 again during the refusal; no deck hold revives, so the note is kept
   *  and a document change drops it. */
  it('does not hold a hand-off ask after the route names another id', () => {
    addDraft(docScope(PATH), {
      id: 'd-held-old-a',
      line: 2,
      text: 'a note on A',
      context: ['line two'],
    });
    addDraft(docScope(HTML_PATH), {
      id: 'd-held-old-b',
      line: 2,
      text: 'a note on B',
      context: ['line two'],
    });
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.hf-ask'),
      'precondition: the route holds the parked deck',
    ).not.toBeNull();

    props.handoff = 'h-2';
    pendingAsks = [];
    push({ wire: { composer: DICTATE_IDLE, pending_asks: [] }, refused: null });
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();

    const note = document.querySelector<HTMLTextAreaElement>('.doc-bottom textarea');
    if (note === null) throw new Error('the document bottom box drew no note field');
    note.value = 'note from A';
    note.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    expect(note.value, 'precondition: the note is typed').toBe('note from A');

    push({ wire: null, refused: 'the seat could not be read' });
    flushSync();
    props.handoff = 'h-1';
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-bottom textarea')?.value,
      'the refusal did not wipe the document bottom-box note',
    ).toBe('note from A');

    props.path = HTML_PATH;
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'markdown',
      bytes: btoa('# other\n\nline two\n\nmore words'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-bottom'),
      'precondition: the new document draws its bottom box',
    ).not.toBeNull();
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-bottom textarea')?.value,
      'the new document draws an empty feedback box',
    ).toBe('');
  });

  /** **A route change during a refused seat read drops the held id.** The
   *  route moves off the parked ask while the seat's read is refused and
   *  names the old id again before any readable read lands: no deck hold
   *  revives, so a note typed while the seat read is refused survives the
   *  same-path document read and a document change drops it. */
  it('does not hold a hand-off ask after the route moves during a refused read', () => {
    addDraft(docScope(PATH), {
      id: 'd-refused-route-a',
      line: 2,
      text: 'a note on A',
      context: ['line two'],
    });
    addDraft(docScope(HTML_PATH), {
      id: 'd-refused-route-b',
      line: 2,
      text: 'a note on B',
      context: ['line two'],
    });
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.hf-ask'),
      'precondition: the route holds the parked deck',
    ).not.toBeNull();

    push({ wire: null, refused: 'the seat could not be read' });
    flushSync();
    props.handoff = 'h-2';
    flushSync();
    props.handoff = 'h-1';
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();

    const note = document.querySelector<HTMLTextAreaElement>('.doc-bottom textarea');
    if (note === null) throw new Error('the document bottom box drew no note field');
    note.value = 'note from A';
    note.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    expect(note.value, 'precondition: the note is typed').toBe('note from A');

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-bottom textarea')?.value,
      'the same-path document read during the refused seat read kept the note',
    ).toBe('note from A');

    props.path = HTML_PATH;
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'markdown',
      bytes: btoa('# other\n\nline two\n\nmore words'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-bottom'),
      'precondition: the new document draws its bottom box',
    ).not.toBeNull();
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-bottom textarea')?.value,
      'the new document draws an empty feedback box',
    ).toBe('');
  });

  /** **A refused seat read does not cancel the Not now beat for an ask that
   *  already left.** The ask is gone from the readable asks before the
   *  refusal lands, so the route holds no parked deck for the refusal to
   *  revive and the beat still leaves for the seat. */
  it('keeps the Not now return beat when a refused seat read lands after the ask left', async () => {
    currentRoute.set({ name: 'doc', slot: SLOT, path: PATH, reviewable: true });
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      buttonByText('Not now').click();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      expect(buttonByText('Not now').disabled, 'the Not now press holds the answers').toBe(true);

      await vi.advanceTimersByTimeAsync(300);
      pendingAsks = [];
      push({ wire: { composer: DICTATE_IDLE, pending_asks: [] }, refused: null });
      flushSync();
      expect(document.querySelector('.hf-ask'), 'the ask left with its pending entry').toBeNull();

      push({ wire: null, refused: 'the seat could not be read' });
      flushSync();

      await vi.advanceTimersByTimeAsync(1000);
      flushSync();
      expect(get(currentRoute), 'the refused read did not cancel the return beat').toEqual({
        name: 'session',
        slot: SLOT,
      });
    } finally {
      vi.useRealTimers();
    }
  });

  /** **A refused seat read leaves the deck's open settings panel focusable.**
   *  The refusal unmounts the deck; when the seat's read lands again and the
   *  deck draws with its panel still open, the keyboard returns inside that
   *  panel rather than staying on the page body. */
  it('returns focus to the deck settings panel after a refused seat read', () => {
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    const close = document.querySelector<HTMLButtonElement>(
      '.hf-ask .pop button[aria-label="close dictation settings"]',
    );
    if (close === null) throw new Error('the deck panel drew no close button');
    close.focus();
    flushSync();
    expect(document.activeElement, 'precondition: focus is inside the deck panel').toBe(close);

    push({ wire: null, refused: 'the seat could not be read' });
    flushSync();
    expect(
      document.querySelector('.hf-ask'),
      'precondition: the refused read unmounts the deck',
    ).toBeNull();

    pushAsk('h-1');
    flushSync();
    expect(
      document.querySelector('.hf-ask .pop'),
      'precondition: the recovered deck draws its open panel',
    ).not.toBeNull();
    const active = document.activeElement;
    expect(active, 'focus does not fall to the page body').not.toBe(document.body);
    const panel = document.querySelector('.hf-ask .pop');
    expect(
      active instanceof Element && panel !== null && panel.contains(active),
      'focus lands inside the recovered deck panel',
    ).toBe(true);
  });

  /** **A failed deck take's line belongs to the deck box.** It stays while
   *  the deck stays parked across a document change, and leaves with the
   *  deck rather than carrying onto the new document. */
  it('clears a failed deck feedback take line when the parked ask leaves after a document change', async () => {
    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.hf-ask .hf-line')?.textContent ?? '',
        'the failed deck take draws its line',
      ).toContain('the mic is gone');
    });

    props.path = '/proj/docs/b.md';
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: '/proj/docs/b.md',
      document_kind: 'markdown',
      bytes: btoa('# other\n\nline two\n\nmore words'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.hf-ask .hf-line')?.textContent ?? '',
      "the deck's failure line stays while the deck is parked",
    ).toContain('the mic is gone');

    push({ wire: { composer: DICTATE_IDLE, pending_asks: [] }, refused: null });
    flushSync();
    expect(document.querySelector('.hf-ask'), 'the deck left with its ask').toBeNull();
    blockTarget('line two').click();
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: a box is open on the new document',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-compose .doc-dictateline'),
      'the old deck failure line did not carry onto the new document',
    ).toBeNull();
  });

  /** **The deck-leaves path clears the deck's own failure line.** While a
   *  bottom box still draws on the new document, the deck's line leaves with
   *  the deck instead of carrying into the new document's composer. */
  it('clears a failed deck feedback take line when the deck leaves while the bottom box draws', async () => {
    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    addDraft(docScope(HTML_PATH), {
      id: 'd-deck-leaves-bottom',
      line: 2,
      text: 'a note on the new document',
      context: ['line two'],
    });
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.hf-ask .hf-line')?.textContent ?? '',
        'the failed deck take draws its line',
      ).toContain('the mic is gone');
    });

    props.path = HTML_PATH;
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'markdown',
      bytes: btoa('# other\n\nline two\n\nmore words'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.hf-ask .hf-line')?.textContent ?? '',
      "the deck's failure line stays while the deck is parked",
    ).toContain('the mic is gone');

    push({ wire: { composer: DICTATE_IDLE, pending_asks: [] }, refused: null });
    flushSync();
    expect(document.querySelector('.hf-ask'), 'the deck left with its ask').toBeNull();
    expect(
      document.querySelector('.doc-bottom'),
      'precondition: the bottom box draws on the new document',
    ).not.toBeNull();
    blockTarget('line two').click();
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: a box is open on the new document',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-compose .doc-dictateline'),
      'the old deck failure line did not carry onto the new document',
    ).toBeNull();
  });

  /** **A composer take's failed line is not the deck's.** On a parked-deck
   *  route a path change clears the block box's failure with its document
   *  while the deck's own box stays. */
  it('clears a failed composer take line on a document change while the deck stays parked', async () => {
    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    blockTarget('line two').click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.doc-compose .doc-dictateline')?.textContent ?? '',
        'the failed composer take draws its line',
      ).toContain('the mic is gone');
    });

    props.path = '/proj/docs/b.md';
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: '/proj/docs/b.md',
      document_kind: 'markdown',
      bytes: btoa('# other\n\nline two\n\nmore words'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    blockTarget('line two').click();
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: a box is open on the new document',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-compose .doc-dictateline'),
      'the old composer failure line is gone',
    ).toBeNull();
    expect(document.querySelector('.hf-ask'), 'the deck stays drawn').not.toBeNull();
  });

  /** **A failed composer take's line goes with its document even after its
   *  binding was forgotten.** A revision that removes the taken row drops the
   *  take's binding while the deck stays parked; a document change then
   *  clears the line rather than drawing it under the new document's
   *  composer. */
  it('clears a failed composer take line whose row was removed when the parked deck route changes document', async () => {
    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    blockTarget('line three').click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.doc-compose .doc-dictateline')?.textContent ?? '',
        'the failed composer take draws its line',
      ).toContain('the mic is gone');
    });

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: the revision closed the box with its row',
    ).toBeNull();
    expect(document.querySelector('.hf-ask'), 'precondition: the deck stays parked').not.toBeNull();

    props.path = '/proj/docs/b.md';
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: '/proj/docs/b.md',
      document_kind: 'markdown',
      bytes: btoa('# other\n\nline two\n\nmore words'),
      reviewable: true,
      content_hash: '44',
      threads: [],
      reviews: [],
    });
    flushSync();
    blockTarget('line two').click();
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: a box is open on the new document',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-compose .doc-dictateline'),
      'the forgotten take failure line did not carry onto the new document',
    ).toBeNull();
  });

  /** **A hand-off route whose ask is not parked draws the bottom box, and
   *  that box is the document's.** Its feedback take is cancelled and
   *  forgotten when the route moves to another document, its settings panel
   *  closes, and no card or words follow it onto the new document. */
  it('cancels a bottom-box feedback take when the route hand-off is not parked', async () => {
    addDraft(docScope(PATH), {
      id: 'd-unparked-live',
      line: 2,
      text: 'a note to file',
      context: ['line two'],
    });
    addDraft(docScope(HTML_PATH), {
      id: 'd-unparked-live-other',
      line: 2,
      text: 'a note on the other document',
      context: ['line two'],
    });
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    push({ wire: { composer: DICTATE_IDLE, pending_asks: [] }, refused: null });
    flushSync();
    expect(document.querySelector('.hf-ask'), 'precondition: no ask is parked').toBeNull();
    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the bottom feedback box drew no mic');
    mic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(
      document.querySelector('.doc-bottom .pop'),
      'precondition: the bottom settings panel is open',
    ).not.toBeNull();
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();

    props.path = HTML_PATH;
    flushSync();
    expect(page.sent, 'the bottom-box feedback take was cancelled').toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });
    expect(
      document.querySelector('.doc-bottom .pop'),
      'the bottom settings panel closed with its box',
    ).toBeNull();
    expect(
      document.querySelector('.doc-bottom .tc'),
      "the old take's card did not stay bound to the new document",
    ).toBeNull();
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-bottom textarea')?.value,
      'the new document draws an empty feedback box',
    ).toBe('');

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    expect(
      [...document.querySelectorAll<HTMLTextAreaElement>('textarea')].some((field) =>
        field.value.includes('the second line reads well'),
      ),
      "the old document's words did not reach the new document's box",
    ).toBe(false);
  });

  /** **A bottom-box note belongs to its document.** A note typed into a deep
   *  link's feedback box is not re-homed onto the next document the route
   *  opens, and cannot ride that document's filing as its review summary. */
  it('clears a document-owned bottom-box note on a document address change', async () => {
    addDraft(docScope(PATH), {
      id: 'd-note-a',
      line: 2,
      text: 'a note on A',
      context: ['line two'],
    });
    addDraft(docScope(HTML_PATH), {
      id: 'd-note-b',
      line: 2,
      text: 'a note on B',
      context: ['line two'],
    });
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: null,
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    const note = document.querySelector<HTMLTextAreaElement>('.doc-bottom textarea');
    if (note === null) throw new Error('the deep-link feedback box drew no note field');
    note.value = 'note from A';
    note.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    expect(note.value, 'precondition: the note is typed').toBe('note from A');

    props.path = HTML_PATH;
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'markdown',
      bytes: btoa('# other\n\nline two\n\nmore words'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-bottom'),
      'precondition: the new document draws its bottom box',
    ).not.toBeNull();
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-bottom textarea')?.value,
      'the new document draws an empty feedback box',
    ).toBe('');

    page.submitAnswer = { body: { id: 'r9', number: 4, summary: null, created_at: 'x' } };
    buttonByText('done (1)').click();
    await vi.waitFor(
      () => {
        expect(JSON.stringify(page.sent), 'the new document filed its draft').toContain(
          'submit_review',
        );
      },
      { timeout: 2000 },
    );
    const submit = (page.sent as Record<string, Record<string, unknown>>[]).find(
      (command) => 'submit_review' in command,
    )?.['submit_review'] as { summary?: unknown; branch?: unknown } | undefined;
    expect(submit?.summary, "the old document's note did not become the new summary").toBeNull();
    expect(submit?.branch, 'filed under the new document scope').toBe(`doc:${HTML_PATH}`);
  });

  /** **A deep link is never a refused hand-off route.** With no hand-off on
   *  the route, a refused seat read leaves the bottom box's note to its
   *  document, so a path change does not carry the note onto the new
   *  document's box. */
  it('clears a deep-link bottom-box note on a document change during a refused seat read', () => {
    addDraft(docScope(PATH), {
      id: 'd-note-refused-a',
      line: 2,
      text: 'a note on A',
      context: ['line two'],
    });
    addDraft(docScope(HTML_PATH), {
      id: 'd-note-refused-b',
      line: 2,
      text: 'a note on B',
      context: ['line two'],
    });
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: null,
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    const note = document.querySelector<HTMLTextAreaElement>('.doc-bottom textarea');
    if (note === null) throw new Error('the deep-link feedback box drew no note field');
    note.value = 'note from A';
    note.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    expect(note.value, 'precondition: the note is typed').toBe('note from A');

    push({ wire: null, refused: 'the seat could not be read' });
    flushSync();

    props.path = HTML_PATH;
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'markdown',
      bytes: btoa('# other\n\nline two\n\nmore words'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-bottom'),
      'precondition: the new document draws its bottom box',
    ).not.toBeNull();
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-bottom textarea')?.value,
      'the new document draws an empty feedback box',
    ).toBe('');
  });

  /** **The parked deck's note stays with the deck.** A note typed into the
   *  deck's feedback box survives a document address change while the ask
   *  stays parked. */
  it('keeps the parked deck note across a document address change', () => {
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    const note = document.querySelector<HTMLTextAreaElement>('.hf-ask textarea');
    if (note === null) throw new Error('the deck feedback box drew no note field');
    note.value = 'note for the deck';
    note.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    props.path = '/proj/docs/b.md';
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: '/proj/docs/b.md',
      document_kind: 'markdown',
      bytes: btoa('# other\n\nline two\n\nmore words'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector<HTMLTextAreaElement>('.hf-ask textarea')?.value,
      "the deck's note stays with its box",
    ).toBe('note for the deck');
  });

  /** **A deep link's feedback take belongs to its document, not the deck.**
   *  A live take from the bottom box is cancelled and forgotten when the
   *  route moves to another document, its settings panel closes, and no
   *  card or words follow it onto the new document. */
  it('cancels a live deep-link feedback take and closes its panel on a document address change', async () => {
    addDraft(docScope(PATH), {
      id: 'd-deep-live',
      line: 2,
      text: 'a note to file',
      context: ['line two'],
    });
    addDraft(docScope(HTML_PATH), {
      id: 'd-deep-live-other',
      line: 2,
      text: 'a note on the other document',
      context: ['line two'],
    });
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: null,
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the deep-link feedback box drew no mic');
    mic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(
      document.querySelector('.doc-bottom .pop'),
      'precondition: the deep-link settings panel is open',
    ).not.toBeNull();
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();

    props.path = HTML_PATH;
    flushSync();
    expect(page.sent, 'the live deep-link feedback take was cancelled').toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });
    expect(
      document.querySelector('.doc-bottom .pop'),
      'the deep-link settings panel closed with its box',
    ).toBeNull();
    expect(
      document.querySelector('.doc-bottom .tc'),
      "the old take's card did not stay bound to the new document",
    ).toBeNull();
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-bottom textarea')?.value,
      'the new document draws an empty feedback box',
    ).toBe('');

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    expect(
      [...document.querySelectorAll<HTMLTextAreaElement>('textarea')].some((field) =>
        field.value.includes('the second line reads well'),
      ),
      "the old document's words did not reach the new document's box",
    ).toBe(false);
  });

  /** **A submitted deep-link feedback take is dropped, not re-homed.** The
   *  capture is not cancelled, but its binding and settings panel go with
   *  the old document and its landing fills nothing on the new one. */
  it('drops a submitted deep-link feedback take across a document address change', async () => {
    addDraft(docScope(PATH), {
      id: 'd-deep-submit',
      line: 2,
      text: 'a note to file',
      context: ['line two'],
    });
    addDraft(docScope(HTML_PATH), {
      id: 'd-deep-submit-other',
      line: 2,
      text: 'a note on the other document',
      context: ['line two'],
    });
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: null,
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the deep-link feedback box drew no mic');
    mic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(
      document.querySelector('.doc-bottom .pop'),
      'precondition: the deep-link settings panel is open',
    ).not.toBeNull();
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    const submit = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (submit === null) throw new Error('the deep-link mic went away mid-take');
    submit.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();

    props.path = HTML_PATH;
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'markdown',
      bytes: btoa('# other\n\nline two\n\nmore words'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(page.sent, 'the submitted take was not cancelled').not.toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });
    expect(
      document.querySelector('.doc-bottom .pop'),
      'the deep-link settings panel closed with its box',
    ).toBeNull();
    expect(
      document.querySelector('.doc-bottom .tc'),
      "the old take's card did not stay bound to the new document",
    ).toBeNull();
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-bottom textarea')?.value,
      'the new document starts with an empty feedback box',
    ).toBe('');

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-bottom textarea')?.value,
      "the old document's words did not reach the new document's box",
    ).toBe('');
  });

  /** **A failed deep-link feedback take's line belongs to its box.** The bottom
   *  feedback box draws its own status line; a block composer opened afterwards
   *  does not borrow it, and a path change clears it with its document. */
  it('clears a failed deep-link feedback take line when the route moves to another document', async () => {
    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    addDraft(docScope(PATH), {
      id: 'd-deep-failed',
      line: 2,
      text: 'a note to file',
      context: ['line two'],
    });
    addDraft(docScope(HTML_PATH), {
      id: 'd-deep-failed-other',
      line: 2,
      text: 'a note on the other document',
      context: ['line two'],
    });
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: null,
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the deep-link feedback box drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.doc-bottom .hf-line')?.textContent,
        'the failed feedback take draws its line in the box',
      ).toContain('the mic is gone');
    });
    blockTarget('line two').click();
    flushSync();
    expect(document.querySelector('.doc-compose'), 'precondition: the box is open').not.toBeNull();
    expect(
      document.querySelector('.doc-compose .doc-dictateline'),
      'the feedback failure is not the block composer to draw',
    ).toBeNull();
    expect(
      document.querySelector('.doc-bottom .hf-line')?.textContent,
      'the feedback failure stays in the bottom box while the composer is open',
    ).toContain('the mic is gone');

    props.path = HTML_PATH;
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'markdown',
      bytes: btoa('# other\n\nline two\n\nmore words'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-bottom textarea'),
      'precondition: the new document draws its feedback box',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-bottom .hf-line'),
      'the old document failure line is gone',
    ).toBeNull();
    blockTarget('line two').click();
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: the box is open on the new document',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-compose .doc-dictateline'),
      'the old document failure line is gone',
    ).toBeNull();
  });

  /** **A microphone open left pending across a route move belongs to the
   *  document it was pressed on.** Its late failure must not be stamped into
   *  the new document's block composer, where the reader never pressed it. */
  it('drops a late microphone-open failure after the route moves to another document', async () => {
    let rejectOpen: (why: unknown) => void = () => {};
    const pending = new Promise<OpenedMic>((_resolve, reject) => {
      rejectOpen = reject;
    });
    const openSpy = vi.spyOn(Microphone, 'open').mockReturnValue(pending);
    addDraft(docScope(PATH), {
      id: 'd-late-open-old',
      line: 2,
      text: 'a note to file',
      context: ['line two'],
    });
    addDraft(docScope(HTML_PATH), {
      id: 'd-late-open-new',
      line: 2,
      text: 'a note on the new document',
      context: ['line two'],
    });
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: null,
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the deep-link feedback box drew no mic');
    mic.click();
    flushSync();

    // The route moves to another document while the microphone open is pending.
    props.path = HTML_PATH;
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'markdown',
      bytes: btoa('# other\n\nline two\n\nmore words'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-bottom'),
      'precondition: the new document draws its own feedback box',
    ).not.toBeNull();

    rejectOpen('the mic is gone');
    await new Promise((resolve) => setTimeout(resolve, 0));
    flushSync();

    expect(
      document.querySelector('.doc-bottom .hf-line'),
      'the new document draws no failure of its own',
    ).toBeNull();
    blockTarget('line two').click();
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: the composer is open on the new document',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-compose .doc-dictateline'),
      "the old document's late failure is not drawn in the new composer",
    ).toBeNull();

    // Positive sanity: a fresh press on the new document draws its own line.
    openSpy.mockRejectedValue('the mic is gone');
    const fresh = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (fresh === null) throw new Error('the new document drew no feedback mic');
    fresh.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.doc-bottom .hf-line')?.textContent,
        'the new document draws its own failed mic line',
      ).toContain('the mic is gone');
    });
  });

  /** **A composer take's failure line is not the feedback box's to clear.**
   *  A re-hand's reading gap takes the deep-link bottom box off the page
   *  while the open composer keeps its failed take's line; the line is still
   *  drawn when the document lands. */
  it('keeps a failed composer take line across a re-hand reading gap on a deep link', async () => {
    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    addDraft(docScope(PATH), {
      id: 'd-deep-gap-line',
      line: 2,
      text: 'a note to file',
      context: ['line two'],
    });
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: null,
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    blockTarget('line two').click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.doc-compose .doc-dictateline')?.textContent ?? '',
        'the failed composer take draws its line',
      ).toContain('the mic is gone');
    });
    expect(
      document.querySelector('.doc-bottom'),
      'precondition: the deep-link bottom box is drawn',
    ).not.toBeNull();

    props.handoff = 'h-rehand';
    flushSync();
    expect(
      document.querySelector('.pending'),
      'precondition: the read is in flight',
    ).not.toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: the composer is open after the re-land',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-compose .doc-dictateline')?.textContent ?? '',
      "the composer's failed take line survived the reading gap",
    ).toContain('the mic is gone');
  });

  /** **A composer take's failure line is not the deck's to clear.** When the
   *  parked ask leaves without a document change, the open composer keeps its
   *  failed take's line. */
  it('keeps a failed composer take line when the parked deck leaves at the same path', async () => {
    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    blockTarget('line two').click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.doc-compose .doc-dictateline')?.textContent ?? '',
        'the failed composer take draws its line',
      ).toContain('the mic is gone');
    });

    push({ wire: { composer: DICTATE_IDLE, pending_asks: [] }, refused: null });
    flushSync();
    expect(document.querySelector('.hf-ask'), 'precondition: the deck left').toBeNull();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: the composer stays open at the same path',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-compose .doc-dictateline')?.textContent ?? '',
      "the composer's failed take line is not the deck's to clear",
    ).toContain('the mic is gone');
  });

  /** **A composer take's failure line is not the new ask's to clear.** When
   *  the park of a document ask resets the deck at the same path, an open
   *  composer keeps its failed take's line. */
  it('keeps a failed composer take line when a document ask parks at the same path', async () => {
    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    push({ wire: { composer: DICTATE_IDLE, pending_asks: [] }, refused: null });
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    blockTarget('line two').click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.doc-compose .doc-dictateline')?.textContent ?? '',
        'the failed composer take draws its line',
      ).toContain('the mic is gone');
    });

    pushAsk('h-1');
    expect(document.querySelector('.hf-ask'), 'precondition: the ask parked').not.toBeNull();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: the composer stays open at the same path',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-compose .doc-dictateline')?.textContent ?? '',
      "the composer's failed take line is not the new ask's to clear",
    ).toContain('the mic is gone');
  });

  /** **A failed deck take's line is the new ask's to clear.** When the route
   *  re-hands to a new ask at the same path while a composer is open, the
   *  deck's stale failed take line leaves with its ask rather than drawing in
   *  the composer. */
  it('clears a failed deck feedback take line when a new ask arrives at the same path', async () => {
    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
      dictation: boolean;
    }>({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(
        document.querySelector('.hf-ask .hf-line')?.textContent ?? '',
        'the failed deck take draws its line',
      ).toContain('the mic is gone');
    });

    blockTarget('line two').click();
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: the composer is open at the same path',
    ).not.toBeNull();

    props.handoff = 'h-2';
    pushAsk('h-2', 'a second look at the plan');
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: PATH,
      document_kind: 'markdown',
      bytes: btoa('# hi\n\nline two\n\nline three'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: the composer stays open at the same path',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-compose .doc-dictateline'),
      "the deck's failed take line is not the new ask's to carry",
    ).toBeNull();
  });

  it('closes the narrow sheet when the route moves to another document', () => {
    const page = fakeDoc({ kind: 'silent' });
    const props = boxed<{
      slot: typeof SLOT;
      path: string;
      reviewable: boolean;
      handoff: string | null;
      connection: typeof page.connection;
    }>({
      slot: SLOT,
      path: HTML_PATH,
      reviewable: true,
      handoff: null,
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(SAMPLE_HTML),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (door === null) throw new Error('no marker on the pricing block');
    door.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel'),
      'precondition: the narrow sheet is open',
    ).not.toBeNull();

    props.path = '/proj/docs/other.html';
    flushSync();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: '/proj/docs/other.html',
      document_kind: 'html',
      bytes: btoa('<article><p>Other.</p></article>'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-html-panel'),
      'the sheet does not open on the new document',
    ).toBeNull();
    expect(document.querySelector('.doc-html-compose'), 'and no composer is drawn').toBeNull();
  });

  it('leaves no composer and no take state when a revision removed the taken target', async () => {
    const page = mountHtml(SAMPLE_HTML, { dictation: true, wide: true });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (door === null) throw new Error('no marker');
    door.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-html-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-html-compose .takeline')).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-cancel-btn')?.click();
    flushSync();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(
        '<article><h1 data-anchor="title">Pricing</h1>' +
          '<p data-anchor="support">Support is extra.</p></article>',
      ),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    expect(document.querySelector('.doc-html-compose'), 'nothing reopens').toBeNull();
    expect(
      shadowRoot().querySelectorAll('[data-forge-active]'),
      'no target is marked',
    ).toHaveLength(0);
    expect(
      document.querySelectorAll('.doc-html-add.is-active'),
      'no marker is active',
    ).toHaveLength(0);

    // End this page's own capture so the push-to-talk key could begin a new
    // take if the dropped take had left a box bound.
    window.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
    );
    flushSync();
    const before = page.sent.length;
    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    window.dispatchEvent(
      new KeyboardEvent('keyup', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    flushSync();
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    flushSync();
    expect(
      (page.sent.slice(before) as Record<string, unknown>[]).some(
        (command) => command['dictate_stream'] !== undefined,
      ),
      'push-to-talk starts no take when the missing-target landing left no box bound',
    ).toBe(false);

    // A fresh press opens an empty box: the dropped take left nothing behind.
    const support = shadowRoot().querySelector('p[data-anchor="support"]');
    support?.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector<HTMLTextAreaElement>(
            '.doc-html-overlay > .doc-html-compose textarea',
          )?.value,
          'a fresh composer opens empty',
        ).toBe('');
      },
      { timeout: 2000 },
    );
  });

  it('drops a landed take whose block a revision removed without filling another composer', async () => {
    const page = mountHtml(TWO_BLOCK_HTML, { dictation: true, wide: true });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const b = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'Support is extra.',
    );
    if (b === undefined) throw new Error('no block B');
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (door === null) throw new Error('no marker on A');
    door.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-html-compose .mic');
    if (mic === null) throw new Error('the composer drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-html-compose .takeline')).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .mic')?.click();
    push(dictateSeat(DICTATE_TRANSCRIBING));
    flushSync();

    b.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    expect(
      document.querySelector('.doc-html-add[data-ordinal="4"]')?.classList.contains('is-active'),
      'precondition: the composer moved to B',
    ).toBe(true);
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document
            .querySelector<HTMLTextAreaElement>('.doc-html-overlay > .doc-html-compose textarea')
            ?.getAttribute('aria-label'),
          'precondition: the composer on B draws its field',
        ).toBe('comment on Support · p');
      },
      { timeout: 2000 },
    );
    const box = document.querySelector<HTMLTextAreaElement>(
      '.doc-html-overlay > .doc-html-compose textarea',
    );
    if (box === null) throw new Error('no composer on B');
    box.value = 'a note on B';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(
        '<article><h1 data-anchor="title">Pricing</h1>' +
          '<h2 data-anchor="support-heading">Support</h2>' +
          '<p data-anchor="support">Support is extra.</p></article>',
      ),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();

    push(dictateSeat(DICTATE_LANDED));
    flushSync();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-html-compose .takeline'),
          'the take bar clears',
        ).toBeNull();
      },
      { timeout: 2000 },
    );
    const field = document.querySelector<HTMLTextAreaElement>(
      '.doc-html-overlay > .doc-html-compose textarea',
    );
    expect(field?.getAttribute('aria-label'), 'B keeps its composer').toBe(
      'comment on Support · p',
    );
    expect(field?.value, 'B keeps its own text, untouched by the take').toBe('a note on B');

    // No hidden take binding is left to block the next press.
    document.querySelector<HTMLButtonElement>('.doc-html-compose .mic')?.click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-html-compose .takeline'),
          'a fresh press begins a take',
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );
  });

  it('drives the HTML rail card flow through the same commands as markdown', async () => {
    const model = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    const support = anchorFor('support', 'Support is extra.', 'Pricing · p');
    const page = mountHtml(
      '<h2 data-anchor="pricing">Pricing</h2>' +
        '<p data-anchor="pricing-model">The model bills per seat.</p>' +
        '<p data-anchor="support">Support is extra.</p>',
      {
        handoff: 'h-1',
        wide: true,
        threads: [
          htmlThread('open-1', model, { line: 2, text: 'from before' }),
          htmlThread('res-1', support, { line: 3, status: 'Resolved', text: 'settled before' }),
          htmlThread('del-1', support, { line: 3, text: 'to delete' }),
        ],
      },
    );

    const upserts = (): Record<string, unknown>[] =>
      (page.sent as Record<string, Record<string, Record<string, unknown>>>[])
        .filter((command) => 'upsert_review_thread' in command)
        .map((command) => command['upsert_review_thread'] ?? {});

    // Draft submit from the HTML composer.
    const target = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'The model bills per seat.',
    );
    target?.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-html-compose textarea');
    if (box === null) throw new Error('no HTML composer');
    box.value = 'a fresh note';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-comment-btn')?.click();
    flushSync();

    const written = upserts()[0];
    expect(written?.['branch']).toBe(`doc:${HTML_PATH}`);
    const writtenThread = written?.['thread'] as Record<string, unknown>;
    const draftId = writtenThread['id'] as string;
    expect((writtenThread['comments'] as { text: string }[])[0]?.text).toBe('a fresh note');

    // Edit the draft's words.
    const edit = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-html-track .doc-draft .rv-a'),
    ].find((button) => button.textContent?.trim() === 'edit');
    edit?.click();
    flushSync();
    const draftBox = document.querySelector<HTMLTextAreaElement>('.doc-editbox .rv-txarea');
    if (draftBox === null) throw new Error('no draft edit box');
    draftBox.value = 'a better note';
    draftBox.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    [...document.querySelectorAll<HTMLButtonElement>('.doc-editbox .rv-acts button')]
      .find((button) => button.textContent?.trim() === 'save')
      ?.click();
    flushSync();
    const edited = upserts().at(-1) as {
      thread: { id: string; comments: { text: string }[] };
    };
    expect(edited.thread.id).toBe(draftId);
    expect(edited.thread.comments[0]?.text).toBe('a better note');

    // Reply: edit a filed turn and save the same thread back.
    const openCard = (): HTMLElement => {
      const card = [
        ...document.querySelectorAll<HTMLElement>('.doc-html-track .doc-html-card:not(.doc-draft)'),
      ].find((candidate) => candidate.getAttribute('data-ordinal') === '2');
      if (card === undefined) throw new Error('no open thread card');
      return card;
    };
    const openTurnCard = openCard();
    openTurnCard.querySelector<HTMLButtonElement>('button.rv-edit')?.click();
    flushSync();
    const replyBox = openTurnCard.querySelector<HTMLTextAreaElement>('.rv-turnedit .rv-txarea');
    if (replyBox === null) throw new Error('no turn edit box');
    replyBox.value = 'from before, edited';
    replyBox.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    openTurnCard.querySelector<HTMLButtonElement>('.rv-turnedit .rv-acts button.on')?.click();
    await vi.waitFor(() => {
      const reply = upserts().at(-1) as
        { thread: { id: string; comments: { text: string }[] } } | undefined;
      expect(reply?.thread.id, 'the filed thread is edited in place').toBe('open-1');
      expect(reply?.thread.comments[0]?.text, 'with the revised words').toBe('from before, edited');
    });

    // Resolve the open thread.
    [...openCard().querySelectorAll<HTMLButtonElement>('.rv-a')]
      .find((button) => button.textContent?.trim() === 'resolve')
      ?.click();
    flushSync();

    // Expand the resolved marker and reopen it.
    const marker = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-html-resolved .rv-marker'),
    ].find((button) => button.textContent?.includes('settled before'));
    marker?.click();
    flushSync();
    const resolvedCard = [
      ...document.querySelectorAll<HTMLElement>('.doc-html-track .doc-html-card'),
    ].find((candidate) => candidate.textContent?.includes('settled before'));
    [...(resolvedCard?.querySelectorAll<HTMLButtonElement>('.rv-a') ?? [])]
      .find((button) => button.textContent?.trim() === 'reopen')
      ?.click();
    flushSync();

    // Delete a thread through its confirm.
    const deleteCard = [
      ...document.querySelectorAll<HTMLElement>('.doc-html-track .doc-html-card'),
    ].find((candidate) => candidate.textContent?.includes('to delete'));
    deleteCard
      ?.querySelector<HTMLButtonElement>('button[aria-label="delete this comment"]')
      ?.click();
    flushSync();
    [...(deleteCard?.querySelectorAll<HTMLButtonElement>('.rv-delask .rv-a') ?? [])]
      .find((button) => button.textContent?.trim() === 'delete')
      ?.click();
    flushSync();

    const statuses = (page.sent as Record<string, Record<string, unknown>>[])
      .filter((command) => 'set_review_thread_status' in command)
      .map((command) => command['set_review_thread_status']);
    expect(statuses).toEqual([
      {
        project: SLOT.project,
        branch: `doc:${HTML_PATH}`,
        thread_id: 'open-1',
        status: 'Resolved',
      },
      { project: SLOT.project, branch: `doc:${HTML_PATH}`, thread_id: 'res-1', status: 'Open' },
    ]);
    const deleted = (page.sent as Record<string, Record<string, unknown>>[]).find(
      (command) => 'delete_review_thread' in command,
    )?.['delete_review_thread'] as { branch: string; thread_id: string } | undefined;
    expect(deleted).toEqual({
      project: SLOT.project,
      branch: `doc:${HTML_PATH}`,
      thread_id: 'del-1',
    });

    // Approve the hand-off: the draft files into a review and answers the call.
    const feedback = document.querySelector<HTMLTextAreaElement>(
      'textarea[placeholder="feedback on the document..."]',
    );
    if (feedback === null) throw new Error('no feedback box');
    feedback.value = 'the html reads well';
    feedback.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    page.submitAnswer = { body: { id: 'r9', number: 4, summary: null, created_at: 'x' } };
    buttonByText('Approve').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.doc-left')?.textContent).toContain('review left (R4)');
    });

    const submit = (page.sent as Record<string, unknown>[]).find(
      (command) => 'submit_review' in command,
    ) as
      | { submit_review: { branch: string; thread_ids: string[]; summary: string | null } }
      | undefined;
    expect(submit?.submit_review.branch).toBe(`doc:${HTML_PATH}`);
    expect(submit?.submit_review.thread_ids).toEqual([draftId]);
    expect(submit?.submit_review.summary).toBe('the html reads well');
    const answered = (page.sent as Record<string, unknown>[]).find(
      (command) => 'answer_document_hand_off' in command,
    ) as
      | {
          answer_document_hand_off: {
            id: string;
            answer: { approve: { review_id: string; note: string | null } };
          };
        }
      | undefined;
    expect(answered?.answer_document_hand_off.id).toBe('h-1');
    expect(answered?.answer_document_hand_off.answer.approve).toEqual({
      review_id: 'r9',
      note: 'the html reads well',
    });
  });

  it('keeps the shadow content when a re-read has the same content and replaces it when it changes', () => {
    const page = mountHtml(SAMPLE_HTML, { wide: true });
    const before = shadowRoot().querySelector('article');
    expect(before).not.toBeNull();

    const target = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'The model bills per seat.',
    );
    target?.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-html-compose textarea');
    if (box !== null) {
      box.value = 'a note';
      box.dispatchEvent(new Event('input', { bubbles: true }));
      flushSync();
    }
    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-comment-btn')?.click();
    flushSync();

    expect(() => {
      page.connection.readDocument(SLOT, HTML_PATH, true);
      flushSync();
    }, 'a re-read after a comment does not throw').not.toThrow();

    const after = shadowRoot().querySelector('article');
    expect(after, 'the shadow content is still drawn').not.toBeNull();
    expect(after, 'an unchanged content re-read keeps the same shadow DOM').toBe(before);
    expect(document.querySelector('.doc-draft')?.textContent).toContain('a note');
    expect(
      commentsControl()?.textContent?.trim(),
      'the draft stays counted after the re-read',
    ).toBe('1 comment');

    const revised =
      '<article><h1 data-anchor="title">Pricing</h1>' +
      '<p data-anchor="pricing-model">The model bills per seat, revised.</p></article>';
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(revised),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    const replaced = shadowRoot().querySelector('article');
    expect(replaced, 'a changed content re-read re-adopts the document').not.toBe(before);
    expect(shadowRoot().querySelector('p')?.textContent).toContain('revised');
  });

  it('recaptures an open composer anchor after a content revision and closes it when the target is gone', () => {
    const page = mountHtml(SAMPLE_HTML);
    const target = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'The model bills per seat.',
    );
    target?.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    document.querySelector<HTMLTextAreaElement>('.doc-html-compose textarea');

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(
        '<article><h1 data-anchor="title">Pricing</h1>' +
          '<p data-anchor="pricing-model">The model bills per seat, revised.</p></article>',
      ),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-html-compose textarea');
    expect(box, 'the composer stays open while its target remains').not.toBeNull();
    if (box !== null) {
      box.value = 'on the revised words';
      box.dispatchEvent(new Event('input', { bubbles: true }));
      flushSync();
    }
    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-comment-btn')?.click();
    flushSync();
    const sent = (page.sent as Record<string, Record<string, Record<string, unknown>>>[])
      .map((command) => command['upsert_review_thread']?.['thread'])
      .find((thread) => thread !== undefined);
    const anchor = sent?.['anchor'] as Record<string, unknown> | undefined;
    expect(
      (anchor?.['html'] as Record<string, unknown> | undefined)?.['quote'],
      'the anchor carries the revised quote',
    ).toBe('The model bills per seat, revised.');

    const moved = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'The model bills per seat, revised.',
    );
    moved?.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    expect(document.querySelector('.doc-html-compose'), 'the composer reopens').not.toBeNull();
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa('<article><h1 data-anchor="title">Pricing</h1><p>Other words.</p></article>'),
      reviewable: true,
      content_hash: '44',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-html-compose'),
      'a revision that removed the target closes the composer',
    ).toBeNull();
    expect(
      shadowRoot().querySelectorAll('[data-forge-active]'),
      'no target stays marked after the target leaves',
    ).toHaveLength(0);
  });

  it('keeps focus off the textarea when a revision re-resolves an open composer', () => {
    const page = mountHtml(SAMPLE_HTML, { wide: true });
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (door === null) throw new Error('no marker');
    door.click();
    flushSync();
    const cancel = document.querySelector<HTMLButtonElement>(
      '.doc-html-overlay > .doc-html-compose .doc-cancel-btn',
    );
    const box = document.querySelector<HTMLTextAreaElement>(
      '.doc-html-overlay > .doc-html-compose textarea',
    );
    if (cancel === null || box === null) throw new Error('the composer did not draw');
    cancel.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the control holds focus').toBe(cancel);

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(
        '<article><h1 data-anchor="title">Pricing</h1>' +
          '<p data-anchor="pricing-model">The model bills per seat, revised.</p></article>',
      ),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-html-overlay > .doc-html-compose'),
      'the composer stays open on the re-resolved target',
    ).not.toBeNull();
    expect(document.activeElement, 'focus stays on the composer control').toBe(cancel);
    expect(document.activeElement, 'the textarea is not refocused').not.toBe(box);
  });

  it('keeps focus outside the wide composer when a revision re-resolves its target', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    const page = mountHtml(SAMPLE_HTML, {
      threads: [htmlThread('t1', anchor, { line: 2 })],
      wide: true,
    });
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (door === null) throw new Error('no marker');
    door.click();
    flushSync();
    const control = commentsControl();
    if (control === null) throw new Error('no comments control');
    control.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the bar control holds focus').toBe(control);

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(
        '<article><h1 data-anchor="title">Pricing</h1>' +
          '<p data-anchor="pricing-model">The model bills per seat, revised.</p></article>',
      ),
      reviewable: true,
      content_hash: '43',
      threads: [htmlThread('t1', anchor, { line: 2 })],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-html-overlay > .doc-html-compose'),
      'the composer stays open on the re-resolved target',
    ).not.toBeNull();
    expect(document.activeElement, 'focus stays on the bar control').toBe(control);
  });

  it('keeps focus off the narrow composer when a revision re-resolves its target', () => {
    const page = mountHtml(SAMPLE_HTML);
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (door === null) throw new Error('no marker');
    door.click();
    flushSync();
    const cancel = document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-cancel-btn');
    if (cancel === null) throw new Error('the sheet composer did not draw');
    cancel.focus();
    flushSync();
    expect(document.activeElement, 'precondition: cancel holds focus').toBe(cancel);

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(
        '<article><h1 data-anchor="title">Pricing</h1>' +
          '<p data-anchor="pricing-model">The model bills per seat, revised.</p></article>',
      ),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    const sheet = document.querySelector('.doc-html-panel');
    expect(sheet, 'the sheet stays open').not.toBeNull();
    expect(
      sheet?.querySelector('.doc-html-compose textarea'),
      'the composer stays open on the re-resolved target',
    ).not.toBeNull();
    expect(document.activeElement, 'focus stays on cancel').toBe(cancel);
  });

  it('opens the composer on a keyless target whose text repeats, by click and by its + door', () => {
    mountHtml('<article><p>Same words.</p><p>Same words.</p></article>');
    const paragraphs = [...shadowRoot().querySelectorAll('p')];
    const first = paragraphs[0];
    if (first === undefined) throw new Error('the repeated paragraphs did not render');

    first.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    expect(
      document.querySelector('.doc-html-compose textarea'),
      'a click on a duplicate-text keyless target opens the composer',
    ).not.toBeNull();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-cancel-btn')?.click();
    flushSync();
    expect(document.querySelector('.doc-html-compose'), 'cancel closes it').toBeNull();

    const doors = [...document.querySelectorAll<HTMLButtonElement>('.doc-html-add')];
    expect(doors, 'each duplicate target draws its + door').toHaveLength(2);
    doors[1]?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-compose textarea'),
      'the second duplicate target opens the composer from its + door',
    ).not.toBeNull();
  });

  it('opens the composer on the clicked target when a data-anchor repeats', () => {
    const page = mountHtml(
      '<article><p data-anchor="dup">Same words.</p>' +
        '<p data-anchor="dup">Same words.</p></article>',
    );
    const second = [...shadowRoot().querySelectorAll('p')][1];
    if (second === undefined) throw new Error('the duplicate anchors did not render');

    second.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-html-compose textarea');
    expect(box, 'the composer stays open on the clicked duplicate anchor').not.toBeNull();
    if (box !== null) {
      box.value = 'on the second duplicate';
      box.dispatchEvent(new Event('input', { bubbles: true }));
      flushSync();
    }
    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-comment-btn')?.click();
    flushSync();
    const thread = (page.sent as Record<string, Record<string, Record<string, unknown>>>[])
      .map((command) => command['upsert_review_thread']?.['thread'])
      .find((candidate) => candidate !== undefined);
    const anchor = thread?.['anchor'] as Record<string, unknown> | undefined;
    expect(anchor?.['line'], 'the anchor is the clicked target, not the first duplicate').toBe(2);
    expect(anchor?.['html']).toMatchObject({
      key: 'dup',
      quote: 'Same words.',
      occurrence: 2,
    });
  });

  it('re-resolves an open keyless duplicate-quote composer across a content revision', () => {
    const page = mountHtml('<article><p>Same words.</p><p>Same words.</p></article>');
    const second = [...shadowRoot().querySelectorAll('p')][1];
    if (second === undefined) throw new Error('the duplicate paragraphs did not render');
    second.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    expect(
      document.querySelector('.doc-html-compose textarea'),
      'the composer opens on the duplicate',
    ).not.toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa('<article><p>Added words.</p><p>Same words.</p><p>Same words.</p></article>'),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-html-compose textarea');
    expect(box, 'the composer survives a revision whose quote still repeats').not.toBeNull();
    if (box !== null) {
      box.value = 'still on the same target';
      box.dispatchEvent(new Event('input', { bubbles: true }));
      flushSync();
    }
    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-comment-btn')?.click();
    flushSync();
    const thread = (page.sent as Record<string, Record<string, Record<string, unknown>>>[])
      .map((command) => command['upsert_review_thread']?.['thread'])
      .find((candidate) => candidate !== undefined);
    const anchor = thread?.['anchor'] as Record<string, unknown> | undefined;
    expect(anchor?.['line'], 'the composer followed the target to its new ordinal').toBe(3);
    expect(anchor?.['html'], 'and recaptured its anchor against the revision').toMatchObject({
      quote: 'Same words.',
      occurrence: 2,
    });
  });

  it('keeps a composer open on its target when duplicate keys leave no unique match', () => {
    const page = mountHtml(
      '<article><p data-anchor="dup">Same words.</p>' +
        '<p data-anchor="dup">Same words.</p></article>',
    );
    const second = [...shadowRoot().querySelectorAll('p')][1];
    if (second === undefined) throw new Error('the duplicate anchors did not render');
    second.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    expect(
      document.querySelector('.doc-html-compose textarea'),
      'the composer opens on the second duplicate anchor',
    ).not.toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(
        '<article><p data-anchor="dup">Other words.</p>' +
          '<p data-anchor="dup">Changed words.</p></article>',
      ),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-html-compose textarea');
    expect(
      box,
      'a tied match keeps the composer open instead of picking the first candidate',
    ).not.toBeNull();
    if (box !== null) {
      box.value = 'written on the second duplicate';
      box.dispatchEvent(new Event('input', { bubbles: true }));
      flushSync();
    }
    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-comment-btn')?.click();
    flushSync();
    const thread = (page.sent as Record<string, Record<string, Record<string, unknown>>>[])
      .map((command) => command['upsert_review_thread']?.['thread'])
      .find((candidate) => candidate !== undefined);
    const anchor = thread?.['anchor'] as Record<string, unknown> | undefined;
    expect(anchor?.['line'], 'the draft keeps the target it was opened on').toBe(2);
    expect(anchor?.['html'], 'and the anchor it captured there').toMatchObject({
      key: 'dup',
      quote: 'Same words.',
      occurrence: 2,
    });
  });

  it('remaps the active and panel target across a content revision', () => {
    const model = anchorFor('model', 'The model bills per seat.', 'Model · p');
    const support = anchorFor('support', 'Support is extra.', 'Support · p');
    const page = mountHtml(
      '<h1 data-anchor="title">Pricing</h1>' +
        '<p data-anchor="model">The model bills per seat.</p>' +
        '<p data-anchor="support">Support is extra.</p>',
      {
        threads: [
          htmlThread('t-model', model, { line: 2, text: 'model note' }),
          htmlThread('t-support', support, { line: 3, text: 'support note' }),
        ],
      },
    );
    const modelBlock = shadowRoot().querySelector<HTMLElement>('p[data-anchor="model"]');
    if (modelBlock === null) throw new Error('the model block did not render');
    modelBlock.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    expect(
      modelBlock.hasAttribute('data-forge-active'),
      'pressing the model block opens the sheet on its composer and marks it',
    ).toBe(true);
    const panel = document.querySelector<HTMLElement>('.doc-html-panel');
    expect(panel, 'the narrow sheet opens with the composer').not.toBeNull();
    expect(
      panel
        ?.querySelector<HTMLTextAreaElement>('.doc-html-compose textarea')
        ?.getAttribute('aria-label'),
      'the composer is labelled for the model target',
    ).toBe('comment on Pricing · p');
    expect(
      panel?.querySelectorAll('.doc-html-card'),
      'the sheet is filtered to the model card',
    ).toHaveLength(1);
    expect(panel?.textContent, 'the model note is listed').toContain('model note');
    expect(panel?.textContent, 'the support note is filtered out').not.toContain('support note');
    expect(
      document.querySelector('.doc-html-add.is-active')?.getAttribute('data-ordinal'),
      'the model marker is active',
    ).toBe('2');

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(
        '<h1 data-anchor="title">Pricing</h1>' +
          '<p data-anchor="intro">Intro.</p>' +
          '<p data-anchor="model">The model bills per seat.</p>' +
          '<p data-anchor="support">Support is extra.</p>',
      ),
      reviewable: true,
      content_hash: '43',
      threads: [
        htmlThread('t-model', model, { line: 2, text: 'model note' }),
        htmlThread('t-support', support, { line: 3, text: 'support note' }),
      ],
      reviews: [],
    });
    flushSync();

    const modelTarget = shadowRoot().querySelector<HTMLElement>('p[data-anchor="model"]');
    const introTarget = shadowRoot().querySelector<HTMLElement>('p[data-anchor="intro"]');
    expect(
      modelTarget?.hasAttribute('data-forge-active'),
      'the mark follows its anchor to the new ordinal',
    ).toBe(true);
    expect(
      introTarget?.hasAttribute('data-forge-active'),
      'the target now holding the old ordinal is not highlighted',
    ).toBe(false);
    expect(
      document.querySelector('.doc-html-add.is-active')?.getAttribute('data-ordinal'),
      'the active marker moved to the new model ordinal',
    ).toBe('3');
    const sheet = document.querySelector<HTMLElement>('.doc-html-panel');
    expect(sheet, 'the sheet stays open').not.toBeNull();
    expect(
      sheet
        ?.querySelector<HTMLTextAreaElement>('.doc-html-compose textarea')
        ?.getAttribute('aria-label'),
      'the composer re-resolved to the new model target',
    ).toBe('comment on Pricing · p');
    expect(
      sheet?.querySelectorAll('.doc-html-card'),
      'the sheet stays filtered to the model card',
    ).toHaveLength(1);
    const active = sheet?.querySelectorAll('.doc-html-card.is-active') ?? [];
    expect(active, 'the selected card follows its target').toHaveLength(1);
    expect(active[0]?.textContent, 'and is the model card').toContain('model note');
    expect(sheet?.textContent, 'the support note stays filtered out').not.toContain('support note');
  });

  it('ages a stale HTML placement even though the server resolution is null', () => {
    const placed = anchorFor('keep', 'Kept words.', 'Document · p');
    const gone = anchorFor('gone-key', 'Vanished words.', 'Document · p');
    const page = mountHtml('<p data-anchor="keep">Kept words.</p>', {
      threads: [htmlThread('placed', placed, { line: 1 }), htmlThread('gone', gone, { line: 1 })],
    });

    const aged = (page.sent as Record<string, Record<string, unknown>>[])
      .filter((command) => 'set_review_thread_status' in command)
      .map((command) => command['set_review_thread_status']);
    expect(aged).toEqual([
      { project: SLOT.project, branch: `doc:${HTML_PATH}`, thread_id: 'gone', status: 'Outdated' },
    ]);
    expect(document.querySelector('.doc-stale')?.textContent).toContain('Vanished words.');
  });

  it('suppresses a pending draft echo on an HTML target and does not age it', async () => {
    const first = mountHtml(SAMPLE_HTML);
    const target = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'The model bills per seat.',
    );
    target?.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-html-compose textarea');
    if (box !== null) {
      box.value = 'per workspace?';
      box.dispatchEvent(new Event('input', { bubbles: true }));
      flushSync();
    }
    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-comment-btn')?.click();
    flushSync();
    const sentThread = (first.sent as Record<string, Record<string, Record<string, unknown>>>[])
      .map((command) => command['upsert_review_thread']?.['thread'])
      .find((thread) => thread !== undefined);
    expect(sentThread, 'the draft was upserted').toBeDefined();

    // The store echoes the draft back as a held thread with the same id.
    const echo = {
      ...(sentThread as Record<string, unknown>),
      created_at: 'x',
      updated_at: 'x',
      resolution: null,
    };
    if (app !== null) await unmount(app);
    app = null;
    document.body.innerHTML = '';
    const second = mountHtml(SAMPLE_HTML, { threads: [echo], wide: true });

    expect(document.querySelectorAll('.doc-html-card.doc-draft')).toHaveLength(1);
    expect(
      document.querySelectorAll('.doc-html-card:not(.doc-draft)'),
      'the echo is not drawn beside its draft',
    ).toHaveLength(0);
    expect(document.querySelector('.doc-html-card.doc-draft')?.textContent).toContain(
      'per workspace?',
    );
    const aged = (second.sent as Record<string, Record<string, unknown>>[]).filter(
      (command) => 'set_review_thread_status' in command,
    );
    expect(aged, 'the pending echo does not age').toHaveLength(0);
  });

  it('keeps a pre-existing thread drawn and counted beside a pending draft on the same target', () => {
    addDraft(docScope(HTML_PATH), {
      id: 'draft-1',
      line: 2,
      text: 'a new note',
      context: ['The model bills per seat.'],
      html: anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p'),
    });
    const existing = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, {
      threads: [htmlThread('existing-1', existing, { line: 2, text: 'from before' })],
      wide: true,
    });

    expect(
      document.querySelector('.doc-html-card:not(.doc-draft)')?.textContent,
      'the existing thread is not mistaken for the draft echo',
    ).toContain('from before');
    expect(document.querySelectorAll('.doc-html-card')).toHaveLength(2);
    expect(commentsControl()?.textContent?.trim()).toBe('2 comments');
  });

  it('re-places an HTML draft after a revision moves its anchor', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    addDraft(docScope(HTML_PATH), {
      id: 'draft-move',
      line: 2,
      text: 'a moved draft',
      context: [anchor.quote],
      html: anchor,
    });
    const page = mountHtml(SAMPLE_HTML, { wide: true });
    const card = (): HTMLElement | null =>
      document.querySelector<HTMLElement>('.doc-html-track .doc-html-card.doc-draft');
    expect(card()?.getAttribute('data-ordinal'), 'the draft starts on target 2').toBe('2');
    expect(commentsControl()?.textContent?.trim()).toBe('1 comment');

    // The revision inserts a target before the draft's target and drops its
    // data-anchor key; the quote is still unique, so the anchor scoring finds
    // the target at its new ordinal.
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(
        '<article><h1 data-anchor="title">Pricing</h1>' +
          '<p data-anchor="extra">Extra.</p>' +
          '<p>The model bills per seat.</p></article>',
      ),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();

    expect(card()?.getAttribute('data-ordinal'), 'the card follows the placed target').toBe('3');
    expect(card()?.textContent, 'and names where it moved from').toContain('moved from 2');
    expect(commentsControl()?.textContent?.trim()).toBe('1 comment');
    expect(document.querySelector('.doc-stale'), 'nothing is unplaceable').toBeNull();

    card()?.click();
    flushSync();
    const target = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'The model bills per seat.',
    );
    expect(target?.hasAttribute('data-forge-active'), 'selecting the draft marks its target').toBe(
      true,
    );
  });

  it('draws an HTML draft as outdated and unplaceable when its anchor is removed', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    addDraft(docScope(HTML_PATH), {
      id: 'draft-gone',
      line: 2,
      text: 'the vanished draft',
      context: [anchor.quote],
      html: anchor,
    });
    const page = mountHtml(SAMPLE_HTML);
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(
        '<article><h1 data-anchor="title">Pricing</h1>' +
          '<p data-anchor="other">Other words.</p></article>',
      ),
      reviewable: true,
      content_hash: '43',
      threads: [],
      reviews: [],
    });
    flushSync();

    const stale = document.querySelector('.doc-stale');
    expect(stale?.textContent, 'the unplaceable draft collects at the end').toContain(
      'the vanished draft',
    );
    expect(stale?.textContent, 'with its anchor quote').toContain('The model bills per seat.');
    expect(stale?.textContent, 'with the reason').toContain('text not found');
    expect(stale?.textContent, 'marked outdated').toContain('outdated');
    expect(document.querySelector('.doc-html-badge'), 'no badge for an unplaced draft').toBeNull();
    expect(document.querySelector('.doc-inline-layer .doc-draft'), 'no inline card').toBeNull();
    expect(
      commentsControl()?.textContent?.trim(),
      'the bar count still names the unplaced draft',
    ).toBe('1 comment');
  });

  it('suppresses a stale or moved HTML draft echo while the drafts draw where they place', () => {
    const stale = anchorFor('gone-key', 'Not in document.', 'Document · p');
    const moved = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    addDraft(docScope(HTML_PATH), {
      id: 'echo-stale',
      line: 9,
      text: 'stale words',
      context: ['Not in document.'],
      html: stale,
    });
    addDraft(docScope(HTML_PATH), {
      id: 'echo-moved',
      line: 1,
      text: 'moved words',
      context: ['The model bills per seat.'],
      html: moved,
    });
    const page = mountHtml(SAMPLE_HTML, {
      threads: [
        htmlThread('echo-stale', stale, { line: 9, text: 'stale words' }),
        htmlThread('echo-moved', moved, { line: 1, text: 'moved words' }),
      ],
      wide: true,
    });

    expect(
      document.querySelectorAll('.doc-html-card:not(.doc-draft)'),
      'neither echo draws as a thread card',
    ).toHaveLength(0);
    const railDraft = document.querySelector<HTMLElement>(
      '.doc-html-track .doc-html-card.doc-draft',
    );
    expect(railDraft?.getAttribute('data-ordinal'), 'the moved draft follows its target').toBe('2');
    expect(railDraft?.textContent, 'and names where it moved from').toContain('moved from 1');
    expect(railDraft?.textContent).toContain('moved words');
    const staleSection = document.querySelector('.doc-stale');
    expect(staleSection?.textContent, 'the gone draft collects as outdated').toContain(
      'stale words',
    );
    expect(staleSection?.textContent).toContain('text not found');
    expect(commentsControl()?.textContent?.trim()).toBe('2 comments');
    const aged = (page.sent as Record<string, Record<string, unknown>>[]).filter(
      (command) => 'set_review_thread_status' in command,
    );
    expect(aged, 'neither echo ages').toHaveLength(0);
  });

  it('draws no overlays for a target inside a closed details and adds them once it opens', async () => {
    const hidden = anchorFor('hidden', 'Inside', 'Document · p');
    mountHtml(
      '<article><details><summary>More</summary><p data-anchor="hidden">Inside</p></details>' +
        '<p data-anchor="shown">Shown</p></article>',
      { threads: [htmlThread('h1', hidden, { line: 1 })] },
    );

    expect(
      document.querySelectorAll('.doc-html-add'),
      'the closed details target earns no + door',
    ).toHaveLength(1);
    expect(document.querySelector('.doc-inline-layer, .doc-inline-card')).toBeNull();
    expect(document.querySelector('.doc-html-panel'), 'the sheet is closed').toBeNull();
    commentsControl()?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel .doc-html-card.doc-html-card-hidden'),
      'its card draws in the hidden state in the opened sheet',
    ).not.toBeNull();
    const details = shadowRoot().querySelector('details');
    if (details === null) throw new Error('the details did not render');

    details.setAttribute('open', '');
    details.dispatchEvent(new Event('toggle'));
    await vi.waitFor(() => {
      expect(
        document.querySelectorAll('.doc-html-add'),
        'opening the details re-measures and adds its door',
      ).toHaveLength(2);
      expect(
        document.querySelector('.doc-html-card.doc-html-card-hidden'),
        'and its card leaves the hidden state',
      ).toBeNull();
    });
  });

  it('reveals a target in a closed details when its comment card is pressed', async () => {
    const hidden = anchorFor('hidden', 'Inside', 'Document · p');
    mountHtml(
      '<article><details><summary>More</summary><p data-anchor="hidden">Inside</p></details>' +
        '<p data-anchor="shown">Shown</p></article>',
      { threads: [htmlThread('h1', hidden, { line: 1, text: 'hidden note' })] },
    );
    const control = commentsControl();
    expect(control?.textContent?.trim(), 'the count includes the hidden target comment').toBe(
      '1 comment',
    );
    const details = shadowRoot().querySelector('details');
    const target = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'Inside',
    );
    if (details === null || target === undefined) {
      throw new Error('the closed details did not render');
    }
    const scrolled = vi.fn();
    Object.defineProperty(target, 'scrollIntoView', { configurable: true, value: scrolled });

    control?.click();
    flushSync();
    const card = document.querySelector<HTMLElement>('.doc-html-panel .doc-html-card');
    expect(card?.getAttribute('aria-label'), 'a card for a hidden target says so').toBe(
      'Show Document · p on the page (hidden in this view)',
    );
    card?.click();
    flushSync();
    expect(details.hasAttribute('open'), 'pressing the card opens the closed details').toBe(true);
    expect(target.hasAttribute('data-forge-active'), 'the revealed target is marked').toBe(true);
    await Promise.resolve();
    expect(scrolled, 'the target scrolls after the reveal').toHaveBeenCalledTimes(1);
    await vi.waitFor(() => {
      expect(
        document.querySelectorAll('.doc-html-add'),
        'both targets draw their markers',
      ).toHaveLength(2);
    });
  });

  it('draws no overlay for a zero-rect phantom target in a laid-out document', async () => {
    mountHtml(
      '<article><p data-anchor="shown">Shown</p><p data-anchor="phantom">Phantom</p></article>',
    );
    const body = document.querySelector<HTMLElement>('.doc-html-body');
    if (body === null) throw new Error('no document body');
    Object.defineProperty(body, 'getBoundingClientRect', {
      configurable: true,
      value: () => ({
        top: 0,
        left: 0,
        width: 400,
        height: 300,
        right: 400,
        bottom: 300,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      }),
    });
    const shown = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'Shown',
    );
    const phantom = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'Phantom',
    );
    if (shown === undefined || phantom === undefined) throw new Error('targets did not render');
    Object.defineProperty(shown, 'getBoundingClientRect', {
      configurable: true,
      value: () => ({
        top: 10,
        left: 10,
        width: 100,
        height: 20,
        right: 110,
        bottom: 30,
        x: 10,
        y: 10,
        toJSON: () => ({}),
      }),
    });
    Object.defineProperty(phantom, 'getBoundingClientRect', {
      configurable: true,
      value: () => ({
        top: 0,
        left: 0,
        width: 0,
        height: 0,
        right: 0,
        bottom: 0,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      }),
    });
    Object.defineProperty(phantom, 'getClientRects', {
      configurable: true,
      value: () => [],
    });

    window.dispatchEvent(new Event('resize'));
    await vi.waitFor(() => {
      expect(
        document.querySelectorAll('.doc-html-add'),
        'only the rendered target earns an overlay',
      ).toHaveLength(1);
    });
    expect(document.querySelector('.doc-html-add')?.getAttribute('aria-label')).toBe(
      'comment on Document · p',
    );
  });

  it('offers a sideways door for a wide block and scrolls only that block', async () => {
    mountHtml(
      '<article><table data-anchor="prices"><tbody><tr><td>Pro</td></tr></tbody></table></article>',
    );
    const table = shadowRoot().querySelector('table');
    if (table === null) throw new Error('the table did not render');
    Object.defineProperty(table, 'scrollWidth', { configurable: true, value: 300 });
    Object.defineProperty(table, 'clientWidth', { configurable: true, value: 100 });

    window.dispatchEvent(new Event('resize'));
    await vi.waitFor(() => {
      expect(table.hasAttribute('data-forge-wide')).toBe(true);
      expect(document.querySelector('.doc-html-scroll')).not.toBeNull();
    });

    const door = document.querySelector<HTMLButtonElement>('.doc-html-scroll');
    expect(door?.getAttribute('aria-label')).toBe('Scroll Document · table sideways');
    door?.click();
    flushSync();
    expect(table.style.overflowX, 'the block itself scrolls sideways').toBe('auto');
  });

  it('keeps a sideways door attached to its block when the wide blocks shift', async () => {
    mountHtml(
      '<h2 data-anchor="a">Alpha</h2><table data-anchor="t1"><tbody><tr><td>A</td></tr></tbody></table>' +
        '<h2 data-anchor="b">Beta</h2><table data-anchor="t2"><tbody><tr><td>B</td></tr></tbody></table>',
    );
    const tables = [...shadowRoot().querySelectorAll('table')];
    const first = tables[0];
    const second = tables[1];
    if (first === undefined || second === undefined) throw new Error('tables did not render');
    Object.defineProperty(second, 'scrollWidth', { configurable: true, value: 300 });
    Object.defineProperty(second, 'clientWidth', { configurable: true, value: 100 });

    window.dispatchEvent(new Event('resize'));
    await vi.waitFor(() => {
      expect(document.querySelectorAll('.doc-html-scroll')).toHaveLength(1);
    });
    const firstDoor = document.querySelector<HTMLButtonElement>('.doc-html-scroll');
    expect(firstDoor?.getAttribute('aria-label')).toBe('Scroll Beta · table sideways');

    Object.defineProperty(first, 'scrollWidth', { configurable: true, value: 300 });
    Object.defineProperty(first, 'clientWidth', { configurable: true, value: 100 });
    window.dispatchEvent(new Event('resize'));
    await vi.waitFor(() => {
      expect(document.querySelectorAll('.doc-html-scroll')).toHaveLength(2);
    });

    const doors = [...document.querySelectorAll<HTMLButtonElement>('.doc-html-scroll')];
    expect(doors.map((door) => door.getAttribute('aria-label'))).toEqual([
      'Scroll Alpha · table sideways',
      'Scroll Beta · table sideways',
    ]);
    expect(doors[1], 'the second block kept its own door node').toBe(firstDoor);
  });

  it('draws the reviewable HTML state with no axe violations, shadow root included', async () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });

    const found = await violationsOf(shadowAwareHtml(document));

    expect(found.map((violation) => violation.id)).toEqual([]);
  });

  it('draws the floating composer and narrow sheet with no axe violations', async () => {
    mountHtml(SAMPLE_HTML, { wide: true });
    document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]')?.click();
    flushSync();
    expect(document.querySelector('.doc-html-overlay > .doc-html-compose')).not.toBeNull();
    const wideFound = await violationsOf(shadowAwareHtml(document));
    expect(
      wideFound.map((violation) => violation.id),
      'the floating composer is axe clean',
    ).toEqual([]);

    if (app !== null) await unmount(app);
    app = null;
    document.body.innerHTML = '';
    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 1024,
    });
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });
    document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]')?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel .doc-html-compose'),
      'precondition: the sheet composer is open',
    ).not.toBeNull();
    const narrowFound = await violationsOf(shadowAwareHtml(document));
    expect(
      narrowFound.map((violation) => violation.id),
      'the narrow sheet composer is axe clean',
    ).toEqual([]);
  });

  it('reports an unnamed control inside a shadow root through the shadow-aware audit', async () => {
    const host = document.createElement('div');
    document.body.appendChild(host);
    const root = host.attachShadow({ mode: 'open' });
    root.appendChild(document.createElement('button'));

    const found = await violationsOf(shadowAwareHtml(document));

    expect(found.map((violation) => violation.id)).toContain('button-name');
  });

  it('names the drawn kinds in the other-kind sentences', async () => {
    draw({
      kind: 'landed',
      document_kind: { other: 'png' },
      bytes: new Uint8Array([0x89, 0x50]),
    });
    expect(document.querySelector('.doc-said')?.textContent).toBe(
      'This is a .png document; the viewer draws HTML, SVG, markdown, PDFs and text.',
    );
    if (app !== null) await unmount(app);
    app = null;
    document.body.innerHTML = '';
    draw({
      kind: 'landed',
      document_kind: { other: '' },
      bytes: new Uint8Array([0x01]),
    });
    expect(document.querySelector('.doc-said')?.textContent).toBe(
      'This document has no extension, and the viewer draws HTML, SVG, markdown, PDFs and text.',
    );
  });

  it('marks a block only from real pointer movement and focus, and clears on scroll and pointerleave', () => {
    const para = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', para, { line: 2 })], wide: true });
    const root = shadowRoot();
    const h1 = root.querySelector('h1');
    const p = root.querySelector('p');
    const card = document.querySelector<HTMLElement>('.doc-html-track .doc-html-card');
    const canvas = document.querySelector<HTMLElement>('.doc-canvas');
    const marker = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="1"]');
    const secondMarker = document.querySelector<HTMLButtonElement>(
      '.doc-html-add[data-ordinal="2"]',
    );
    if (
      h1 === null ||
      p === null ||
      card === null ||
      canvas === null ||
      marker === null ||
      secondMarker === null
    ) {
      throw new Error('the targets, card, markers or canvas did not render');
    }
    const move = (element: Element, x: number, y: number, pointerType = 'mouse'): void => {
      element.dispatchEvent(
        new PointerEvent('pointermove', {
          bubbles: true,
          composed: true,
          clientX: x,
          clientY: y,
          pointerType,
        }),
      );
      flushSync();
    };
    const active = (): string[] =>
      [...root.querySelectorAll('[data-forge-active]')].map((element) => element.localName);

    move(p, 10, 20);
    expect(active(), 'changed coordinates mark the target under the pointer').toEqual(['p']);

    move(h1, 10, 20);
    expect(active(), 'unchanged coordinates do not move the mark').toEqual(['p']);

    move(h1, 11, 20);
    expect(active(), 'changed coordinates mark the new target').toEqual(['h1']);

    move(secondMarker, 18, 20);
    expect(active(), 'moving from block 1 onto the paragraph marker marks target 2').toEqual(['p']);
    move(h1, 19, 20);
    expect(active(), 'moving back marks block 1').toEqual(['h1']);
    move(p, 20, 20);
    expect(active(), 'moving onto block 2 marks it').toEqual(['p']);
    move(secondMarker, 21, 20);
    expect(active(), 'moving from block 2 onto its own marker keeps it marked').toEqual(['p']);
    move(h1, 22, 20);
    expect(active(), 'back on block 1 before the touch check').toEqual(['h1']);

    move(p, 12, 20, 'touch');
    expect(active(), 'touch never creates a hover mark').toEqual(['h1']);

    move(card, 13, 20);
    expect(active(), 'a card hover marks its block').toEqual(['p']);
    expect(card.classList.contains('is-active'), 'and the card').toBe(true);

    canvas.dispatchEvent(new Event('scroll'));
    flushSync();
    expect(active(), 'a canvas scroll clears block and card hover').toEqual([]);
    move(p, 13, 20);
    expect(
      active(),
      'the synthetic move at the last coordinates stays ignored after scroll',
    ).toEqual([]);

    move(p, 14, 20);
    expect(active(), 'a changed coordinate marks the block').toEqual(['p']);
    document.documentElement.dispatchEvent(new Event('pointerleave'));
    flushSync();
    expect(active(), 'pointerleave clears the hover').toEqual([]);
    move(p, 14, 20);
    expect(active(), 'a re-entry at the same point marks again').toEqual(['p']);
    window.dispatchEvent(new Event('blur'));
    flushSync();
    expect(active(), 'a window blur clears the hover').toEqual([]);
    move(p, 14, 20);
    expect(active(), 'a re-entry after blur marks again').toEqual(['p']);

    marker.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
    flushSync();
    expect(active(), 'marker focusin marks its target').toEqual(['h1']);
    marker.dispatchEvent(new FocusEvent('focusout', { bubbles: true }));
    flushSync();
    expect(active(), 'marker focusout clears it').toEqual([]);
  });

  it('marks exactly one target with card hover over block hover over selected', () => {
    const title = anchorFor('title', 'Pricing', 'Document · h1');
    mountHtml(
      '<h1 data-anchor="title">Pricing</h1>' +
        '<p data-anchor="pricing-model">The model bills per seat.</p>' +
        '<p data-anchor="support">Support is extra.</p>',
      { threads: [htmlThread('t1', title, { line: 1 })], wide: true },
    );
    const root = shadowRoot();
    const h1 = root.querySelector('h1');
    const model = root.querySelector('p[data-anchor="pricing-model"]');
    const support = root.querySelector('p[data-anchor="support"]');
    const card = document.querySelector<HTMLElement>('.doc-html-track .doc-html-card');
    if (h1 === null || model === null || support === null || card === null) {
      throw new Error('the targets or card did not render');
    }
    const activeTargets = (): Element[] => [...root.querySelectorAll('[data-forge-active]')];
    const activeMarkers = (): Element[] => [
      ...document.querySelectorAll('.doc-html-add.is-active'),
    ];
    const move = (element: Element, x: number, y: number): void => {
      element.dispatchEvent(
        new PointerEvent('pointermove', {
          bubbles: true,
          composed: true,
          clientX: x,
          clientY: y,
          pointerType: 'mouse',
        }),
      );
      flushSync();
    };

    support.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    expect(activeTargets(), 'selected marks its target').toEqual([support]);
    expect(activeMarkers(), 'and one marker').toHaveLength(1);
    expect(activeMarkers()[0]?.getAttribute('data-ordinal')).toBe('3');

    move(model, 10, 20);
    expect(activeTargets(), 'block hover beats selected').toEqual([model]);
    expect(activeMarkers(), 'still one marker').toHaveLength(1);
    expect(activeMarkers()[0]?.getAttribute('data-ordinal')).toBe('2');

    const scrolled = vi.fn();
    Object.defineProperty(h1, 'scrollIntoView', { configurable: true, value: scrolled });
    move(card, 20, 30);
    expect(activeTargets(), 'card hover beats block hover').toEqual([h1]);
    expect(activeMarkers(), 'still one marker').toHaveLength(1);
    expect(activeMarkers()[0]?.getAttribute('data-ordinal')).toBe('1');
    expect(card.classList.contains('is-active'), 'the hovered card is active').toBe(true);
    expect(scrolled, 'hovering a card never scrolls its target').not.toHaveBeenCalled();

    // A marker focusin moves hoverOrdinal without clearing the card hover:
    // the card's mark still beats it.
    const marker = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (marker === null) throw new Error('no marker for the second target');
    marker.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
    flushSync();
    expect(activeTargets(), 'card hover beats a focused marker hover').toEqual([h1]);
    expect(activeMarkers(), 'still one marker').toHaveLength(1);
    expect(activeMarkers()[0]?.getAttribute('data-ordinal')).toBe('1');

    move(document.body, 30, 40);
    expect(activeTargets(), 'leaving falls back to the selected target').toEqual([support]);
    expect(activeMarkers()[0]?.getAttribute('data-ordinal')).toBe('3');
  });

  it('clears a hovered card mark when the narrow sheet closes', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });
    const back = vi.spyOn(window.history, 'back').mockImplementation(() => {});
    try {
      const root = shadowRoot();
      const target = root.querySelector('p');
      const control = commentsControl();
      if (target === null || control === null) throw new Error('no target or control');
      control.click();
      flushSync();
      const card = document.querySelector<HTMLElement>('.doc-html-panel .doc-html-card');
      if (card === null) throw new Error('the sheet drew no card');
      card.dispatchEvent(
        new PointerEvent('pointermove', {
          bubbles: true,
          composed: true,
          clientX: 20,
          clientY: 30,
          pointerType: 'mouse',
        }),
      );
      flushSync();
      expect(target.hasAttribute('data-forge-active'), 'hovering the card marks its target').toBe(
        true,
      );
      expect(
        document.querySelector('.doc-html-add[data-ordinal="2"]')?.classList.contains('is-active'),
        'and its marker',
      ).toBe(true);

      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      flushSync();
      expect(document.querySelector('.doc-html-panel'), 'the sheet closed').toBeNull();
      expect(
        target.hasAttribute('data-forge-active'),
        'the target loses its mark with the sheet',
      ).toBe(false);
      expect(
        document.querySelector('.doc-html-add[data-ordinal="2"]')?.classList.contains('is-active'),
        'the marker loses its active state',
      ).toBe(false);
    } finally {
      back.mockRestore();
    }
  });

  it('clears a hovered card mark when its card is removed', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    addDraft(docScope(HTML_PATH), {
      id: 'draft-hover',
      line: 2,
      text: 'a hovered draft',
      context: [anchor.quote],
      html: anchor,
    });
    mountHtml(SAMPLE_HTML, {
      threads: [htmlThread('t-hover', anchor, { line: 2 })],
      wide: true,
    });
    const root = shadowRoot();
    const target = root.querySelector('p');
    const card = document.querySelector<HTMLElement>('.doc-html-track .doc-draft.doc-html-card');
    if (target === null || card === null) throw new Error('no target or draft card');
    card.dispatchEvent(
      new PointerEvent('pointermove', {
        bubbles: true,
        composed: true,
        clientX: 20,
        clientY: 30,
        pointerType: 'mouse',
      }),
    );
    flushSync();
    expect(
      target.hasAttribute('data-forge-active'),
      'precondition: the draft card hover marks its target',
    ).toBe(true);

    card.querySelector<HTMLButtonElement>('button[aria-label="delete this comment"]')?.click();
    flushSync();
    [...document.querySelectorAll<HTMLButtonElement>('.doc-html-card .rv-delask .rv-a')]
      .find((button) => button.textContent?.trim() === 'delete')
      ?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-track .doc-draft'),
      'the removed draft card leaves the track',
    ).toBeNull();
    const survivor = document.querySelector<HTMLElement>(
      '.doc-html-track .doc-html-card:not(.doc-draft)',
    );
    expect(survivor, 'the thread card at the same ordinal stays').not.toBeNull();
    expect(
      survivor?.classList.contains('is-active'),
      'the surviving card takes no hover mark',
    ).toBe(false);
    expect(
      target.hasAttribute('data-forge-active'),
      'the removed draft no longer marks its target',
    ).toBe(false);
  });

  it('clears a hovered card mark when the wide rail closes from the bar count', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })], wide: true });
    const root = shadowRoot();
    const target = root.querySelector('p');
    const card = document.querySelector<HTMLElement>('.doc-html-track .doc-html-card');
    const control = commentsControl();
    if (target === null || card === null || control === null) {
      throw new Error('no target, card or comment count');
    }
    card.dispatchEvent(
      new PointerEvent('pointermove', {
        bubbles: true,
        composed: true,
        clientX: 20,
        clientY: 30,
        pointerType: 'mouse',
      }),
    );
    flushSync();
    expect(
      target.hasAttribute('data-forge-active'),
      'precondition: the card hover marks its block',
    ).toBe(true);

    control.click();
    flushSync();
    expect(document.querySelector('.doc-html-track'), 'the rail closed').toBeNull();
    expect(
      target.hasAttribute('data-forge-active'),
      'the card hover mark cleared with the rail',
    ).toBe(false);
    expect(
      document.querySelectorAll('.doc-html-add.is-active'),
      'and no marker stays active',
    ).toHaveLength(0);
  });

  it('bands the marked HTML target inline with important styles and clears them on unmark', () => {
    mountHtml(
      '<article>' +
        '<p data-anchor="p">The model bills per seat.</p>' +
        '<div class="d-tldr" data-anchor="tldr">Summary.</div>' +
        '<table><tbody><tr><td data-anchor="cell">Pro</td></tr></tbody></table>' +
        '</article>',
      { wide: true },
    );
    const root = shadowRoot();
    const para = root.querySelector<HTMLElement>('p[data-anchor="p"]');
    const tldr = root.querySelector<HTMLElement>('.d-tldr');
    const cell = root.querySelector<HTMLElement>('td[data-anchor="cell"]');
    if (para === null || tldr === null || cell === null) throw new Error('targets did not render');
    const band = (element: HTMLElement): [string, string, string, string] => [
      element.style.getPropertyValue('background-color'),
      element.style.getPropertyPriority('background-color'),
      element.style.getPropertyValue('box-shadow'),
      element.style.getPropertyPriority('box-shadow'),
    ];

    document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="1"]')?.click();
    flushSync();
    expect(para.hasAttribute('data-forge-active'), 'the target carries the mark').toBe(true);
    expect(band(para), 'a plain block takes the s2 tint as an important band').toEqual([
      'var(--doc-s2)',
      'important',
      '0 0 0 4px var(--doc-s2)',
      'important',
    ]);
    expect(root.querySelectorAll('[data-forge-active]'), 'one target marked').toHaveLength(1);

    document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="3"]')?.click();
    flushSync();
    expect(para.hasAttribute('data-forge-active'), 'the old target loses the mark').toBe(false);
    expect(band(para), 'and its inline band').toEqual(['', '', '', '']);
    expect(band(cell), 'a cell takes the tint without the outer shadow').toEqual([
      'var(--doc-s2)',
      'important',
      '',
      '',
    ]);

    document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]')?.click();
    flushSync();
    expect(band(tldr), 'a d-* surface takes the s3 tint').toEqual([
      'var(--doc-s3)',
      'important',
      '0 0 0 4px var(--doc-s3)',
      'important',
    ]);
    expect(band(cell), 'the previous target loses its band').toEqual(['', '', '', '']);

    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-cancel-btn')?.click();
    flushSync();
    expect(band(tldr), 'unmarking removes the inline band').toEqual(['', '', '', '']);
    expect(root.querySelectorAll('[data-forge-active]'), 'no target stays marked').toHaveLength(0);
  });

  it('bands a target nested inside a d-* surface with the s3 tint from its ancestor', () => {
    mountHtml(
      '<article>' +
        '<div class="d-tldr"><p data-anchor="tldr-1">Summary.</p>' +
        '<table><tbody><tr><td data-anchor="cell">Pro</td></tr></tbody></table></div>' +
        '</article>',
      { wide: true },
    );
    const root = shadowRoot();
    const inner = root.querySelector<HTMLElement>('p[data-anchor="tldr-1"]');
    const cell = root.querySelector<HTMLElement>('td[data-anchor="cell"]');
    if (inner === null || cell === null) throw new Error('targets did not render');

    document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="1"]')?.click();
    flushSync();
    expect(inner.hasAttribute('data-forge-active'), 'the nested target carries the mark').toBe(
      true,
    );
    expect(
      [
        inner.style.getPropertyValue('background-color'),
        inner.style.getPropertyPriority('background-color'),
        inner.style.getPropertyValue('box-shadow'),
        inner.style.getPropertyPriority('box-shadow'),
      ],
      'a target inside a d-* surface takes the s3 tint and shadow',
    ).toEqual(['var(--doc-s3)', 'important', '0 0 0 4px var(--doc-s3)', 'important']);

    document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]')?.click();
    flushSync();
    expect(inner.hasAttribute('data-forge-active'), 'the inner target loses the mark').toBe(false);
    expect(
      [
        cell.style.getPropertyValue('background-color'),
        cell.style.getPropertyPriority('background-color'),
        cell.style.getPropertyValue('box-shadow'),
        cell.style.getPropertyPriority('box-shadow'),
      ],
      'a cell inside a d-* surface takes the s3 tint without the outer shadow',
    ).toEqual(['var(--doc-s3)', 'important', '', '']);
  });

  it('draws the SVG band as the first child of the root svg and removes it when the mark clears', () => {
    const rootCtm = { a: 2, b: 0, c: 0, d: 2, e: 0, f: 0 };
    const targetCtm = { a: 2, b: 0, c: 0, d: 2, e: 10, f: 40 };
    const box = { x: 0, y: 0, width: 30, height: 12 };
    const rect = [-3, 12, 46, 28];
    const anchor = anchorFor('n', 'Flow', 'Document · text');
    mountHtml(
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 50">' +
        '<g><text data-anchor="n" x="5" y="20">Flow</text></g></svg>',
      {
        kind: 'svg',
        path: SVG_PATH,
        threads: [htmlThread('s-1', anchor, { path: SVG_PATH })],
        wide: true,
      },
    );
    const root = shadowRoot();
    const svg = root.querySelector('svg');
    const text = root.querySelector('text');
    if (svg === null || text === null) throw new Error('the SVG did not render');
    Object.defineProperty(svg, 'getCTM', { configurable: true, value: () => rootCtm });
    Object.defineProperty(text, 'getCTM', { configurable: true, value: () => targetCtm });
    Object.defineProperty(text, 'getBBox', { configurable: true, value: () => box });

    document.querySelector<HTMLButtonElement>('.doc-html-add')?.click();
    flushSync();
    const band = svg.firstElementChild;
    expect(band?.localName, 'a rect is inserted as the first child').toBe('rect');
    expect(band?.hasAttribute('data-forge-band'), 'the band is marked').toBe(true);
    expect(
      [
        Number(band?.getAttribute('x')),
        Number(band?.getAttribute('y')),
        Number(band?.getAttribute('width')),
        Number(band?.getAttribute('height')),
      ],
      'the band geometry',
    ).toEqual(rect);
    expect(band?.getAttribute('rx'), 'rounded corners').toBe('10');

    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-cancel-btn')?.click();
    flushSync();
    expect(
      root.querySelector('[data-forge-band]'),
      'clearing the mark removes the band',
    ).toBeNull();
  });

  it('marks an SVG target without painting the SVG element box', () => {
    mountHtml(
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 50" id="root" data-anchor="root">' +
        '<text x="5" y="20">Flow</text></svg>',
      { kind: 'svg', path: SVG_PATH, wide: true },
    );
    const root = shadowRoot();
    const svg = root.querySelector('svg');
    if (svg === null) throw new Error('the SVG root did not render');
    Object.defineProperty(svg, 'getBBox', {
      configurable: true,
      value: () => ({ x: 0, y: 0, width: 100, height: 40 }),
    });

    const door = document.querySelector<HTMLButtonElement>('.doc-html-add');
    if (door === null) throw new Error('the SVG root drew no marker');
    door.click();
    flushSync();
    expect(svg.hasAttribute('data-forge-active'), 'the SVG element takes no active attribute').toBe(
      false,
    );
    expect(root.querySelectorAll('[data-forge-active]'), 'no element is marked').toHaveLength(0);
    const band = svg.firstElementChild;
    expect(band?.localName, 'the band rect draws behind the SVG target').toBe('rect');
    expect(band?.hasAttribute('data-forge-band'), 'the band is marked').toBe(true);
    expect(
      root.querySelector('.doc-forge-pad'),
      'commenting on the SVG root inserts no spacer',
    ).toBeNull();
  });

  it('places the HTML margin marker outside the target right edge with no numbered badge', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });
    const door = document.querySelector<HTMLButtonElement>(
      '.doc-html-add[aria-label="comment on Pricing · p"]',
    );
    expect(door, 'the marker draws').not.toBeNull();
    expect(document.querySelector('.doc-html-badge'), 'no numbered badge draws').toBeNull();
    expect(door?.style.top, 'the marker centers on the target top').toBe('0px');
    expect(door?.style.left, 'the marker starts 4px outside the target right edge').toBe('4px');
  });

  it('places the + door outside the right edge of a tall SVG text target', async () => {
    const anchor = anchorFor('n', 'Flow', 'Document · text');
    mountHtml(
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 50">' +
        '<g><text data-anchor="n" x="5" y="20">Flow</text></g></svg>',
      {
        kind: 'svg',
        path: SVG_PATH,
        threads: [htmlThread('s-1', anchor, { path: SVG_PATH })],
      },
    );
    const body = document.querySelector<HTMLElement>('.doc-html-body');
    const text = shadowRoot().querySelector('text');
    if (body === null || text === null) throw new Error('the SVG text target did not render');
    const box = (top: number, left: number, width: number, height: number): DOMRect => ({
      top,
      left,
      width,
      height,
      right: left + width,
      bottom: top + height,
      x: left,
      y: top,
      toJSON: () => ({}),
    });
    Object.defineProperty(body, 'getBoundingClientRect', {
      configurable: true,
      value: () => box(0, 0, 400, 300),
    });
    // A viewBox-only SVG scaled to the host draws its text 54px tall.
    Object.defineProperty(text, 'getBoundingClientRect', {
      configurable: true,
      value: () => box(20, 40, 240, 54),
    });

    window.dispatchEvent(new Event('resize'));
    await vi.waitFor(() => {
      const door = document.querySelector<HTMLButtonElement>(
        '.doc-html-add[aria-label="comment on Document · text"]',
      );
      expect(door, 'the + door draws').not.toBeNull();
      expect(door?.style.left, 'the + door sits outside the text right edge').toBe('284px');
      expect(door?.style.top, 'the + door centers on the target top').toBe('20px');
    });
    expect(document.querySelector('.doc-html-badge'), 'no numbered badge draws').toBeNull();
  });

  it('does not open the composer when the press toggles a details summary', () => {
    mountHtml(
      '<article data-anchor="guide"><details><summary>More</summary><p>Inside the fold.</p></details></article>',
    );
    const summary = shadowRoot().querySelector('summary');
    expect(summary, 'the details summary rendered').not.toBeNull();
    summary?.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    expect(
      document.querySelector('.doc-html-compose'),
      'toggling the details summary opens no composer',
    ).toBeNull();

    const para = shadowRoot().querySelector('p');
    para?.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    expect(
      document.querySelector('.doc-html-compose'),
      'a press on the details content still opens its target composer',
    ).not.toBeNull();
  });

  /** **A link inside an HTML target is the link's.** A press on it navigates
   *  and opens no composer over it; a press on the paragraph itself still
   *  opens its composer. The sanitizer strips a fragment-only href from an
   *  anchor, leaving an inert `<a>` that the click guard does not treat as a
   *  link, so the live link the guard protects is an absolute one. */
  it('leaves a link inside an HTML target alone', () => {
    mountHtml('<p data-anchor="p"><a href="https://example.com/x">link</a> words</p>');
    const link = shadowRoot().querySelector('a');
    expect(link?.getAttribute('href'), 'the link survives the sanitizer').toBe(
      'https://example.com/x',
    );
    const press = new MouseEvent('click', {
      bubbles: true,
      composed: true,
      cancelable: true,
    });
    link?.dispatchEvent(press);
    flushSync();
    expect(press.defaultPrevented, 'the link press leaves navigation its default').toBe(false);
    expect(
      document.querySelector('.doc-html-compose'),
      'the link press opens no composer',
    ).toBeNull();

    const para = shadowRoot().querySelector('p');
    expect(para, 'the anchored paragraph rendered').not.toBeNull();
    para?.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    expect(
      document.querySelector('.doc-html-compose'),
      'a press on the paragraph opens its composer',
    ).not.toBeNull();
  });

  it('opens the composer from the + door of a target', () => {
    mountHtml(SAMPLE_HTML);

    const door = document.querySelector<HTMLButtonElement>(
      '.doc-html-add[aria-label="comment on Pricing · p"]',
    );
    expect(door, 'the + door is drawn and named for its target').not.toBeNull();
    door?.click();
    flushSync();

    expect(
      document
        .querySelector<HTMLTextAreaElement>('.doc-html-compose textarea')
        ?.getAttribute('aria-label'),
    ).toBe('comment on Pricing · p');
  });

  it('draws the narrow control and panel outside the container-type document body', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });

    const control = commentsControl();
    expect(control, 'the bar count draws').not.toBeNull();
    expect(
      control?.closest('.doc-body'),
      'a fixed control outside the body is positioned against the viewport',
    ).toBeNull();
    control?.click();
    flushSync();
    const panel = document.querySelector('.doc-html-panel');
    expect(panel, 'the panel opens').not.toBeNull();
    expect(
      panel?.closest('.doc-body'),
      'the fixed panel is not a descendant of the container-type body',
    ).toBeNull();
  });

  it('opens the narrow sheet from the bar count and edits a draft from it', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    addDraft(docScope(HTML_PATH), {
      id: 'draft-narrow',
      line: 2,
      text: 'a narrow draft',
      context: [anchor.quote],
      html: anchor,
    });
    mountHtml(SAMPLE_HTML);

    expect(document.querySelector('.doc-inline-layer'), 'no inline layer exists').toBeNull();
    expect(document.querySelector('.doc-inline-card'), 'no inline card exists').toBeNull();
    expect(
      document.querySelector('.doc-html-card'),
      'no card draws before the sheet opens',
    ).toBeNull();
    expect(document.querySelector('.doc-html-panel'), 'the panel is closed').toBeNull();
    const control = commentsControl();
    expect(control?.textContent?.trim()).toBe('1 comment');
    control?.click();
    flushSync();
    expect(
      document.querySelectorAll('.doc-html-panel .doc-html-card'),
      'the sheet lists the card once',
    ).toHaveLength(1);
    const edit = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-html-panel .doc-html-card .rv-a'),
    ].find((button) => button.textContent?.trim() === 'edit');
    if (edit === undefined) throw new Error('the draft drew no edit act');
    edit.click();
    flushSync();
    expect(document.querySelectorAll('.doc-editbox'), 'one editor instance exists').toHaveLength(1);
    const box = document.querySelector<HTMLTextAreaElement>('.doc-editbox .rv-txarea');
    expect(document.activeElement, 'the editor takes focus').toBe(box);
  });

  it('keeps an unplaceable draft edit box open across a narrow sheet close', () => {
    const gone = anchorFor('gone-key', 'Vanished words.', 'Document · p');
    addDraft(docScope(HTML_PATH), {
      id: 'draft-stale-edit',
      line: 1,
      text: 'a vanished draft',
      context: [gone.quote],
      html: gone,
    });
    mountHtml('<p data-anchor="keep">Kept words.</p>', {
      threads: [
        htmlThread('placed', anchorFor('keep', 'Kept words.', 'Document · p'), { line: 1 }),
      ],
    });
    const edit = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-stale .doc-draft .rv-a'),
    ].find((button) => button.textContent?.trim() === 'edit');
    if (edit === undefined) throw new Error('the unplaceable draft drew no edit act');
    edit.click();
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-editbox .rv-txarea');
    if (box === null) throw new Error('the unplaceable draft editor did not open');
    box.value = 'the typed words';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    commentsControl()?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel'),
      'precondition: the narrow sheet opened',
    ).not.toBeNull();
    document.querySelector<HTMLButtonElement>('.doc-html-panel-close')?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel'),
      'precondition: the narrow sheet closed',
    ).toBeNull();
    expect(
      document.querySelector('.doc-editbox'),
      'the unplaceable draft editor survives the sheet close',
    ).not.toBeNull();
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-editbox .rv-txarea')?.value,
      'the typed words stay in the unplaceable editor',
    ).toBe('the typed words');
  });

  it('clears a placed thread edit box when the narrow sheet closes', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, {
      threads: [htmlThread('t-sheet-edit', anchor, { line: 2 })],
    });
    commentsControl()?.click();
    flushSync();
    const edit = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-html-panel .doc-html-card .rv-a'),
    ].find((button) => button.textContent?.trim() === 'edit');
    if (edit === undefined) throw new Error('the placed thread card drew no edit act');
    edit.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel .rv-turnedit'),
      'precondition: the edit box is open in the sheet',
    ).not.toBeNull();
    document.querySelector<HTMLButtonElement>('.doc-html-panel-close')?.click();
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'precondition: the sheet closed').toBeNull();
    commentsControl()?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel .rv-turnedit'),
      'the sheet close cleared the placed thread edit state',
    ).toBeNull();
  });

  it('clears a sheet edit when another target refilters the sheet cards', () => {
    const model = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    const support = anchorFor('support', 'Support is extra.', 'Pricing · p');
    mountHtml(TWO_BLOCK_HTML, {
      threads: [
        htmlThread('t-refilter-edit', model, { line: 2 }),
        htmlThread('t-refilter-other', support, { line: 4 }),
      ],
    });
    const control = commentsControl();
    expect(control?.textContent?.trim(), 'the bar counts both comments').toBe('2 comments');
    control?.click();
    flushSync();
    expect(
      document.querySelectorAll('.doc-html-panel .doc-html-card'),
      'precondition: the sheet lists both cards',
    ).toHaveLength(2);
    const edit = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-html-panel .doc-html-card .rv-a'),
    ].find((button) => button.textContent?.trim() === 'edit');
    if (edit === undefined) throw new Error('the first sheet card drew no edit act');
    edit.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel .rv-turnedit'),
      'precondition: the edit box is open in the sheet',
    ).not.toBeNull();

    document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="4"]')?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel .rv-turnedit'),
      'precondition: the sheet refiltered onto the other target and unmounted the edit',
    ).toBeNull();
    document.querySelector<HTMLButtonElement>('.doc-html-panel-close')?.click();
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'precondition: the sheet closed').toBeNull();
    commentsControl()?.click();
    flushSync();
    expect(
      document.querySelectorAll('.doc-html-panel .doc-html-card'),
      'precondition: the reopened sheet lists both cards again',
    ).toHaveLength(2);
    expect(
      document.querySelector('.doc-html-panel .rv-turnedit'),
      'the refilter cleared the edit state rather than hiding it',
    ).toBeNull();
  });

  it('clears a sheet draft edit when another target refilters the sheet cards', () => {
    const model = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    const support = anchorFor('support', 'Support is extra.', 'Pricing · p');
    addDraft(docScope(HTML_PATH), {
      id: 'draft-refilter-edit',
      line: 2,
      text: 'a sheet draft',
      context: [model.quote],
      html: model,
    });
    mountHtml(TWO_BLOCK_HTML, {
      threads: [htmlThread('t-refilter-other', support, { line: 4 })],
    });
    const control = commentsControl();
    expect(control?.textContent?.trim(), 'the bar counts both comments').toBe('2 comments');
    control?.click();
    flushSync();
    expect(
      document.querySelectorAll('.doc-html-panel .doc-html-card'),
      'precondition: the sheet lists both cards',
    ).toHaveLength(2);
    const edit = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-html-panel .doc-draft .rv-a'),
    ].find((button) => button.textContent?.trim() === 'edit');
    if (edit === undefined) throw new Error('the draft sheet card drew no edit act');
    edit.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel .doc-editbox'),
      'precondition: the draft edit box is open in the sheet',
    ).not.toBeNull();

    document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="4"]')?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel .doc-editbox'),
      'precondition: the sheet refiltered onto the other target and unmounted the draft edit',
    ).toBeNull();
    document.querySelector<HTMLButtonElement>('.doc-html-panel-close')?.click();
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'precondition: the sheet closed').toBeNull();
    commentsControl()?.click();
    flushSync();
    expect(
      document.querySelectorAll('.doc-html-panel .doc-html-card'),
      'precondition: the reopened sheet lists both cards again',
    ).toHaveLength(2);
    expect(
      document.querySelector('.doc-html-panel .doc-editbox'),
      'the refilter cleared the draft edit state rather than hiding it',
    ).toBeNull();
  });

  it('clears a collapsed-rail draft edit box and cancels its live take', async () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    addDraft(docScope(HTML_PATH), {
      id: 'draft-rail-collapse',
      line: 2,
      text: 'a rail draft',
      context: [anchor.quote],
      html: anchor,
    });
    const page = mountHtml(SAMPLE_HTML, { dictation: true, wide: true });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    expect(
      document.querySelector('.doc-html-track'),
      'precondition: the wide rail draws before the collapse',
    ).not.toBeNull();
    const edit = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-html-track .doc-html-card .rv-a'),
    ].find((button) => button.textContent?.trim() === 'edit');
    if (edit === undefined) throw new Error('the rail draft card drew no edit act');
    edit.click();
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>(
      '.doc-html-track .doc-editbox .rv-txarea',
    );
    if (box === null) throw new Error('the rail draft editor did not open');
    box.value = 'words typed in the rail';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-html-track .doc-editbox .mic');
    if (mic === null) throw new Error('the rail draft editor drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-html-track .doc-editbox .takeline'),
          'precondition: the draft edit take is running in the rail',
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );

    commentsControl()?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-track'),
      'precondition: the bar control collapsed the rail',
    ).toBeNull();
    expect(
      document.querySelector('.doc-editbox'),
      'no draft edit box is drawn after the rail collapses',
    ).toBeNull();
    expect(page.sent, 'the collapse cancelled the live draft edit take').toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });

    commentsControl()?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-track'),
      'precondition: the rail reopened after the collapse',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-html-track .doc-editbox'),
      'the collapsed draft edit state was cleared, not hidden',
    ).toBeNull();
  });

  it('clears a collapsed-rail narrow sheet edit and cancels its live take when the layout widens', async () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    const page = mountHtml(SAMPLE_HTML, {
      threads: [htmlThread('t-collapsed-flip', anchor, { line: 2 })],
      dictation: true,
      wide: true,
    });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    expect(
      document.querySelector('.doc-html-track'),
      'precondition: the wide rail draws before the collapse',
    ).not.toBeNull();
    commentsControl()?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-track'),
      'precondition: the bar control collapsed the rail',
    ).toBeNull();

    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 1024,
    });
    window.dispatchEvent(new Event('resize'));
    flushSync();
    commentsControl()?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel'),
      'precondition: the narrow sheet opened',
    ).not.toBeNull();
    const edit = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-html-panel .doc-html-card .rv-a'),
    ].find((button) => button.textContent?.trim() === 'edit');
    if (edit === undefined) throw new Error('the sheet card drew no edit act');
    edit.click();
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>(
      '.doc-html-panel .rv-turnedit .rv-txarea',
    );
    if (box === null) throw new Error('the sheet edit box did not open');
    box.value = 'words typed in the collapsed sheet';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-html-panel .rv-turnedit .mic');
    if (mic === null) throw new Error('the sheet edit box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-html-panel .rv-turnedit .takeline'),
          'precondition: the edit take is running in the sheet',
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );

    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 1600,
    });
    window.dispatchEvent(new Event('resize'));
    flushSync();
    expect(
      document.querySelector('.rv-turnedit'),
      'no edit box is drawn after the collapsed-wide flip',
    ).toBeNull();
    expect(page.sent, 'the flip cancelled the live edit take').toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });

    commentsControl()?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-track'),
      'precondition: the rail reopened after the flip',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-html-track .rv-turnedit'),
      'the flipped edit state was cleared, not hidden',
    ).toBeNull();
  });

  it('keeps a narrow sheet edit box and its words when the layout widens with the rail open', async () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    const page = mountHtml(SAMPLE_HTML, {
      threads: [htmlThread('t-open-flip', anchor, { line: 2 })],
      dictation: true,
    });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    expect(
      document.querySelector('.doc-html-track'),
      'precondition: no rail draws at narrow',
    ).toBeNull();
    commentsControl()?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel'),
      'precondition: the narrow sheet opened',
    ).not.toBeNull();
    const edit = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-html-panel .doc-html-card .rv-a'),
    ].find((button) => button.textContent?.trim() === 'edit');
    if (edit === undefined) throw new Error('the sheet card drew no edit act');
    edit.click();
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>(
      '.doc-html-panel .rv-turnedit .rv-txarea',
    );
    if (box === null) throw new Error('the sheet edit box did not open');
    box.value = 'words kept across the flip';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    const mic = document.querySelector<HTMLButtonElement>('.doc-html-panel .rv-turnedit .mic');
    if (mic === null) throw new Error('the sheet edit box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.doc-html-panel .rv-turnedit .takeline'),
          'precondition: the edit take is running in the sheet',
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );

    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 1600,
    });
    window.dispatchEvent(new Event('resize'));
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'the narrow sheet closed').toBeNull();
    expect(
      document.querySelector('.doc-html-track .rv-turnedit'),
      'the rail draws the edit box across the flip',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-html-track .rv-turnedit .takeline'),
      'the flip kept the edit take live in the rail',
    ).not.toBeNull();
    expect(page.sent, 'the flip kept the edit take binding').not.toContainEqual({
      dictate_stop: { key: SLOT, submit: false },
    });

    const abandon = document.querySelector<HTMLButtonElement>(
      '.doc-html-track .rv-turnedit [aria-label="abandon the take"]',
    );
    if (abandon === null) throw new Error('the rail edit take drew no abandon act');
    abandon.click();
    flushSync();
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-html-track .rv-turnedit .rv-txarea')?.value,
      'the typed words survive the abandoned take',
    ).toBe('words kept across the flip');
    const cancel = [
      ...document.querySelectorAll<HTMLButtonElement>(
        '.doc-html-track .rv-turnedit .rv-acts button',
      ),
    ].find((button) => button.textContent?.trim() === 'cancel');
    if (cancel === undefined) throw new Error('the rail edit box drew no cancel');
    cancel.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-track .rv-turnedit'),
      'the rail edit box closed cleanly',
    ).toBeNull();
  });

  it('closes a placed draft edit when the narrow sheet closes', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    addDraft(docScope(HTML_PATH), {
      id: 'draft-sheet-close',
      line: 2,
      text: 'a sheet draft',
      context: [anchor.quote],
      html: anchor,
    });
    mountHtml(SAMPLE_HTML);
    commentsControl()?.click();
    flushSync();
    const edit = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-html-panel .doc-html-card .rv-a'),
    ].find((button) => button.textContent?.trim() === 'edit');
    if (edit === undefined) throw new Error('the placed draft card drew no edit act');
    edit.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel .doc-editbox'),
      'precondition: the draft edit box is open in the sheet',
    ).not.toBeNull();
    document.querySelector<HTMLButtonElement>('.doc-html-panel-close')?.click();
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'precondition: the sheet closed').toBeNull();
    commentsControl()?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel .doc-draft'),
      'precondition: the reopened sheet lists the draft',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-html-panel .doc-editbox'),
      'the sheet close cleared the placed draft edit state',
    ).toBeNull();
  });

  it('closes a thread edit box when a landed read drops the edited thread', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    const page = mountHtml(SAMPLE_HTML, {
      threads: [htmlThread('t-reread-drop', anchor, { line: 2 })],
      wide: true,
    });
    const edit = document.querySelector<HTMLButtonElement>('.doc-html-track .rv-edit');
    if (edit === null) throw new Error('the rail thread card drew no edit act');
    edit.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-track .rv-turnedit'),
      'precondition: the thread edit box is open in the rail',
    ).not.toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(SAMPLE_HTML),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-html-track'),
      'precondition: the dropped thread emptied the rail',
    ).toBeNull();

    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(SAMPLE_HTML),
      reviewable: true,
      content_hash: '42',
      threads: [htmlThread('t-reread-drop', anchor, { line: 2 })],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelector('.doc-html-track .doc-html-card'),
      'precondition: the restored thread draws its rail card',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-html-track .rv-turnedit'),
      'the landed read that dropped the thread cleared the edit state',
    ).toBeNull();
  });

  it('keeps an unplaceable thread edit box and its words across a sheet open and close', () => {
    const gone = anchorFor('gone-key', 'Vanished words.', 'Document · p');
    const keep = anchorFor('keep', 'Kept words.', 'Document · p');
    mountHtml('<p data-anchor="keep">Kept words.</p>', {
      threads: [htmlThread('keep-thread', keep, { line: 1 }), htmlThread('gone-thread-edit', gone)],
    });
    const edit = document.querySelector<HTMLButtonElement>('.doc-stale .doc-note button.rv-edit');
    if (edit === null) throw new Error('the unplaceable turn drew no edit act');
    edit.click();
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-stale .rv-turnedit .rv-txarea');
    if (box === null) throw new Error('the unplaceable thread editor did not open');
    box.value = 'words kept in the stale section';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    commentsControl()?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel'),
      'precondition: the narrow sheet opened',
    ).not.toBeNull();
    document.querySelector<HTMLButtonElement>('.doc-html-panel-close')?.click();
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'precondition: the sheet closed').toBeNull();
    expect(
      document.querySelector('.doc-stale .rv-turnedit'),
      'the unplaceable thread edit box stays in the stale section',
    ).not.toBeNull();
    expect(
      document.querySelector<HTMLTextAreaElement>('.doc-stale .rv-turnedit .rv-txarea')?.value,
      'the typed words stay in the stale thread editor',
    ).toBe('words kept in the stale section');
  });

  it('opens the narrow composer at the top of the bottom sheet without reflowing the document', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });
    const root = shadowRoot();
    const body = document.querySelector<HTMLElement>('.doc-html-body');
    const p = root.querySelector<HTMLElement>('p');
    if (body === null || p === null) throw new Error('no body or target');
    Object.defineProperty(body, 'offsetHeight', { configurable: true, value: 640 });

    p.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();

    const panel = document.querySelector<HTMLElement>('.doc-html-panel');
    expect(panel, 'the sheet opens from the block press').not.toBeNull();
    const head = panel?.querySelector<HTMLElement>('.doc-sheet-head') ?? null;
    expect(head, 'the sheet draws a head row').not.toBeNull();
    expect(
      head?.querySelector('.doc-sheet-count')?.textContent?.trim(),
      'the head counts the sheet comments',
    ).toBe('1 comment');
    expect(
      head?.querySelector('.doc-html-panel-close'),
      'the close control sits in the head row',
    ).not.toBeNull();
    const compose = panel?.querySelector<HTMLElement>('.doc-html-compose') ?? null;
    expect(compose, 'the composer draws at the top of the sheet').not.toBeNull();
    expect(
      compose?.previousElementSibling,
      'the composer follows the sheet head, above the cards',
    ).toBe(head);
    const box = compose?.querySelector<HTMLTextAreaElement>('textarea') ?? null;
    expect(box?.getAttribute('aria-label')).toBe('comment on Pricing · p');
    expect(document.activeElement, 'the sheet composer takes the caret').toBe(box);
    expect(root.querySelector('.doc-forge-pad'), 'no shadow-root spacer exists').toBeNull();
    expect(
      document.querySelector('.doc-inline-layer, .doc-inline-card'),
      'no inline cards exist',
    ).toBeNull();
    expect(p.hasAttribute('data-forge-active'), 'the target is marked').toBe(true);

    document.querySelector<HTMLButtonElement>('.doc-html-panel-close')?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel'),
      'the close control closes the sheet',
    ).toBeNull();
    expect(
      document.querySelector('.doc-html-compose'),
      'the composer closed with the sheet',
    ).toBeNull();
    expect(p.hasAttribute('data-forge-active'), 'the target loses its mark with the sheet').toBe(
      false,
    );

    p.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    expect(
      document.querySelector('.doc-html-panel .doc-html-compose'),
      'a second press reopens the sheet with its composer',
    ).not.toBeNull();
  });

  it('drops the sheet composer and its mark on a hardware Back', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });
    const root = shadowRoot();
    const p = root.querySelector<HTMLElement>('p');
    if (p === null) throw new Error('no target');
    p.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    expect(
      document.querySelector('.doc-html-panel .doc-html-compose'),
      'precondition: the sheet composer is open',
    ).not.toBeNull();
    expect(p.hasAttribute('data-forge-active'), 'precondition: the target is marked').toBe(true);

    history.replaceState(null, '', location.href);
    window.dispatchEvent(new PopStateEvent('popstate'));
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'Back closes the sheet').toBeNull();
    expect(document.querySelector('.doc-html-compose'), 'and its composer').toBeNull();
    expect(p.hasAttribute('data-forge-active'), 'and clears the target mark').toBe(false);

    p.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    expect(
      document.querySelector('.doc-html-panel .doc-html-compose'),
      'a second press opens the sheet composer again',
    ).not.toBeNull();
  });

  it('focuses the narrow composer on a press and keeps the sheet focus from the bar count', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });
    const root = shadowRoot();
    const p = root.querySelector<HTMLElement>('p');
    if (p === null) throw new Error('the paragraph did not render');
    p.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    const first = document.querySelector<HTMLTextAreaElement>(
      '.doc-html-panel .doc-html-compose textarea',
    );
    expect(first?.getAttribute('aria-label'), 'the composer is labelled for the block').toBe(
      'comment on Pricing · p',
    );
    expect(document.activeElement, 'a block press lands the caret in the composer').toBe(first);

    document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="1"]')?.click();
    flushSync();
    const second = document.querySelector<HTMLTextAreaElement>(
      '.doc-html-panel .doc-html-compose textarea',
    );
    expect(second?.getAttribute('aria-label'), 'the composer switches to the new target').toBe(
      'comment on Document · h1',
    );
    expect(document.activeElement, 'the new composer takes the caret').toBe(second);
    expect(document.querySelectorAll('.doc-html-panel'), 'one sheet stays open').toHaveLength(1);

    document.querySelector<HTMLButtonElement>('.doc-html-panel-close')?.click();
    flushSync();
    const control = commentsControl();
    control?.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-compose'),
      'the bar count opens the list only',
    ).toBeNull();
    expect(document.activeElement, 'the bar-count open focuses the sheet').toBe(
      document.querySelector('.doc-html-panel'),
    );
  });

  it('presses a sheet card to close the sheet and reveal its target', () => {
    const model = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    const support = anchorFor('support', 'Support is extra.', 'Pricing · p');
    mountHtml(
      '<p data-anchor="pricing-model">The model bills per seat.</p>' +
        '<p data-anchor="support">Support is extra.</p>',
      {
        threads: [
          htmlThread('t1', model, { line: 1, text: 'model note' }),
          htmlThread('t2', support, { line: 2, text: 'support note' }),
        ],
      },
    );
    const root = shadowRoot();
    const target = [...root.querySelectorAll('p')].find(
      (el) => el.textContent === 'The model bills per seat.',
    );
    if (target === undefined) throw new Error('the target did not render');
    const scrolled = vi.fn();
    Object.defineProperty(target, 'scrollIntoView', { configurable: true, value: scrolled });

    const openCard = (text: string): HTMLElement => {
      if (document.querySelector('.doc-html-panel') === null) {
        commentsControl()?.click();
        flushSync();
      }
      const card = [
        ...document.querySelectorAll<HTMLElement>('.doc-html-panel .doc-html-card'),
      ].find((candidate) => candidate.textContent?.includes(text));
      if (card === undefined) throw new Error(`no sheet card for ${text}`);
      return card;
    };

    openCard('model note').click();
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'the card press closes the sheet').toBeNull();
    expect(target.hasAttribute('data-forge-active'), 'and marks its target').toBe(true);
    expect(scrolled, 'the target scrolls into view').toHaveBeenCalledTimes(1);

    scrolled.mockClear();
    const enterCard = openCard('model note');
    enterCard.focus();
    enterCard.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'Enter closes the sheet').toBeNull();
    expect(target.hasAttribute('data-forge-active'), 'Enter marks the target').toBe(true);
    expect(scrolled, 'Enter scrolls the target').toHaveBeenCalledTimes(1);

    scrolled.mockClear();
    const spaceCard = openCard('model note');
    spaceCard.focus();
    spaceCard.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', bubbles: true }));
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'Space closes the sheet').toBeNull();
    expect(target.hasAttribute('data-forge-active'), 'Space marks the target').toBe(true);
    expect(scrolled, 'Space scrolls the target').toHaveBeenCalledTimes(1);

    scrolled.mockClear();
    const hoverCard = openCard('model note');
    hoverCard.dispatchEvent(
      new PointerEvent('pointermove', {
        bubbles: true,
        composed: true,
        clientX: 5,
        clientY: 6,
        pointerType: 'mouse',
      }),
    );
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'hover keeps the sheet open').not.toBeNull();
    expect(target.hasAttribute('data-forge-active'), 'hover marks its block').toBe(true);
    expect(scrolled, 'hover never scrolls').not.toHaveBeenCalled();
  });

  it('moves focus into the narrow panel, contains Tab, and returns focus on close', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });

    const control = commentsControl();
    control?.click();
    flushSync();
    const panel = document.querySelector<HTMLElement>('.doc-html-panel');
    expect(panel?.getAttribute('role')).toBe('dialog');
    expect(panel?.getAttribute('aria-modal'), 'the bottom sheet declares itself modal').toBe(
      'true',
    );
    expect(
      document.activeElement === panel || (panel?.contains(document.activeElement) ?? false),
      'opening the dialog moves focus into it',
    ).toBe(true);

    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true }));
    flushSync();
    expect(document.activeElement, 'the first Tab stop is the close button').toBe(
      panel?.querySelector('.doc-html-panel-close'),
    );
    window.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Tab', shiftKey: true, bubbles: true }),
    );
    flushSync();
    const buttons = [...(panel?.querySelectorAll<HTMLButtonElement>('button') ?? [])];
    expect(document.activeElement, 'Shift+Tab wraps to the last control in the dialog').toBe(
      buttons.at(-1),
    );
    expect(panel?.contains(document.activeElement), 'focus stays inside the dialog').toBe(true);

    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'Escape closes the dialog').toBeNull();
    expect(document.activeElement, 'and returns focus to its opener').toBe(control);
  });

  it('returns focus to the sheet when deleting the last comment unmounts the panel opener', async () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    const page = mountHtml(SAMPLE_HTML, {
      threads: [htmlThread('t-1', anchor, { line: 2 })],
    });
    const control = commentsControl();
    if (control === null) throw new Error('no comments control');
    control.click();
    flushSync();
    const card = document.querySelector<HTMLElement>('.doc-html-panel .doc-html-card');
    if (card === null) throw new Error('no panel card');
    card.querySelector<HTMLButtonElement>('button[aria-label="delete this comment"]')?.click();
    flushSync();
    const ask = card.querySelector<HTMLElement>('.rv-delask');
    [...(ask?.querySelectorAll<HTMLButtonElement>('.rv-a') ?? [])]
      .find((button) => button.textContent?.trim() === 'delete')
      ?.click();
    await vi.waitFor(() => {
      expect(
        (page.sent as Record<string, unknown>[]).some(
          (command) => 'delete_review_thread' in command,
        ),
        'the delete command left',
      ).toBe(true);
      expect(page.reads, 'the delete re-read completed').toHaveLength(2);
    });
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(SAMPLE_HTML),
      reviewable: true,
      content_hash: '42',
      threads: [],
      reviews: [],
    });
    flushSync();
    expect(document.querySelector('.doc-html-card'), 'the card unmounted').toBeNull();
    expect(commentsControl(), 'the comments control unmounted').toBeNull();

    document.querySelector<HTMLButtonElement>('.doc-html-panel-close')?.click();
    flushSync();
    expect(document.querySelector('.doc-html-panel')).toBeNull();
    expect(document.activeElement, 'focus falls back to the focusable sheet').toBe(
      document.querySelector('.doc-page'),
    );
  });

  it('returns focus to the narrow control when another target still holds a comment', async () => {
    const model = anchorFor('pricing-model', 'The model bills per seat.', 'Model · p');
    const support = anchorFor('support', 'Support is extra.', 'Support · p');
    const page = mountHtml(
      '<article><p data-anchor="pricing-model">The model bills per seat.</p>' +
        '<p data-anchor="support">Support is extra.</p></article>',
      {
        threads: [
          htmlThread('t1', model, { line: 1 }),
          htmlThread('t2', support, { line: 2, text: 'support note' }),
        ],
      },
    );
    const control = commentsControl();
    if (control === null) throw new Error('no comments control');
    control.click();
    flushSync();
    const card = document.querySelector<HTMLElement>('.doc-html-panel .doc-html-card');
    if (card === null) throw new Error('no panel card');
    card.querySelector<HTMLButtonElement>('button[aria-label="delete this comment"]')?.click();
    flushSync();
    const ask = card.querySelector<HTMLElement>('.rv-delask');
    [...(ask?.querySelectorAll<HTMLButtonElement>('.rv-a') ?? [])]
      .find((button) => button.textContent?.trim() === 'delete')
      ?.click();
    await vi.waitFor(() => {
      expect(page.reads, 'the delete re-read completed').toHaveLength(2);
    });
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa(
        '<article><p data-anchor="pricing-model">The model bills per seat.</p>' +
          '<p data-anchor="support">Support is extra.</p></article>',
      ),
      reviewable: true,
      content_hash: '42',
      threads: [htmlThread('t2', support, { line: 2, text: 'support note' })],
      reviews: [],
    });
    flushSync();
    expect(
      document.querySelectorAll('.doc-html-panel .doc-html-card'),
      'the deleted card is gone from the list',
    ).toHaveLength(1);
    expect(control?.textContent?.trim(), 'one comment remains').toBe('1 comment');

    document.querySelector<HTMLButtonElement>('.doc-html-panel-close')?.click();
    flushSync();
    expect(document.activeElement, 'focus falls back to the comments control').toBe(control);
  });

  it('returns focus to the sheet when only unplaceable comments remain', () => {
    const placedAnchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    const gone = anchorFor('gone-key', 'Not in document.', 'Document · p');
    const page = mountHtml(SAMPLE_HTML, {
      threads: [htmlThread('t-1', placedAnchor, { line: 2 }), htmlThread('t-gone', gone)],
    });
    const control = commentsControl();
    if (control === null) throw new Error('no comments control');
    expect(control.tagName, 'the placed card draws a button control').toBe('BUTTON');
    control.click();
    flushSync();
    expect(
      document.querySelectorAll('.doc-html-panel .doc-html-card'),
      'panel lists the placed card',
    ).toHaveLength(1);
    // Re-read: the placed thread's anchor vanished, the unplaced one remains.
    page.emit({
      kind: 'document_read',
      session: SLOT,
      path: HTML_PATH,
      document_kind: 'html',
      bytes: btoa('<article><p data-anchor="other">Other words.</p></article>'),
      reviewable: true,
      content_hash: '99',
      threads: [htmlThread('t-gone', gone)],
      reviews: [],
    });
    flushSync();
    const ctl = document.querySelector<HTMLElement>('.doc-shell .hf-bar .hf-btn.sm');
    expect(ctl?.tagName, 'only the unplaceable comment remains: control is a span').toBe('SPAN');
    expect(ctl?.textContent?.trim()).toBe('1 comment');
    document.querySelector<HTMLButtonElement>('.doc-html-panel-close')?.click();
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'panel closed').toBeNull();
    expect(document.activeElement).toBe(document.querySelector('.doc-page'));
  });

  it('drops the narrow panel history entry when the viewer unmounts while it is open', async () => {
    const back = vi.spyOn(window.history, 'back').mockImplementation(() => {});
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });
    commentsControl()?.click();
    flushSync();
    expect(document.querySelector('.doc-html-panel')).not.toBeNull();
    expect((window.history.state as Record<string, unknown> | null)?.['docPanel']).toBe(true);
    expect(back, 'opening alone does not step back').not.toHaveBeenCalled();

    if (app !== null) await unmount(app);
    app = null;
    expect(back, 'the panel entry is popped on unmount').toHaveBeenCalledTimes(1);
  });

  it('leaves no popstate listener when unmounted with a buried panel entry', async () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });
    commentsControl()?.click();
    flushSync();
    // Another entry at the same address buries the panel entry: the current
    // history state is no longer the panel's, so the viewer cannot step back
    // over it on unmount.
    history.pushState(null, '', location.href);
    expect((history.state as Record<string, unknown> | null)?.['docPanel']).not.toBe(true);

    const added: string[] = [];
    const originalAdd = window.addEventListener.bind(window);
    vi.spyOn(window, 'addEventListener').mockImplementation((type, listener, options) => {
      if (type === 'popstate') added.push(type);
      originalAdd(type, listener, options);
    });
    if (app !== null) await unmount(app);
    app = null;
    expect(added, 'the buried entry leaves no popstate listener behind').toEqual([]);
  });

  it('closes the narrow panel when the layout flips wide on resize', () => {
    const back = vi.spyOn(window.history, 'back').mockImplementation(() => {});
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });
    commentsControl()?.click();
    flushSync();
    expect(document.querySelector('.doc-html-panel')).not.toBeNull();

    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 1600,
    });
    window.dispatchEvent(new Event('resize'));
    flushSync();

    expect(document.querySelector('.doc-html-panel'), 'the narrow panel goes away').toBeNull();
    expect(document.querySelector('.doc-html-track'), 'and the wide track draws').not.toBeNull();
    expect(back, 'through the panel history entry').toHaveBeenCalledTimes(1);
  });

  it('opens the panel from the bar count and closes it on a second press', () => {
    const back = vi.spyOn(window.history, 'back').mockImplementation(() => {});
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });
    const control = commentsControl();
    expect(control).not.toBeNull();
    control?.click();
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'the first press opens it').not.toBeNull();
    control?.click();
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'the second press closes it').toBeNull();
    expect(back, 'through the panel history entry').toHaveBeenCalledTimes(1);
  });

  it('counts one comment in the singular on the bar control', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });
    const control = commentsControl();
    expect(control?.textContent?.trim()).toBe('1 comment');
  });

  it('closes the narrow panel on a hardware Back popstate', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });

    const control = commentsControl();
    control?.click();
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'the control opens the panel').not.toBeNull();

    // A hardware Back lands on the entry before the panel's own, whose state
    // is null. jsdom does not move history on a dispatched popstate, so the
    // replaceState sets the current entry's state to that null, standing in
    // for the landing.
    history.replaceState(null, '', location.href);
    window.dispatchEvent(new PopStateEvent('popstate'));
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'Back closes the panel').toBeNull();
    expect(document.activeElement, 'and the control gets focus back').toBe(control);
  });

  it('draws the full-window shell, bar and canvas, and back to chat leaves for the seat', () => {
    currentRoute.set({
      name: 'doc',
      slot: SLOT,
      path: HTML_PATH,
      reviewable: true,
      handoff: 'h-1',
    });
    mountHtml(SAMPLE_HTML, { handoff: 'h-1' });

    const shell = document.querySelector('.doc-shell.doc-page');
    expect(shell, 'the page is a document shell').not.toBeNull();
    expect(shell?.getAttribute('data-kind')).toBe('html');
    expect(shell?.querySelector(':scope > .hf-bar'), 'the shared bar is at the top').not.toBeNull();
    expect(
      shell?.querySelector(':scope > .doc-canvas'),
      'the canvas fills the middle',
    ).not.toBeNull();
    expect(shell?.querySelector(':scope > .hf-ask'), 'the deck docks at the bottom').not.toBeNull();
    const bar = shell?.querySelector('.hf-bar');
    expect(bar?.querySelector('.hf-title')?.textContent).toBe('document hand-off · spec.html');
    expect(bar?.querySelector('.hf-sub')?.textContent).toBe(HTML_PATH);
    const back = [...(bar?.querySelectorAll('button') ?? [])].find(
      (button) => button.textContent?.trim() === 'back to chat',
    );
    expect(back, 'back to chat is on the bar').toBeDefined();
    back?.click();
    flushSync();
    expect(get(currentRoute)).toEqual({ name: 'session', slot: SLOT });
  });

  it('draws the deck reason from the matched pending ask', () => {
    mountHtml(SAMPLE_HTML, { handoff: 'h-1' });
    expect(document.querySelector('.hf-ask .hf-reason')?.textContent).toContain(
      'Read the plan and approve it',
    );
    expect(document.querySelector('.hf-ask .hf-btn.p')?.textContent?.trim()).toBe('Approve');
    expect(buttonByText('send feedback')).toBeDefined();
    expect(buttonByText('Not now')).toBeDefined();

    pushAsk('h-other');
    expect(document.querySelector('.hf-ask'), 'an ask for another id draws no deck').toBeNull();
  });

  it('draws the microphone-opening line after the open outlasts the delay', async () => {
    const pending = new Promise<never>(() => {});
    vi.spyOn(Microphone, 'open').mockReturnValue(pending);
    mountHtml(SAMPLE_HTML, { handoff: 'h-1', dictation: true });
    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      mic.click();
      flushSync();
      expect(
        document.querySelector('.hf-ask .hf-line')?.textContent ?? '',
        'a quick press flashes nothing',
      ).not.toContain('opening the microphone');
      await vi.advanceTimersByTimeAsync(260);
      flushSync();
      expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain(
        'opening the microphone...',
      );
      expect(
        document.querySelector('.hf-ask .hf-line .hf-ring'),
        'the ring says the open is working',
      ).not.toBeNull();
      expect(
        document.querySelector('.hf-ask .hf-acts-row'),
        'answers stand down while the microphone opens',
      ).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it('clears the deck dictation state when the parked ask changes', async () => {
    vi.spyOn(Microphone, 'open').mockRejectedValue('the mic is gone');
    const page = mountHtml(SAMPLE_HTML, { handoff: 'h-1', dictation: true });
    const store = {
      value: {
        subscribe: (fn: (value: unknown) => void) => {
          fn({});
          return () => {};
        },
      },
      snapshot: () => null,
      updates: () => [],
      state: () => ({ kind: 'loading' as const }),
      dropped: () => 0,
      version: () => null,
      unexpected: () => [],
    };
    page.connection.subscribe = () =>
      store as unknown as ReturnType<typeof page.connection.subscribe>;
    page.connection.unsubscribe = () => {};
    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.click();
    await vi.waitFor(() => {
      expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain('the mic is gone');
    });
    mic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(document.querySelector('.hf-ask .pop'), 'the settings panel opens').not.toBeNull();

    // The ask leaves and another look at the same ask comes back: the
    // deck's stale line and panel belong to the old ask, not this one.
    push({ wire: { composer: DICTATE_IDLE, pending_asks: [] }, refused: null });
    flushSync();
    expect(document.querySelector('.hf-ask')).toBeNull();
    pushAsk('h-1');
    expect(document.querySelector('.hf-ask .pop'), 'the stale panel is gone').toBeNull();
    expect(
      document.querySelector('.hf-ask .hf-line')?.textContent ?? '',
      'the stale line is gone',
    ).not.toContain('the mic is gone');
  });

  it('clears the deck note and line when a new parked ask arrives', async () => {
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'html',
      bytes: enc(SAMPLE_HTML),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: HTML_PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1', 'the first parked ask', HTML_PATH);

    const field = document.querySelector<HTMLTextAreaElement>('.hf-ask textarea');
    if (field === null) throw new Error('no note field');
    field.value = 'notes for the first ask';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    page.answerReject = 'the call is gone';
    buttonByText('Not now').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain(
        'Not sent - the connection is down.',
      );
    });

    // The same viewer is handed a new parked ask: the note and the line
    // belong to the old one.
    props.handoff = 'h-2';
    pushAsk('h-2', 'a second look at the spec', HTML_PATH);
    flushSync();

    expect(
      document.querySelector<HTMLTextAreaElement>('.hf-ask textarea')?.value,
      'the old note is cleared',
    ).toBe('');
    expect(document.querySelector('.hf-ask .hf-line'), 'the old deck line is gone').toBeNull();
    expect(document.querySelector('.hf-ask .hf-reason')?.textContent).toContain(
      'a second look at the spec',
    );
  });

  /** **A refused press belongs to the ask it was made on.** A deck mic
   *  refused by a take live on another seat leaves its busy line stamped
   *  with no take bound; a path change while the deck stays parked keeps the
   *  line with the deck, and a new ask parking clears it with the rest of
   *  the old deck's state. */
  it('clears a refused-press line when a new ask parks', async () => {
    const SLOT2 = { ...SLOT, label: 'reviewer' };
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: 'h-1',
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    pushAsk('h-1');
    push(dictateSeat(DICTATE_IDLE));
    flushSync();

    // A take starts on the first seat and lands its words; the capture stays
    // attached to that seat when the route moves to the second.
    const mic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.hf-ask .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    push(dictateSeat(DICTATE_LANDED));
    flushSync();

    props.slot = SLOT2;
    flushSync();
    const second = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (second === null) throw new Error('the moved deck drew no mic');
    second.click();
    flushSync();
    await vi.waitFor(() => {
      expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain(
        'the microphone is in use by session',
      );
    });

    // A document change while the deck stays parked keeps the deck's line.
    props.path = HTML_PATH;
    flushSync();
    expect(
      document.querySelector('.hf-ask .hf-line')?.textContent ?? '',
      'the parked deck keeps its refused-press line across a document change',
    ).toContain('the microphone is in use by session');

    props.handoff = 'h-2';
    pushAsk('h-2', 'a second look');
    flushSync();
    expect(
      document.querySelector('.hf-ask .hf-line'),
      "the new ask draws none of the old ask's refused-press line",
    ).toBeNull();
  });

  /** **A refused deep-link press stays in the box that was pressed.** With a
   *  take live on the seat the route left, the busy line belongs to the
   *  bottom box and never to a block composer opened afterwards. */
  it('keeps a refused deep-link press line in the bottom box', async () => {
    const SLOT2 = { ...SLOT, label: 'reviewer' };
    addDraft(docScope(PATH), {
      id: 'd-refused-box',
      line: 2,
      text: 'a note to file',
      context: ['line two'],
    });
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: null,
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();

    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the deep-link feedback box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    push(dictateSeat(DICTATE_LANDED));
    flushSync();

    props.slot = SLOT2;
    flushSync();
    const moved = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (moved === null) throw new Error('the moved deep-link box drew no mic');
    moved.click();
    flushSync();
    await vi.waitFor(() => {
      expect(document.querySelector('.doc-bottom .hf-line')?.textContent).toContain(
        'the microphone is in use by session',
      );
    });
    blockTarget('line two').click();
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: the composer is open on the new seat',
    ).not.toBeNull();
    expect(
      document.querySelector('.doc-compose .doc-dictateline'),
      'the refused press is not the block composer to draw',
    ).toBeNull();
    expect(
      document.querySelector('.doc-bottom .hf-line')?.textContent,
      'the refused press line stays in the bottom box while the composer is open',
    ).toContain('the microphone is in use by session');
  });

  /** **A refused edit-box press stays in the edit box.** A take still live on
   *  the seat the route left refuses the draft edit box's mic even with a
   *  block composer open, and the busy line belongs to the edit box that was
   *  pressed rather than the composer or the bottom feedback box. */
  it('keeps a refused deep-link edit-box press line in the edit box', async () => {
    const SLOT2 = { ...SLOT, label: 'reviewer' };
    addDraft(docScope(PATH), {
      id: 'd-refused-edit',
      line: 2,
      text: 'a note to fix',
      context: ['line two'],
    });
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: null,
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();

    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the deep-link feedback box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    push(dictateSeat(DICTATE_LANDED));
    flushSync();

    props.slot = SLOT2;
    flushSync();
    blockTarget('line two').click();
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: the composer is open on the new seat',
    ).not.toBeNull();
    const edit = [...document.querySelectorAll<HTMLButtonElement>('.doc-draft .rv-a')].find(
      (button) => button.textContent?.trim() === 'edit',
    );
    if (edit === undefined) throw new Error('the draft drew no edit act');
    edit.click();
    flushSync();
    const editMic = document.querySelector<HTMLButtonElement>('.doc-editbox .mic');
    if (editMic === null) throw new Error('the edit box drew no mic');
    editMic.click();
    flushSync();
    await vi.waitFor(() => {
      expect(document.querySelector('.doc-editbox .rv-dictateline')?.textContent).toContain(
        'the microphone is in use by session',
      );
    });
    expect(
      document.querySelector('.doc-compose .doc-dictateline'),
      'the refused press is not the block composer to draw',
    ).toBeNull();
    expect(
      document.querySelector('.doc-bottom .hf-line'),
      'the deep-link feedback box does not repeat it',
    ).toBeNull();
  });

  /** **A refused composer press draws its line in the composer.** A take
   *  still live on the seat the route left refuses the new seat's block
   *  composer mic, and that press owes its busy line to the composer's own
   *  box even though no take ever bound to it. */
  it('draws a refused block-composer press line in its composer', async () => {
    const SLOT2 = { ...SLOT, label: 'reviewer' };
    addDraft(docScope(PATH), {
      id: 'd-refused-compose',
      line: 2,
      text: 'a note to file',
      context: ['line two'],
    });
    const page = fakeDoc({
      kind: 'landed',
      document_kind: 'markdown',
      bytes: enc('# hi\nline two\nline three'),
      reviewable: true,
      content_hash: '42',
    });
    const props = boxed({
      slot: SLOT,
      path: PATH,
      reviewable: true,
      handoff: null,
      connection: page.connection,
      dictation: true,
    });
    app = mount(Document, { target: document.body, props });
    flushSync();
    push(dictateSeat(DICTATE_IDLE));
    flushSync();

    const mic = document.querySelector<HTMLButtonElement>('.doc-bottom .mic');
    if (mic === null) throw new Error('the deep-link feedback box drew no mic');
    mic.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.doc-bottom .tc'), "the take's card").not.toBeNull();
      },
      { timeout: 2000 },
    );
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    push(dictateSeat(DICTATE_LANDED));
    flushSync();

    props.slot = SLOT2;
    flushSync();
    blockTarget('line two').click();
    flushSync();
    expect(
      document.querySelector('.doc-compose'),
      'precondition: the composer opened on the new seat',
    ).not.toBeNull();
    const composerMic = document.querySelector<HTMLButtonElement>('.doc-compose .mic');
    if (composerMic === null) throw new Error('the block composer drew no mic');
    composerMic.click();
    flushSync();

    expect(
      document.querySelector('.doc-compose .doc-dictateline')?.textContent,
      'the refused press draws in the composer that was pressed',
    ).toContain('the microphone is in use by session');
    expect(
      document.querySelector('.doc-bottom .hf-line'),
      'the deep-link box does not repeat it',
    ).toBeNull();
  });

  it('hides the reason row when the pending ask carries no reason', () => {
    mountHtml(SAMPLE_HTML, { handoff: 'h-1' });
    pushAsk('h-1', '');
    expect(document.querySelector('.hf-ask')).not.toBeNull();
    expect(document.querySelector('.hf-ask .hf-reason')).toBeNull();
  });

  it('names a deep link by its own title and draws the done row with no deck', () => {
    currentRoute.set({ name: 'doc', slot: SLOT, path: HTML_PATH, reviewable: true });
    mountHtml(SAMPLE_HTML);
    const bar = document.querySelector('.doc-shell > .hf-bar');
    expect(bar?.querySelector('.hf-title')?.textContent).toBe('document · spec.html');
    expect(bar?.querySelector('.hf-sub')?.textContent).toBe(HTML_PATH);
    expect(document.querySelector('.hf-ask')).toBeNull();
    expect(document.querySelector('.doc-bottom .hf-btn')?.textContent?.trim()).toBe('done');
    const back = [...(bar?.querySelectorAll('button') ?? [])].find(
      (button) => button.textContent?.trim() === 'back to chat',
    );
    expect(back, 'back to chat is on the bar').toBeDefined();
    back?.click();
    flushSync();
    expect(get(currentRoute), 'back to chat leaves for the seat').toEqual({
      name: 'session',
      slot: SLOT,
    });
  });

  it('sends the note under Not now, answers not_now, and returns to the seat', async () => {
    currentRoute.set({
      name: 'doc',
      slot: SLOT,
      path: HTML_PATH,
      reviewable: true,
      handoff: 'h-1',
    });
    const page = mountHtml(SAMPLE_HTML, { handoff: 'h-1' });
    const field = document.querySelector<HTMLTextAreaElement>('.hf-ask textarea');
    if (field === null) throw new Error('no note field');
    field.value = 'not this one, wait for the next';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    buttonByText('Not now').click();
    await vi.waitFor(() => expect(get(currentRoute)).toEqual({ name: 'session', slot: SLOT }), {
      timeout: 3000,
    });

    const sent = page.sent as Record<string, Record<string, unknown>>[];
    const prompt = sent.find((command) => 'prompt_under' in command)?.['prompt_under'];
    expect(prompt, 'the note rides as a prompt under the answer').toMatchObject({
      key: SLOT,
      text: 'not this one, wait for the next',
      attachments: [],
      source: 'you',
    });
    const answered = sent.find((command) => 'answer_document_hand_off' in command)?.[
      'answer_document_hand_off'
    ];
    expect(answered).toEqual({ key: SLOT, id: 'h-1', answer: 'not_now' });
    expect(
      sent.findIndex((command) => 'prompt_under' in command),
      'the prompt leaves before the answer',
    ).toBeLessThan(sent.findIndex((command) => 'answer_document_hand_off' in command));
  });

  it('draws the refusal and stays when Not now cannot be sent', async () => {
    currentRoute.set({
      name: 'doc',
      slot: SLOT,
      path: HTML_PATH,
      reviewable: true,
      handoff: 'h-1',
    });
    const page = mountHtml(SAMPLE_HTML, { handoff: 'h-1' });
    const field = document.querySelector<HTMLTextAreaElement>('.hf-ask textarea');
    if (field === null) throw new Error('no note field');
    field.value = 'wait for the next one';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    page.answerReject = 'the call is gone';
    buttonByText('Not now').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain(
        'Not sent - the connection is down.',
      );
    });
    expect(field.value, 'the note stays in the box after the refusal').toBe(
      'wait for the next one',
    );
    expect(document.querySelector('.hf-ask .hf-line')?.classList.contains('bad')).toBe(true);
    expect(get(currentRoute), 'the viewer stays on the refusal').toMatchObject({ name: 'doc' });
  });

  /** **A Not now retry sends the note once.** The prompt crossed before the
   *  refused answer; pressing again answers only, keeping the words in the
   *  field without a second prompt. */
  it('sends the Not now note once when the answer is retried', async () => {
    currentRoute.set({
      name: 'doc',
      slot: SLOT,
      path: HTML_PATH,
      reviewable: true,
      handoff: 'h-1',
    });
    const page = mountHtml(SAMPLE_HTML, { handoff: 'h-1' });
    const field = document.querySelector<HTMLTextAreaElement>('.hf-ask textarea');
    if (field === null) throw new Error('no note field');
    field.value = 'not this one, wait for the next';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    page.answerReject = 'the call is gone';
    buttonByText('Not now').click();
    await vi.waitFor(() => {
      expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain(
        'Not sent - the connection is down.',
      );
    });
    expect(field.value, 'the note stays in the box after the refusal').toBe(
      'not this one, wait for the next',
    );
    buttonByText('Not now').click();
    await vi.waitFor(
      () => {
        expect(get(currentRoute)).toEqual({ name: 'session', slot: SLOT });
      },
      { timeout: 3000 },
    );

    const sent = page.sent as Record<string, Record<string, unknown>>[];
    const prompts = sent
      .filter((command) => 'prompt_under' in command)
      .map((command) => command['prompt_under']);
    expect(prompts, 'the note crossed as a prompt once').toEqual([
      expect.objectContaining({ text: 'not this one, wait for the next' }),
    ]);
    expect(
      sent.filter((command) => 'answer_document_hand_off' in command),
      'both presses answered; only the first carried the prompt',
    ).toHaveLength(2);
  });

  /** **The Not now beat keeps listening after the write resolved.** A late
   *  socket refusal draws its words in the deck, keeps the drafts, and keeps
   *  the page from walking away as though the answer had landed. */
  it('draws a socket refusal that lands during the Not now beat', async () => {
    currentRoute.set({
      name: 'doc',
      slot: SLOT,
      path: HTML_PATH,
      reviewable: true,
      handoff: 'h-1',
    });
    const page = mountHtml(SAMPLE_HTML, { handoff: 'h-1' });
    const target = [...shadowRoot().querySelectorAll('p')].find(
      (para) => para.textContent === 'The model bills per seat.',
    );
    target?.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    const box = document.querySelector<HTMLTextAreaElement>('.doc-html-compose textarea');
    if (box === null) throw new Error('no HTML composer');
    box.value = 'a note to keep';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-comment-btn')?.click();
    flushSync();

    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      buttonByText('Not now').click();
      // Let the write resolve and the pre-navigation beat start before the
      // refusal lands, as a socket's error frame does.
      await vi.advanceTimersByTimeAsync(0);
      page.emit({
        kind: 'error',
        what: 'respond_document_hand_off',
        why: 'that document hand-off is no longer waiting',
        seat: SLOT,
      });
      flushSync();

      expect(document.querySelector('.hf-ask .hf-line')?.textContent).toContain(
        'no longer waiting',
      );
      expect(document.querySelector('.doc-draft'), 'the draft stays').not.toBeNull();
      expect(buttonByText('Not now'), 'the deck keeps the parked ask').toBeDefined();
      await vi.advanceTimersByTimeAsync(1400);
      flushSync();
      expect(get(currentRoute), 'the viewer stays on the refusal').toMatchObject({ name: 'doc' });
    } finally {
      vi.useRealTimers();
    }
  });

  /** A selection range inside the shadow root's first match, in viewport terms
   *  (jsdom drops a shadow-root range from its Selection, so the spy stands in
   *  for the browser's selection while keeping the real Range). */
  function selectShadowText(selector: string, start: number, end: number): void {
    const target = shadowRoot().querySelector(selector)?.firstChild;
    if (target === null || target === undefined) throw new Error(`no text in ${selector}`);
    const range = document.createRange();
    range.setStart(target, start);
    range.setEnd(target, end);
    const text = target.textContent ?? '';
    const sel = {
      rangeCount: 1,
      isCollapsed: false,
      anchorNode: target,
      anchorOffset: start,
      focusNode: target,
      focusOffset: end,
      toString: () => text.slice(start, end),
      getRangeAt: (index: number) => {
        if (index !== 0) throw new Error('the selection has one range');
        return range;
      },
    };
    vi.spyOn(window, 'getSelection').mockReturnValue(sel as unknown as Selection);
  }

  it('raises the selection pill above a selection and opens the composer at that target', () => {
    const page = mountHtml(SAMPLE_HTML, { wide: true });
    const host = document.querySelector<HTMLElement>('.doc-html-host');
    const body = document.querySelector<HTMLElement>('.doc-html-body');
    const main = document.querySelector<HTMLElement>('.doc-html-main');
    const para = shadowRoot().querySelector<HTMLElement>('p');
    if (host === null || body === null || main === null || para === null) {
      throw new Error('no host, body, main or target');
    }
    stubRect(body, domRect(0, 0, 704, 900));
    Object.defineProperty(body, 'offsetHeight', { configurable: true, value: 900 });
    stubRect(main, domRect(0, 0, 704, 900));
    main.style.paddingLeft = '38px';
    main.style.paddingRight = '38px';
    stubRect(para, domRect(300, 38, 200, 20));
    selectShadowText('p', 4, 12);
    host.dispatchEvent(new Event('pointerup'));
    flushSync();

    const pill = document.querySelector<HTMLButtonElement>('.doc-html-pill');
    expect(pill, 'the pill draws above the selection').not.toBeNull();
    expect(pill?.textContent?.replace(/\s+/g, ' ').trim()).toBe('+ comment');
    pill?.click();
    flushSync();

    expect(document.querySelector('.doc-html-pill'), 'the pill clears on open').toBeNull();
    const compose = document.querySelector<HTMLElement>('.doc-html-overlay > .doc-html-compose');
    expect(compose, 'the composer renders in the body overlay').not.toBeNull();
    expect(
      document.querySelector('.doc-html-main .doc-html-compose'),
      'the composer is not inside the main column',
    ).toBeNull();
    const box = compose?.querySelector<HTMLTextAreaElement>('textarea') ?? null;
    expect(box?.getAttribute('aria-label')).toBe('comment on Pricing · p');
    expect(document.activeElement, 'focus enters the anchor composer').toBe(box);
    expect(compose?.style.top, 'the composer carries its body top').toBe('328px');
    expect(compose?.style.left, 'the composer carries its left inset').toBe('38px');
    expect(compose?.style.right, 'the composer carries its right inset').toBe('38px');

    if (box !== null) {
      box.value = 'a note on the selection';
      box.dispatchEvent(new Event('input', { bubbles: true }));
      flushSync();
    }
    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-comment-btn')?.click();
    flushSync();
    const thread = (page.sent as Record<string, Record<string, Record<string, unknown>>>[])
      .map((command) => command['upsert_review_thread']?.['thread'])
      .find((candidate) => candidate !== undefined);
    expect(
      thread?.['anchor'],
      'the selection draft anchors to its containing target',
    ).toMatchObject({
      line: 2,
      html: { key: 'pricing-model', quote: 'The model bills per seat.' },
    });
  });

  it('returns focus to the target marker when a pill-opened composer cancels', () => {
    mountHtml(SAMPLE_HTML);
    selectShadowText('p', 0, 4);
    document.querySelector('.doc-html-host')?.dispatchEvent(new Event('pointerup'));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-pill')?.click();
    flushSync();
    expect(document.querySelector('.doc-html-compose')).not.toBeNull();

    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-cancel-btn')?.click();
    flushSync();
    expect(document.querySelector('.doc-html-compose')).toBeNull();
    expect(document.activeElement, 'the target marker takes focus back').toBe(
      document.querySelector('.doc-html-add[data-ordinal="2"]'),
    );
  });

  it('does not open the composer on a target press while a selection sits inside it', () => {
    mountHtml(SAMPLE_HTML);
    selectShadowText('p', 0, 4);
    const host = document.querySelector<HTMLElement>('.doc-html-host');
    host?.dispatchEvent(new Event('pointerup'));
    flushSync();
    expect(document.querySelector('.doc-html-pill')).not.toBeNull();

    const p = shadowRoot().querySelector('p');
    p?.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    expect(
      document.querySelector('.doc-html-compose'),
      'the pill owns a selection press, not the target composer',
    ).toBeNull();
  });

  it('clears the selection pill on canvas scroll', () => {
    mountHtml(SAMPLE_HTML);
    selectShadowText('p', 0, 4);
    document.querySelector('.doc-html-host')?.dispatchEvent(new Event('pointerup'));
    flushSync();
    expect(document.querySelector('.doc-html-pill')).not.toBeNull();

    document.querySelector('.doc-canvas')?.dispatchEvent(new Event('scroll'));
    flushSync();
    expect(document.querySelector('.doc-html-pill'), 'scrolling clears the pill').toBeNull();
  });

  it('draws no pill for a collapsed selection and clears it on selectionchange', () => {
    mountHtml(SAMPLE_HTML);
    const host = document.querySelector<HTMLElement>('.doc-html-host');
    if (host === null) throw new Error('no host');
    const collapsed = {
      rangeCount: 0,
      isCollapsed: true,
      anchorNode: null,
      anchorOffset: 0,
      focusNode: null,
      focusOffset: 0,
      toString: () => '',
      getRangeAt: () => {
        throw new Error('a collapsed selection has no range');
      },
    };
    const selection = vi
      .spyOn(window, 'getSelection')
      .mockReturnValue(collapsed as unknown as Selection);
    host.dispatchEvent(new Event('pointerup'));
    flushSync();
    expect(document.querySelector('.doc-html-pill'), 'an empty selection draws no pill').toBeNull();

    selectShadowText('p', 4, 12);
    host.dispatchEvent(new Event('pointerup'));
    flushSync();
    expect(document.querySelector('.doc-html-pill'), 'a selection raises the pill').not.toBeNull();

    selection.mockReturnValue(collapsed as unknown as Selection);
    document.dispatchEvent(new Event('selectionchange'));
    flushSync();
    expect(
      document.querySelector('.doc-html-pill'),
      'selectionchange clearing the selection drops the pill',
    ).toBeNull();
  });

  it('draws no pill for a selection outside every reviewable target', () => {
    mountHtml(SAMPLE_HTML);
    const host = document.querySelector<HTMLElement>('.doc-html-host');
    if (host === null) throw new Error('no host');

    const outside = document.createElement('p');
    outside.textContent = 'outside the document';
    document.body.appendChild(outside);
    const outsideText = outside.firstChild;
    if (outsideText === null) throw new Error('no outside text');
    const outsideRange = document.createRange();
    outsideRange.setStart(outsideText, 0);
    outsideRange.setEnd(outsideText, 4);
    const selection = vi.spyOn(window, 'getSelection').mockReturnValue({
      rangeCount: 1,
      isCollapsed: false,
      anchorNode: outsideText,
      anchorOffset: 0,
      focusNode: outsideText,
      focusOffset: 4,
      toString: () => 'outs',
      getRangeAt: (index: number) => {
        if (index !== 0) throw new Error('the selection has one range');
        return outsideRange;
      },
    } as unknown as Selection);
    host.dispatchEvent(new Event('pointerup'));
    flushSync();
    expect(
      document.querySelector('.doc-html-pill'),
      'a selection outside the shadow root draws no pill',
    ).toBeNull();

    const article = shadowRoot().querySelector('article');
    if (article === null) throw new Error('no article wrapper');
    const wrapperRange = document.createRange();
    wrapperRange.setStart(article, 0);
    wrapperRange.setEnd(article, 1);
    selection.mockReturnValue({
      rangeCount: 1,
      isCollapsed: false,
      anchorNode: article,
      anchorOffset: 0,
      focusNode: article,
      focusOffset: 1,
      toString: () => 'PricingThe model bills per seat.',
      getRangeAt: (index: number) => {
        if (index !== 0) throw new Error('the selection has one range');
        return wrapperRange;
      },
    } as unknown as Selection);
    host.dispatchEvent(new Event('pointerup'));
    flushSync();
    expect(
      document.querySelector('.doc-html-pill'),
      'a selection outside any target draws no pill',
    ).toBeNull();
  });

  it('draws the comment doors instant and covers the transitioning + under reduced motion', () => {
    const sheet = readFileSync('src/assets/web.css', 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    const blocks = [
      ...sheet.matchAll(
        /@media\s*\(prefers-reduced-motion:\s*reduce\)\s*\{((?:[^{}]|\{[^{}]*\})*)\}/g,
      ),
    ].map((match) => match[1] ?? '');
    const block = blocks.find((text) => text.includes('.doc-add'));
    expect(block, 'a reduced-motion block covers the block +').toBeDefined();
    const rules = [...(block ?? '').matchAll(/([^{}]+)\{([^{}]*)\}/g)].map((match) => ({
      selector: match[1] ?? '',
      body: match[2] ?? '',
    }));
    for (const rule of rules) {
      for (const part of rule.selector.split(',').map((selector) => selector.trim())) {
        expect(rule.body, `${part} turns its transition off`).toMatch(/transition:\s*none/);
        const declared = new RegExp(
          `${part.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\s*\\{[^}]*transition:`,
        ).test(sheet);
        expect(declared, `${part} still declares a transition in the sheet`).toBe(true);
      }
    }
    const markerRules = [...sheet.matchAll(/([^{}]*\.doc-html-add[^{}]*)\{([^{}]*)\}/g)].map(
      (match) => ({ selector: match[1] ?? '', body: match[2] ?? '' }),
    );
    const exact = markerRules.find((rule) => rule.selector.trim().endsWith('.doc-html-add'));
    expect(exact, 'the HTML marker rule exists').toBeDefined();
    expect(exact?.body, 'the HTML marker has no fade transition').not.toMatch(/transition:/);
    expect(block ?? '', 'the HTML marker is not listed under reduced motion').not.toContain(
      '.doc-html-add',
    );
  });

  it('opens the anchor composer as a floating overlay without a spacer or a shifted block host', () => {
    mountHtml(SAMPLE_HTML, { wide: true });
    const root = shadowRoot();
    const body = document.querySelector<HTMLElement>('.doc-html-body');
    const main = document.querySelector<HTMLElement>('.doc-html-main');
    const target = root.querySelector<HTMLElement>('p');
    const door = document.querySelector<HTMLButtonElement>(
      '.doc-html-add[aria-label="comment on Pricing · p"]',
    );
    if (body === null || main === null || target === null || door === null) {
      throw new Error('no body, main, target or marker');
    }
    stubRect(body, domRect(0, 0, 704, 900));
    Object.defineProperty(body, 'offsetHeight', { configurable: true, value: 900 });
    stubRect(main, domRect(0, 0, 704, 900));
    main.style.paddingLeft = '38px';
    main.style.paddingRight = '38px';
    stubRect(target, domRect(300, 38, 200, 20));

    door.click();
    flushSync();

    const box = document.querySelector<HTMLTextAreaElement>(
      '.doc-html-overlay > .doc-html-compose textarea',
    );
    expect(box, 'the composer floats in the body overlay').not.toBeNull();
    expect(document.activeElement, 'focus enters the composer').toBe(box);
    expect(root.querySelector('.doc-forge-pad'), 'no shadow-root spacer is inserted').toBeNull();
    expect(target.nextElementSibling, 'the block host keeps its neighbours').toBeNull();
    expect(
      document.querySelector('.doc-inline-layer, .doc-inline-card'),
      'no inline card layer exists',
    ).toBeNull();
    const compose = box?.closest<HTMLElement>('.doc-html-compose') ?? null;
    expect(compose?.style.top, 'the composer floats below its target').toBe('328px');
    expect(compose?.style.left, 'at the main content box left inset').toBe('38px');
    expect(compose?.style.right, 'at the main content box right inset').toBe('38px');

    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-cancel-btn')?.click();
    flushSync();
    expect(document.querySelector('.doc-html-compose'), 'cancel closes the composer').toBeNull();
    expect(root.querySelector('.doc-forge-pad'), 'still no spacer').toBeNull();
    expect(target.nextElementSibling, 'the block host is still untouched').toBeNull();
    expect(document.activeElement, 'cancel returns focus to the trigger').toBe(door);

    door.click();
    flushSync();
    const typed = document.querySelector<HTMLTextAreaElement>(
      '.doc-html-overlay > .doc-html-compose textarea',
    );
    if (typed === null) throw new Error('the reopened composer drew no field');
    typed.value = 'per workspace?';
    typed.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-comment-btn')?.click();
    flushSync();
    expect(document.querySelector('.doc-html-compose'), 'the write closes the composer').toBeNull();
    expect(root.querySelector('.doc-forge-pad'), 'a comment write inserts no spacer').toBeNull();
  });

  it('marks the selected target and its card when the anchor composer opens', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })], wide: true });
    const p = shadowRoot().querySelector('p');
    p?.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
    flushSync();
    expect(shadowRoot().querySelectorAll('[data-forge-active]'), 'one target marked').toHaveLength(
      1,
    );
    expect(p?.hasAttribute('data-forge-active'), 'the selected target carries the mark').toBe(true);
    expect(
      document.querySelectorAll('.doc-html-card.is-active'),
      'its card is the only active card',
    ).toHaveLength(1);
    expect(
      document.querySelector('.doc-html-card')?.classList.contains('is-active'),
      'opening on the anchor highlights its card',
    ).toBe(true);
    expect(
      document.querySelectorAll('.doc-html-add.is-active'),
      'and its marker is the only active one',
    ).toHaveLength(1);
  });

  it('positions wide track cards by their anchors with collision clamping', async () => {
    Object.defineProperty(window, 'innerWidth', {
      configurable: true,
      writable: true,
      value: 1600,
    });
    const model = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, {
      threads: [
        htmlThread('t1', model, { line: 2, text: 'first note' }),
        htmlThread('t2', model, { line: 2, text: 'second note' }),
      ],
      wide: true,
    });
    const track = document.querySelector<HTMLElement>('.doc-html-track');
    const target = shadowRoot().querySelector('p');
    if (track === null || target === null) throw new Error('no track or target');
    const box = (top: number, height: number): DOMRect => ({
      top,
      left: 0,
      width: 100,
      height,
      right: 100,
      bottom: top + height,
      x: 0,
      y: top,
      toJSON: () => ({}),
    });
    Object.defineProperty(track, 'getBoundingClientRect', {
      configurable: true,
      value: () => box(0, 500),
    });
    Object.defineProperty(target, 'getBoundingClientRect', {
      configurable: true,
      value: () => box(40, 20),
    });
    const cards = [...document.querySelectorAll<HTMLElement>('.doc-track-card')];
    expect(cards, 'both cards draw in the track').toHaveLength(2);
    expect(cards[0]?.textContent).toContain('first note');
    expect(cards[1]?.textContent).toContain('second note');
    for (const card of cards) {
      Object.defineProperty(card, 'offsetHeight', { configurable: true, value: 50 });
    }

    window.dispatchEvent(new Event('resize'));
    await vi.waitFor(() => {
      expect(cards[0]?.style.top).toBe('40px');
      expect(cards[1]?.style.top, 'the second card clamps below the first plus the gap').toBe(
        '102px',
      );
    });
  });

  it('floats the composer in body coordinates under its target and clamps it inside the body', async () => {
    mountHtml(SAMPLE_HTML, { wide: true });
    const body = document.querySelector<HTMLElement>('.doc-html-body');
    const main = document.querySelector<HTMLElement>('.doc-html-main');
    const target = shadowRoot().querySelector<HTMLElement>('p');
    const door = document.querySelector<HTMLButtonElement>(
      '.doc-html-add[aria-label="comment on Pricing · p"]',
    );
    if (body === null || main === null || target === null || door === null) {
      throw new Error('no body, main, target or marker');
    }
    stubRect(body, domRect(0, 0, 704, 900));
    Object.defineProperty(body, 'offsetHeight', { configurable: true, value: 900 });
    stubRect(main, domRect(0, 0, 704, 900));
    main.style.paddingLeft = '38px';
    main.style.paddingRight = '38px';
    stubRect(target, domRect(300, 38, 200, 20));

    door.click();
    flushSync();

    const compose = document.querySelector<HTMLElement>('.doc-html-overlay > .doc-html-compose');
    expect(compose, 'the composer floats in the body overlay').not.toBeNull();
    expect(
      compose?.style.top,
      'the composer sits 8px below its target bottom from the body top',
    ).toBe('328px');
    expect(compose?.style.left, 'the left edge is the main content box left').toBe('38px');
    expect(compose?.style.right, 'the right inset is the main content box right').toBe('38px');

    Object.defineProperty(compose as HTMLElement, 'offsetHeight', {
      configurable: true,
      value: 100,
    });
    stubRect(target, domRect(1400, 38, 200, 20));
    window.dispatchEvent(new Event('resize'));
    await vi.waitFor(() => {
      expect(compose?.style.top, 'a target past the body clamps to the body bottom').toBe('792px');
    });

    stubRect(target, domRect(-220, 38, 200, 20));
    window.dispatchEvent(new Event('resize'));
    await vi.waitFor(() => {
      expect(compose?.style.top, 'a target above the body clamps to its top').toBe('0px');
    });
  });

  it('switches an open composer to another target without scrolling against a stale top', async () => {
    mountHtml(SAMPLE_HTML, { wide: true });
    const body = document.querySelector<HTMLElement>('.doc-html-body');
    const main = document.querySelector<HTMLElement>('.doc-html-main');
    const root = shadowRoot();
    const h1 = root.querySelector<HTMLElement>('h1');
    const p = root.querySelector<HTMLElement>('p');
    const first = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="1"]');
    const second = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (
      body === null ||
      main === null ||
      h1 === null ||
      p === null ||
      first === null ||
      second === null
    ) {
      throw new Error('no body, main, targets or markers');
    }
    stubRect(body, domRect(0, 0, 704, 900));
    Object.defineProperty(body, 'offsetHeight', { configurable: true, value: 900 });
    stubRect(main, domRect(0, 0, 704, 900));
    main.style.paddingLeft = '38px';
    main.style.paddingRight = '38px';
    stubRect(h1, domRect(100, 38, 300, 20));
    stubRect(p, domRect(400, 38, 300, 20));
    const rectOfP = p.getBoundingClientRect.bind(p);
    let rectReads = 0;
    Object.defineProperty(p, 'getBoundingClientRect', {
      configurable: true,
      value: () => {
        rectReads += 1;
        return rectOfP();
      },
    });

    const scrolled: { element: Element; options: unknown; top: string }[] = [];
    const original = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollIntoView');
    Object.defineProperty(Element.prototype, 'scrollIntoView', {
      configurable: true,
      value: function (this: Element, options?: ScrollIntoViewOptions): void {
        scrolled.push({
          element: this,
          options,
          top: this instanceof HTMLElement ? this.style.top : '',
        });
      },
    });
    const descriptor = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'focus');
    const realFocus = descriptor?.value as
      ((this: HTMLElement, options?: FocusOptions) => void) | undefined;
    const canvas = document.querySelector<HTMLElement>('.doc-canvas');
    const focus = vi.spyOn(HTMLElement.prototype, 'focus').mockImplementation(function (
      this: HTMLElement,
      options?: FocusOptions,
    ) {
      if (options?.preventScroll !== true && canvas !== null) canvas.scrollTop = 0;
      realFocus?.call(this, options);
    });
    try {
      first.click();
      flushSync();
      const compose = document.querySelector<HTMLElement>('.doc-html-overlay > .doc-html-compose');
      expect(compose, 'the composer opens in the body overlay').not.toBeNull();
      expect(compose?.style.top, 'placed from the first target').toBe('128px');
      expect(scrolled, 'one nearest reveal scroll runs on the placed composer').toEqual([
        { element: compose, options: { block: 'nearest' }, top: '128px' },
      ]);
      expect(focus, 'focus is applied without a scroll').toHaveBeenCalledWith({
        preventScroll: true,
      });
      expect(h1.hasAttribute('data-forge-active'), 'the first target is marked').toBe(true);

      scrolled.length = 0;
      // A re-measure with no target change updates the composer box while the
      // reveal is spent; the switch must still reveal once at its new top.
      const readsBefore = rectReads;
      window.dispatchEvent(new Event('resize'));
      await vi.waitFor(() => {
        expect(rectReads, 'the resize re-measured the targets').toBeGreaterThan(readsBefore);
      });
      flushSync();
      // A real press focuses the marker first, and the canvas is scrolled.
      second.focus();
      if (canvas !== null) canvas.scrollTop = 42;
      focus.mockClear();
      second.click();
      flushSync();
      expect(compose?.style.top, 'switching positions from the new target, not a stale top').toBe(
        '428px',
      );
      expect(scrolled, 'the switch reveals the composer once at its new top').toEqual([
        { element: compose, options: { block: 'nearest' }, top: '428px' },
      ]);
      expect(p.hasAttribute('data-forge-active'), 'the new target is marked').toBe(true);
      expect(h1.hasAttribute('data-forge-active'), 'the old target is cleared').toBe(false);
      expect(document.querySelectorAll('.doc-html-add.is-active')).toHaveLength(1);
      expect(document.activeElement, 'the switch returns the caret to the composer textarea').toBe(
        document.querySelector('.doc-html-overlay > .doc-html-compose textarea'),
      );
      expect(focus, 'the switch focus keeps the canvas scroll').toHaveBeenCalledWith({
        preventScroll: true,
      });
      expect(canvas?.scrollTop, 'the canvas scroll stays put').toBe(42);
    } finally {
      if (original === undefined) Reflect.deleteProperty(Element.prototype, 'scrollIntoView');
      else Object.defineProperty(Element.prototype, 'scrollIntoView', original);
      focus.mockRestore();
    }
  });

  it('ignores a held key on the document comment count', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });
    const control = commentsControl();
    if (control === null) throw new Error('no comment count');
    const first = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true });
    control.dispatchEvent(first);
    expect(first.defaultPrevented, 'the first press is the native activation').toBe(false);
    const repeat = new KeyboardEvent('keydown', {
      key: 'Enter',
      repeat: true,
      bubbles: true,
      cancelable: true,
    });
    control.dispatchEvent(repeat);
    expect(repeat.defaultPrevented, 'a held Enter is not another toggle').toBe(true);
    const space = new KeyboardEvent('keydown', {
      key: ' ',
      repeat: true,
      bubbles: true,
      cancelable: true,
    });
    control.dispatchEvent(space);
    expect(space.defaultPrevented, 'a held Space too').toBe(true);
  });

  it('re-clamps the floating composer when it grows', async () => {
    const observers: {
      target: Element | null;
      callback: ResizeObserverCallback;
      disconnected: boolean;
    }[] = [];
    class StubObserver {
      private readonly record: (typeof observers)[number];
      constructor(callback: ResizeObserverCallback) {
        this.record = { target: null, callback, disconnected: false };
        observers.push(this.record);
      }
      observe(target: Element): void {
        this.record.target = target;
      }
      disconnect(): void {
        this.record.disconnected = true;
      }
      unobserve(): void {}
    }
    vi.stubGlobal('ResizeObserver', StubObserver);
    try {
      mountHtml(SAMPLE_HTML, { wide: true });
      const body = document.querySelector<HTMLElement>('.doc-html-body');
      const main = document.querySelector<HTMLElement>('.doc-html-main');
      const target = shadowRoot().querySelector<HTMLElement>('p');
      if (body === null || main === null || target === null) {
        throw new Error('no body, main or target');
      }
      stubRect(body, domRect(0, 0, 704, 900));
      Object.defineProperty(body, 'offsetHeight', { configurable: true, value: 900 });
      stubRect(main, domRect(0, 0, 704, 900));
      main.style.paddingLeft = '38px';
      main.style.paddingRight = '38px';
      stubRect(target, domRect(1380, 38, 200, 20));
      const door = document.querySelector<HTMLButtonElement>(
        '.doc-html-add[aria-label="comment on Pricing · p"]',
      );
      if (door === null) throw new Error('no margin marker');
      door.click();
      flushSync();

      const compose = document.querySelector<HTMLElement>('.doc-html-overlay > .doc-html-compose');
      if (compose === null) throw new Error('no composer');
      expect(compose.style.top, 'the composer starts clamped to the body bottom').toBe('892px');
      const watched = observers.find((record) => record.target === compose);
      expect(watched, 'the open composer is observed').toBeDefined();
      expect(shadowRoot().querySelector('.doc-forge-pad'), 'no spacer exists').toBeNull();

      Object.defineProperty(compose, 'offsetHeight', { configurable: true, value: 180 });
      watched?.callback(
        [{ contentRect: { width: 300, height: 180 } } as ResizeObserverEntry],
        {} as ResizeObserver,
      );
      await vi.waitFor(() => {
        expect(compose.style.top, 'the grown composer re-clamps inside the body').toBe('712px');
      });

      document.querySelector<HTMLButtonElement>('.doc-html-compose .doc-cancel-btn')?.click();
      flushSync();
      expect(watched?.disconnected, 'closing the composer stops observing it').toBe(true);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('closes an open composer when the layout flips between wide and narrow', async () => {
    const back = vi.spyOn(window.history, 'back').mockImplementation(() => {});
    const observers: {
      target: Element | null;
      callback: ResizeObserverCallback;
      disconnected: boolean;
    }[] = [];
    class StubObserver {
      private readonly record: (typeof observers)[number];
      constructor(callback: ResizeObserverCallback) {
        this.record = { target: null, callback, disconnected: false };
        observers.push(this.record);
      }
      observe(target: Element): void {
        this.record.target = target;
      }
      disconnect(): void {
        this.record.disconnected = true;
      }
      unobserve(): void {}
    }
    vi.stubGlobal('ResizeObserver', StubObserver);
    const cases: { name: string; fromWide: boolean; width: number; via?: 'observer' }[] = [
      { name: 'wide to narrow', fromWide: true, width: 1024 },
      { name: 'narrow to wide', fromWide: false, width: 1600 },
      {
        name: 'wide to narrow via the body observer',
        fromWide: true,
        width: 1024,
        via: 'observer',
      },
    ];
    try {
      for (const c of cases) {
        if (app !== null) {
          await unmount(app);
        }
        app = null;
        document.body.innerHTML = '';
        history.replaceState(null, '', location.href);
        Object.defineProperty(window, 'innerWidth', {
          configurable: true,
          writable: true,
          value: c.fromWide ? 1600 : 1024,
        });
        const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
        mountHtml(SAMPLE_HTML, {
          threads: [htmlThread('t1', anchor, { line: 2 })],
          wide: c.fromWide,
        });
        const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
        if (door === null) throw new Error(`${c.name}: no marker`);
        door.click();
        flushSync();
        expect(
          document.querySelector('.doc-html-compose'),
          `${c.name}: composer open`,
        ).not.toBeNull();
        const target = shadowRoot().querySelector('p');
        if (target === null) throw new Error(`${c.name}: no target`);
        expect(
          target.hasAttribute('data-forge-active'),
          `${c.name}: the target starts marked`,
        ).toBe(true);

        if (c.via === 'observer') {
          const body = document.querySelector<HTMLElement>('.doc-html-body');
          if (body === null) throw new Error(`${c.name}: no body`);
          const record = observers
            .filter((entry) => entry.target === body && !entry.disconnected)
            .at(-1);
          if (record === undefined) throw new Error(`${c.name}: no body observer`);
          record.callback(
            [{ contentRect: { width: c.width } } as ResizeObserverEntry],
            {} as ResizeObserver,
          );
        } else {
          Object.defineProperty(window, 'innerWidth', {
            configurable: true,
            writable: true,
            value: c.width,
          });
          window.dispatchEvent(new Event('resize'));
        }
        flushSync();

        expect(
          document.querySelector('.doc-html-compose'),
          `${c.name}: composer closed`,
        ).toBeNull();
        expect(
          target.hasAttribute('data-forge-active'),
          `${c.name}: the target loses its mark`,
        ).toBe(false);
        expect(
          document.querySelector('.doc-html-panel'),
          `${c.name}: no sheet stays open`,
        ).toBeNull();
        if (c.width >= 1100) {
          expect(
            document.querySelector('.doc-html-track'),
            `${c.name}: the wide track draws`,
          ).not.toBeNull();
        }

        // One more press opens the composer again in the layout's own home.
        target.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
        flushSync();
        if (c.width >= 1100) {
          expect(
            document.querySelector('.doc-html-overlay > .doc-html-compose'),
            `${c.name}: the press opens the overlay composer`,
          ).not.toBeNull();
        } else {
          expect(
            document.querySelector('.doc-html-panel .doc-html-compose'),
            `${c.name}: the press opens the sheet composer`,
          ).not.toBeNull();
        }
      }
    } finally {
      back.mockRestore();
      vi.unstubAllGlobals();
    }
  });

  it('re-measures rail cards when the host content shifts in place', async () => {
    const observers: {
      target: Element | null;
      callback: ResizeObserverCallback;
      disconnected: boolean;
    }[] = [];
    class StubObserver {
      private readonly record: (typeof observers)[number];
      constructor(callback: ResizeObserverCallback) {
        this.record = { target: null, callback, disconnected: false };
        observers.push(this.record);
      }
      observe(target: Element): void {
        this.record.target = target;
      }
      disconnect(): void {
        this.record.disconnected = true;
      }
      unobserve(): void {}
    }
    vi.stubGlobal('ResizeObserver', StubObserver);
    try {
      const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
      mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })], wide: true });
      const host = document.querySelector<HTMLElement>('.doc-html-host');
      const track = document.querySelector<HTMLElement>('.doc-html-track');
      const target = shadowRoot().querySelector<HTMLElement>('p');
      const card = document.querySelector<HTMLElement>('.doc-track-card');
      if (host === null || track === null || target === null || card === null) {
        throw new Error('no host, track, target or card');
      }
      stubRect(track, domRect(0, 0, 340, 500));
      const shift = (top: number): void => {
        stubRect(target, domRect(top, 0, 100, 20));
      };
      const hostObserver = (): ResizeObserverCallback => {
        const record = observers
          .filter((entry) => entry.target === host && !entry.disconnected)
          .at(-1);
        if (record === undefined) throw new Error('no host observer');
        return record.callback;
      };

      shift(40);
      hostObserver()([], {} as ResizeObserver);
      await vi.waitFor(() => {
        expect(card.style.top, 'the host observer re-measures the rail card').toBe('40px');
      });

      shift(140);
      hostObserver()([], {} as ResizeObserver);
      await vi.waitFor(() => {
        expect(card.style.top, 'a further in-place shift re-measures again').toBe('140px');
      });

      const root = shadowRoot();
      shift(220);
      root.dispatchEvent(new Event('load'));
      await vi.waitFor(() => {
        expect(card.style.top, 'a shadow-root load re-measures the rail card').toBe('220px');
      });

      const measured = vi.fn(() => domRect(220, 0, 100, 20));
      Object.defineProperty(target, 'getBoundingClientRect', {
        configurable: true,
        value: measured,
      });
      if (app !== null) await unmount(app);
      app = null;
      const hostRecords = observers.filter((entry) => entry.target === host);
      expect(hostRecords.length, 'the host observer existed').toBeGreaterThan(0);
      expect(
        hostRecords.every((entry) => entry.disconnected),
        'the host observer disconnects on teardown',
      ).toBe(true);
      measured.mockClear();
      root.dispatchEvent(new Event('load'));
      await new Promise<void>((resolve) => {
        if (typeof requestAnimationFrame === 'function') requestAnimationFrame(() => resolve());
        else resolve();
      });
      expect(
        measured,
        'a shadow-root load after teardown does not re-measure',
      ).not.toHaveBeenCalled();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('an open narrow panel owns Escape over a take on the seat', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    const page = mountHtml(SAMPLE_HTML, {
      threads: [htmlThread('t1', anchor, { line: 2 })],
      dictation: true,
    });
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    const control = commentsControl();
    control?.click();
    flushSync();
    expect(document.querySelector('.doc-html-panel'), 'precondition: panel open').not.toBeNull();

    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    flushSync();
    const sent = JSON.stringify(page.sent);
    expect(
      document.querySelector('.doc-html-panel'),
      'the modal panel closed on Escape',
    ).toBeNull();
    expect(sent, 'the take behind the modal was not cancelled').not.toContain('dictate_stop');
  });

  it("an edit box's settings popover inside the narrow panel owns Escape before the panel", () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    addDraft(docScope(HTML_PATH), {
      id: 'draft-escape',
      line: 2,
      text: 'a narrow draft',
      context: [anchor.quote],
      html: anchor,
    });
    mountHtml(SAMPLE_HTML, { dictation: true });
    commentsControl()?.click();
    flushSync();
    const panel = document.querySelector<HTMLElement>('.doc-html-panel');
    expect(panel, 'precondition: panel open').not.toBeNull();
    const edit = [
      ...document.querySelectorAll<HTMLButtonElement>('.doc-html-panel .doc-html-card .rv-a'),
    ].find((button) => button.textContent?.trim() === 'edit');
    if (edit === undefined) throw new Error('the draft drew no edit act');
    edit.click();
    flushSync();
    const mic = document.querySelector<HTMLButtonElement>('.doc-editbox .mic');
    if (mic === null) throw new Error('the edit box drew no mic');
    mic.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', shiftKey: true, bubbles: true }),
    );
    flushSync();
    expect(
      document.querySelector('.doc-editbox .pop'),
      'precondition: dictation settings open',
    ).not.toBeNull();
    // Move focus away from the box so the return is the handler's own.
    panel?.focus();

    const press = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(press);
    flushSync();
    expect(press.defaultPrevented, 'the open settings popover consumes the Escape').toBe(true);
    expect(document.querySelector('.doc-html-panel'), 'the narrow panel stays open').not.toBeNull();
    expect(
      document.querySelector('.doc-editbox .pop'),
      'the edit box settings popover closed',
    ).toBeNull();
    expect(document.activeElement, 'and the caret returns to the edit box').toBe(
      document.querySelector('.doc-editbox .rv-txarea'),
    );
  });

  it('orders Escape through the composer popover, the composer and then the narrow sheet', () => {
    const back = vi.spyOn(window.history, 'back').mockImplementation(() => {});
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    const page = mountHtml(SAMPLE_HTML, {
      threads: [htmlThread('t1', anchor, { line: 2 })],
      dictation: true,
    });
    push(dictateSeat(DICTATE_TAKE));
    flushSync();
    const door = document.querySelector<HTMLButtonElement>(
      '.doc-html-add[aria-label="comment on Pricing · p"]',
    );
    if (door === null) throw new Error('the + door did not draw');
    door.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-panel'),
      'precondition: the sheet opened',
    ).not.toBeNull();
    const mic = document.querySelector<HTMLButtonElement>('.doc-html-compose .mic');
    if (mic === null) throw new Error('the HTML composer drew no mic');
    mic.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', shiftKey: true, bubbles: true }),
    );
    flushSync();
    expect(
      document.querySelector('.doc-html-compose .pop'),
      'precondition: dictation settings open',
    ).not.toBeNull();
    const target = shadowRoot().querySelector('p');
    expect(
      target?.hasAttribute('data-forge-active'),
      'precondition: the composer marks its target',
    ).toBe(true);

    const first = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(first);
    flushSync();
    expect(first.defaultPrevented, 'the settings popover consumes the first Escape').toBe(true);
    expect(document.querySelector('.doc-html-compose .pop'), 'the popover closed').toBeNull();
    expect(document.querySelector('.doc-html-compose'), 'the composer stays open').not.toBeNull();
    expect(document.querySelector('.doc-html-panel'), 'the sheet stays open').not.toBeNull();
    expect(JSON.stringify(page.sent), 'the take on the seat was not stopped').not.toContain(
      'dictate_stop',
    );

    const second = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(second);
    flushSync();
    expect(second.defaultPrevented, 'the composer consumes the next Escape').toBe(true);
    expect(document.querySelector('.doc-html-compose'), 'the composer closed').toBeNull();
    expect(
      document.querySelector('.doc-html-panel'),
      'the sheet stays open on its list',
    ).not.toBeNull();
    expect(target?.hasAttribute('data-forge-active'), 'the composer mark cleared').toBe(false);
    expect(JSON.stringify(page.sent), 'the take was still not stopped').not.toContain(
      'dictate_stop',
    );

    window.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', repeat: true, bubbles: true }),
    );
    flushSync();
    expect(
      document.querySelector('.doc-html-panel'),
      'a held repeat leaves the sheet open',
    ).not.toBeNull();
    expect(back, 'and steps no history').not.toHaveBeenCalled();

    const third = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(third);
    flushSync();
    expect(third.defaultPrevented, 'the sheet consumes the third Escape').toBe(true);
    expect(document.querySelector('.doc-html-panel'), 'the sheet closed').toBeNull();
    expect(back, 'through the panel history entry').toHaveBeenCalledTimes(1);
    expect(JSON.stringify(page.sent), 'the take was never cancelled').not.toContain('dictate_stop');
  });

  it('closes the composer and clears its mark before the sheet on Escape', async () => {
    const cases: { name: string; wide: boolean; take?: boolean }[] = [
      { name: 'wide overlay', wide: true, take: true },
      { name: 'narrow sheet', wide: false },
    ];
    for (const c of cases) {
      if (app !== null) {
        await unmount(app);
      }
      app = null;
      document.body.innerHTML = '';
      history.replaceState(null, '', location.href);
      const back = vi.spyOn(window.history, 'back').mockImplementation(() => {});
      try {
        Object.defineProperty(window, 'innerWidth', {
          configurable: true,
          writable: true,
          value: c.wide ? 1600 : 1024,
        });
        const page = mountHtml(SAMPLE_HTML, { wide: c.wide, dictation: c.take === true });
        const target = shadowRoot().querySelector('p');
        const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
        if (target === null || door === null) throw new Error(`${c.name}: no target or marker`);
        if (c.take === true) {
          push(dictateSeat(DICTATE_IDLE));
          flushSync();
          push(dictateSeat(DICTATE_TAKE));
          flushSync();
        }
        door.click();
        flushSync();
        expect(
          target.hasAttribute('data-forge-active'),
          `${c.name}: the open composer marks its target`,
        ).toBe(true);
        if (!c.wide) {
          expect(document.querySelector('.doc-html-panel'), `${c.name}: sheet open`).not.toBeNull();
        }

        const escape = (): KeyboardEvent => {
          const event = new KeyboardEvent('keydown', {
            key: 'Escape',
            bubbles: true,
            cancelable: true,
          });
          window.dispatchEvent(event);
          flushSync();
          return event;
        };

        if (c.take === true) {
          const held = escape();
          expect(held.defaultPrevented, `${c.name}: the seat's take claims the first Escape`).toBe(
            true,
          );
          expect(page.sent, `${c.name}: the take on the seat is stopped`).toContainEqual({
            dictate_stop: { key: SLOT, submit: false },
          });
          expect(
            document.querySelector('.doc-html-compose'),
            `${c.name}: the composer stays open`,
          ).not.toBeNull();
          expect(target.hasAttribute('data-forge-active'), `${c.name}: the mark stays`).toBe(true);
          // The server ended the stopped take before the next Escape.
          push(dictateSeat(DICTATE_IDLE));
          flushSync();
        }

        const first = escape();
        expect(first.defaultPrevented, `${c.name}: Escape is claimed`).toBe(true);
        expect(
          document.querySelector('.doc-html-compose'),
          `${c.name}: composer closed`,
        ).toBeNull();
        expect(target.hasAttribute('data-forge-active'), `${c.name}: mark cleared`).toBe(false);
        expect(document.activeElement, `${c.name}: focus returns to the marker`).toBe(door);
        if (!c.wide) {
          expect(
            document.querySelector('.doc-html-panel'),
            `${c.name}: the sheet stays open on its list`,
          ).not.toBeNull();
          const second = escape();
          expect(second.defaultPrevented, `${c.name}: the next Escape owns the sheet`).toBe(true);
          expect(
            document.querySelector('.doc-html-panel'),
            `${c.name}: second Escape closes the sheet`,
          ).toBeNull();
          expect(back, `${c.name}: the sheet steps back`).toHaveBeenCalledTimes(1);
        }
      } finally {
        back.mockRestore();
      }
    }
  });

  it("keeps the wide composer open while the deck's feedback settings own Escape", () => {
    mountHtml(SAMPLE_HTML, { handoff: 'h-1', dictation: true, wide: true });
    push(dictateSeat(DICTATE_IDLE));
    flushSync();
    const target = shadowRoot().querySelector('p');
    const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
    if (target === null || door === null) throw new Error('no target or marker');
    door.click();
    flushSync();
    expect(
      document.querySelector('.doc-html-overlay > .doc-html-compose'),
      'precondition: the wide composer is open',
    ).not.toBeNull();

    const deckMic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
    if (deckMic === null) throw new Error('the deck drew no mic');
    deckMic.dispatchEvent(
      new KeyboardEvent('keydown', {
        key: 'Enter',
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    flushSync();
    expect(
      document.querySelector('.hf-ask .pop'),
      'precondition: deck settings open',
    ).not.toBeNull();

    const first = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(first);
    flushSync();
    expect(first.defaultPrevented, 'the feedback settings panel claims Escape').toBe(true);
    expect(document.querySelector('.hf-ask .pop'), 'the settings panel closed').toBeNull();
    expect(
      document.activeElement,
      'the caret returns to the feedback box, not the block composer',
    ).toBe(document.querySelector('.hf-ask textarea'));
    expect(
      document.querySelector('.doc-html-overlay > .doc-html-compose'),
      'the wide composer stays open',
    ).not.toBeNull();
    expect(target.hasAttribute('data-forge-active'), 'the target stays marked').toBe(true);

    const second = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(second);
    flushSync();
    expect(second.defaultPrevented, 'the next Escape closes the composer').toBe(true);
    expect(
      document.querySelector('.doc-html-overlay > .doc-html-compose'),
      'the wide composer closes',
    ).toBeNull();
    expect(target.hasAttribute('data-forge-active'), 'the mark clears').toBe(false);
  });

  it('cancels a take the open composer owns on Escape before closing the composer', async () => {
    const cases: { name: string; wide: boolean }[] = [
      { name: 'wide overlay', wide: true },
      { name: 'narrow sheet', wide: false },
    ];
    for (const c of cases) {
      if (app !== null) {
        await unmount(app);
      }
      app = null;
      document.body.innerHTML = '';
      history.replaceState(null, '', location.href);
      const back = vi.spyOn(window.history, 'back').mockImplementation(() => {});
      try {
        Object.defineProperty(window, 'innerWidth', {
          configurable: true,
          writable: true,
          value: c.wide ? 1600 : 1024,
        });
        const page = mountHtml(SAMPLE_HTML, { dictation: true, wide: c.wide });
        push(dictateSeat(DICTATE_IDLE));
        flushSync();
        const target = shadowRoot().querySelector('p');
        const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
        if (target === null || door === null) throw new Error(`${c.name}: no target or marker`);
        door.click();
        flushSync();
        const mic = document.querySelector<HTMLButtonElement>('.doc-html-compose .mic');
        if (mic === null) throw new Error(`${c.name}: the composer drew no mic`);
        mic.click();
        await vi.waitFor(
          () => {
            expect(
              document.querySelector('.doc-html-compose .takeline'),
              `${c.name}: the take's bar takes the composer's line`,
            ).not.toBeNull();
          },
          { timeout: 2000 },
        );
        push(dictateSeat(DICTATE_TAKE));
        flushSync();

        const first = new KeyboardEvent('keydown', {
          key: 'Escape',
          bubbles: true,
          cancelable: true,
        });
        window.dispatchEvent(first);
        flushSync();
        expect(first.defaultPrevented, `${c.name}: the first Escape is claimed`).toBe(true);
        expect(page.sent, `${c.name}: the open composer's take is cancelled`).toContainEqual({
          dictate_stop: { key: SLOT, submit: false },
        });
        expect(
          document.querySelector('.doc-html-compose'),
          `${c.name}: the composer stays open`,
        ).not.toBeNull();
        expect(target.hasAttribute('data-forge-active'), `${c.name}: the mark stays`).toBe(true);
        if (!c.wide) {
          expect(
            document.querySelector('.doc-html-panel'),
            `${c.name}: the sheet stays open`,
          ).not.toBeNull();
        }

        // The server ended the stopped take before the next Escape.
        push(dictateSeat(DICTATE_IDLE));
        flushSync();
        const second = new KeyboardEvent('keydown', {
          key: 'Escape',
          bubbles: true,
          cancelable: true,
        });
        window.dispatchEvent(second);
        flushSync();
        expect(second.defaultPrevented, `${c.name}: the next Escape claims the composer`).toBe(
          true,
        );
        expect(
          document.querySelector('.doc-html-compose'),
          `${c.name}: the composer closed on the second Escape`,
        ).toBeNull();
        expect(target.hasAttribute('data-forge-active'), `${c.name}: the mark cleared`).toBe(false);
        if (!c.wide) {
          expect(
            document.querySelector('.doc-html-panel'),
            `${c.name}: the sheet stays open on its list`,
          ).not.toBeNull();
        }
      } finally {
        back.mockRestore();
      }
    }
  });

  /** **Escape keys the take to the open composer's own box, not to a
   *  feedback or edit take that merely shares its target.** A deck feedback
   *  take started while the narrow HTML sheet composer is open does not
   *  belong to the composer: Escape closes the composer and leaves the take
   *  running. */
  it('closes the narrow sheet composer on Escape while a deck feedback take runs', async () => {
    const back = vi.spyOn(window.history, 'back').mockImplementation(() => {});
    try {
      const page = mountHtml(SAMPLE_HTML, { handoff: 'h-1', dictation: true });
      push(dictateSeat(DICTATE_IDLE));
      flushSync();
      const door = document.querySelector<HTMLButtonElement>('.doc-html-add[data-ordinal="2"]');
      if (door === null) throw new Error('no marker on the pricing block');
      door.click();
      flushSync();
      expect(
        document.querySelector('.doc-html-panel .doc-html-compose'),
        'precondition: the sheet composer is open',
      ).not.toBeNull();

      const deckMic = document.querySelector<HTMLButtonElement>('.hf-ask .mic');
      if (deckMic === null) throw new Error('the deck drew no mic');
      deckMic.click();
      await vi.waitFor(
        () => {
          expect(document.querySelector('.hf-ask .tc'), "the deck's take card").not.toBeNull();
        },
        { timeout: 2000 },
      );
      push(dictateSeat(DICTATE_TAKE));
      flushSync();
      const before = page.sent.length;

      const escape = new KeyboardEvent('keydown', {
        key: 'Escape',
        bubbles: true,
        cancelable: true,
      });
      window.dispatchEvent(escape);
      flushSync();
      expect(escape.defaultPrevented, 'the sheet composer claims Escape').toBe(true);
      expect(
        document.querySelector('.doc-html-panel .doc-html-compose'),
        'the sheet composer closed',
      ).toBeNull();
      expect(page.sent.slice(before), 'the deck take was left running').toEqual([]);
      expect(
        document.querySelector('.hf-ask .tc'),
        "the deck's take card stays drawn",
      ).not.toBeNull();
      expect(
        document.querySelector('.doc-html-panel'),
        'the sheet stays open on its list',
      ).not.toBeNull();
    } finally {
      back.mockRestore();
    }
  });

  it('strips file prompt keys from the panel history entry', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    history.replaceState({ base: true, forgeFilePrompt: true, forgeFilePromptToken: 4 }, '');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });
    commentsControl()?.click();
    flushSync();
    const state = history.state as Record<string, unknown>;
    expect(state['base'], 'base state kept').toBe(true);
    expect(state['docPanel'], 'panel entry pushed').toBe(true);
    expect(state, 'prompt flag carried').not.toHaveProperty('forgeFilePrompt');
    expect(state, 'prompt token carried').not.toHaveProperty('forgeFilePromptToken');
  });

  it('keeps the narrow panel open on a popstate landing on its own entry', () => {
    const anchor = anchorFor('pricing-model', 'The model bills per seat.', 'Pricing · p');
    mountHtml(SAMPLE_HTML, { threads: [htmlThread('t1', anchor, { line: 2 })] });
    const control = commentsControl();
    control?.click();
    flushSync();
    const panelState = history.state as Record<string, unknown>;
    expect(panelState['docPanel'], 'precondition: panel entry').toBe(true);
    expect(
      typeof panelState['docPanelToken'],
      'precondition: the entry carries this open real token',
    ).toBe('string');
    // A nested overlay closing returns to the panel entry and fires popstate
    // with the panel's own state still current; the panel must stay.
    window.dispatchEvent(new PopStateEvent('popstate'));
    flushSync();
    expect(
      document.querySelector('.doc-html-panel'),
      'a pop landing on the panel entry closed the panel',
    ).not.toBeNull();
  });
});
