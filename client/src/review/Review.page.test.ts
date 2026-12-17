// @vitest-environment jsdom
/**
 * The review page's own take: the words a landed take leaves go into the box
 * that began it, and the bar takes that box's line while it runs.
 *
 * **The seat's read is mocked**, because what this file is about is the page's
 * half of the bargain - which box a landing belongs to - and not the
 * subscription that carries the record, which `session/live.test.ts` covers
 * over a real socket. The record the page folds is driven straight into it.
 */

import { flushSync, mount, unmount } from 'svelte';
import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const mic = vi.hoisted(() => {
  /** The frame sink the live take attached, so a case can feed it frames. */
  const held: { onFrame: ((bytes: Uint8Array) => void) | null } = { onFrame: null };
  return {
    held,
    open: (): Promise<unknown> =>
      Promise.resolve({
        get onFrame(): ((bytes: Uint8Array) => void) | null {
          return held.onFrame;
        },
        set onFrame(fn: ((bytes: Uint8Array) => void) | null) {
          held.onFrame = fn;
        },
        resolved: undefined,
        flush: () => null,
        flushWorklet: () => undefined,
        stop: () => undefined,
      }),
  };
});

vi.mock('../composer/mic', () => ({
  Microphone: { open: mic.open },
  inputs: vi.fn((): Promise<unknown[]> => Promise.resolve([])),
  inputLine: (): string => 'the inputs could not be listed \u{b7} try again',
  micSilence: (): Promise<null> => Promise.resolve(null),
  silenceCause: (): null => null,
}));

import { SILENT_NOTICE_MS } from '../composer/dictate.svelte';

const viewer = vi.hoisted(() => ({ built: [] as string[] }));

vi.mock('@git-diff-view/core', () => ({
  // The viewer's own model, stood in for the way the component is: what a
  // test reads is the diff TEXT each build was handed, which is where an
  // opened gap either reached the viewer or did not.
  DiffFile: class {
    constructor(...args: unknown[]) {
      const hunks = args[4];
      viewer.built.push(Array.isArray(hunks) ? hunks.join('') : '');
    }
  },
}));

vi.mock('@git-diff-view/svelte', async () => {
  const { default: Viewer } = await import('./testing/Viewer.svelte');
  return { DiffView: Viewer, DiffModeEnum: { Split: 3, Unified: 4 } };
});

/** The seat's read, as the page subscribes it: real enough to carry a record
 *  in, which is all this file needs of the one the socket serves. */
const seat = vi.hoisted(() => ({
  listeners: new Set<(read: unknown) => void>(),
  /** Every `watchSession` this page made, with the seat and intent it named. */
  watched: [] as { slot: unknown; options: { review?: boolean } | undefined }[],
  /** Every `clearReview`, which is the page letting its read go. */
  cleared: [] as unknown[],
  rereads: [] as { review?: boolean }[],
  /** Every ask with the seat it named, so a case can tell which seat read. */
  asked: [] as { slot: unknown; options: { review?: boolean } }[],
}));

vi.mock('../session/live', () => ({
  watchSession: (
    _connection: unknown,
    slot: unknown,
    _answering: boolean,
    options?: { review?: boolean },
  ) => {
    seat.watched.push({ slot, options });
    return {
      subscribe: (fn: (read: unknown) => void) => {
        seat.listeners.add(fn);
        // A store hands its value over on subscribe: a page handed another
        // seat starts from nothing until that seat's own record lands.
        fn({ wire: null, refused: null, review: false });
        return () => {
          seat.listeners.delete(fn);
        };
      },
      hold: () => () => {},
    };
  },
  clearReview: (_connection: unknown, slot: unknown) => {
    seat.cleared.push(slot);
  },
  rereadSeat: (_connection: unknown, slot: unknown, options?: { review?: boolean }) => {
    seat.rereads.push(options ?? {});
    seat.asked.push({ slot, options: options ?? {} });
  },
}));

/** Hand the page the record it would have folded out of a frame. */
function push(read: unknown): void {
  for (const fn of [...seat.listeners]) fn(read);
}

import { installResizeObserver } from '../chat/testing/viewport';
import { TAP_MS } from '../composer/dictate-key';
import { TRUNCATED } from '../composer/view';
import { fileIcon, folderIcon } from '../files/icons';
import { currentRoute } from '../routes';
import type { Connection } from '../socket';
import type { SessionRecord } from '../session/wire';
import type { SessionSlot } from '../wire/types';
import Review from './Review.svelte';
import SlotHarness from './testing/SlotHarness.svelte';
import { anchorHash } from './write';

const SLOT: SessionSlot = { org: 'Busytools', project: 'forge', label: 'orchestrator' };
const SLOT_B: SessionSlot = { org: 'Busytools', project: 'forge', label: 'review-slice' };

/** One file with one line, which the comment box's door is drawn on. */
const DIFF = {
  state: 'populated',
  files: [
    {
      path: 'src/a.rs',
      oldPath: null,
      status: 'modified',
      binary: false,
      submodule: false,
      truncated: false,
      hunks: [
        {
          oldStart: 1,
          oldCount: 1,
          newStart: 1,
          newCount: 1,
          lines: [{ kind: 'context', text: 'one', oldLine: 1, newLine: 1 }],
        },
      ],
    },
  ],
};

/** Two hunks round the stood-in viewer's two carried lines (1 and 4): the
 *  gap between them hides lines 2 and 3. */
const TWO_HUNKS = {
  state: 'populated',
  files: [
    {
      path: 'src/a.rs',
      oldPath: null,
      status: 'modified',
      binary: false,
      submodule: false,
      truncated: false,
      hunks: [
        {
          oldStart: 1,
          oldCount: 1,
          newStart: 1,
          newCount: 1,
          lines: [{ kind: 'context', text: 'one', oldLine: 1, newLine: 1 }],
        },
        {
          oldStart: 4,
          oldCount: 1,
          newStart: 4,
          newCount: 1,
          lines: [{ kind: 'context', text: 'four', oldLine: 4, newLine: 4 }],
        },
      ],
    },
  ],
};

/** The file's whole content, as the read would answer it. */
const LINES = ['one', 'two', 'three', 'four'];

/** Two hunks far apart, at the stood-in viewer's first and last rows: the gap
 *  between them (lines 2..29) is longer than one press fills, and the file
 *  goes on past the last hunk (31..40), which is the row-of-its-own gap. */
const BIG_GAP = {
  state: 'populated',
  files: [
    {
      path: 'src/a.rs',
      oldPath: null,
      status: 'modified',
      binary: false,
      submodule: false,
      truncated: false,
      hunks: [
        {
          oldStart: 1,
          oldCount: 1,
          newStart: 1,
          newCount: 1,
          lines: [{ kind: 'context', text: 'l1', oldLine: 1, newLine: 1 }],
        },
        {
          oldStart: 30,
          oldCount: 1,
          newStart: 30,
          newCount: 1,
          lines: [{ kind: 'context', text: 'l30', oldLine: 30, newLine: 30 }],
        },
      ],
    },
  ],
};

/** That file's whole content: forty lines, ten past its last hunk. */
const BIG_LINES = Array.from({ length: 40 }, (_, i) => `l${i + 1}`);

let app: Record<string, unknown> | null = null;
let frames: FrameRequestCallback[] = [];
/** The scrolls the page asked for, as the element and the options it named.
 *  `options` is spelled as accepting `undefined` because a call may omit it,
 *  and the repo's `exactOptionalPropertyTypes` reads an explicit one
 *  differently from an absent key. */
let scrolled: { el: Element; options: ScrollIntoViewOptions | undefined }[] = [];

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
  frames = [];
  vi.restoreAllMocks();
  vi.useRealTimers();
});

beforeEach(() => {
  installResizeObserver();
  // jsdom performs no layout: scrollIntoView is a browser call the jump and
  // the comment stepper make, so it is stood in for the way the board and
  // the chat's own reveal stand it in - recording what was scrolled and how,
  // because where a step lands is the step's whole point.
  Object.defineProperty(Element.prototype, 'scrollIntoView', {
    configurable: true,
    value: function (this: Element, options?: ScrollIntoViewOptions) {
      scrolled.push({ el: this, options });
    },
  });
  (globalThis as { matchMedia?: unknown }).matchMedia = () => ({
    matches: true,
    addEventListener: () => {},
    removeEventListener: () => {},
  });
  vi.spyOn(globalThis, 'requestAnimationFrame').mockImplementation((frame) => {
    frames.push(frame);
    return frames.length;
  });
});

/** Run the frames the page asked for, and the effects their mounts scheduled. */
function paint(): void {
  const asked = frames;
  frames = [];
  for (const frame of asked) frame(0);
  flushSync();
}

/** The work a mount leaves for later: the viewer's mocked import landing, and
 *  the reconciler's frames. */
async function settle(until: () => boolean): Promise<void> {
  for (let round = 0; round < 60; round += 1) {
    await new Promise((resolve) => setTimeout(resolve, 0));
    flushSync();
    paint();
    if (until()) return;
  }
  throw new Error(
    `the page never drew what the test waited for: ${document.body.innerHTML.slice(0, 4000)}`,
  );
}

/** One thread, placed on the diff's single line. */
const THREAD = {
  id: 't1',
  anchor: {
    path: 'src/a.rs',
    side: 'new',
    line: 1,
    content_hash: '1',
    context: ['one'],
    base_ref: 'main',
  },
  comments: [{ author: { kind: 'user' }, text: 'the opening', at: 'x', review_id: null }],
  status: 'open',
  created_at: 'x',
  updated_at: 'x',
  commit: null,
  resolution: { state: 'placed', line: 1, moved_from: null },
};

/** The seat's record, as the page reads it - only the fields it reads are real. */
function record(
  composer: unknown,
  threads: unknown[] = [],
  reviews: unknown[] = [],
  diff: unknown = DIFF,
  commits: { sha: string; subject: string; time?: number }[] = [],
  total = commits.length,
  base: unknown = null,
  defaultBranch = 'main',
  /** What the seat's watch last measured for the base (the row's `base`). */
  watchBase: unknown = null,
  /** Why the base fetch did not run, in git's own words. */
  baseError: unknown = null,
  /** Why the watch's own refresh could not run, beside the row's `base`. */
  watchBaseError: unknown = null,
): SessionRecord {
  return {
    slot: SLOT,
    composer,
    work: { branch: 'b', dirt: 'clean' },
    git: {
      defaultBranch,
      base: watchBase,
      baseError: watchBaseError,
      ahead:
        commits.length === 0 && total === 0
          ? null
          : { commit_count: total, count: total, commits, stats: null },
    },
    diff: { branchAhead: diff, base, baseError },
    reviews: {
      threads: { outcome: 'read', value: threads },
      reviews: { outcome: 'read', value: reviews },
    },
  } as unknown as SessionRecord;
}

/** The seat's composer, with nothing in flight - the state before a take. */
const IDLE = {
  take: null,
  notice: null,
  machine: null,
  signIn: null,
  bind: 'right_cmd',
  mode: 'auto',
};

/** The take the record shows once the server has registered the page's own. */
const TAKE = {
  ...IDLE,
  take: {
    phase: 'recording',
    levels: [],
    peakDb: -50,
    progress: { done: 0, total: null },
    elapsedMs: 1200,
    floorDb: -50,
  },
};

/** The words the record holds once the take landed. */
const LANDED = {
  ...TAKE,
  take: null,
  notice: { kind: 'landed', text: 'this read is the whole input', truncated: false, generation: 1 },
};

/** A second take's landing, with words of its own - or the same ones again. */
const landedAgain = (text: string, generation: number): unknown => ({
  ...TAKE,
  take: null,
  notice: { kind: 'landed', text, truncated: false, generation },
});

/** One filed round, so the conversation half draws its thread and its reply. */
const ROUND = { id: 'r1', number: 1, summary: null, created_at: 'x' };

/** A second thread on the same line, for the box-moves-mid-take case. */
const SECOND = { ...THREAD, id: 't2' };

/** The record while the server transcribes a take the page let go. */
const TRANSCRIBING = { ...TAKE, take: { ...TAKE.take, phase: 'transcribing' } };

/** The thread as a round carries it: its opening turn belongs to ROUND. */
const HELD_THREAD = {
  ...THREAD,
  comments: [{ ...THREAD.comments[0], review_id: 'r1' }],
};

/** The commands the page dispatched, cleared at each draw, so a test can
 *  read what a take's start or its end put on the wire. */
let sent: unknown[] = [];
/** The file-content asks the canvas sent, and the listeners a test answers
 *  them through. */
let asked: { path: string; sha: string | null }[] = [];
const hearers = new Set<(message: unknown) => void>();
const statusHearers = new Set<(next: 'open' | 'closed' | 'connecting') => void>();

/** Hand the page the frame the server would have sent. */
function pushMessage(message: unknown): void {
  for (const hear of [...hearers]) hear(message);
}

/** The socket's own state, as the page would hear it move. */
function pushStatus(next: 'open' | 'closed' | 'connecting'): void {
  for (const hear of [...statusHearers]) hear(next);
  flushSync();
}

function connection(): Connection {
  return {
    settings: () => null,
    dispatch: (command?: unknown) => {
      sent.push(command);
      // A dispatch's answer, from the few writes that read one: the seal
      // reads a round back (inert for every other command).
      return { id: 'r9', number: 4, summary: null, created_at: '2026-01-01T00:00:00Z' };
    },
    refresh: () => undefined,
    commitDiff: () => undefined,
    fileContent: (_session: unknown, path: string, sha: string | null) => {
      asked.push({ path, sha });
      return true;
    },
    status: () => 'open',
    // The take's frames ride the same socket; a case that feeds the
    // microphone drives the ring with them.
    frame: (_bytes: Uint8Array) => true,
    // A real listener, so a test can move the socket's state: the reconnect
    // path (an ask that never landed is asked again) is a state transition
    // and nothing else can drive it.
    onStatus: (fn: (next: 'open' | 'closed' | 'connecting') => void) => {
      statusHearers.add(fn);
      return () => {
        statusHearers.delete(fn);
      };
    },
    onMessage: (fn: (message: unknown) => void) => {
      hearers.add(fn);
      return () => {
        hearers.delete(fn);
      };
    },
  } as unknown as Connection;
}

/** The page over a seat whose record the test drives, drawn to the point its
 *  diff's own doors are on screen. */
async function draw(
  threads: unknown[] = [],
  reviews: unknown[] = [],
  dictation = true,
  diff: unknown = DIFF,
  commits: { sha: string; subject: string; time?: number }[] = [],
  total = commits.length,
  base: unknown = null,
  defaultBranch = 'main',
  /** Whether the record pushed is the page's own (review-scoped) read. */
  review = true,
  /** What the seat's watch last measured for the base (the row's `base`). */
  watchBase: unknown = null,
  /** Why the base fetch did not run, in git's own words. */
  baseError: unknown = null,
  /** Why the watch's own refresh could not run, beside the row's `base`. */
  watchBaseError: unknown = null,
): Promise<void> {
  sent = [];
  asked = [];
  hearers.clear();
  statusHearers.clear();
  viewer.built = [];
  scrolled = [];
  seat.rereads = [];
  seat.asked = [];
  seat.watched = [];
  seat.cleared = [];
  app = mount(Review, {
    target: document.body,
    props: { connection: connection(), slot: SLOT, dictation },
  });
  flushSync();
  push({
    wire: record(
      IDLE,
      threads,
      reviews,
      diff,
      commits,
      total,
      base,
      defaultBranch,
      watchBase,
      baseError,
      watchBaseError,
    ),
    refused: null,
    review,
  });
  // Unified, in which each row carries one number cell: the stood-in viewer
  // draws that shape, and the doors hang off the lines' own rows.
  await settle(() => {
    const button = [...document.querySelectorAll<HTMLButtonElement>('.rv-mode button')].find(
      (held) => held.textContent?.trim() === 'unified',
    );
    if (button === undefined) return false;
    if (!button.classList.contains('on')) {
      button.click();
      return false;
    }
    return document.querySelector('button.rv-add') !== null;
  });
}

/** Open the comment box on the diff's one line. */
async function openComment(): Promise<void> {
  const door = document.querySelector<HTMLButtonElement>('button.rv-add');
  if (door === null) throw new Error('the canvas drew no door to comment from');
  door.click();
  await settle(() => document.querySelector('.rv-thread.comment') !== null);
}

/** The conversation half, where the round's summary box lives. */
async function openConversation(): Promise<void> {
  const tabButton = [...document.querySelectorAll<HTMLButtonElement>('.rv-tabs > button')].find(
    (button) => button.textContent?.trim() === 'Conversation',
  );
  if (tabButton === undefined) throw new Error('the page drew no Conversation tab');
  tabButton.click();
  await settle(() => document.querySelector('.rv-finishstack') !== null);
}

/** The reply box under the diff's thread, opened by its own respond. */
async function openReply(): Promise<void> {
  await settle(() => document.querySelector('tr.rv-insert') !== null);
  const respond = [...document.querySelectorAll<HTMLButtonElement>('tr.rv-insert button')].find(
    (button) => button.textContent?.trim() === 'respond',
  );
  if (respond === undefined) throw new Error('the thread card drew no respond');
  respond.click();
  await settle(() => document.querySelector('.rv-reply') !== null);
}

/** Press one of the diff half's own buttons, and let the press settle. */
function press(where: 'previous comment' | 'next comment' | 'previous scope' | 'next scope'): void {
  const button = document.querySelector<HTMLButtonElement>(`.rv-step-btn[aria-label="${where}"]`);
  if (button === null) throw new Error(`the page drew no ${where} button`);
  button.click();
  flushSync();
}

function micIn(where: string): HTMLButtonElement {
  const found = document.querySelector<HTMLButtonElement>(`${where} .mic`);
  if (found === null) throw new Error(`${where} drew no mic`);
  return found;
}

/**
 * Let a take's start settle: opening the microphone is a promise, and the
 * command goes once it resolves.
 */
async function opened(): Promise<void> {
  for (let turn = 0; turn < 4; turn += 1) await Promise.resolve();
  flushSync();
}

/** The commands dispatched so far, as one string a failure message can carry. */
function wire(): string {
  return sent.map((command) => JSON.stringify(command)).join(' ');
}

/** The page's take, from a box's mic to its landing, and the words it left. */
async function dictateInto(
  where: string,
  threads: unknown[] = [],
  reviews: unknown[] = [],
): Promise<void> {
  micIn(where).click();
  await vi.waitFor(
    () => {
      expect(
        document.querySelector(`${where} .takeline`),
        "the bar takes the box's line",
      ).not.toBeNull();
    },
    { timeout: 2000 },
  );
  // The server registers the take where the record can see it, and then the
  // release lands the words - the order the frames really arrive in.
  push({ wire: record(TAKE, threads, reviews), refused: null });
  flushSync();
  push({ wire: record(LANDED, threads, reviews), refused: null });
  // The reader's release: the take ends, the bar goes with it, and the box
  // draws the words that landed in it. The release drains the capture on real
  // timers (#2159), so this waits in real time rather than in frames.
  micIn(where).click();
  await vi.waitFor(
    () => {
      expect(document.querySelector(`${where} .takeline`), 'the bar goes with the take').toBeNull();
    },
    { timeout: 2000 },
  );
}

describe('a landing', () => {
  it('goes into the comment box that began the take', async () => {
    await draw();
    await openComment();
    await dictateInto('.rv-thread.comment');

    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-thread.comment .rv-txarea')?.value,
      "the take's words, at the end of the box that began it",
    ).toBe('this read is the whole input');
  });

  it('goes into the reply box that began the take, and nowhere else', async () => {
    await draw([THREAD]);
    await openComment();
    await openReply();

    // The reply box's own mic: the comment box is open beside it, which is
    // what makes the routing visible - the words must go where the reader
    // pressed, not into the box that merely happens to be on screen.
    await dictateInto('.rv-reply', [THREAD]);

    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-reply .rv-txarea')?.value,
      'the reply box, where the mic was pressed',
    ).toBe('this read is the whole input');
    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-thread.comment .rv-txarea')?.value,
      'and nothing in the box that did not begin it',
    ).toBe('');
  });

  it('goes into the round summary that began the take', async () => {
    await draw();
    await openConversation();

    await dictateInto('.rv-finishstack');

    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-finishstack .rv-txarea')?.value,
      'the round summary, where the mic was pressed',
    ).toBe('this read is the whole input');
  });

  /**
   * **A quick take the record never showed still lands.** The record a page
   * reads is written once per painted frame, so a press and a release can fold
   * into one write with no take in it at all: the arm is the press's own, and
   * the words land in the box that began the take all the same (the composer's
   * own quick-release case, the maintainer, 2026-10-15).
   */
  it('lands a take the record never showed, after a quick release', async () => {
    await draw();
    await openComment();

    micIn('.rv-thread.comment').click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.rv-thread.comment .takeline'),
          "the bar takes the box's line",
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );

    // The words land with the record never having shown a take: only the
    // press knows this take exists on the page's side.
    push({ wire: record(LANDED), refused: null });
    flushSync();

    // The release, and the box draws the words.
    micIn('.rv-thread.comment').click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.rv-thread.comment .takeline'), 'the bar goes').toBeNull();
      },
      { timeout: 2000 },
    );

    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-thread.comment .rv-txarea')?.value,
      'the words of a take the record never showed',
    ).toBe('this read is the whole input');
  });

  /**
   * **The seat's carried words are the composer's to place, not this page's**
   * (#1360), even after this page has had a take of its own: the guard reads
   * whether a take is in flight, not the last box the page began - a stale
   * box must not be re-opened for words that are the composer's, nor draw the
   * truncated warn row about them.
   */
  it('draws nothing for a carried notice after this page has had a take', async () => {
    await draw();
    await openComment();
    await dictateInto('.rv-thread.comment');
    push({ wire: record(LANDED), refused: null });
    flushSync();

    push({
      wire: record({
        ...IDLE,
        notice: {
          kind: 'landed',
          text: 'the unsent words',
          truncated: true,
          carried: true,
          generation: 4,
        },
      }),
      refused: null,
    });
    flushSync();

    expect(
      document.body.textContent,
      'no warn row about words this page cannot hold',
    ).not.toContain(TRUNCATED);
    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-thread.comment .rv-txarea')?.value ?? '',
      'and the stale box was not opened with words the composer owns',
    ).not.toContain('the unsent words');
  });

  /**
   * **A carried notice for a box this page no longer holds is dropped**, even
   * when it names this page and the page still stamps the box its last take
   * began in. The spot, thread or turn is not on the re-hand, so the words are
   * dropped deliberately rather than guessed into the stale box.
   */
  it('drops a carried notice naming this page rather than reusing its stale box', async () => {
    await draw();
    await openComment();
    await dictateInto('.rv-thread.comment');
    push({ wire: record(LANDED), refused: null });
    flushSync();

    push({
      wire: record({
        ...IDLE,
        notice: {
          kind: 'landed',
          text: 'the unsent words',
          truncated: false,
          carried: true,
          generation: 4,
          surface: 'review',
        },
      }),
      refused: null,
    });
    flushSync();

    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-thread.comment .rv-txarea')?.value ?? '',
      'the re-hand names no spot, so it is dropped rather than written into the last box',
    ).not.toContain('the unsent words');
  });

  /**
   * **A parked row is not a dead end** (the maintainer, 2026-10-15). The Outdated rows
   * used to draw no actions at all - no respond, no resolve - so the one
   * thread the resolver could not place was the one row with no door back.
   * Here the thread is held by no round, so the reply box - which draws only
   * under a round's own copy - has nowhere to open: resolve is the door.
   */
  it('offers resolve on a parked thread no round holds', async () => {
    const parked = {
      id: 'parked-1',
      anchor: {
        path: 'src/a.rs',
        side: 'New',
        line: 9,
        content_hash: '1',
        context: ['captured one', 'captured two'],
        base_ref: 'main',
      },
      comments: [
        {
          author: { Agent: { label: 'w1' } },
          text: 'still open',
          at: '2026-01-01T00:00:00Z',
        },
      ],
      status: 'Open',
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
      commit: null,
      resolution: null,
    };
    await draw([parked]);
    await openConversation();

    const row = document.querySelector('.thread.parked');
    expect(row, 'the thread parked').not.toBeNull();
    const acts = [...(row?.querySelectorAll('.acts .rv-a') ?? [])].map((button) =>
      button.textContent?.trim(),
    );
    expect(
      acts,
      'with resolve and the retraction, and no respond the page could not honour',
    ).toEqual(['resolve', 'delete']);

    sent = [];
    [...(row?.querySelectorAll<HTMLButtonElement>('.acts .rv-a') ?? [])][0]?.click();
    flushSync();
    expect(sent, 'and resolve writes the state for the parked thread').toEqual([
      {
        set_review_thread_status: {
          project: 'forge',
          branch: 'b',
          thread_id: 'parked-1',
          status: 'Resolved',
        },
      },
    ]);
    expect(seat.rereads, 'the write announces itself, so no read is asked').toEqual([]);
  });

  it('offers respond on a parked thread a round holds', async () => {
    // The parked copy of a thread filed into ROUND: respond is offered
    // because the reply box it opens draws under that round's own copy.
    const parked = {
      id: 'parked-1',
      anchor: {
        path: 'src/a.rs',
        side: 'New',
        line: 9,
        content_hash: '1',
        context: ['captured one', 'captured two'],
        base_ref: 'main',
      },
      comments: [
        {
          author: { Agent: { label: 'w1' } },
          text: 'still open',
          at: '2026-01-01T00:00:00Z',
          review_id: 'r1',
        },
      ],
      status: 'Open',
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
      commit: null,
      resolution: null,
    };
    await draw([parked], [ROUND]);
    await openConversation();

    const row = document.querySelector('.thread.parked');
    expect(row, 'the thread parked').not.toBeNull();
    const acts = [...(row?.querySelectorAll('.acts .rv-a') ?? [])].map((button) =>
      button.textContent?.trim(),
    );
    expect(acts, 'respond rides along where the round draws the box').toEqual([
      'respond',
      'resolve',
      'delete',
    ]);

    [...(row?.querySelectorAll<HTMLButtonElement>('.acts .rv-a') ?? [])][0]?.click();
    flushSync();
    expect(
      document.querySelector('.rv-reply'),
      'and the reply box opens under the round that holds it',
    ).not.toBeNull();
  });

  /**
   * **A comment is editable and retractable, wherever its card is drawn**
   * (the maintainer, 2026-10-17): the edit act opens the page's own box on that turn
   * with its words in it and save upserts the text, and delete asks before
   * anything is written.
   */
  it("edits a turn's words and deletes a thread from the conversation", async () => {
    const hasDelete = (command: unknown): boolean =>
      typeof command === 'object' && command !== null && 'delete_review_thread' in command;
    const hasUpsert = (command: unknown): boolean =>
      typeof command === 'object' && command !== null && 'upsert_review_thread' in command;
    const thread = {
      id: 't-edit',
      anchor: {
        path: 'src/a.rs',
        side: 'New',
        line: 2,
        content_hash: '1',
        context: ['ctx'],
        base_ref: 'main',
      },
      comments: [
        {
          author: { kind: 'user' },
          text: 'the first words',
          at: '2026-01-01T00:00:00Z',
          review_id: null,
        },
      ],
      status: 'Open',
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
      commit: null,
      resolution: null,
    };
    await draw([thread]);
    await openConversation();

    const edit = document.querySelector<HTMLButtonElement>('.rv-turn .rv-edit');
    expect(edit, 'a turn the reader wrote draws the edit act').not.toBeNull();
    edit?.click();
    flushSync();

    const box = document.querySelector<HTMLTextAreaElement>('.rv-turnedit .rv-txarea');
    expect(box, 'the box opens under the turn it changes').not.toBeNull();
    expect(box?.value, "and it holds the turn's words").toBe('the first words');
    if (box !== null) {
      box.value = 'the better words';
      box.dispatchEvent(new Event('input', { bubbles: true }));
      flushSync();
    }
    [...document.querySelectorAll<HTMLButtonElement>('.rv-turnedit .rv-acts button')]
      .find((button) => button.textContent?.trim() === 'save')
      ?.click();
    await settle(() => sent.some(hasUpsert));

    const upsert = sent.find(hasUpsert) as
      { upsert_review_thread: { thread: { comments: { text: string }[] } } } | undefined;
    expect(upsert?.upsert_review_thread.thread.comments[0]?.text, 'save files the edit').toBe(
      'the better words',
    );

    const del = [...document.querySelectorAll<HTMLButtonElement>('.thread .acts .rv-a')].find(
      (button) => button.textContent?.trim() === 'delete',
    );
    expect(del, 'the card carries the retraction').not.toBeNull();
    del?.click();
    flushSync();
    const go = [...document.querySelectorAll<HTMLButtonElement>('.rv-delask .rv-a')].find(
      (button) => button.textContent?.trim() === 'delete',
    );
    expect(go, 'and the act asks before anything is written').not.toBeNull();
    go?.click();
    await settle(() => sent.some(hasDelete));

    const cut = sent.find(hasDelete) as { delete_review_thread: { thread_id: string } } | undefined;
    expect(cut?.delete_review_thread.thread_id, 'the confirm deletes that thread').toBe('t-edit');
  });

  /**
   * **A resolved thread collapses to its marker line, everywhere** (the maintainer,
   * 2026-10-17: "git diff also does not show the resolve expansion like the
   * file view does"): the conversation draws the marker, a press opens the
   * card back up, and its acts are the hand-back and the fold.
   */
  it('collapses a resolved thread to its marker and opens it again', async () => {
    const thread = {
      id: 't-done',
      anchor: {
        path: 'src/a.rs',
        side: 'New',
        line: 3,
        content_hash: '1',
        context: ['ctx'],
        base_ref: 'main',
      },
      comments: [
        {
          author: { kind: 'user' },
          text: 'settled in the end',
          at: '2026-01-01T00:00:00Z',
          review_id: 'r1',
        },
      ],
      status: 'resolved',
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
      commit: null,
      resolution: { state: 'placed', line: 3, moved_from: null },
    };
    await draw([thread], [ROUND]);
    await openConversation();

    const marker = document.querySelector<HTMLButtonElement>('.rv-conv .rv-marker');
    expect(marker, 'the resolved thread collapsed').not.toBeNull();
    expect(marker?.textContent, 'and the marker reads its first words').toContain(
      'settled in the end',
    );
    expect(
      document.querySelector('.rv-conv .thread'),
      'and the card is not drawn beside it',
    ).toBeNull();

    marker?.click();
    flushSync();
    const acts = [...document.querySelectorAll('.rv-conv .thread .acts .rv-a')].map((button) =>
      button.textContent?.trim(),
    );
    expect(acts, 'a press opens it back up, with the hand-back and the fold').toEqual([
      'reopen',
      'collapse',
      'delete',
    ]);
  });

  /**
   * **Done closes the round** (the maintainer, 2026-10-15): a landed seal closes the
   * comment and reply boxes and clears the summary - the page is back to the
   * diff with nothing of the round left open. The mock answers the seal with
   * a round, which is what `finishRound` reads to call it landed (inert for
   * every other case, which never reads a dispatch's answer).
   */
  it('closes the round when Done seals it', async () => {
    const live = {
      id: 't-open',
      anchor: {
        path: 'src/a.rs',
        side: 'New',
        line: 1,
        content_hash: '1',
        context: ['one'],
        base_ref: 'main',
      },
      comments: [
        {
          author: { Agent: { label: 'w1' } },
          text: 'answered words',
          at: '2026-01-01T00:00:00Z',
          review_id: 'r1',
        },
      ],
      status: 'Addressed',
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
      commit: null,
      resolution: { state: 'placed', line: 1, moved_from: null },
    };
    await draw([live], [ROUND]);
    await openComment();

    const box = document.querySelector<HTMLTextAreaElement>('.rv-thread.comment .rv-txarea');
    if (box === null) throw new Error('the comment box drew no field');
    box.value = 'a drafted comment';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    const file = [
      ...document.querySelectorAll<HTMLButtonElement>('.rv-thread.comment button'),
    ].find((button) => button.textContent?.trim() === 'comment');
    if (file === undefined) throw new Error('the comment box drew no comment action');
    file.click();
    await settle(() => sent.some((held) => typeof held === 'object' && held !== null));

    await openReply();
    await openConversation();
    // The precondition the seal's own assert rests on: the conversation half
    // is where the reply box is left, and only a round that holds the thread
    // draws it - without this the assert below passes on a box never drawn.
    expect(
      document.querySelector('.rv-reply'),
      'precondition: the reply box is open on the conversation half',
    ).not.toBeNull();

    const summaryField = document.querySelector<HTMLTextAreaElement>('.rv-finishstack .rv-txarea');
    if (summaryField === null) throw new Error('the round drew no summary field');
    summaryField.value = 'the round summary';
    summaryField.dispatchEvent(new Event('input', { bubbles: true }));
    summaryField.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
    );
    await settle(() => document.body.textContent?.includes('the round summary') === false);

    expect(
      sent.some((held) => typeof held === 'object' && held !== null && 'submit_review' in held),
      'the seal went out',
    ).toBe(true);
    expect(document.querySelector('.rv-reply'), 'the reply box closed with the round').toBeNull();
    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-finishstack .rv-txarea')?.value ?? '',
      'and the summary is cleared',
    ).toBe('');
    // The comment box's own clears in `finish()` are not observable from
    // here: the seal runs on the conversation half, and the canvas closes
    // the box when it mounts on the return. They earn their place the day a
    // Done door draws on the files half.
  });

  /**
   * **A landing the record re-hands is not the new take's.** Any write between
   * the press and the take's own start runs the landing with the PREVIOUS
   * notice still on the record: skipping that notice rather than spending the
   * arm on it is what lets the new take's words land (the gate's F1,
   * 2026-10-15).
   */
  it("lands a second take's words with the first landing re-read at its press", async () => {
    await draw();
    await openComment();
    await dictateInto('.rv-thread.comment');

    // The second take's press, with the first landing still on the record -
    // and a write that hands that same notice over again while it runs.
    micIn('.rv-thread.comment').click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.rv-thread.comment .takeline'),
          "the bar takes the box's line",
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );
    push({ wire: record(LANDED), refused: null });
    flushSync();

    push({ wire: record(landedAgain('and this one lands too', 2)), refused: null });
    flushSync();

    micIn('.rv-thread.comment').click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.rv-thread.comment .takeline'), 'the bar goes').toBeNull();
      },
      { timeout: 2000 },
    );

    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-thread.comment .rv-txarea')?.value,
      "the second take's words, at the end of the first landing",
    ).toContain('and this one lands too');
  });

  /**
   * **The same words spoken twice are two landings.** The record hands a
   * notice over on every write, so the take's own number is what tells the
   * first landing re-read from a second take that spoke the same words - and
   * the second take here is quick, so no write clears the first notice before
   * its own lands (the gate's F2, 2026-10-15).
   */
  it('lands the same words again when another take spoke them', async () => {
    await draw();
    await openComment();
    await dictateInto('.rv-thread.comment');

    micIn('.rv-thread.comment').click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.rv-thread.comment .takeline'),
          "the bar takes the box's line",
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );
    // The second take lands the same words, its take's own number and all.
    push({ wire: record(landedAgain('this read is the whole input', 2)), refused: null });
    flushSync();

    micIn('.rv-thread.comment').click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.rv-thread.comment .takeline'), 'the bar goes').toBeNull();
      },
      { timeout: 2000 },
    );

    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-thread.comment .rv-txarea')?.value,
      'the same words twice, as two takes spoke them',
    ).toBe('this read is the whole input this read is the whole input');
  });
});

describe('a comment box opens', () => {
  /**
   * **The caret goes in with the box** (the maintainer, 2026-10-16): clicking a line to
   * comment is a reader asking to write there, and a box that opened
   * unfocused made them click a second time before a word could be typed.
   */
  it('puts the caret in the field the click opened', async () => {
    await draw();
    await openComment();

    expect(document.activeElement, 'the caret is in the box the click opened').toBe(
      document.querySelector('.rv-thread.comment .rv-txarea'),
    );
  });
});

describe('the steppers', () => {
  const FIRST_COMMIT = { sha: 'abc123', subject: 'the first commit' };
  const SECOND_COMMIT = { sha: 'def456', subject: 'the second commit' };

  /** The scope the bar names on screen. */
  function scope(): string | null {
    return document.querySelector('.rv-scope-now')?.textContent?.trim() ?? null;
  }

  /** The place the bar states for the scope on screen. */
  function place(): string | null {
    return document.querySelector('.rv-scope-place')?.textContent?.trim() ?? null;
  }

  /** One of the scope stepper's own buttons. */
  function step(where: 'previous scope' | 'next scope'): HTMLButtonElement {
    const button = document.querySelector<HTMLButtonElement>(`.rv-step-btn[aria-label="${where}"]`);
    if (button === null) throw new Error(`the page drew no ${where} button`);
    return button;
  }

  /** A key on the page, the way the reader presses it. */
  function key(init: KeyboardEventInit): void {
    document.body.dispatchEvent(
      new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init }),
    );
    flushSync();
  }

  /** The readout the comment stepper draws, or null when it drew none. */
  function readout(): string | null {
    return document.querySelector('.rv-cstep-n')?.textContent?.trim() ?? null;
  }

  /**
   * **The comments' stepper cycles, with buttons a finger can press** (the maintainer,
   * 2026-10-16): the last comment steps round to the first rather than
   * stopping at a wall, and the pair is on screen so a touch reader has a
   * door the keys are not. The scope stepper's ends stop (the maintainer, 2026-10-22).
   */
  it('walks the scope comments with wrap-around, from its own buttons', async () => {
    await draw([
      THREAD,
      {
        ...THREAD,
        id: 't4',
        resolution: { state: 'placed', line: 4, moved_from: null },
        anchor: { ...THREAD.anchor, line: 4 },
      },
    ]);

    expect(readout(), 'nothing stepped to yet').toBe('0/2');
    press('next comment');
    expect(readout()).toBe('1/2');
    press('next comment');
    expect(readout()).toBe('2/2');
    press('next comment');
    expect(readout(), 'the last comment steps round to the first').toBe('1/2');
    press('previous comment');
    expect(readout(), 'and the first steps back round to the last').toBe('2/2');
  });

  /**
   * **A step lands on the card it names, not merely on the counter.** The
   * stepper's whole point is the movement, so this pins the scroll a step
   * makes: the stepped-to comment's own row, brought to the middle of the
   * canvas - a counter that counted without moving would pass everything
   * else here.
   */
  it('brings the stepped-to comment into view', async () => {
    await draw([
      THREAD,
      {
        ...THREAD,
        id: 't4',
        resolution: { state: 'placed', line: 4, moved_from: null },
        anchor: { ...THREAD.anchor, line: 4 },
      },
    ]);

    press('next comment');
    await settle(() => scrolled.some((held) => held.options?.block === 'center'));

    const landed = scrolled.find((held) => held.options?.block === 'center');
    expect(
      landed?.el.textContent,
      'the row the step brought into view is the stepped-to comment',
    ).toContain('one');
  });

  /**
   * **A step taken before its scope is drawn still travels.** The commit's
   * layer arrives over the socket (and its models build asynchronously), so
   * a step pressed the moment the scope changes has nothing to land on yet -
   * the jump has to recover when the models arrive, which is what the built
   * files being tracked is for.
   */
  it('travels to a step whose scope had not been drawn yet', async () => {
    const scoped = {
      ...THREAD,
      id: 't-c',
      commit: 'abc123',
      anchor: { ...THREAD.anchor, line: 4 },
      resolution: null,
    };
    await draw([scoped], [], true, TWO_HUNKS, [{ sha: 'abc123', subject: 'the first commit' }]);

    press('next scope');
    await settle(() => document.querySelector('.rv-quiet') !== null);
    press('next comment');
    // The step's own retry is spent before the scope lands - eight frames
    // and it gives up - so what carries the jump after this is the models
    // arriving, which is the recovery this test is for.
    for (let round = 0; round < 12; round += 1) paint();
    expect(
      scrolled.some((held) => held.options?.block === 'center'),
      'nothing to land on yet, and nothing to land on wrongly',
    ).toBe(false);

    pushMessage({
      kind: 'commit_diff',
      sha: 'abc123',
      files: { populated: TWO_HUNKS.files },
      truncated: false,
    });
    await settle(() => scrolled.some((held) => held.options?.block === 'center'));

    const landed = scrolled.find((held) => held.options?.block === 'center');
    expect(landed?.el.textContent, 'the row the step travelled to once its scope landed').toContain(
      'four',
    );
  });

  /**
   * **A rebuild after the step landed is not a step.** Opening a gap (or a
   * scope or mode switch) rebuilds the models the jump reads; a jump that
   * re-fired there would yank a reader back from wherever they had scrolled.
   */
  it('does not travel again when a rebuild follows the step', async () => {
    await draw([THREAD], [], true, TWO_HUNKS);
    press('next comment');
    await settle(() => scrolled.some((held) => held.options?.block === 'center'));
    const landed = scrolled.filter((held) => held.options?.block === 'center').length;

    // The reader opened a gap: that file's model is rebuilt.
    pushMessage({
      kind: 'file_content',
      session: SLOT,
      path: 'src/a.rs',
      sha: null,
      content: { state: 'read', lines: LINES, truncated: false },
    });
    await settle(() => document.querySelector('.rv-gapbtn') !== null);
    document.querySelector<HTMLButtonElement>('.rv-gapbtn')?.click();
    await settle(() => document.querySelector('.rv-gapbtn') === null);
    paint();

    expect(
      scrolled.filter((held) => held.options?.block === 'center').length,
      'the rebuild travelled the canvas back to the comment',
    ).toBe(landed);
  });

  /**
   * **The scopes are a line, not a ring** (the maintainer, 2026-10-22): All changes at
   * position 0, the commits 1..N oldest to newest, right walks into commit 1
   * and stops at N, left walks back to All changes and stops there. Neither
   * end wraps, so which commit is first is never ambiguous.
   */
  it('steps the scopes linearly and stops at both ends', async () => {
    // The wire walks the chain newest first; commit 1 is its oldest.
    await draw([], [], true, DIFF, [SECOND_COMMIT, FIRST_COMMIT]);

    expect(scope(), 'the first position is all changes').toBe('All changes');
    expect(place(), 'and the bar states its place').toBe('scope 1 of 3');
    expect(step('previous scope').disabled, 'nothing is before all changes').toBe(true);
    press('previous scope');
    expect(scope(), 'and a press there steps nowhere').toBe('All changes');

    press('next scope');
    expect(scope(), 'right from all changes lands on the first commit').toBe('the first commit');
    expect(place()).toBe('scope 2 of 3');
    press('next scope');
    expect(scope()).toBe('the second commit');
    expect(place(), 'the last commit is the last place').toBe('scope 3 of 3');
    expect(step('next scope').disabled, 'nothing is past the last commit').toBe(true);
    press('next scope');
    expect(scope(), 'and a press there steps nowhere').toBe('the second commit');

    press('previous scope');
    expect(scope()).toBe('the first commit');
    press('previous scope');
    expect(scope(), 'left from the first commit returns to all changes').toBe('All changes');
    expect(step('previous scope').disabled).toBe(true);
  });

  /**
   * **The keys are the pair the hint names**: arrows step commits, and
   * shift+arrows step comments - the same walks the buttons make, and the
   * arrows stop at the same two ends.
   */
  it('steps comments on shift+arrows and commits on the arrows', async () => {
    await draw([THREAD], [], true, DIFF, [SECOND_COMMIT]);

    key({ key: 'ArrowRight', shiftKey: true });
    expect(readout(), 'shift+right steps a comment').toBe('1/1');
    key({ key: 'ArrowLeft', shiftKey: true });
    expect(readout(), 'and shift+left steps back round').toBe('1/1');

    key({ key: 'ArrowLeft' });
    expect(scope(), 'a bare left at all changes steps nowhere').toBe('All changes');
    key({ key: 'ArrowRight' });
    expect(scope(), 'a bare right still steps the scope').toBe('the second commit');
    key({ key: 'ArrowRight' });
    expect(scope(), 'and stops at the last commit').toBe('the second commit');

    expect(document.querySelector('.rv-hint')?.textContent, 'and the hint row says both').toContain(
      'shift',
    );
  });

  /** `a` flips between all changes and the commit the reader was on. */
  it('flips between all changes and the commit on a', async () => {
    await draw([], [], true, DIFF, [SECOND_COMMIT, FIRST_COMMIT]);

    key({ key: 'a' });
    expect(scope(), 'from all changes a lands on the commit held').toBe('the first commit');
    press('next scope');
    expect(scope()).toBe('the second commit');
    key({ key: 'a' });
    expect(scope(), 'a second a returns to all changes').toBe('All changes');
    key({ key: 'a' });
    expect(scope(), 'and a third returns to the commit it held, not the first').toBe(
      'the second commit',
    );
  });

  /** A commit the record gives no subject falls back to its short sha, so
   *  the bar is never blank. */
  it('falls back to the short sha for a commit with no subject', async () => {
    await draw([], [], true, DIFF, [{ sha: 'abcdef1234', subject: '' }]);
    press('next scope');
    expect(scope(), 'the bar names the commit by what it has').toBe('abcdef12');
  });

  /** A branch with no commits has one scope, and `a` stays on it. */
  it('keeps to the one scope a commitless branch has', async () => {
    await draw([], [], true, DIFF, []);

    expect(place(), 'the only scope').toBe('scope 1 of 1');
    expect(
      document.querySelector('.rv-scope-sub')?.textContent?.trim(),
      'an empty chain is not an unread one',
    ).toBe('0 commits');
    key({ key: 'a' });
    expect(scope(), 'a has nowhere to land').toBe('All changes');
    expect(place()).toBe('scope 1 of 1');
  });

  /**
   * **A diff drawn from a stale base says so.** The server refreshes the base
   * before it reads the branch layer; when that refresh could not run, the
   * page names the lag beside the files rather than drawing them as the
   * branch's own change - the silence the maintainer reported.
   */
  it('says how far behind a base the diff could not refresh is', async () => {
    // The wire names the remote-tracking ref; the reader knows it as `main`.
    await draw(
      [],
      [],
      true,
      DIFF,
      [FIRST_COMMIT],
      1,
      { state: 'behind', behind: 3 },
      'origin/main',
    );

    expect(
      document.querySelector('.rv-base')?.textContent,
      'the all-changes scope names the base and its lag, without the remote prefix',
    ).toContain('main is 3 commits behind upstream');
    expect(
      document.querySelector('.rv-base')?.textContent,
      'and not the ref spelling the socket uses',
    ).not.toContain('origin/main');

    press('next scope');
    expect(
      document.querySelector('.rv-base'),
      'a commit scope reads its own immutable tree, so it carries no base caveat',
    ).toBeNull();
  });

  /**
   * **An unknown base state is drawn, never read as a healthy one** (rule 22,
   * rule 25). A state this build cannot name is exactly the case a silent arm
   * would hide, and it would hide the one warning the page exists to give.
   */
  it('draws an unknown base state rather than reading it as current', async () => {
    await draw([], [], true, DIFF, [], 0, { state: 'unknown', raw: 'sagging' });

    expect(
      document.querySelector('.rv-base')?.textContent,
      'the page says it could not read the base rather than drawing nothing',
    ).toContain('could not be read');
  });

  /** A base that could not be checked is said plainly, with no invented count. */
  it('says an unchecked base was not checked, without a number', async () => {
    await draw([], [], true, DIFF, [], 0, { state: 'unverified' });

    const text = document.querySelector('.rv-base')?.textContent ?? '';
    expect(text, 'the page says the base could not be checked').toContain('could not be checked');
    expect(text, 'and claims no count it does not have').not.toMatch(/\d+ commits? behind/);
  });

  /**
   * **A failed fetch says what git said.** "Could not be refreshed" alone
   * tells a reader the check did not happen; git's own line names the cause
   * they can act on - a dead remote, a refused credential.
   */
  it("names git's own words for a base fetch that failed", async () => {
    await draw(
      [],
      [],
      true,
      DIFF,
      [FIRST_COMMIT],
      1,
      { state: 'unverified' },
      'origin/main',
      true,
      null,
      'fatal: could not resolve host: github.com',
    );

    const text = document.querySelector('.rv-base')?.textContent ?? '';
    expect(text, 'the state is said first').toContain('could not be checked');
    expect(text, "and the fetch's own words follow it").toContain(
      'fatal: could not resolve host: github.com',
    );
  });

  /**
   * **The open says what it is waiting for.** The record read still builds the
   * diff and its reviews before it answers, so the longest wait the page has
   * is the one it must explain; the work spinner is the mark every other
   * surface uses for work in flight.
   */
  it('says it is reading the base while its own read is in flight', () => {
    app = mount(Review, {
      target: document.body,
      props: { connection: connection(), slot: SLOT, dictation: true },
    });
    flushSync();

    const pending = document.querySelector('.pending');
    expect(pending?.textContent, 'the open names the wait').toContain(
      'Reading the base for the diff',
    );
    expect(pending?.querySelector('.ring'), 'with the work spinner beside it').not.toBeNull();

    push({ wire: record(IDLE), refused: null, review: true });
    flushSync();
    expect(document.querySelector('.pending'), 'and lands on the diff').toBeNull();
  });

  /** A base the scan refreshed is not a caveat. */
  it('draws no base caveat when the base is current', async () => {
    await draw([], [], true, DIFF, [], 0, { state: 'current' });
    expect(document.querySelector('.rv-base'), 'a refreshed base draws nothing').toBeNull();
  });

  /** A local base has no upstream to lag behind, so nothing is drawn. */
  it('draws no base caveat when the base is local', async () => {
    await draw([], [], true, DIFF, [], 0, { state: 'local' });
    expect(document.querySelector('.rv-base'), 'a local base has no upstream to lag').toBeNull();
  });

  /**
   * **The page opens the seat as its own read.** The record it opens on may
   * have been read for whichever page asked last, so the intent is handed to
   * the seat at open - which is where every later ask (a reconnect, a
   * replacement frame) reads it from - and taken back when the page lets the
   * seat go.
   */
  it('opens the seat as a review read, and takes the intent back on leaving', async () => {
    await draw();

    expect(seat.watched, 'the page opened the seat as a review-scoped read').toEqual([
      { slot: SLOT, options: { review: true } },
    ]);
    expect(seat.cleared, 'and nothing was given back while it is open').toEqual([]);

    if (app !== null) await unmount(app);
    app = null;
    flushSync();
    expect(
      seat.cleared,
      'leaving takes the intent back, so the next page asks an ordinary read',
    ).toEqual([SLOT]);
  });

  /**
   * **A record the page's own read did not produce says nothing about the
   * base.** Drawing "could not be refreshed" off one names a refresh that
   * never ran, which is the false caveat every open used to flash while its
   * own read was in flight.
   */
  it('draws no base caveat off a record another read answered', async () => {
    await draw([], [], true, DIFF, [], 0, { state: 'behind', behind: 3 }, 'main', false);

    expect(
      document.querySelector('.rv-base'),
      'the page waits for its own read before saying anything about the base',
    ).toBeNull();
  });

  /**
   * **A diff read once goes old under a live record.** `work_changed` moves
   * the count and the chain while the diff stays where the last read left
   * it, so a moved chain asks this page's own read again - debounced - rather
   * than drawing a fresh count beside the file list of an older base.
   */
  it('asks its own read again when the chain behind the diff moves', async () => {
    const first = { sha: 'aaaaaaa', subject: 'one' };
    await draw([], [], true, DIFF, [first], 1, { state: 'current' });
    // Armed after the draw: the page's own settle waits on real timers.
    vi.useFakeTimers();

    // A work_changed frame moves the chain; the diff itself is unchanged.
    push({
      wire: record(IDLE, [], [], DIFF, [first, { sha: 'bbbbbbb', subject: 'two' }], 2, {
        state: 'current',
      }),
      refused: null,
      review: true,
    });
    flushSync();
    expect(seat.rereads, 'the page waits a beat before asking').toEqual([]);

    vi.advanceTimersByTime(2_001);
    flushSync();
    expect(seat.rereads, 'then asks its own read for the moved chain').toEqual([{ review: true }]);

    // The answer lands with the chain it asked for, and the record moving on
    // without the chain is not a second ask.
    push({
      wire: record(IDLE, [], [], DIFF, [first, { sha: 'bbbbbbb', subject: 'two' }], 2, {
        state: 'current',
      }),
      refused: null,
      review: true,
    });
    flushSync();
    vi.advanceTimersByTime(2_001);
    flushSync();
    expect(seat.rereads, 'an unmoved chain asks nothing').toEqual([{ review: true }]);
  });

  /**
   * **A chain that appears or goes is a move, not a first sight.** A seat with
   * no ahead layer - a freshly spawned worktree branch, a detached or default
   * checkout - draws a count of nothing, and a branch that merges back to its
   * base returns to it. Either move leaves the canvas on the diff the last
   * read drew, so the page takes its baseline from the record its own read
   * answered and compares a null chain as a value rather than stopping.
   */
  it('asks its own read again when the chain appears or goes', async () => {
    // The page opens on a seat with no ahead layer at all.
    await draw([], [], true, DIFF, [], 0, { state: 'current' });
    vi.useFakeTimers();

    // A commit lands: the picker has a count, the canvas has the opening diff.
    push({
      wire: record(IDLE, [], [], DIFF, [{ sha: 'aaaaaaa', subject: 'one' }], 1, {
        state: 'current',
      }),
      refused: null,
      review: true,
    });
    flushSync();
    expect(seat.rereads, 'the page waits a beat before asking').toEqual([]);
    vi.advanceTimersByTime(2_001);
    flushSync();
    expect(seat.rereads, 'the count arriving asks its own read').toEqual([{ review: true }]);

    // The branch merges back to its base: the chain goes.
    push({
      wire: record(IDLE, [], [], DIFF, [], 0, { state: 'current' }),
      refused: null,
      review: true,
    });
    flushSync();
    // Past the floor the last ask started.
    vi.advanceTimersByTime(10_001);
    flushSync();
    expect(seat.rereads, 'the chain going asks its own read again').toEqual([
      { review: true },
      { review: true },
    ]);
  });

  /**
   * **A notice-driven answer does not switch the page's base tracking off.**
   * A thread replying to a review has the page's re-read answered with an
   * ordinary record; the base LINE is provenance and hides for it, but the
   * chain the page is watching belongs to the page being mounted, so the next
   * move still asks - and that read is the page's own.
   */
  it('keeps watching the chain after a notice-driven ordinary answer', async () => {
    const first = { sha: 'aaaaaaa', subject: 'one' };
    await draw([], [], true, DIFF, [first], 1, { state: 'current' });
    // The notice's answer: a record this page's own scope did not read.
    push({
      wire: record(IDLE, [], [], DIFF, [first], 1, { state: 'current' }),
      refused: null,
      review: false,
    });
    flushSync();
    expect(
      document.querySelector('.rv-base'),
      'the ordinary record draws no base line of its own',
    ).toBeNull();

    vi.useFakeTimers();
    push({
      wire: record(IDLE, [], [], DIFF, [first, { sha: 'bbbbbbb', subject: 'two' }], 2, {
        state: 'current',
      }),
      refused: null,
      review: false,
    });
    flushSync();
    vi.advanceTimersByTime(2_001);
    flushSync();
    expect(seat.rereads, 'the page stopped tracking the chain with the notice').toEqual([
      { review: true },
    ]);
  });

  /** The same gate for the base trigger: a notice-driven answer must not
   *  stop the page hearing the watch's next measurement. */
  it('keeps watching the measured base after a notice-driven ordinary answer', async () => {
    await draw([], [], true, DIFF, [], 0, { state: 'current' }, 'main', true, {
      state: 'current',
    });
    push({
      wire: record(IDLE, [], [], DIFF, [], 0, { state: 'current' }, 'main', {
        state: 'current',
      }),
      refused: null,
      review: false,
    });
    flushSync();

    vi.useFakeTimers();
    push({
      wire: record(IDLE, [], [], DIFF, [], 0, { state: 'current' }, 'main', {
        state: 'behind',
        behind: 1,
      }),
      refused: null,
      review: false,
    });
    flushSync();
    vi.advanceTimersByTime(2_001);
    flushSync();
    expect(seat.rereads, 'the page stopped watching the measured base').toEqual([{ review: true }]);
  });

  /**
   * **A base can move without the chain moving**, and the page hears it only
   * from the seat's own watch measurement: `git.base` moves, the count and the
   * chain do not, and the diff's stated base is now behind it.
   */
  it('asks its own read again when the watch measures a moved base', async () => {
    await draw([], [], true, DIFF, [], 0, { state: 'current' }, 'main', true, { state: 'current' });
    vi.useFakeTimers();
    expect(seat.rereads, 'the first measurement is what the page drew').toEqual([]);

    // The watch's next pass found the base one commit behind: a base-only move.
    push({
      wire: record(IDLE, [], [], DIFF, [], 0, { state: 'current' }, 'main', {
        state: 'behind',
        behind: 1,
      }),
      refused: null,
      review: true,
    });
    flushSync();
    expect(seat.rereads, 'the debounce runs first').toEqual([]);
    vi.advanceTimersByTime(2_001);
    flushSync();
    expect(seat.rereads, 'then the page re-reads against the moved base').toEqual([
      { review: true },
    ]);

    // The same measurement again is not news.
    push({
      wire: record(IDLE, [], [], DIFF, [], 0, { state: 'current' }, 'main', {
        state: 'behind',
        behind: 1,
      }),
      refused: null,
      review: true,
    });
    flushSync();
    vi.advanceTimersByTime(2_001);
    flushSync();
    expect(seat.rereads, 'and an unchanged measurement asks nothing').toEqual([{ review: true }]);
  });

  /**
   * **The first measurement after the page's read is a move too.** A seat
   * whose watch has not measured yet answers `git.base` null, so what the
   * page drew is "nothing measured"; the measurement that arrives afterwards
   * is news when it disagrees with the base the diff was drawn against.
   */
  it('asks its own read when the first measurement arrives after it', async () => {
    await draw([], [], true, DIFF, [], 0, { state: 'current' }, 'main', true, null);
    vi.useFakeTimers();

    push({
      wire: record(IDLE, [], [], DIFF, [], 0, { state: 'current' }, 'main', {
        state: 'behind',
        behind: 1,
      }),
      refused: null,
      review: true,
    });
    flushSync();
    expect(seat.rereads, 'the page waits a beat before asking').toEqual([]);
    vi.advanceTimersByTime(2_001);
    flushSync();
    expect(seat.rereads, 'the measurement disagrees with the drawn base').toEqual([
      { review: true },
    ]);
  });

  /**
   * **A record whose own read answered nothing still heals.** A refresh cut
   * short, or one whose leader was cancelled, leaves the page's diff
   * unchecked while the seat's row already states the store's check; that
   * disagreement in the record the page opened on is its own read owing a
   * check, and it asks again rather than waiting for the watch's next pass.
   */
  it('asks its own read again when the record row checks a base its own read did not', () => {
    seat.rereads = [];
    seat.watched = [];
    seat.cleared = [];
    seat.listeners.clear();
    app = mount(Review, {
      target: document.body,
      props: { connection: connection(), slot: SLOT, dictation: true },
    });
    flushSync();
    vi.useFakeTimers();
    push({
      wire: record(IDLE, [], [], DIFF, [], 0, { state: 'unverified' }, 'main', {
        state: 'current',
      }),
      refused: null,
      review: true,
    });
    flushSync();
    expect(seat.rereads, 'the debounce runs first').toEqual([]);
    vi.advanceTimersByTime(2_001);
    flushSync();
    expect(seat.rereads, 'then the page asks its own read for the check it never made').toEqual([
      { review: true },
    ]);
  });

  /**
   * **An unmeasured seat has nothing to disagree with.** The heal compares
   * the diff's unverified base against what the seat's row measured; a row
   * that has not measured yet holds no value to compare, so no read is asked
   * on the strength of a missing measurement.
   */
  it('does not ask when the first answer is unverified and the seat has measured no base', () => {
    seat.rereads = [];
    seat.watched = [];
    seat.cleared = [];
    seat.listeners.clear();
    app = mount(Review, {
      target: document.body,
      props: { connection: connection(), slot: SLOT, dictation: true },
    });
    flushSync();
    vi.useFakeTimers();
    push({
      wire: record(IDLE, [], [], DIFF, [], 0, { state: 'unverified' }, 'main', null),
      refused: null,
      review: true,
    });
    flushSync();
    expect(seat.rereads, 'the debounce runs first').toEqual([]);
    vi.advanceTimersByTime(10_001);
    flushSync();
    expect(seat.rereads, 'an unmeasured base asked a read for a check it could not owe').toEqual(
      [],
    );
  });

  /**
   * **A failed check's words are news even when its state is not.** A page that
   * drew the base unchecked has to hear the reason the watch's refresh could
   * not run; `unverified` alone is the state it already drew, so the words are
   * what asks the page to read again.
   */
  it('asks its own read again when a failed measurement brings new words', async () => {
    await draw([], [], true, DIFF, [], 0, { state: 'current' }, 'main', true, {
      state: 'unverified',
    });
    vi.useFakeTimers();
    expect(seat.rereads, 'the first measurement is what the page drew').toEqual([]);

    // The watch's next check failed, with words the page has not drawn.
    push({
      wire: record(
        IDLE,
        [],
        [],
        DIFF,
        [],
        0,
        { state: 'current' },
        'main',
        { state: 'unverified' },
        null,
        'fatal: could not resolve host: github.com',
      ),
      refused: null,
      review: true,
    });
    flushSync();
    expect(seat.rereads, 'the debounce runs first').toEqual([]);
    vi.advanceTimersByTime(2_001);
    flushSync();
    expect(seat.rereads, 'then the page re-reads for the reason it now has').toEqual([
      { review: true },
    ]);

    // The same failure again is not news.
    push({
      wire: record(
        IDLE,
        [],
        [],
        DIFF,
        [],
        0,
        { state: 'current' },
        'main',
        { state: 'unverified' },
        null,
        'fatal: could not resolve host: github.com',
      ),
      refused: null,
      review: true,
    });
    flushSync();
    vi.advanceTimersByTime(2_001);
    flushSync();
    expect(seat.rereads, 'and the same words again ask nothing').toEqual([{ review: true }]);
  });

  /**
   * **A branch moving faster than a read answers is still one read at a
   * time.** The debounce coalesces a burst, but a chain that moves again just
   * after an answer would ask again at once; the floor is what bounds the
   * rate to one whole record and one base fetch per window.
   */
  it('floors its own reads to one per window', async () => {
    await draw([], [], true, DIFF, [{ sha: 'aaaaaaa', subject: 'one' }], 1, { state: 'current' });
    vi.useFakeTimers();

    const moved = (sha: string, subject: string, total: number): void => {
      push({
        wire: record(IDLE, [], [], DIFF, [{ sha, subject }], total, { state: 'current' }),
        refused: null,
        review: true,
      });
      flushSync();
    };

    // The first move asks after the debounce, and starts the window.
    moved('bbbbbbb', 'two', 2);
    vi.advanceTimersByTime(2_001);
    flushSync();
    expect(seat.rereads, 'the first moved chain is asked').toEqual([{ review: true }]);

    // A second move one second later would ask at once under the debounce
    // alone; the floor holds it to the window.
    vi.advanceTimersByTime(1_000);
    moved('ccccccc', 'three', 3);
    vi.advanceTimersByTime(2_001);
    flushSync();
    expect(seat.rereads, 'a move inside the floor window waits').toEqual([{ review: true }]);

    vi.advanceTimersByTime(8_000);
    flushSync();
    expect(seat.rereads, 'and is asked once the window is past').toEqual([
      { review: true },
      { review: true },
    ]);
  });

  /**
   * **The list is a reader's map of the branch**: all changes first, then
   * the commits 1st to last with their short sha and how long ago each was
   * made, the scope on screen marked.
   */
  it('lists the scopes oldest first, each with its sha and age', async () => {
    const base = Math.floor(Date.now() / 1_000);
    // Newest first, as the wire walks the chain.
    await draw([], [], true, DIFF, [
      { sha: 'e8b4c7f1cc', subject: 'release v0.2.22', time: base - 18 * 60 },
      { sha: 'a72e55d0bb', subject: 'GPU plotting via wgpu', time: base - 26 * 3_600 },
      { sha: '9b0f1c33aa', subject: 'drop the CUDA toolkit', time: base - 2 * 86_400 },
      { sha: 'd41c2e7a99', subject: 'the carriage ignores a blank', time: base - 3 * 86_400 },
    ]);

    document.querySelector<HTMLButtonElement>('.rv-scope-btn')?.click();
    flushSync();

    const rows = [...document.querySelectorAll('.rv-menu-it')].map((row) => ({
      text: row.textContent?.replace(/\s+/g, ' ').trim() ?? '',
      on: row.classList.contains('on'),
    }));
    expect(
      rows.map((row) => row.text),
      'all changes, then the commits oldest first',
    ).toEqual([
      'A All changes 4 commits',
      '1 the carriage ignores a blank d41c2e7a 3d ago',
      '2 drop the CUDA toolkit 9b0f1c33 2d ago',
      '3 GPU plotting via wgpu a72e55d0 26h ago',
      '4 release v0.2.22 e8b4c7f1 18m ago',
    ]);
    expect(rows[0]?.on, 'the scope on screen is the one marked').toBe(true);

    // Choosing a row takes that scope, and the next open marks it.
    document.querySelectorAll<HTMLButtonElement>('.rv-menu-it')[1]?.click();
    flushSync();
    expect(scope()).toBe('the carriage ignores a blank');
    document.querySelector<HTMLButtonElement>('.rv-scope-btn')?.click();
    flushSync();
    expect(document.querySelector('.rv-menu-it.on')?.textContent, 'and the mark follows').toContain(
      'the carriage ignores a blank',
    );
  });

  /** A commit whose time the record does not carry says so, not a date in
   *  the year 20000. */
  it('names a commit with no recorded time as unknown', async () => {
    await draw([], [], true, DIFF, [{ sha: 'abcdef12', subject: 'no stamp', time: 0 }]);
    document.querySelector<HTMLButtonElement>('.rv-scope-btn')?.click();
    flushSync();
    expect(
      document.querySelectorAll('.rv-menu-it')[1]?.textContent?.replace(/\s+/g, ' ').trim(),
      'the row says the time is unknown',
    ).toContain('time unknown');
  });

  /**
   * **The chain the record counts is longer than the list it carries.** The
   * carried commits keep their TRUE ordinals - the oldest carried one is
   * `total - carried + 1`, never 1 - and the list says which span it did
   * not carry, so a capped walk never prints a false number.
   */
  it('names the chain by the record count, with the true ordinals', async () => {
    await draw([], [], true, DIFF, [FIRST_COMMIT], 40);

    expect(document.querySelector('.rv-scope-sub')?.textContent?.trim(), 'the whole chain').toBe(
      '40 commits',
    );
    expect(place()).toBe('scope 1 of 41');
    press('next scope');
    expect(
      document.querySelector('.rv-scope-sub')?.textContent?.trim(),
      'the one carried commit is the fortieth',
    ).toBe('commit 40 of 40');
    expect(place()).toBe('scope 41 of 41');

    document.querySelector<HTMLButtonElement>('.rv-scope-btn')?.click();
    flushSync();
    expect(
      document.querySelector('.rv-menu-note')?.textContent?.replace(/\s+/g, ' ').trim(),
      'the missing span is named',
    ).toContain('the oldest 39 commits are not carried');
    expect(document.querySelectorAll('.rv-menu-it')[1]?.textContent, 'a true ordinal').toContain(
      '40',
    );
  });

  /** A chain whose walk failed still has its count: the page says so rather
   *  than drawing 40 commits with an empty list and a dead arrow. */
  it('says the commit list could not be read', async () => {
    await draw([], [], true, DIFF, [], 40);

    expect(document.querySelector('.rv-scope-sub')?.textContent?.trim()).toBe(
      '40 commits · list not read',
    );
    expect(place()).toBe('scope 1 of 1');
    document.querySelector<HTMLButtonElement>('.rv-scope-btn')?.click();
    flushSync();
    expect(
      document.querySelector('.rv-menu-note')?.textContent,
      'the picker says why it is empty',
    ).toContain('the commit list could not be read');
  });
});

/**
 * **The review page draws and refreshes its own diff.** An ordinary seat
 * record carries no diff; the page asks its own review-scoped read and draws
 * the canvas only once an answer carrying one lands. A stamp of the branch
 * name, the default branch, the branch-ahead chain and the seat's measured
 * base decides when the drawn diff has gone old under a live record, and the
 * page holds its asks while hidden.
 */
describe('the diff the review read answers', () => {
  it('names the wait while the held record carries no diff, then draws its own answer', async () => {
    app = mount(Review, {
      target: document.body,
      props: { connection: connection(), slot: SLOT, dictation: true },
    });
    flushSync();
    push({ wire: { ...record(IDLE), diff: null }, refused: null, review: false });
    flushSync();

    const pending = document.querySelector('.pending');
    expect(
      pending?.textContent,
      'an ordinary record holds no diff, so the pending line stands',
    ).toContain('Reading the base for the diff');
    expect(pending?.querySelector('.ring'), 'with the work spinner beside it').not.toBeNull();
    expect(
      document.querySelector('.rv-body'),
      'no canvas draws a diff that is not held',
    ).toBeNull();

    push({ wire: record(IDLE), refused: null, review: true });
    flushSync();
    await settle(() => document.querySelector('.rv-body') !== null);
    expect(document.querySelector('.pending'), 'the review answer landed the canvas').toBeNull();
    expect(document.querySelector('.rv-body'), 'and the canvas drew').not.toBeNull();
  });

  it('asks its own read when the branch, default branch, chain or measured base moves', async () => {
    const first = { sha: 'aaaaaaa', subject: 'one' };
    await draw([], [], true, DIFF, [first], 1, { state: 'current' }, 'main', true, {
      state: 'current',
    });
    vi.useFakeTimers();

    const moved = (wire: unknown): void => {
      const before = seat.rereads.length;
      push({ wire, refused: null, review: true });
      flushSync();
      expect(seat.rereads, 'the debounce runs first').toHaveLength(before);
      // Past the floor the last ask started.
      vi.advanceTimersByTime(10_001);
      flushSync();
      expect(seat.rereads, 'the moved stamp asked a read').toHaveLength(before + 1);
      expect(seat.rereads.at(-1)).toEqual({ review: true });
    };

    moved(
      record(IDLE, [], [], DIFF, [first], 1, { state: 'current' }, 'develop', {
        state: 'current',
      }),
    );
    moved({
      ...record(IDLE, [], [], DIFF, [first], 1, { state: 'current' }, 'develop', {
        state: 'current',
      }),
      work: { branch: 'other', dirt: 'clean' },
    });
    moved({
      ...record(
        IDLE,
        [],
        [],
        DIFF,
        [first, { sha: 'bbbbbbb', subject: 'two' }],
        2,
        { state: 'current' },
        'develop',
        { state: 'current' },
      ),
      work: { branch: 'other', dirt: 'clean' },
    });
    moved({
      ...record(
        IDLE,
        [],
        [],
        DIFF,
        [first, { sha: 'bbbbbbb', subject: 'two' }],
        2,
        { state: 'current' },
        'develop',
        { state: 'behind', behind: 1 },
      ),
      work: { branch: 'other', dirt: 'clean' },
    });
  });

  it('never arms the review re-ask on an ordinary record whose stamp moved', async () => {
    seat.rereads = [];
    app = mount(Review, {
      target: document.body,
      props: { connection: connection(), slot: SLOT, dictation: true },
    });
    flushSync();
    push({ wire: { ...record(IDLE), diff: null }, refused: null, review: false });
    flushSync();
    vi.useFakeTimers();
    const first = { sha: 'aaaaaaa', subject: 'one' };

    push({
      wire: {
        ...record(
          IDLE,
          [],
          [],
          null,
          [first, { sha: 'bbbbbbb', subject: 'two' }],
          2,
          { state: 'current' },
          'develop',
          { state: 'behind', behind: 1 },
        ),
        diff: null,
        work: { branch: 'other', dirt: 'clean' },
      },
      refused: null,
      review: false,
    });
    flushSync();
    vi.advanceTimersByTime(10_001);
    flushSync();
    expect(seat.rereads, 'an ordinary record whose stamp moved asked a review read').toEqual([]);

    vi.useRealTimers();
    push({ wire: record(IDLE), refused: null, review: true });
    flushSync();
    await settle(() => document.querySelector('.rv-body') !== null);
    expect(document.querySelector('.pending'), 'the review answer landed the canvas').toBeNull();
    expect(document.querySelector('.rv-body'), 'a record carrying a diff drew it').not.toBeNull();
  });

  /**
   * **An outrun-absorbed first record asks once for a fresh diff.** The
   * absorb hands the page the frames' newer chain and base with an answer's
   * diff encoded before them - a diff older than the stamp beside it.
   * Baselining on that record would draw the older diff under the newer stamp
   * until the stamp moved again, so the page asks its own read once and draws
   * the fresh answer.
   */
  it('asks one read when the first diff-carrying record came from an outrun absorb', async () => {
    seat.rereads = [];
    app = mount(Review, {
      target: document.body,
      props: { connection: connection(), slot: SLOT, dictation: true },
    });
    flushSync();
    vi.useFakeTimers();

    const diffWith = (path: string, text: string): unknown => ({
      state: 'populated',
      files: [
        {
          path,
          oldPath: null,
          status: 'modified',
          binary: false,
          submodule: false,
          truncated: false,
          hunks: [
            {
              oldStart: 1,
              oldCount: 1,
              newStart: 1,
              newCount: 1,
              lines: [{ kind: 'context', text, oldLine: 1, newLine: 1 }],
            },
          ],
        },
      ],
    });
    const chain = [
      { sha: 'aaaaaaa', subject: 'one' },
      { sha: 'bbbbbbb', subject: 'two' },
    ];
    push({
      wire: record(
        IDLE,
        [],
        [],
        diffWith('src/stale.rs', 'stale-line'),
        chain,
        2,
        { state: 'current' },
        'main',
        { state: 'current' },
      ),
      refused: null,
      review: true,
      outran: true,
    });
    flushSync();
    expect(seat.rereads, 'the debounce runs first').toEqual([]);
    vi.advanceTimersByTime(2_001);
    flushSync();
    expect(seat.rereads, 'the outrun-absorbed diff asked a fresh review read').toEqual([
      { review: true },
    ]);

    // The fresh answer lands with the same stamp and a new diff: it draws, and
    // asks nothing more.
    push({
      wire: record(
        IDLE,
        [],
        [],
        diffWith('src/fresh.rs', 'fresh-line'),
        chain,
        2,
        { state: 'current' },
        'main',
        { state: 'current' },
      ),
      refused: null,
      review: true,
      outran: false,
    });
    flushSync();
    vi.advanceTimersByTime(10_001);
    flushSync();
    expect(seat.rereads, 'the fresh answer asked nothing more').toEqual([{ review: true }]);

    vi.useRealTimers();
    await settle(() => document.querySelector('[data-path="src/fresh.rs"]') !== null);
    expect(
      document.querySelector('[data-path="src/stale.rs"]'),
      'the older outrun diff is replaced by the fresh one',
    ).toBeNull();
  });

  it('asks nothing while the page is hidden, and holds an owed ask for the return', async () => {
    await draw([], [], true, DIFF, [{ sha: 'aaaaaaa', subject: 'one' }], 1, { state: 'current' });
    vi.useFakeTimers();
    const hidden = vi.spyOn(document, 'hidden', 'get').mockReturnValue(true);

    // A move while hidden schedules nothing and marks an ask owed.
    push({
      wire: record(
        IDLE,
        [],
        [],
        DIFF,
        [
          { sha: 'aaaaaaa', subject: 'one' },
          { sha: 'bbbbbbb', subject: 'two' },
        ],
        2,
        { state: 'current' },
      ),
      refused: null,
      review: true,
    });
    flushSync();
    vi.advanceTimersByTime(10_001);
    flushSync();
    expect(seat.rereads, 'a hidden page read while nobody was looking').toEqual([]);

    // The page comes back: the owed ask runs once.
    hidden.mockReturnValue(false);
    document.dispatchEvent(new Event('visibilitychange'));
    flushSync();
    vi.advanceTimersByTime(2_001);
    flushSync();
    expect(seat.rereads, 'the return asks the read it owed').toEqual([{ review: true }]);

    // A second visibility event with nothing owed asks nothing more.
    document.dispatchEvent(new Event('visibilitychange'));
    flushSync();
    vi.advanceTimersByTime(10_001);
    flushSync();
    expect(seat.rereads, 'a stale owed flag asked twice').toEqual([{ review: true }]);
  });

  it('holds an ask armed while visible when the page goes hidden before it fires', async () => {
    await draw([], [], true, DIFF, [{ sha: 'aaaaaaa', subject: 'one' }], 1, { state: 'current' });
    vi.useFakeTimers();
    const hidden = vi.spyOn(document, 'hidden', 'get').mockReturnValue(false);

    push({
      wire: record(
        IDLE,
        [],
        [],
        DIFF,
        [
          { sha: 'aaaaaaa', subject: 'one' },
          { sha: 'bbbbbbb', subject: 'two' },
        ],
        2,
        { state: 'current' },
      ),
      refused: null,
      review: true,
    });
    flushSync();
    // The debounce is armed; the page goes hidden before it fires.
    hidden.mockReturnValue(true);
    vi.advanceTimersByTime(2_001);
    flushSync();
    expect(seat.rereads, 'an armed ask read while the page was hidden').toEqual([]);

    hidden.mockReturnValue(false);
    document.dispatchEvent(new Event('visibilitychange'));
    flushSync();
    vi.advanceTimersByTime(2_001);
    flushSync();
    expect(seat.rereads, 'the return asks the held read once').toEqual([{ review: true }]);
  });

  it('asks nothing on a visibility return when no stamp moved while hidden', async () => {
    await draw([], [], true, DIFF, [{ sha: 'aaaaaaa', subject: 'one' }], 1, { state: 'current' });
    vi.useFakeTimers();
    const hidden = vi.spyOn(document, 'hidden', 'get').mockReturnValue(true);

    push({
      wire: record(IDLE, [], [], DIFF, [{ sha: 'aaaaaaa', subject: 'one' }], 1, {
        state: 'current',
      }),
      refused: null,
      review: true,
    });
    flushSync();
    hidden.mockReturnValue(false);
    document.dispatchEvent(new Event('visibilitychange'));
    flushSync();
    vi.advanceTimersByTime(10_001);
    flushSync();
    expect(seat.rereads, 'a return with nothing owed asked a read').toEqual([]);
  });

  it('clears a pending ask and removes the visibility listener on unmount', async () => {
    const added = vi.spyOn(document, 'addEventListener');
    const removed = vi.spyOn(document, 'removeEventListener');
    await draw([], [], true, DIFF, [{ sha: 'aaaaaaa', subject: 'one' }], 1, { state: 'current' });
    const listened = added.mock.calls
      .filter(([name]) => name === 'visibilitychange')
      .map(([, fn]) => fn);
    expect(listened.length, 'precondition: the page listens for the return').toBeGreaterThan(0);
    vi.useFakeTimers();

    push({
      wire: record(
        IDLE,
        [],
        [],
        DIFF,
        [
          { sha: 'aaaaaaa', subject: 'one' },
          { sha: 'bbbbbbb', subject: 'two' },
        ],
        2,
        { state: 'current' },
      ),
      refused: null,
      review: true,
    });
    flushSync();
    expect(seat.rereads, 'precondition: the moved stamp armed the debounce').toEqual([]);

    if (app !== null) await unmount(app);
    app = null;
    flushSync();
    vi.advanceTimersByTime(10_001);
    flushSync();

    expect(seat.rereads, 'a pending ask ran after the page left').toEqual([]);
    const taken = removed.mock.calls
      .filter(([name]) => name === 'visibilitychange')
      .map(([, fn]) => fn);
    expect(
      listened.every((fn) => taken.includes(fn)),
      'the visibility listener was left on the document',
    ).toBe(true);
  });

  /** The page mounted once over two seats it can be handed between. */
  function openTwo(): { flip: () => void } {
    seat.rereads = [];
    seat.asked = [];
    seat.watched = [];
    seat.cleared = [];
    // `mount` hands back the component's exports, and the test drives the
    // switch through them.
    const column = mount(SlotHarness, {
      target: document.body,
      props: { connection: connection(), first: SLOT, second: SLOT_B, dictation: true },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();
    return column;
  }

  /** The record an answer carries, for the seat it answers. */
  function answered(
    at: SessionSlot,
    commits: { sha: string; subject: string }[],
    total: number,
  ): unknown {
    return {
      ...record(IDLE, [], [], DIFF, commits, total, { state: 'current' }, 'main', {
        state: 'current',
      }),
      slot: at,
    };
  }

  const ONE = { sha: 'aaaaaaa', subject: 'one' };
  const TWO = { sha: 'bbbbbbb', subject: 'two' };

  it('drops a pending ask when the page is handed another seat', () => {
    const column = openTwo();
    push({ wire: answered(SLOT, [ONE], 1), refused: null, review: true });
    flushSync();
    expect(seat.rereads, 'precondition: the first answer is the baseline').toEqual([]);

    vi.useFakeTimers();
    push({ wire: answered(SLOT, [ONE, TWO], 2), refused: null, review: true });
    flushSync();
    expect(seat.rereads, 'precondition: the moved stamp armed the debounce').toEqual([]);

    column.flip();
    flushSync();
    push({ wire: answered(SLOT_B, [], 0), refused: null, review: true });
    flushSync();
    vi.advanceTimersByTime(10_001);
    flushSync();

    expect(seat.rereads, 'a pending ask from the first seat read the second').toEqual([]);
    expect(
      seat.asked.filter((call) => call.slot === SLOT_B),
      'the second seat was asked before it owed a read',
    ).toEqual([]);
  });

  it('holds no owed ask from a seat the page no longer holds', () => {
    const column = openTwo();
    push({ wire: answered(SLOT, [ONE], 1), refused: null, review: true });
    flushSync();

    vi.useFakeTimers();
    const hidden = vi.spyOn(document, 'hidden', 'get').mockReturnValue(true);
    push({ wire: answered(SLOT, [ONE, TWO], 2), refused: null, review: true });
    flushSync();
    vi.advanceTimersByTime(10_001);
    flushSync();
    expect(seat.rereads, 'a hidden page read while nobody was looking').toEqual([]);

    column.flip();
    flushSync();
    hidden.mockReturnValue(false);
    document.dispatchEvent(new Event('visibilitychange'));
    flushSync();
    vi.advanceTimersByTime(10_001);
    flushSync();

    expect(seat.rereads, "the first seat's owed ask ran for the second").toEqual([]);
    expect(
      seat.asked.filter((call) => call.slot === SLOT_B),
      "the return asked the second seat for the first seat's move",
    ).toEqual([]);
  });

  it("does not let the first seat's ask throttle the second seat's first move", () => {
    const column = openTwo();
    push({ wire: answered(SLOT, [ONE], 1), refused: null, review: true });
    flushSync();

    vi.useFakeTimers();
    push({ wire: answered(SLOT, [ONE, TWO], 2), refused: null, review: true });
    flushSync();
    vi.advanceTimersByTime(2_001);
    flushSync();
    expect(seat.rereads, 'precondition: the first seat asked its own read').toEqual([
      { review: true },
    ]);

    column.flip();
    flushSync();
    push({ wire: answered(SLOT_B, [ONE], 1), refused: null, review: true });
    flushSync();
    vi.advanceTimersByTime(2_001);
    flushSync();
    expect(seat.rereads, "the second seat's first answer is its baseline").toEqual([
      { review: true },
    ]);

    push({ wire: answered(SLOT_B, [ONE, TWO], 2), refused: null, review: true });
    flushSync();
    expect(seat.rereads, 'the debounce runs first').toEqual([{ review: true }]);
    vi.advanceTimersByTime(2_001);
    flushSync();
    expect(seat.rereads, "the second seat's ask waited on the first seat's floor").toEqual([
      { review: true },
      { review: true },
    ]);
    expect(seat.asked.at(-1)?.slot, 'the ask named the second seat').toBe(SLOT_B);
  });
});

describe('the files half finishes the round too', () => {
  /** File one comment on the diff, so the round has a draft to seal. */
  async function draft(): Promise<void> {
    await openComment();
    const box = document.querySelector<HTMLTextAreaElement>('.rv-thread.comment .rv-txarea');
    if (box === null) throw new Error('the comment box drew no field');
    box.value = 'a drafted comment';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    const file = [
      ...document.querySelectorAll<HTMLButtonElement>('.rv-thread.comment button'),
    ].find((button) => button.textContent?.trim() === 'comment');
    if (file === undefined) throw new Error('the comment box drew no comment action');
    file.click();
    await settle(() => sent.some((held) => typeof held === 'object' && held !== null));
  }

  /**
   * **The summary's box follows the half that draws it** (the maintainer, 2026-10-16):
   * the files half's finish row is the round's own box, so the dictation key
   * speaks into it and the words land there. A rule that knew only the
   * conversation half's copy would leave a reader dictating into a box that
   * is not on screen.
   */
  it("takes the key in the files half's own finish row", async () => {
    await draw();
    await draft();
    const button = document.querySelector<HTMLButtonElement>('.rv-finishbar .rv-finish');
    button?.click();
    await settle(() => document.querySelector('.rv-finishbar .rv-txarea') !== null);

    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    await opened();
    expect(wire(), 'the key began no take in the row the reader opened').toContain(
      'dictate_stream',
    );

    push({ wire: record(TAKE), refused: null });
    flushSync();
    push({ wire: record(LANDED), refused: null });
    flushSync();
    await new Promise((resolve) => setTimeout(resolve, TAP_MS + 100));
    window.dispatchEvent(
      new KeyboardEvent('keyup', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.rv-finishbar .takeline'),
          'the bar goes with the take',
        ).toBeNull();
      },
      { timeout: 2000 },
    );

    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-finishbar .rv-txarea')?.value,
      'the key take went somewhere the reader cannot see',
    ).toBe('this read is the whole input');
  });

  /**
   * **A press opens the round's row, and the seal returns the reader to the
   * seat's chat** (the maintainer, 2026-10-16; the landing 2026-10-28): a
   * `finish review (N)` control in the files half opens the page's own
   * finish row in place, the summary field takes the caret, and Enter seals
   * the round - after which the page closes onto the seat's conversation,
   * the way a hand-off's Done does.
   */
  it('opens the row on a press, takes the caret, and seals on Enter', async () => {
    await draw();
    await draft();
    // A route the seal must move off, so the landing assertion below is this
    // seal's to prove and not a value an earlier case left behind.
    currentRoute.set({ name: 'home' });

    const button = document.querySelector<HTMLButtonElement>('.rv-finishbar .rv-finish');
    expect(button, 'the files half drew its finish control').not.toBeNull();
    expect(button?.textContent?.trim(), 'naming the drafts it would seal').toContain('(1)');

    button?.click();
    await settle(() => document.querySelector('.rv-finishbar .rv-txarea') !== null);

    expect(document.activeElement, 'the field a press opened takes the caret').toBe(
      document.querySelector('.rv-finishbar .rv-txarea'),
    );
    // **The sealing button keeps the row's right edge** (the maintainer, 2026-10-28):
    // the acts row's last control is the button, so the second press lands in
    // the corner the collapsed control had.
    expect(
      document.querySelector('.rv-finishbar .rv-finishacts')?.lastElementChild,
      'the button holds the row-end, not the mic',
    ).toBe(document.querySelector('.rv-finishbar .rv-finish'));

    sent = [];
    const field = document.querySelector<HTMLTextAreaElement>('.rv-finishbar .rv-txarea');
    if (field === null) throw new Error('the files half drew no summary field');
    field.value = 'the round summary';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    field.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
    );
    await settle(() => document.querySelector('.rv-finishbar .rv-txarea') === null);

    expect(
      sent.some((held) => typeof held === 'object' && held !== null && 'submit_review' in held),
      'the seal the conversation half runs, from the files half',
    ).toBe(true);
    expect(
      document.querySelector('.rv-finishbar .rv-finish'),
      'and the row collapsed back to its control',
    ).not.toBeNull();
    expect(get(currentRoute), 'the sealed round leaves the reader with the agent').toEqual({
      name: 'session',
      slot: SLOT,
    });
  });

  /**
   * **A live take seals nothing** (the maintainer, 2026-10-28): the seal closes the
   * page, so words the take is still carrying would close with it and never
   * reach the box. The button waits for the take to settle.
   */
  it('will not seal while the summary take is still running', async () => {
    await draw();
    await draft();
    document.querySelector<HTMLButtonElement>('.rv-finishbar .rv-finish')?.click();
    await settle(() => document.querySelector('.rv-finishbar .rv-txarea') !== null);

    micIn('.rv-finishbar').click();
    await opened();
    push({ wire: record(TAKE), refused: null });
    flushSync();

    expect(
      document.querySelector<HTMLButtonElement>('.rv-finishbar .rv-finish')?.disabled,
      'a take is still carrying words into the box the seal would close',
    ).toBe(true);
  });
});

describe("the diff half draws the files view's own glyphs", () => {
  /**
   * **One tree, one set of marks** (the maintainer, 2026-10-28): the diff half's file
   * tree is the files page's own rows, so a reader recognises a folder and a
   * file by the same glyph in both places. A tree drawn without icons makes
   * the same paths read as two different listings.
   */
  it('gives a folder row and a file row their icons', async () => {
    await draw();
    const dir = document.querySelector('.rv-files .rv-dir');
    const file = document.querySelector('.rv-files .rv-frow');
    expect(dir, 'the fixture drew no folder row').not.toBeNull();
    expect(file, 'the fixture drew no file row').not.toBeNull();
    // **Each row's own kind decides its glyph**, so the two maps are asserted
    // separately: a row drawn with the wrong kind's icon reads as a folder
    // that opens a file.
    expect(
      dir?.querySelector('img.rv-icon')?.getAttribute('src'),
      "a folder row draws the folder map's own glyph",
    ).toBe(folderIcon('src', true));
    expect(
      file?.querySelector('img.rv-icon')?.getAttribute('src'),
      "a file row draws the file map's own glyph",
    ).toBe(fileIcon('src/a.rs'));
  });
});

describe('the lines a diff left out', () => {
  /**
   * **A revealed line's comment is anchored from the file read.** The door on
   * an expanded line, the box it opens and the anchor the page files are one
   * path the record cannot check: the line is not in the hunks, so its text
   * and neighbours must come from the content. The plausible regression is a
   * door that opens but files the anchor from the wrong source - no line
   * text, or a neighbour set from a hunk - which lands outdated or on
   * unrelated code.
   */
  it('files a comment on a revealed line with the content neighbours', async () => {
    await draw([], [], true, BIG_GAP);
    pushMessage({
      kind: 'file_content',
      session: SLOT,
      path: 'src/a.rs',
      sha: null,
      content: { state: 'read', lines: BIG_LINES, truncated: false },
    });
    await settle(() => document.querySelector('.rv-gapbtn') !== null);

    const down = [...document.querySelectorAll<HTMLButtonElement>('.rv-gapbtn')].find((button) =>
      (button.getAttribute('aria-label') ?? '').includes('the next 20'),
    );
    if (down === undefined) throw new Error('the page drew no down strip');
    down.click();
    await settle(
      () => document.querySelector('button[aria-label="comment on the new line 9"]') !== null,
    );

    document
      .querySelector<HTMLButtonElement>('button[aria-label="comment on the new line 9"]')
      ?.click();
    await settle(() => document.querySelector('.rv-thread.comment') !== null);
    const box = document.querySelector<HTMLTextAreaElement>('.rv-thread.comment .rv-txarea');
    if (box === null) throw new Error('the comment box drew no field');
    box.value = 'a comment on a revealed line';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    [...document.querySelectorAll<HTMLButtonElement>('.rv-thread.comment button')]
      .find((button) => (button.textContent ?? '').trim() === 'comment')
      ?.click();
    await settle(() =>
      sent.some(
        (command) =>
          (command as { upsert_review_thread?: unknown }).upsert_review_thread !== undefined,
      ),
    );

    const command = sent.find(
      (held) => (held as { upsert_review_thread?: unknown }).upsert_review_thread !== undefined,
    ) as { upsert_review_thread: { thread: { anchor: Record<string, unknown> } } };
    expect(command.upsert_review_thread.thread.anchor, 'the anchor the file read gives').toEqual({
      path: 'src/a.rs',
      side: 'New',
      line: 9,
      content_hash: anchorHash('l9').toString(),
      context: ['l6', 'l7', 'l8', 'l10', 'l11', 'l12'],
      base_ref: 'main',
    });
  });

  /**
   * **The read is asked when the file is drawn**, not when a control is
   * pressed: the answer is what decides whether a control exists at all, so
   * a door that would open on a read that cannot fill it is never drawn.
   */
  it('asks for the file the canvas draws, and draws the control its answer earns', async () => {
    await draw([], [], true, TWO_HUNKS);

    expect(
      asked.map((held) => held.path),
      'the canvas asked for the drawn file',
    ).toEqual(['src/a.rs']);
    expect(asked[0]?.sha, 'in the all-changes scope, against the branch tip').toBeNull();
    expect(
      document.querySelector('.rv-gapbtn'),
      'no control before the read landed: a door nothing could fill yet',
    ).toBeNull();

    pushMessage({
      kind: 'file_content',
      session: SLOT,
      path: 'src/a.rs',
      sha: null,
      content: { state: 'read', lines: LINES, truncated: false },
    });
    await settle(() => document.querySelector('.rv-gapbtn') !== null);

    const control = document.querySelector('.rv-gapbtn');
    expect(
      control?.getAttribute('aria-label'),
      'the accessible name carries what the glyph cannot',
    ).toBe('show all 2 hidden lines of src/a.rs');
    expect(control?.getAttribute('title'), "and the tooltip is GitHub's own word").toBe(
      'Expand All',
    );
    // **The hunk header's own gutter cell is the control's place** (the maintainer,
    // 2026-10-16, from the look): a strip in the line-number column of a row
    // the diff already draws, the way GitHub puts it, rather than a strip
    // row of its own.
    expect(
      control?.closest('td')?.className,
      'the control is drawn in the hunk header, in the numbers column',
    ).toContain('hunk-action');
    expect(
      control?.closest('tr')?.className,
      "and on a row of the viewer's own table rather than an inserted strip",
    ).not.toContain('rv-insert');
    // A gap this small opens in one press, so the strip is the two-way
    // glyph - GitHub's own choice for a gap one fetch fills.
    expect(control?.querySelector('use')?.getAttribute('href'), 'the two-way glyph').toBe(
      '#i-unfold',
    );

    // **The press re-emits the file's diff text with the gap drawn as
    // context**, which is the only way the viewer can number those rows: a
    // heading that kept its old counts would number every hunk below wrong.
    // The gap closed, the two hunks now run together under one heading.
    control?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    await settle(() => document.querySelector('.rv-gapbtn') === null);

    const text = viewer.built.at(-1) ?? '';
    expect(text, 'the closed gap joins the hunks into one block').toContain(
      '@@ -1,4 +1,4 @@\n one\n two\n three\n four\n',
    );
    expect(
      text.split('\n').filter((held) => held.startsWith('@@')),
      'and the second heading is gone',
    ).toEqual(['@@ -1,4 +1,4 @@']);
  });

  /**
   * **An answer belongs to the scope that asked for it.** A reader who steps
   * to another commit before it lands comes back to a scope whose answer is
   * in hand: keyed to the scope on screen the answer would be dropped, and
   * the ask it was remembered under would keep that scope control-less for
   * good, with nothing on screen to say why.
   */
  it('keeps an answer for the scope that asked, and draws it on the way back', async () => {
    await draw([], [], true, TWO_HUNKS, [{ sha: 'abc123', subject: 'the first commit' }]);
    expect(
      asked.map((held) => held.sha),
      'the scope on screen asked first',
    ).toEqual([null]);

    // The reader steps away - the commit's own layer is not fetched in this
    // harness, so the canvas draws its "Reading the commit..." state - and
    // the answer for the scope they left arrives while they are gone.
    press('next scope');
    pushMessage({
      kind: 'file_content',
      session: SLOT,
      path: 'src/a.rs',
      sha: null,
      content: { state: 'read', lines: LINES, truncated: false },
    });
    flushSync();
    paint();
    expect(
      document.querySelector('.rv-gapbtn'),
      'and the answer draws nothing for the scope on screen',
    ).toBeNull();

    // Back: the control is drawn from the answer that landed, with no second
    // ask for a scope whose content is already in hand.
    press('previous scope');
    await settle(() => document.querySelector('.rv-gapbtn') !== null);
    expect(
      document.querySelector('.rv-gapbtn')?.getAttribute('aria-label'),
      'the control the late answer earned',
    ).toBe('show all 2 hidden lines of src/a.rs');
    expect(
      asked.map((held) => held.sha),
      'and no ask was repeated',
    ).toEqual([null]);
  });

  /**
   * **A one-line gap is named in the singular.** The accessible name is the
   * only place the count is spelled, and a lone remaining line is the case a
   * builder that concatenates a numeral and a fixed plural gets wrong - the
   * plausible regression is dropping the singular branch while simplifying
   * the label into one template.
   */
  it('names a one-line gap in the singular', async () => {
    // The hunks carry lines 1 and 2, then 4: the gap holds line 3 alone. The
    // rows are the stood-in viewer's own, so the anchor the control hangs off
    // is one it has drawn.
    await draw([], [], true, {
      state: 'populated',
      files: [
        {
          ...TWO_HUNKS.files[0],
          hunks: [
            {
              oldStart: 1,
              oldCount: 2,
              newStart: 1,
              newCount: 2,
              lines: [
                { kind: 'context', text: 'one', oldLine: 1, newLine: 1 },
                { kind: 'context', text: 'two', oldLine: 2, newLine: 2 },
              ],
            },
            {
              oldStart: 4,
              oldCount: 1,
              newStart: 4,
              newCount: 1,
              lines: [{ kind: 'context', text: 'four', oldLine: 4, newLine: 4 }],
            },
          ],
        },
      ],
    });
    pushMessage({
      kind: 'file_content',
      session: SLOT,
      path: 'src/a.rs',
      sha: null,
      content: { state: 'read', lines: ['one', 'two', 'three', 'four'], truncated: false },
    });
    await settle(() => document.querySelector('.rv-gapbtn') !== null);

    expect(
      document.querySelector('.rv-gapbtn')?.getAttribute('aria-label'),
      'one hidden line, named as one line',
    ).toBe('show all 1 hidden line of src/a.rs');
  });

  /**
   * **A placed comment outside the hunks is drawn on a reload.** A comment
   * written on a revealed line resolves outside the diff's hunks, and a
   * reload starts with every gap closed - without the page opening the gap
   * holding it, the card has no row and the stepper counts a comment that is
   * not on screen. The plausible regression is dropping that opening as a
   * nicety, which leaves the comment invisible until the reader happens to
   * expand its gap.
   */
  it('opens the gap holding a placed comment outside the hunks', async () => {
    await draw([], [], true, TWO_HUNKS);
    pushMessage({
      kind: 'file_content',
      session: SLOT,
      path: 'src/a.rs',
      sha: null,
      content: { state: 'read', lines: LINES, truncated: false },
    });
    await settle(() => document.querySelector('.rv-gapbtn') !== null);
    expect(
      document.querySelector('.rv-gapbtn')?.getAttribute('aria-label'),
      'both lines are hidden before the comment is read',
    ).toBe('show all 2 hidden lines of src/a.rs');

    const placed = {
      ...THREAD,
      id: 't3',
      anchor: { ...THREAD.anchor, line: 3 },
      resolution: { state: 'placed', line: 3, moved_from: null },
    };
    push({ wire: record(IDLE, [placed], [], TWO_HUNKS, []), refused: null });
    await settle(
      () =>
        document.querySelector('.rv-gapbtn')?.getAttribute('aria-label') ===
        'show all 1 hidden line of src/a.rs',
    );
    expect(
      viewer.built.at(-1),
      'and the revealed line reached the viewer, so the row is drawn',
    ).toContain('three');
  });

  /**
   * **A comment the read cannot reach is still somewhere.** A placed thread
   * whose line sits outside the hunks and whose file read failed cannot be
   * drawn in the table or revealed by a gap; the file's section says where
   * it is, so the tally and the comment stepper never count nothing.
   */
  it('draws a comment the file read cannot reach as a parked line', async () => {
    await draw([], [], true, TWO_HUNKS);
    const placed = {
      ...THREAD,
      id: 't9',
      anchor: { ...THREAD.anchor, line: 9 },
      resolution: { state: 'placed', line: 9, moved_from: null },
    };
    push({ wire: record(IDLE, [placed], [], TWO_HUNKS, []), refused: null });
    await settle(() => document.querySelector('.rv-parked') !== null);

    expect(document.querySelector('.rv-parked')?.textContent, 'it names its line').toContain(
      'line 9',
    );
    expect(document.querySelector('.rv-parked')?.textContent, 'and why it is parked').toContain(
      'the file content is not in hand',
    );
  });

  /**
   * **A long gap wears GitHub's own pair of strips, one per end, and steps
   * open a screenful a press.** The maintainer, 2026-10-16, from the look: between two
   * hunks GitHub draws the down strip at the top of the header's gutter and
   * the up strip under it, the gap below the last hunk gets a row of its own
   * after the file's last line, and a press moves twenty lines from the end
   * it names. The plausible regression is a press opening the whole gap at
   * once - a jump of hundreds of lines where the reader asked for the next
   * screenful - the strips stacked in the other order, or the
   * below-the-last-hunk control riding a hunk header it has no business on.
   */
  it('draws the pair of strips on a long gap, and steps it a screenful a press', async () => {
    await draw([], [], true, BIG_GAP);
    pushMessage({
      kind: 'file_content',
      session: SLOT,
      path: 'src/a.rs',
      sha: null,
      content: { state: 'read', lines: BIG_LINES, truncated: false },
    });
    await settle(() => document.querySelector('.rv-gapbtn') !== null);

    // The gap between the hunks (lines 2..29) is longer than one press
    // fills: two strips in the header's gutter cell, the down one first.
    const headerStrips = (): HTMLButtonElement[] => [
      ...document.querySelectorAll<HTMLButtonElement>(
        'tr:not(.rv-gaprow) td[class*="hunk-action"] button.rv-gapbtn',
      ),
    ];
    expect(headerStrips().length, 'one strip per end of the gap between the hunks').toBe(2);
    expect(headerStrips().map((held) => held.title)).toEqual(['Expand Down', 'Expand Up']);
    expect(headerStrips().map((held) => held.getAttribute('aria-label'))).toEqual([
      'show the next 20 hidden lines of src/a.rs',
      'show the previous 20 hidden lines of src/a.rs',
    ]);
    expect(headerStrips().map((held) => held.querySelector('use')?.getAttribute('href'))).toEqual([
      '#i-fold-down',
      '#i-fold-up',
    ]);
    expect(
      headerStrips()[0]?.closest('tr')?.querySelector('td[class*="hunk-content"]')?.textContent,
      "both ride the following hunk's own header",
    ).toContain('@@ -30,1 +30,1 @@');

    // The gap below the last hunk gets a row of its own, right after the
    // file's last drawn line and empty but for its strip.
    const bottomRow = document.querySelector('tr.rv-gaprow');
    expect(bottomRow, 'a row after the last line, holding the control').not.toBeNull();
    expect(
      bottomRow?.previousElementSibling?.querySelector('span[data-line-new-num]')?.textContent,
      "drawn under the file's last drawn line",
    ).toBe('30');
    const bottom = bottomRow?.querySelector('button.rv-gapbtn');
    expect(bottom?.getAttribute('title'), 'the rest of the file fits one press').toBe('Expand All');
    expect(bottom?.querySelector('use')?.getAttribute('href')).toBe('#i-unfold');

    // A press opens exactly one screenful, and no more.
    headerStrips()[0]?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    await settle(() => headerStrips().length === 1 && headerStrips()[0]?.title === 'Expand All');

    const text = viewer.built.at(-1) ?? '';
    expect(text, 'the down press drew the twenty lines below the first hunk').toContain(
      '@@ -1,21 +1,21 @@',
    );
    expect(text, 'and stopped there').not.toContain(' l22\n');
    expect(
      headerStrips().length,
      'the remainder now fits one press, so the pair collapses to the one control',
    ).toBe(1);

    // The last press closes the gap, and the hunks run together.
    headerStrips()[0]?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    await settle(() => headerStrips().length === 0);

    const joined = viewer.built.at(-1) ?? '';
    expect(
      joined.split('\n').filter((held) => held.startsWith('@@')),
      'one heading for the whole run, the second header gone',
    ).toEqual(['@@ -1,30 +1,30 @@']);
  });

  /**
   * **An ask the socket did not carry is asked again.** A connection that
   * goes down mid-ask never answers it, so the remembered key comes off and
   * the scope asks afresh when the socket is back - otherwise the reader's
   * file stays control-less with nothing on screen to say why.
   */
  it('asks again for a read the connection dropped', async () => {
    await draw([], [], true, TWO_HUNKS);
    expect(
      asked.map((held) => held.path),
      'the read the draw asked for',
    ).toEqual(['src/a.rs']);

    pushStatus('closed');
    pushStatus('open');
    await settle(() => asked.length > 1);

    expect(
      asked.map((held) => held.path),
      'the same file, asked again rather than remembered',
    ).toEqual(['src/a.rs', 'src/a.rs']);
  });

  /** An added file's one hunk is its whole content: no lines are left out,
   *  so there is no control to earn and no read worth asking for. */
  it('asks nothing for a file with no gap to fill', async () => {
    await draw([], [], true, {
      state: 'populated',
      files: [{ ...TWO_HUNKS.files[0], status: 'added' }],
    });
    await settle(() => document.querySelector('.rv-frow') !== null);

    expect(asked, 'no read for a file whose hunks carry all of it').toEqual([]);
  });

  /** A read that refused earns no control: the page draws no door onto a
   *  read the server answers with a refusal. */
  it('draws no control for a file whose read refused', async () => {
    await draw([], [], true, TWO_HUNKS);

    pushMessage({
      kind: 'file_content',
      session: SLOT,
      path: 'src/a.rs',
      sha: null,
      content: { state: 'failed', why: 'no file at src/a.rs in HEAD' },
    });
    await settle(() => asked.length > 0);

    expect(document.querySelector('.rv-gapbtn'), 'no door onto a refused read').toBeNull();
  });

  /**
   * **An unrevealed line takes no door.** A line the hunks do not carry is
   * drawn only by an expansion, and its anchor comes from the file read:
   * with no reveal there is no line to place, so the page offers nothing.
   * A revealed one takes a door and its comment lands (the reveal's own
   * test above).
   */
  it('draws no door, and opens no box, on a line no press has revealed', async () => {
    await draw();

    const rows = [...document.querySelectorAll('tr.diff-line')];
    const uncarried = rows.find((row) => row.querySelector('span[data-line-new-num="9"]') !== null);
    expect(uncarried, 'the stood-in viewer drew the uncarried line').toBeDefined();
    expect(uncarried?.querySelector('button.rv-add'), 'no door on it').toBeNull();

    uncarried?.querySelector<HTMLElement>('td.diff-line-content')?.click();
    flushSync();
    expect(
      document.querySelector('.rv-thread.comment'),
      'and a click on it opens no box',
    ).toBeNull();
  });
});

describe('a scope and its threads', () => {
  /** A comment written inside a commit, whose line the branch still carries -
   *  the server resolved it there, by content. */
  const SCOPED = {
    ...THREAD,
    id: 't-scoped',
    commit: 'abc123',
    comments: [
      { author: { kind: 'user' }, text: 'written inside a commit', at: 'x', review_id: null },
    ],
    resolution: { state: 'placed', line: 4, moved_from: null },
  };
  /** And one the branch no longer shows where it was. */
  const SCOPED_GONE = {
    ...THREAD,
    id: 't-scoped-gone',
    commit: 'abc123',
    comments: [
      { author: { kind: 'user' }, text: 'the branch lost this one', at: 'x', review_id: null },
    ],
    resolution: { state: 'outdated', reason: 'gone' },
  };

  /**
   * **A thread written inside a commit draws in all changes too**, where the
   * branch's diff still carries its line: the resolver placed it by content,
   * and the page draws it at that landing rather than hiding it in the
   * commit's own scope.
   */
  it('draws a comment written inside a commit on the all-changes canvas', async () => {
    await draw([SCOPED]);
    await settle(() => document.querySelector('tr.rv-insert') !== null);

    expect(
      document.querySelector('tr.rv-insert')?.textContent,
      'the commit-scoped thread, on the branch canvas',
    ).toContain('written inside a commit');
  });

  /**
   * **A commit thread the branch no longer carries parks rather than being
   * guessed onto its commit-numbered line** - that number addresses
   * unrelated code in this numbering, and its own commit's view still draws
   * it where it was written.
   */
  it('parks a commit thread the branch no longer carries', async () => {
    await draw([SCOPED_GONE]);
    await openConversation();

    const parked = document.querySelector('.thread.parked');
    expect(parked, 'the thread the branch cannot place parked').not.toBeNull();
    expect(parked?.textContent, 'with its own words').toContain('the branch lost this one');
  });
});

describe("the take's bar", () => {
  it("takes the line of the box that began the take, and no other box's", async () => {
    await draw([THREAD]);
    await openComment();
    await openReply();

    micIn('.rv-thread.comment').click();
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.rv-thread.comment .takeline'),
          'the bar took the line of the box whose mic was pressed',
        ).not.toBeNull();
      },
      { timeout: 2000 },
    );

    // The reply box is open beside it, so a bar drawn for every box on screen
    // would show here - the take is the comment box's, and the reply box keeps
    // drawing its field.
    expect(
      document.querySelector('.rv-reply .tc'),
      "and drew nothing in a box the take is not this one's",
    ).toBeNull();
    expect(
      document.querySelector('.rv-reply .rv-txarea'),
      'which still draws the field it was drawing',
    ).not.toBeNull();
  });
});

describe("a take's end", () => {
  /**
   * **A take goes with its box.** Closing the box mid-take ends the take:
   * without it the microphone keeps capturing into a box nothing draws, and
   * the words land where the reader cannot see them.
   */
  it('ends the take when its box closes', async () => {
    await draw();
    await openComment();

    micIn('.rv-thread.comment').click();
    await opened();
    push({ wire: record(TAKE), refused: null });
    flushSync();
    sent = [];

    const cancel = [
      ...document.querySelectorAll<HTMLButtonElement>('.rv-thread.comment .rv-acts button'),
    ].find((button) => button.textContent?.trim() === 'cancel');
    if (cancel === undefined) throw new Error('the comment box drew no cancel');
    cancel.click();
    flushSync();

    expect(sent, 'a take outlived the box that began it').toEqual([
      { dictate_stop: { key: SLOT, submit: false } },
    ]);
  });

  /**
   * **A take this page starts says when the device is feeding it nothing.**
   * The page builds its own Dictation, so the silence line has to reach ITS
   * take row: the composer's wiring alone would leave a silenced microphone
   * dictating a comment with nothing on screen saying so.
   */
  it('says a silent capture on the box it is dictated into', async () => {
    await draw();
    await openComment();
    // The clock is faked only for the take: the page's own draw settles on
    // real timers, and a frozen clock before it would hang the setup.
    vi.useFakeTimers();
    try {
      micIn('.rv-thread.comment').click();
      await opened();
      mic.held.onFrame?.(new Uint8Array(641));
      flushSync();

      vi.advanceTimersByTime(SILENT_NOTICE_MS + 1);
      flushSync();
      expect(
        document.querySelector('.rv-thread.comment .tc .silent')?.textContent,
        'the box says the capture is producing nothing',
      ).toContain('nothing is coming through it');
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **The summary's box is the conversation half's, so the files tab ends a
   * summary take too.** The box goes with the tab, and a take that kept
   * capturing would draw its bar nowhere and land its words out of sight.
   */
  it('ends a summary take when the conversation half goes', async () => {
    await draw();
    await openConversation();

    micIn('.rv-finishstack').click();
    await opened();
    push({ wire: record(TAKE), refused: null });
    flushSync();
    sent = [];

    const filesTab = [...document.querySelectorAll<HTMLButtonElement>('.rv-tabs > button')].find(
      (button) => button.textContent?.trim().startsWith('Files changed') === true,
    );
    if (filesTab === undefined) throw new Error('the page drew no Files tab');
    filesTab.click();
    flushSync();

    expect(sent, 'a summary take outlived the half that draws it').toEqual([
      { dictate_stop: { key: SLOT, submit: false } },
    ]);
  });

  /**
   * **A submitted take's words are never dropped silently.** With the record
   * transcribing, the reader closes the box; the words land afterwards, and
   * the box is opened again at the spot it began at so the reader sees them
   * instead of losing them silently.
   */
  it('opens the box again when the words land after it closed', async () => {
    await draw();
    await openComment();

    micIn('.rv-thread.comment').click();
    await opened();
    push({ wire: record(TAKE), refused: null });
    flushSync();
    // The finish: the release submits, and the capture drains before the
    // stop goes - the window the close below lands in.
    micIn('.rv-thread.comment').click();
    sent = [];

    const cancel = [
      ...document.querySelectorAll<HTMLButtonElement>('.rv-thread.comment .rv-acts button'),
    ].find((button) => button.textContent?.trim() === 'cancel');
    if (cancel === undefined) throw new Error('the comment box drew no cancel');
    cancel.click();
    await settle(() => document.querySelector('.rv-thread.comment') === null);

    // The drain runs on real timers: the stop that lands must be the
    // SUBMIT the reader chose, never the abandon a close would send.
    await vi.waitFor(
      () => {
        expect(wire(), 'the submitted take never reached the wire').toContain('"submit":true');
        expect(wire(), 'the close sent an abandon for a submitted take').not.toContain(
          '"submit":false',
        );
      },
      { timeout: 2000 },
    );

    push({ wire: record(TRANSCRIBING), refused: null });
    flushSync();
    push({ wire: record(LANDED), refused: null });
    flushSync();
    await settle(() => document.querySelector('.rv-thread.comment .rv-txarea') !== null);

    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-thread.comment .rv-txarea')?.value,
      'the words landed after the box closed and went nowhere the reader can see',
    ).toBe('this read is the whole input');
  });

  /**
   * **The reply reopens too, on the thread the take began on.** The comment
   * box's reopen is one branch of the same effect; a reply closed between
   * the release and the landing must come back on ITS thread, not another's
   * and not nowhere.
   */
  it('opens the reply box again on its thread when the words land after it closed', async () => {
    await draw([THREAD]);
    await openComment();
    await openReply();

    micIn('.rv-reply').click();
    await opened();
    push({ wire: record(TAKE, [THREAD]), refused: null });
    flushSync();
    micIn('.rv-reply').click();
    sent = [];

    const cancel = [
      ...document.querySelectorAll<HTMLButtonElement>('.rv-reply .rv-acts button'),
    ].find((button) => button.textContent?.trim() === 'cancel');
    if (cancel === undefined) throw new Error('the reply box drew no cancel');
    cancel.click();
    await settle(() => document.querySelector('.rv-reply') === null);
    await vi.waitFor(
      () => {
        expect(wire(), 'the submitted take never reached the wire').toContain('"submit":true');
      },
      { timeout: 2000 },
    );

    push({ wire: record(TRANSCRIBING, [THREAD]), refused: null });
    flushSync();
    push({ wire: record(LANDED, [THREAD]), refused: null });
    flushSync();
    await settle(() => document.querySelector('.rv-reply .rv-txarea') !== null);

    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-reply .rv-txarea')?.value,
      'the words landed after the reply box closed and went nowhere the reader can see',
    ).toBe('this read is the whole input');
  });

  /** An install without dictation starts nothing from the key, either: the
   *  gate exists so a parked engine is never sent a take. */
  it('offers no key take when dictation is off', async () => {
    await draw([], [], false);
    await openConversation();

    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    await opened();

    expect(wire(), 'a parked engine was sent a take').not.toContain('dictate_stream');
  });

  /**
   * **A MOVED box is not the take's box either.** Moving the reply to
   * another thread mid-take would file the words as an answer to a thread
   * the reader never dictated on, so the take ends with the move - the
   * document page's rule, on this page.
   */
  it('ends the take when its box moves to another thread', async () => {
    await draw([THREAD, SECOND]);
    await openComment();
    await openReply();

    micIn('.rv-reply').click();
    await opened();
    push({ wire: record(TAKE, [THREAD, SECOND]), refused: null });
    flushSync();
    sent = [];

    // The second thread's own respond: the box moves to it.
    const responds = [
      ...document.querySelectorAll<HTMLButtonElement>('tr.rv-insert button'),
    ].filter((button) => button.textContent?.trim() === 'respond');
    const second = responds[1];
    if (second === undefined) throw new Error('the canvas drew no second respond');
    second.click();
    flushSync();
    expect(
      document.querySelector('.rv-reply'),
      'the click closed the box rather than moving it, so nothing was tested',
    ).not.toBeNull();

    expect(sent, 'the take survived the move and would file under the wrong thread').toEqual([
      { dictate_stop: { key: SLOT, submit: false } },
    ]);
  });

  /** Escape is the other door out of a live take, wherever the focus is. */
  it('cancels a live take on Escape', async () => {
    await draw();
    await openComment();

    micIn('.rv-thread.comment').click();
    await opened();
    push({ wire: record(TAKE), refused: null });
    flushSync();
    sent = [];

    window.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
    );
    flushSync();

    expect(sent, 'Escape left the take running').toEqual([
      { dictate_stop: { key: SLOT, submit: false } },
    ]);
  });
});

describe("the record's line", () => {
  /**
   * **The record's line goes to the box that began the take.** A take that
   * fails server-side settles as a line on the record, and a line routed to
   * the comment box by default draws nothing at all for a take that failed in
   * the reply - whose box is not the comment box, and whose failure the
   * reader would then never see.
   */
  it("draws a failed take's line in the box that began it", async () => {
    await draw([THREAD]);
    await openComment();
    await openReply();

    micIn('.rv-reply').click();
    await opened();
    push({ wire: record(TAKE, [THREAD]), refused: null });
    flushSync();
    push({
      wire: record(
        {
          ...TAKE,
          take: null,
          notice: { kind: 'line', tone: 'bad', text: 'nothing above -60 dBFS in 3s' },
        },
        [THREAD],
      ),
      refused: null,
    });
    flushSync();

    expect(
      document.querySelector('.rv-reply .rv-dictateline')?.textContent,
      "the failed take's line, in the box that began it",
    ).toContain('nothing above -60 dBFS in 3s');
    expect(
      document.querySelector('.rv-thread.comment .rv-dictateline'),
      'and not in the comment box, which began nothing',
    ).toBeNull();
  });
});

describe("the key's box", () => {
  /**
   * **The key speaks in every box on this page** (the maintainer, 2026-10-16): the
   * dictation key starts a take in the box the reader is in - the comment
   * box on the diff and the reply box under a thread, as well as the round's
   * summary - over the same registration the composer's own box uses.
   */
  it('starts a take in the comment box the reader is in', async () => {
    await draw();
    await openComment();

    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    await opened();
    expect(wire(), 'the key began no take at all').toContain('dictate_stream');
    expect(
      wire(),
      'the take names this page, so the record hands the words back here and nowhere else',
    ).toContain('"surface":"review"');

    push({ wire: record(TAKE), refused: null });
    flushSync();
    push({ wire: record(LANDED), refused: null });
    flushSync();
    // The hold has to clear TAP_MS, or the release is a tap and means
    // nothing (the composer's own rule).
    await new Promise((resolve) => setTimeout(resolve, TAP_MS + 100));
    window.dispatchEvent(
      new KeyboardEvent('keyup', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    await vi.waitFor(
      () => {
        expect(document.querySelector('.rv-thread.comment .takeline'), 'the bar goes').toBeNull();
      },
      { timeout: 2000 },
    );

    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-thread.comment .rv-txarea')?.value,
      'the key take went somewhere other than the box the reader was in',
    ).toBe('this read is the whole input');
  });

  /**
   * **A landing the composer's own capture began places nothing here.** The
   * take news of a seat reaches every surface drawing it, and the record keeps
   * a landing until a prompt sends it: with this page armed for a take of its
   * own, words the composer began must not fill a review box.
   */
  it('places nothing for a landing the composer began', async () => {
    await draw();
    await openComment();

    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    await opened();

    push({ wire: record(TAKE), refused: null });
    flushSync();
    push({
      wire: record({ ...LANDED, notice: { ...LANDED.notice, surface: 'composer' } }),
      refused: null,
    });
    flushSync();
    // The take still has to end for the box to draw its field again, and the
    // hold has to clear TAP_MS or the release is a tap that means nothing.
    await new Promise((resolve) => setTimeout(resolve, TAP_MS + 100));
    window.dispatchEvent(
      new KeyboardEvent('keyup', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    await vi.waitFor(
      () => {
        expect(document.querySelector('.rv-thread.comment .takeline'), 'the bar goes').toBeNull();
      },
      { timeout: 2000 },
    );

    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-thread.comment .rv-txarea')?.value,
      'the composer began these words, and this box has none of them',
    ).toBe('');
  });

  it('starts a take in the reply box the reader is in', async () => {
    await draw([THREAD]);
    await openComment();
    await openReply();
    // The reader's caret is what names the box: clicking into the reply is
    // what says they are dictating there rather than in the comment box
    // still open beside it.
    document.querySelector<HTMLTextAreaElement>('.rv-reply .rv-txarea')?.focus();

    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    await opened();
    expect(wire(), 'the key began no take at all').toContain('dictate_stream');

    push({ wire: record(TAKE, [THREAD]), refused: null });
    flushSync();
    push({ wire: record(LANDED, [THREAD]), refused: null });
    flushSync();
    await new Promise((resolve) => setTimeout(resolve, TAP_MS + 100));
    window.dispatchEvent(
      new KeyboardEvent('keyup', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    await vi.waitFor(
      () => {
        expect(document.querySelector('.rv-reply .takeline'), 'the bar goes').toBeNull();
      },
      { timeout: 2000 },
    );

    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-reply .rv-txarea')?.value,
      'the key take went somewhere other than the reply box the reader was in',
    ).toBe('this read is the whole input');
  });

  /**
   * **A key-begun take goes to a box that is DRAWN.** A comment spot outlives
   * the files tab; the take it would have claimed is the summary's, whose box
   * is on screen - never one the reader cannot see.
   */
  it('gives the key take to the drawn summary, not a reply the half does not draw', async () => {
    // The reply is open on an UNFILED thread: the files half draws it, the
    // conversation half draws no box for it at all.
    await draw([THREAD]);
    await openComment();
    await openReply();
    await openConversation();

    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    await opened();

    push({ wire: record(TAKE), refused: null });
    flushSync();
    push({ wire: record(LANDED), refused: null });
    flushSync();
    expect(wire(), 'the key began no take at all').toContain('dictate_stream');

    await new Promise((resolve) => setTimeout(resolve, TAP_MS + 100));
    window.dispatchEvent(
      new KeyboardEvent('keyup', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.rv-finishstack .takeline'),
          'the bar goes with the take',
        ).toBeNull();
      },
      { timeout: 2000 },
    );

    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-finishstack .rv-txarea')?.value,
      'the key take went into a reply box the half does not draw',
    ).toBe('this read is the whole input');
  });

  it('gives the key take to the drawn summary, not a stale comment spot', async () => {
    await draw();
    await openComment();
    await openConversation();

    window.dispatchEvent(
      new KeyboardEvent('keydown', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    await opened();

    push({ wire: record(TAKE), refused: null });
    flushSync();
    push({ wire: record(LANDED), refused: null });
    flushSync();
    expect(wire(), 'the key began no take at all').toContain('dictate_stream');

    // The release ends the take, and the bar goes with it - on the drain's
    // real timers (#2159), which is what puts the field back in the
    // summary's line for the assertion to read. The hold has to clear
    // TAP_MS, or the release is a tap and means nothing.
    await new Promise((resolve) => setTimeout(resolve, TAP_MS + 100));
    window.dispatchEvent(
      new KeyboardEvent('keyup', { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.rv-finishstack .takeline'),
          'the bar goes with the take',
        ).toBeNull();
      },
      { timeout: 2000 },
    );

    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-finishstack .rv-txarea')?.value,
      'the key take went somewhere the reader cannot see',
    ).toBe('this read is the whole input');
  });
});

describe("the conversation half's reply box", () => {
  /**
   * **A box is a box on either half.** The conversation half's reply takes a
   * take from its own mic, and the words land APPENDED - what the reader
   * typed before the press survives the landing.
   */
  it('takes a take from its own mic, after what was typed', async () => {
    await draw([HELD_THREAD], [ROUND]);
    await openConversation();

    const respond = [...document.querySelectorAll<HTMLButtonElement>('.thread .acts button')].find(
      (button) => button.textContent?.trim() === 'respond',
    );
    if (respond === undefined) throw new Error('the conversation half drew no respond');
    respond.click();
    await settle(() => document.querySelector('.rv-reply') !== null);

    const box = document.querySelector<HTMLTextAreaElement>('.rv-reply .rv-txarea');
    if (box === null) throw new Error('the reply box drew no field');
    box.value = 'noted: ';
    box.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    await dictateInto('.rv-reply', [HELD_THREAD], [ROUND]);

    expect(
      document.querySelector<HTMLTextAreaElement>('.rv-reply .rv-txarea')?.value,
      "the take's words were not appended to what was already typed",
    ).toBe('noted: this read is the whole input');
  });
});
