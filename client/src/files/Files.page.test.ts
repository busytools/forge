// @vitest-environment jsdom
/**
 * The Files page's own glyph wiring: the root row wears the theme's
 * root-folder glyph (its path is the lookup key when the manifest names a
 * root, and 5.39.0's root-name map is empty), a shut folder takes its shut
 * glyph and an open one its open glyph, and a file row takes its own. **The
 * seat's read is mocked**, as the review page's test mocks it: what this
 * file is about is what the page hands the tree, not the subscription that
 * carries the record, which `session/live.test.ts` covers over a real socket.
 */

import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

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

/** The file read the reader gets when a case opens a markdown file: the
 *  comment box opens from a rendered block, so this is what a comment box
 *  needs to exist. Every other case opens no file and never reads it. */
const doc = vi.hoisted((): { held: unknown } => ({ held: null }));
vi.mock('../doc/live', () => ({
  watchDocument: () => ({
    subscribe: (fn: (read: unknown) => void) => {
      fn(doc.held);
      return () => {};
    },
  }),
}));

/** A microphone that opens without an audio stack; the take's wire is the
 *  subject here, not the capture. A case gates the open on `held.release` to
 *  hold the permission round trip. */
const mic = vi.hoisted(() => {
  const held: {
    onFrame: ((bytes: Uint8Array) => void) | null;
    gated: boolean;
    release: (() => void) | null;
  } = { onFrame: null, gated: false, release: null };
  const source = {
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
  };
  return {
    held,
    open: (): Promise<unknown> =>
      held.gated
        ? new Promise((resolve) => {
            held.release = () => resolve(source);
          })
        : Promise.resolve(source),
  };
});

vi.mock('../composer/mic', () => ({
  Microphone: { open: mic.open },
  inputs: vi.fn((): Promise<unknown[]> => Promise.resolve([])),
  inputLine: (): string => 'the inputs could not be listed \u{b7} try again',
  micSilence: (): Promise<null> => Promise.resolve(null),
  silenceCause: (): null => null,
}));

import { OPEN_DRAWN_MS, SILENT_NOTICE_MS } from '../composer/dictate.svelte';
import { TRUNCATED } from '../composer/view';
import type { Connection } from '../socket';
import type { SessionSlot } from '../wire/types';
import Files from './Files.svelte';

const SLOT: SessionSlot = { org: 'Busytools', project: 'forge', label: 'orchestrator' };

/** Hand the page the record it would have folded out of a frame. */
function push(read: unknown): void {
  for (const fn of [...seat.listeners]) fn(read);
}

/** The seat's record, as the page reads it - only those fields are real. */
function record(scanCwd: string): unknown {
  return {
    state: { scan_cwd: scanCwd },
    file_index: {
      entries: {
        'src/main.rs': { rel_path: 'src/main.rs', depth: 1 },
        'crates/forge/lib.rs': { rel_path: 'crates/forge/lib.rs', depth: 2 },
        README: { rel_path: 'README', depth: 0 },
      },
    },
    tree_reviews: {
      threads: { outcome: 'read', value: [] },
      reviews: { outcome: 'read', value: [] },
    },
  };
}

let app: Record<string, unknown> | null = null;

/** jsdom defines no `matchMedia` (or whatever the host gave): `stubMedia`
 *  installs its own per case, and the hook puts this back so no stub outlives
 *  its test and the cases stay order-independent. */
const ORIGINAL_MATCH_MEDIA = Object.getOwnPropertyDescriptor(globalThis, 'matchMedia');

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
  seat.listeners.clear();
  history.replaceState(null, '', '/');
  mic.held.onFrame = null;
  mic.held.gated = false;
  mic.held.release = null;
  doc.held = null;
  vi.useRealTimers();
  if (ORIGINAL_MATCH_MEDIA === undefined) {
    Reflect.deleteProperty(globalThis, 'matchMedia');
  } else {
    Object.defineProperty(globalThis, 'matchMedia', ORIGINAL_MATCH_MEDIA);
  }
});

describe('the files page tree', () => {
  it('draws the root row from the scan path with the theme root folder', () => {
    app = mount(Files, {
      target: document.body,
      props: { connection: {} as Connection, slot: SLOT, dictation: false },
    });
    flushSync();
    push({ wire: record('/Users/me/proj'), refused: null });
    flushSync();

    const root = document.querySelector('.rv-root');
    expect(root, 'the root row drew').not.toBeNull();
    expect(root?.querySelector('.rv-rootname')?.textContent, 'named for the project').toBe('forge');
    expect(
      root?.querySelector('.rv-rootpath')?.getAttribute('title'),
      'the seat scanning path beside it',
    ).toBe('/Users/me/proj');
    expect(
      (root?.querySelector('img.rv-icon')?.getAttribute('src') ?? '').split('?')[0],
      'the theme root folder, keyed off the path',
    ).toMatch(/\/folder-root-open\.svg$/);

    const shut = document.querySelector('[data-path="src"] img.rv-icon');
    expect(
      (shut?.getAttribute('src') ?? '').split('?')[0],
      'a shut folder takes its shut glyph',
    ).toMatch(/\/folder-src\.svg$/);

    const open = document.querySelector('[data-path="crates"] img.rv-icon');
    expect(
      (open?.getAttribute('src') ?? '').split('?')[0],
      'a folder-only folder opens and takes its open glyph',
    ).toMatch(/\/folder-lib-open\.svg$/);

    const file = document.querySelector('[data-path="README"] img.rv-icon');
    expect(
      (file?.getAttribute('src') ?? '').split('?')[0],
      'and a file row takes its own glyph',
    ).toMatch(/\/readme\.svg$/);
  });
});

describe('the files page take', () => {
  /** A socket that records the commands the page sends. */
  function fakeConnection() {
    const sent: Record<string, unknown>[] = [];
    return {
      sent,
      connection: {
        settings: () => null,
        dispatch(command: unknown): null {
          sent.push(command as Record<string, unknown>);
          return null;
        },
        status: () => 'open',
        onStatus: () => () => {},
        onMessage: () => () => {},
        frame: () => true,
      } as unknown as Connection,
    };
  }

  /**
   * **The take names this page**, so the record can hand its words back here
   * and nowhere else. A copied name still compiles, so the wire itself is
   * what this pins.
   */
  it('names this page on its take command', async () => {
    // jsdom has no media queries, and the page's rail reads one to decide
    // whether its summary box is up.
    (globalThis as { matchMedia?: unknown }).matchMedia = () => ({
      matches: false,
      addEventListener: () => {},
      removeEventListener: () => {},
    });
    const fake = fakeConnection();
    app = mount(Files, {
      target: document.body,
      props: { connection: fake.connection, slot: SLOT, dictation: true },
    });
    flushSync();
    push({ wire: record('/Users/me/proj'), refused: null });
    flushSync();

    const button =
      document.querySelector<HTMLButtonElement>('.files-railhold .mic') ??
      document.querySelector<HTMLButtonElement>('.mic');
    if (button === null) throw new Error('the files page drew no mic');
    button.click();
    await vi.waitFor(
      () => {
        expect(
          fake.sent.some((command) => command['dictate_stream'] !== undefined),
          'the mic began no take',
        ).toBe(true);
      },
      { timeout: 2000 },
    );
    const start = fake.sent.find((command) => command['dictate_stream'] !== undefined);
    expect(start?.['dictate_stream'], 'the take names this page').toMatchObject({
      surface: 'files',
    });
  });

  /**
   * **A carried notice for a box this page no longer holds is dropped**, even
   * with the rail's summary still stamped as the box the last take began in -
   * the re-hand names no box, so it is never written into the last one.
   */
  it('drops a carried notice rather than reusing its stale box', async () => {
    (globalThis as { matchMedia?: unknown }).matchMedia = () => ({
      matches: false,
      addEventListener: () => {},
      removeEventListener: () => {},
    });
    const fake = fakeConnection();
    app = mount(Files, {
      target: document.body,
      props: { connection: fake.connection, slot: SLOT, dictation: true },
    });
    flushSync();
    const base = record('/Users/me/proj') as Record<string, unknown>;
    const at = (composer: unknown): unknown => ({ ...base, composer });
    push({
      wire: at({ take: null, notice: null, machine: null }),
      refused: null,
    });
    flushSync();

    const button = document.querySelector<HTMLButtonElement>('.files-finish .mic');
    if (button === null) throw new Error('the rail drew no mic');
    button.click();
    await vi.waitFor(
      () => {
        expect(
          fake.sent.some((command) => command['dictate_stream'] !== undefined),
          'the mic began no take',
        ).toBe(true);
      },
      { timeout: 2000 },
    );
    // The server shows the take, lands its words, and the page places them;
    // then the record re-hands the seat's words carried.
    push({
      wire: at({
        take: {
          phase: 'recording',
          levels: [],
          peak_db: -50,
          progress: { done: 0, total: null },
          elapsed_ms: 1200,
          floor_db: -50,
        },
        notice: null,
        machine: null,
      }),
      refused: null,
    });
    flushSync();
    push({
      wire: at({
        take: null,
        notice: { kind: 'landed', text: 'the words', truncated: false, generation: 1 },
        machine: null,
      }),
      refused: null,
    });
    flushSync();
    // The reader's release: the take ends and the field comes back with the
    // words the live landing placed.
    button.click();
    await vi.waitFor(
      () => {
        expect(document.querySelector('.files-finish .takeline'), 'the bar goes').toBeNull();
      },
      { timeout: 2000 },
    );
    expect(
      document.querySelector<HTMLTextAreaElement>('.files-finish .rv-txarea')?.value ?? '',
      'the live landing reaches the rail box',
    ).toContain('the words');

    push({
      wire: at({
        take: null,
        notice: {
          kind: 'landed',
          text: 'the unsent words',
          truncated: false,
          carried: true,
          generation: 4,
        },
        machine: null,
      }),
      refused: null,
    });
    flushSync();
    expect(
      document.querySelector<HTMLTextAreaElement>('.files-finish .rv-txarea')?.value ?? '',
      'the re-hand names no box, so it is dropped rather than written into the last one',
    ).not.toContain('the unsent words');
  });

  /** The take the record shows, in the narrowed shape the page folds. */
  function takeRecord(over: Record<string, unknown> = {}): Record<string, unknown> {
    return {
      phase: 'recording',
      levels: [],
      peak_db: -50,
      progress: { done: 0, total: null },
      elapsed_ms: 1200,
      floor_db: -50,
      ...over,
    };
  }

  /** jsdom has no media queries; the page reads one for its narrow rail and
   *  watches it for a resize. The controller flips the query and notifies
   *  the page's listener. */
  function stubMedia(narrow = false): { set: (matches: boolean) => void } {
    type Change = (event: { matches: boolean }) => void;
    const listeners = new Set<Change>();
    const media = {
      matches: narrow,
      addEventListener: (_kind: string, fn: Change) => {
        listeners.add(fn);
      },
      removeEventListener: (_kind: string, fn: Change) => {
        listeners.delete(fn);
      },
    };
    (globalThis as { matchMedia?: unknown }).matchMedia = () => media;
    return {
      set: (matches: boolean) => {
        media.matches = matches;
        for (const fn of [...listeners]) fn({ matches });
      },
    };
  }

  /** Let the mic open's own promises settle and the page draw: fake timers
   *  do not advance the permission round trip. */
  async function opened(): Promise<void> {
    for (let turn = 0; turn < 4; turn += 1) await Promise.resolve();
    flushSync();
  }

  /** Put focus back on the page body, where a key press has no box. */
  function leaveFocusOnBody(): void {
    if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
  }

  /** The seat's record, with whatever composer state a case hands over. */
  function wireOf(composer?: unknown): unknown {
    const base = record('/Users/me/proj') as Record<string, unknown>;
    return composer === undefined ? base : { ...base, composer };
  }

  /** The markdown file's read, as the reader receives it: the cases that
   *  open the comment box press a rendered block of this file. */
  function markdownDoc(): unknown {
    return {
      state: 'landed',
      path: 'plan.md',
      kind: 'markdown',
      bytes: new TextEncoder().encode('# Heading\n\nBody text\n'),
      reviewable: true,
      contentHash: '1',
      threads: [],
      reviews: [],
      refused: null,
    };
  }

  /** A record whose tree carries `plan.md`, for the comment-box cases. */
  function withMarkdown(composer?: unknown): unknown {
    const base = record('/Users/me/proj') as Record<string, unknown>;
    const fileIndex = base['file_index'] as { entries: Record<string, unknown> };
    fileIndex.entries['plan.md'] = { rel_path: 'plan.md', depth: 0 };
    return composer === undefined ? base : { ...base, composer };
  }

  /** A record whose tree carries one open thread on its round, for the
   *  conversation's reply box. */
  function withThread(composer?: unknown): unknown {
    const thread = {
      id: 't1',
      anchor: {
        path: 'src/main.rs',
        side: 'new',
        line: 1,
        content_hash: '1',
        context: ['ctx'],
        base_ref: 'tree:Busytools/forge/orchestrator',
      },
      comments: [
        {
          author: { kind: 'user' },
          text: 'the opening',
          at: '2026-01-01T00:00:00Z',
          review_id: 'r1',
        },
      ],
      status: 'open',
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
      commit: null,
      resolution: { state: 'placed', line: 1, moved_from: null },
      excerpt: null,
    };
    const round = { id: 'r1', number: 1, summary: null, created_at: '2026-01-01T00:00:00Z' };
    const base = record('/Users/me/proj') as Record<string, unknown>;
    return {
      ...base,
      ...(composer === undefined ? {} : { composer }),
      tree_reviews: {
        threads: { outcome: 'read', value: [thread] },
        reviews: { outcome: 'read', value: [round] },
      },
    };
  }

  function mountPage(fake: ReturnType<typeof fakeConnection>, dictation = true): void {
    app = mount(Files, {
      target: document.body,
      props: { connection: fake.connection, slot: SLOT, dictation },
    });
    flushSync();
  }

  function filterMic(): HTMLButtonElement {
    const found = document.querySelector<HTMLButtonElement>('.files-filterrow .mic');
    if (found === null) throw new Error('the filter row drew no mic');
    return found;
  }

  /** Every `dictate_stop` the page sent, in order. */
  function stops(sent: Record<string, unknown>[]): Record<string, unknown>[] {
    return sent
      .map((command) => command['dictate_stop'])
      .filter((stop): stop is Record<string, unknown> => stop !== undefined);
  }

  /** Wait for the page to send one command naming the take's lifecycle. */
  async function waitForCommand(
    sent: Record<string, unknown>[],
    name: 'dictate_stream' | 'dictate_stop',
  ): Promise<void> {
    await vi.waitFor(
      () => {
        expect(
          sent.some((command) => command[name] !== undefined),
          `the page sent no ${name}`,
        ).toBe(true);
      },
      { timeout: 2000 },
    );
  }

  function clickTab(label: string): void {
    const button = [...document.querySelectorAll<HTMLButtonElement>('.rv-tabs button')].find(
      (held) => held.textContent?.trim().startsWith(label),
    );
    if (button === undefined) throw new Error(`the page drew no ${label} tab`);
    button.click();
    flushSync();
  }

  function openTreeSheet(): void {
    const button = [...document.querySelectorAll<HTMLButtonElement>('.files-sheetbtn')].find(
      (held) => held.textContent?.trim() === 'tree',
    );
    if (button === undefined) throw new Error('the page drew no tree sheet door');
    button.click();
    flushSync();
  }

  function openCommentsSheet(): void {
    const button = [...document.querySelectorAll<HTMLButtonElement>('.files-sheetbtn')].find(
      (held) => held.textContent?.trim().startsWith('comments') === true,
    );
    if (button === undefined) throw new Error('the page drew no comments sheet door');
    button.click();
    flushSync();
  }

  /** The tree filter's own input, which the take card replaces while it runs. */
  function filterInput(): HTMLInputElement {
    const found = document.querySelector<HTMLInputElement>('.files-filterrow .files-filter');
    if (found === null) throw new Error('the filter row drew no input');
    return found;
  }

  /** Press the page's push-to-talk key, as the window receives it. */
  function holdKey(kind: 'keydown' | 'keyup'): void {
    window.dispatchEvent(
      new KeyboardEvent(kind, { code: 'ControlRight', bubbles: true, cancelable: true }),
    );
    flushSync();
  }

  it('draws the filter mic when dictation is offered', () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf(), refused: null });
    flushSync();

    const mic = filterMic();
    expect(mic.getAttribute('aria-label'), 'the mic does not say what a press does').toBe(
      'dictate',
    );
    expect(filterInput(), 'the mic stands beside the filter input').not.toBeNull();
  });

  it('draws no filter mic when dictation is not offered', () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake, false);
    push({ wire: wireOf(), refused: null });
    flushSync();

    expect(
      document.querySelector('.files-filterrow .mic'),
      'the filter row drew a mic the install does not offer',
    ).toBeNull();
    expect(filterInput(), 'the filter input is still drawn').not.toBeNull();
  });

  /**
   * **The filter is the page's fourth dictated box.** Its mic starts the
   * files page's one take, the shared card takes the input's place while it
   * runs, the row goes live, and the card's way out abandons the take.
   */
  it('starts one files take from the filter mic and draws its card in the row', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    filterMic().click();
    await waitForCommand(fake.sent, 'dictate_stream');
    const starts = fake.sent.filter((command) => command['dictate_stream'] !== undefined);
    expect(starts, 'one press is one take').toHaveLength(1);
    expect(starts[0]?.['dictate_stream'], 'the take names this page').toMatchObject({
      key: SLOT,
      surface: 'files',
    });

    push({ wire: wireOf({ take: takeRecord(), notice: null, machine: null }), refused: null });
    flushSync();

    const row = document.querySelector('.files-filterrow');
    expect(row, 'the filter row did not draw').not.toBeNull();
    expect(row?.classList.contains('takeline'), 'the row is not a take row').toBe(true);
    expect(row?.classList.contains('on'), 'the row is not live').toBe(true);
    expect(
      row?.querySelector('.tc'),
      "the card did not take the filter input's place",
    ).not.toBeNull();
    expect(row?.querySelector('input.files-filter'), 'the input stayed under the card').toBeNull();
    expect(
      row?.querySelector('.mic')?.getAttribute('aria-label'),
      'the mic does not say what its press does',
    ).toBe('stop dictating');

    const close = row?.querySelector('.tc .x');
    if (!(close instanceof HTMLElement)) throw new Error('the take card drew no way out');
    close.click();
    flushSync();
    expect(
      stops(fake.sent).some((stop) => stop['submit'] === false),
      'the card did not abandon the take',
    ).toBe(true);
  });

  /**
   * **A cancelled take spends its landing arm**: the card's way out drops the
   *  arm before the cancel, so a notice that is not this page's take's - a
   *  later landing for a generation this page never began - cannot ride the
   *  arm and write words into the filter.
   */
  it('drops the landing arm when the take card is cancelled', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    filterMic().click();
    await waitForCommand(fake.sent, 'dictate_stream');
    push({ wire: wireOf({ take: takeRecord(), notice: null, machine: null }), refused: null });
    flushSync();
    const close = document.querySelector<HTMLElement>('.files-filterrow .tc .x');
    if (close === null) throw new Error('the take card drew no way out');
    close.click();
    flushSync();
    expect(stops(fake.sent).some((stop) => stop['submit'] === false)).toBe(true);

    push({
      wire: wireOf({
        take: null,
        notice: {
          kind: 'landed',
          text: 'stray words',
          truncated: false,
          generation: 7,
          surface: 'files',
        },
        machine: null,
      }),
      refused: null,
    });
    flushSync();

    expect(
      filterInput().value,
      'a notice the cancelled take never produced landed in the filter',
    ).toBe('');
  });

  /**
   * **The card's x returns the caret to the filter input**: the card leaves
   *  without a landing, so the box puts the reader back where the next key
   *  goes rather than leaving focus on the body.
   */
  it('returns the caret to the filter after the take card is cancelled', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    filterMic().click();
    await waitForCommand(fake.sent, 'dictate_stream');
    await opened();
    const close = document.querySelector<HTMLElement>('.files-filterrow .tc .x');
    if (close === null) throw new Error('the take card drew no way out');
    close.click();
    flushSync();

    const filter = filterInput();
    await vi.waitFor(
      () => {
        expect(document.activeElement, 'the caret did not return to the filter').toBe(filter);
      },
      { timeout: 2000 },
    );
  });

  /**
   * **A slow open draws the ready card in the pressed box**: while the
   *  permission round trip runs past `OPEN_DRAWN_MS` the filter row shows the
   *  take card in its ready phase rather than staying idle, and the stream
   *  leaves once the capture opens.
   */
  it('draws the ready card in the filter row while the capture is still opening', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    mic.held.gated = true;
    try {
      vi.useFakeTimers();
      try {
        filterMic().click();
        flushSync();
        expect(
          fake.sent.some((command) => command['dictate_stream'] !== undefined),
          'a gated open sent its stream before the permission answered',
        ).toBe(false);
        vi.advanceTimersByTime(OPEN_DRAWN_MS + 1);
        flushSync();
        const row = document.querySelector('.files-filterrow');
        expect(row?.querySelector('.tc'), 'the opening take drew no card').not.toBeNull();
        expect(
          row?.querySelector('input.files-filter'),
          'the input stayed under the card',
        ).toBeNull();
        expect(
          row?.querySelector('.tc .count')?.textContent,
          'the opening card does not say ready',
        ).toBe('ready');
        expect(row?.classList.contains('takeline'), 'the row is not a take row').toBe(true);
        expect(row?.classList.contains('on'), 'the row is not live').toBe(true);
      } finally {
        vi.useRealTimers();
      }
      mic.held.release?.();
      await waitForCommand(fake.sent, 'dictate_stream');
      await opened();
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
    }
    const starts = fake.sent.filter((command) => command['dictate_stream'] !== undefined);
    expect(starts, 'one press is one take').toHaveLength(1);
    expect(starts[0]?.['dictate_stream'], 'the take names this page').toMatchObject({
      key: SLOT,
      surface: 'files',
    });

    mic.held.onFrame?.(new Uint8Array([0, 0, 64]));
    push({ wire: wireOf({ take: takeRecord(), notice: null, machine: null }), refused: null });
    flushSync();
    const row = document.querySelector('.files-filterrow');
    expect(row?.querySelector('.tc'), 'the live take card did not stay drawn').not.toBeNull();
    expect(row?.classList.contains('takeline'), 'the row is not a take row').toBe(true);
    expect(row?.classList.contains('on'), 'the row is not live').toBe(true);
    expect(
      row?.querySelector('.tc .count'),
      'the card still reads ready after a real sample',
    ).toBeNull();
  });

  /**
   * **A slow open keeps its ready card on the take's own box**: the capture
   *  belongs to the filter the reader pressed, so a tap on another box's mic
   *  while it opens queues the finish without moving the card to the clicked
   *  box - the take's words still come from the filter's capture.
   */
  it("keeps the opening ready card on the take's box while another mic is pressed", async () => {
    stubMedia();
    doc.held = markdownDoc();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: withMarkdown({ take: null, notice: null, machine: null }), refused: null });
    flushSync();
    document.querySelector<HTMLButtonElement>('[data-path="plan.md"]')?.click();
    flushSync();
    const block = document.querySelector<HTMLElement>('.doc-block');
    if (block === null) throw new Error('the markdown file drew no block');
    block.click();
    flushSync();
    const commentMic = document.querySelector<HTMLButtonElement>('.files-block .mic');
    if (commentMic === null) throw new Error('the comment box drew no mic');

    mic.held.gated = true;
    try {
      vi.useFakeTimers();
      try {
        filterMic().click();
        flushSync();
        vi.advanceTimersByTime(OPEN_DRAWN_MS + 1);
        flushSync();
        expect(
          document.querySelector('.files-filterrow .tc .count')?.textContent,
          'the opening card does not say ready in the filter row',
        ).toBe('ready');

        commentMic.click();
        flushSync();
        expect(
          document.querySelector('.files-filterrow .tc .count')?.textContent,
          'the ready card left the filter row for the clicked box',
        ).toBe('ready');
        expect(
          document.querySelector('.files-block .tc'),
          'the ready card jumped to a box the take does not own',
        ).toBeNull();

        mic.held.release?.();
        await opened();
        mic.held.onFrame?.(new Uint8Array([0, 0, 64]));
        push({
          wire: withMarkdown({ take: takeRecord(), notice: null, machine: null }),
          refused: null,
        });
        flushSync();
      } finally {
        vi.useRealTimers();
      }
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
    }

    const starts = fake.sent.filter((command) => command['dictate_stream'] !== undefined);
    expect(starts, 'one press is one take').toHaveLength(1);
    expect(
      document.querySelector('.files-filterrow .tc'),
      'the recording card did not draw in the filter row',
    ).not.toBeNull();
    expect(
      document.querySelector('.files-filterrow .tc .count'),
      'the card still reads ready after a real sample',
    ).toBeNull();
    expect(
      document.querySelector('.files-block .tc'),
      'the recording card drew in the comment box',
    ).toBeNull();
  });

  /**
   * **A landed filter take lands in the query**: the tree re-filters to the
   * matches and the caret comes back to the input for the next key.
   */
  it('lands a filter take in the query, re-filters the tree and returns the caret', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    filterMic().click();
    await waitForCommand(fake.sent, 'dictate_stream');

    // The reader lets go: the take submits, and the box comes back.
    filterMic().click();
    await vi.waitFor(
      () => {
        expect(
          stops(fake.sent).some((stop) => stop['submit'] === true),
          'the take never submitted',
        ).toBe(true);
      },
      { timeout: 2000 },
    );
    flushSync();
    expect(filterInput(), 'the filter input did not come back').not.toBeNull();

    push({
      wire: wireOf({
        take: null,
        notice: { kind: 'landed', text: 'src', truncated: false, generation: 1 },
        machine: null,
      }),
      refused: null,
    });
    flushSync();

    const filter = filterInput();
    expect(filter.value, 'the words did not land in the filter').toBe('src');
    expect(
      document.querySelector('[data-path="src/main.rs"]'),
      'the matching row did not stay',
    ).not.toBeNull();
    expect(
      document.querySelector('[data-path="README"]'),
      'the non-matching row did not hide',
    ).toBe(null);
    await vi.waitFor(
      () => {
        expect(document.activeElement, 'the caret did not return to the filter').toBe(filter);
      },
      { timeout: 2000 },
    );
  });

  /**
   * **A landing that lands the same frame the take clears still returns the
   * caret**: the card goes and the input returns in the branch swap that
   * commits after the landing effect, so the focus waits for the DOM commit.
   */
  it('lands a take and its notice in one push and returns the caret to the filter', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    filterMic().click();
    await waitForCommand(fake.sent, 'dictate_stream');
    filterMic().click();
    await vi.waitFor(
      () => {
        expect(
          stops(fake.sent).some((stop) => stop['submit'] === true),
          'the take never submitted',
        ).toBe(true);
      },
      { timeout: 2000 },
    );
    flushSync();
    push({ wire: wireOf({ take: takeRecord(), notice: null, machine: null }), refused: null });
    flushSync();
    expect(
      document.querySelector('.files-filterrow .tc'),
      'the card did not take the filter input',
    ).not.toBeNull();

    push({
      wire: wireOf({
        take: null,
        notice: { kind: 'landed', text: 'src', truncated: false, generation: 1 },
        machine: null,
      }),
      refused: null,
    });
    flushSync();

    const filter = filterInput();
    expect(filter.value, 'the words did not land in the filter').toBe('src');
    await vi.waitFor(
      () => {
        expect(document.activeElement, 'the caret did not return to the filter').toBe(filter);
      },
      { timeout: 2000 },
    );
  });

  /**
   * **A landing appends to the query already typed**, joined with one space,
   * and the tree filters by the joined query.
   */
  it('appends a landed filter take to the query already typed', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    const base = record('/Users/me/proj') as Record<string, unknown>;
    const fileIndex = base['file_index'] as { entries: Record<string, unknown> };
    fileIndex.entries['docs/my notes.md'] = { rel_path: 'docs/my notes.md', depth: 1 };
    const wireAt = (composer: unknown): unknown => ({ ...base, composer });
    push({ wire: wireAt({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    const input = filterInput();
    input.value = 'my';
    input.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    expect(
      document.querySelector('[data-path="src/main.rs"]'),
      'the typed query did not narrow the tree',
    ).toBeNull();

    filterMic().click();
    await waitForCommand(fake.sent, 'dictate_stream');
    filterMic().click();
    await vi.waitFor(
      () => {
        expect(
          stops(fake.sent).some((stop) => stop['submit'] === true),
          'the take never submitted',
        ).toBe(true);
      },
      { timeout: 2000 },
    );
    flushSync();

    push({
      wire: wireAt({
        take: null,
        notice: { kind: 'landed', text: 'notes', truncated: false, generation: 1 },
        machine: null,
      }),
      refused: null,
    });
    flushSync();

    expect(filterInput().value, 'the words did not append to the typed query').toBe('my notes');
    expect(
      document.querySelector('[data-path="docs/my notes.md"]'),
      'the tree did not filter by the joined query',
    ).not.toBeNull();
    expect(
      document.querySelector('[data-path="README"]'),
      'a row outside the joined query stayed',
    ).toBeNull();
  });

  /** **The box going takes a live filter take with it** - the tab switch. */
  it('abandons a live filter take when the tab switches', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    filterMic().click();
    await waitForCommand(fake.sent, 'dictate_stream');
    clickTab('Conversation');

    expect(
      stops(fake.sent).some((stop) => stop['submit'] === false),
      'switching tabs did not abandon the live filter take',
    ).toBe(true);
  });

  /** The narrow tree sheet closing by its done button abandons the live take. */
  it('abandons a live filter take when the tree sheet is done', async () => {
    stubMedia(true);
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    filterMic().click();
    await waitForCommand(fake.sent, 'dictate_stream');
    openTreeSheet();
    const done = document.querySelector<HTMLButtonElement>('.files-side .files-sheetclose');
    if (done === null) throw new Error('the tree sheet drew no done door');
    done.click();
    flushSync();

    expect(
      stops(fake.sent).some((stop) => stop['submit'] === false),
      'closing the tree sheet did not abandon the live filter take',
    ).toBe(true);
  });

  /** The history Back door closes the tree sheet without `closeSheet`. */
  it('abandons a live filter take when the tree sheet is dismissed by a pop', async () => {
    stubMedia(true);
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    filterMic().click();
    await waitForCommand(fake.sent, 'dictate_stream');
    openTreeSheet();
    window.dispatchEvent(new PopStateEvent('popstate'));
    flushSync();

    expect(
      stops(fake.sent).some((stop) => stop['submit'] === false),
      'the history pop did not abandon the live filter take',
    ).toBe(true);
  });

  /**
   * **A reply take is unchanged by a tab switch**: the filter's rule is the
   * filter's, and another box's take is not cancelled when the tab moves.
   */
  it('keeps a live reply take through a tab switch', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: withThread({ take: null, notice: null, machine: null }), refused: null });
    flushSync();
    clickTab('Conversation');

    const respond = [
      ...document.querySelectorAll<HTMLButtonElement>('.rv-conv .thread button'),
    ].find((held) => held.textContent?.trim() === 'respond');
    if (respond === undefined) throw new Error('the round drew no respond door');
    respond.click();
    flushSync();

    const mic = document.querySelector<HTMLButtonElement>('.rv-reply .mic');
    if (mic === null) throw new Error('the reply box drew no mic');
    mic.click();
    await waitForCommand(fake.sent, 'dictate_stream');
    const starts = fake.sent.filter((command) => command['dictate_stream'] !== undefined);
    expect(starts[0]?.['dictate_stream'], 'the reply take names this page').toMatchObject({
      key: SLOT,
      surface: 'files',
    });

    clickTab('Files');

    expect(
      stops(fake.sent),
      'a tab switch cancelled a reply take, which belongs to its own box',
    ).toEqual([]);
  });

  /**
   * **A cancelled reply take drops the page's landing arm too**: the reply box
   *  is mounted by the conversation over the page's voice, so the arm goes
   *  with its card's x as it does for the filter - a later notice cannot
   *  write words into the reply left open behind it.
   */
  it('drops the landing arm when a reply take card is cancelled', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: withThread({ take: null, notice: null, machine: null }), refused: null });
    flushSync();
    clickTab('Conversation');

    const respond = [
      ...document.querySelectorAll<HTMLButtonElement>('.rv-conv .thread button'),
    ].find((held) => held.textContent?.trim() === 'respond');
    if (respond === undefined) throw new Error('the round drew no respond door');
    respond.click();
    flushSync();

    const mic = document.querySelector<HTMLButtonElement>('.rv-reply .mic');
    if (mic === null) throw new Error('the reply box drew no mic');
    mic.click();
    await waitForCommand(fake.sent, 'dictate_stream');
    await opened();
    const close = document.querySelector<HTMLElement>('.rv-reply .tc .x');
    if (close === null) throw new Error('the reply take card drew no way out');
    close.click();
    flushSync();
    expect(stops(fake.sent)).toEqual([{ key: SLOT, submit: false }]);

    push({
      wire: withThread({
        take: null,
        notice: {
          kind: 'landed',
          text: 'stray words',
          truncated: false,
          generation: 42,
          surface: 'files',
        },
        machine: null,
      }),
      refused: null,
    });
    flushSync();
    const area = document.querySelector<HTMLTextAreaElement>('.rv-reply .rv-txarea');
    expect(area, 'the reply box did not come back').not.toBeNull();
    expect(area?.value ?? '', 'a notice the cancelled reply take never produced landed').toBe('');
  });

  /**
   * **A submitted filter take is not cancelled by the box going**: the words
   * still land in the query for the box's return.
   */
  it('keeps a submitted filter take and lands its words for the Files return', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    filterMic().click();
    await waitForCommand(fake.sent, 'dictate_stream');
    // The reader finished the take, and the tab moves while it drains.
    filterMic().click();
    clickTab('Conversation');
    await vi.waitFor(
      () => {
        expect(
          stops(fake.sent).some((stop) => stop['submit'] === true),
          'the finish never reached the page',
        ).toBe(true);
      },
      { timeout: 2000 },
    );
    flushSync();
    expect(
      stops(fake.sent).some((stop) => stop['submit'] === false),
      'the submitted filter take was abandoned by the tab switch',
    ).toBe(false);

    push({
      wire: wireOf({
        take: null,
        notice: { kind: 'landed', text: 'src', truncated: false, generation: 1 },
        machine: null,
      }),
      refused: null,
    });
    flushSync();

    clickTab('Files');
    expect(filterInput().value, "the submitted take's words did not land in the query").toBe('src');
  });

  /** Push-to-talk with the caret in the filter begins a take that lands there. */
  it('lands a push-to-talk take begun in the filter in the filter', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({
      wire: wireOf({ take: null, notice: null, machine: null, bind: 'right_cmd', mode: 'hold' }),
      refused: null,
    });
    flushSync();

    filterInput().focus();
    holdKey('keydown');
    await waitForCommand(fake.sent, 'dictate_stream');
    const starts = fake.sent.filter((command) => command['dictate_stream'] !== undefined);
    expect(starts[0]?.['dictate_stream'], 'the key take names this page').toMatchObject({
      key: SLOT,
      surface: 'files',
    });
    holdKey('keyup');
    await vi.waitFor(
      () => {
        expect(
          stops(fake.sent).some((stop) => stop['submit'] === true),
          'the take never finished',
        ).toBe(true);
      },
      { timeout: 2000 },
    );
    flushSync();
    expect(stops(fake.sent), 'the release produced another stop').toEqual([
      { key: SLOT, submit: true },
    ]);

    push({
      wire: wireOf({
        take: null,
        notice: { kind: 'landed', text: 'src', truncated: false, generation: 1 },
        machine: null,
      }),
      refused: null,
    });
    flushSync();

    expect(filterInput().value, 'the key take did not land in the filter').toBe('src');
  });

  /** The line a failed filter attempt left draws under the row in its tone. */
  it('draws a take line under the filter row with its tone', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    filterMic().click();
    await waitForCommand(fake.sent, 'dictate_stream');
    push({
      wire: wireOf({
        take: null,
        notice: { kind: 'line', tone: 'bad', text: 'the microphone was refused' },
        machine: null,
      }),
      refused: null,
    });
    flushSync();

    const line = document.querySelector<HTMLElement>('.files-dictateline');
    expect(line, 'the filter row drew no take line').not.toBeNull();
    expect(line?.classList.contains('bad'), 'the line lost its tone class').toBe(true);
    expect(line?.getAttribute('role'), 'the line is not a live region').toBe('status');
    expect(line?.textContent, 'the line does not say what went wrong').toBe(
      'the microphone was refused',
    );
  });

  /**
   * **A take still opening when its box goes is abandoned too**: the filter
   * is behind the tab, so the queued cancel lands the moment the capture
   * opens rather than leaving the microphone streaming into a box nothing
   * draws.
   */
  it('abandons a filter take that was still opening when the tab switched', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    mic.held.gated = true;
    try {
      filterMic().click();
      expect(
        fake.sent.some((command) => command['dictate_stream'] !== undefined),
        'a gated open sent its stream before the permission answered',
      ).toBe(false);
      clickTab('Conversation');
      mic.held.release?.();
      await waitForCommand(fake.sent, 'dictate_stop');
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
    }

    const streamAt = fake.sent.findIndex((command) => command['dictate_stream'] !== undefined);
    const stopAt = fake.sent.findIndex((command) => command['dictate_stop'] !== undefined);
    expect(streamAt, 'the release did not open the take').toBeGreaterThanOrEqual(0);
    expect(stopAt, 'the stop did not follow the open').toBeGreaterThan(streamAt);
    expect(stops(fake.sent)).toEqual([{ key: SLOT, submit: false }]);
  });

  /**
   * **The key targets the narrow tree sheet's filter**: with the tree sheet
   * up on a narrow page the rail is not drawn, so the filter is the box the
   * key can begin in and the take's card draws there.
   */
  it('targets the filter from the narrow tree sheet with no caret in a box', async () => {
    stubMedia(true);
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();
    openTreeSheet();
    leaveFocusOnBody();

    holdKey('keydown');
    await waitForCommand(fake.sent, 'dictate_stream');
    const starts = fake.sent.filter((command) => command['dictate_stream'] !== undefined);
    expect(starts, 'one press is one take').toHaveLength(1);
    expect(starts[0]?.['dictate_stream'], 'the key take names this page').toMatchObject({
      key: SLOT,
      surface: 'files',
    });

    push({ wire: wireOf({ take: takeRecord(), notice: null, machine: null }), refused: null });
    flushSync();
    expect(
      document.querySelector('.files-filterrow .tc'),
      'the card did not draw in the filter row',
    ).not.toBeNull();
  });

  /**
   * **The narrow tree sheet over an open comment box still targets the
   *  filter**: the sheet is the half that is up, so a push-to-talk with focus
   *  on the body begins in the filter and draws its card there rather than in
   *  the comment box behind the sheet.
   */
  it('targets the filter under the narrow tree sheet over an open comment box', async () => {
    stubMedia(true);
    doc.held = markdownDoc();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: withMarkdown({ take: null, notice: null, machine: null }), refused: null });
    flushSync();
    document.querySelector<HTMLButtonElement>('[data-path="plan.md"]')?.click();
    flushSync();
    const block = document.querySelector<HTMLElement>('.doc-block');
    if (block === null) throw new Error('the markdown file drew no block');
    block.click();
    flushSync();
    expect(
      document.querySelector('.files-block .rv-txarea'),
      'the comment box did not open',
    ).not.toBeNull();

    openTreeSheet();
    leaveFocusOnBody();

    holdKey('keydown');
    await waitForCommand(fake.sent, 'dictate_stream');
    const starts = fake.sent.filter((command) => command['dictate_stream'] !== undefined);
    expect(starts, 'one press is one take').toHaveLength(1);
    expect(starts[0]?.['dictate_stream'], 'the key take names this page').toMatchObject({
      key: SLOT,
      surface: 'files',
    });

    push({
      wire: withMarkdown({ take: takeRecord(), notice: null, machine: null }),
      refused: null,
    });
    flushSync();
    expect(
      document.querySelector('.files-filterrow .tc'),
      'the card did not draw in the filter row',
    ).not.toBeNull();
    expect(
      document.querySelector('.files-block .tc'),
      'the card drew in the comment box behind the sheet',
    ).toBeNull();
  });

  /**
   * **With no sheet up on a wide page the key targets the rail's summary**:
   * the filter is a box only while its sheet is the one open, so a take
   * begun from the page itself lands in the finish summary, not the filter.
   */
  it('targets the rail summary from a wide page with no caret in a box', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();
    leaveFocusOnBody();

    holdKey('keydown');
    await waitForCommand(fake.sent, 'dictate_stream');
    push({ wire: wireOf({ take: takeRecord(), notice: null, machine: null }), refused: null });
    flushSync();

    expect(
      document.querySelector('.files-finish .tc'),
      'the card did not draw in the rail summary',
    ).not.toBeNull();
    expect(
      document.querySelector('.files-filterrow .tc'),
      'the card drew in the filter instead of the rail summary',
    ).toBeNull();
    expect(filterInput(), 'the filter input went under a card it did not own').not.toBeNull();
  });

  /**
   * **A landed filter box does not keep the key**: the last box a take used
   * is not a take in flight, so a fresh push-to-talk from a file row targets
   * the wide rail's summary rather than the filter.
   */
  it('does not target the filter from a stale landed take', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    filterInput().focus();
    holdKey('keydown');
    await waitForCommand(fake.sent, 'dictate_stream');
    holdKey('keyup');
    filterMic().click();
    await vi.waitFor(
      () => {
        expect(
          stops(fake.sent).some((stop) => stop['submit'] === true),
          'the take never finished',
        ).toBe(true);
      },
      { timeout: 2000 },
    );
    flushSync();
    push({
      wire: wireOf({
        take: null,
        notice: { kind: 'landed', text: 'src', truncated: false, generation: 1 },
        machine: null,
      }),
      refused: null,
    });
    flushSync();
    expect(filterInput().value, 'the take did not land in the filter').toBe('src');
    await vi.waitFor(
      () => {
        expect(document.activeElement, 'the caret did not return to the filter').toBe(
          filterInput(),
        );
      },
      { timeout: 2000 },
    );

    const row = document.querySelector<HTMLElement>('button.rv-frow');
    if (row === null) throw new Error('the tree drew no file row');
    row.focus();
    flushSync();
    fake.sent.length = 0;

    holdKey('keydown');
    await waitForCommand(fake.sent, 'dictate_stream');
    push({ wire: wireOf({ take: takeRecord(), notice: null, machine: null }), refused: null });
    flushSync();

    expect(
      document.querySelector('.files-finish .tc'),
      'the key did not target the rail summary',
    ).not.toBeNull();
    expect(
      document.querySelector('.files-filterrow .tc'),
      'the stale filter box took the take',
    ).toBeNull();
  });

  /**
   * **The tree sheet handing over to the comments sheet is a box going**: a
   * live filter take goes with the sheet it began in, not with the tree.
   */
  it('abandons a live filter take when the tree sheet switches to comments', async () => {
    stubMedia(true);
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    filterMic().click();
    await waitForCommand(fake.sent, 'dictate_stream');
    openTreeSheet();
    openCommentsSheet();

    expect(stops(fake.sent)).toEqual([{ key: SLOT, submit: false }]);
  });

  /**
   * **A resize that hides the tree column is the box going too**: narrowing
   * under a live filter take abandons it rather than leaving it drawn
   * nowhere.
   */
  it('abandons a live filter take when the page turns narrow', async () => {
    const media = stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    filterMic().click();
    await waitForCommand(fake.sent, 'dictate_stream');
    media.set(true);
    flushSync();

    expect(stops(fake.sent)).toEqual([{ key: SLOT, submit: false }]);
  });

  /**
   * **A silent capture says so in the filter row**: the page builds its own
   * Dictation, so the composer's silence line has to reach the filter's take
   * card or a muted device dictates with nothing on screen saying so.
   */
  it('says a silent capture in the filter row', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    vi.useFakeTimers();
    try {
      filterMic().click();
      await opened();
      vi.advanceTimersByTime(SILENT_NOTICE_MS + 1);
      flushSync();
      expect(
        document.querySelector('.files-filterrow .tc .silent')?.textContent,
        'the filter row says the capture is producing nothing',
      ).toContain('nothing is coming through it');
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **A silent capture says so in a WordsBox take card too**: the page's own
   *  Dictation feeds every box, so a muted device is named on the comment
   *  box's card exactly as it is on the filter's.
   */
  it('says a silent capture in a comment box take card', async () => {
    stubMedia();
    doc.held = markdownDoc();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: withMarkdown({ take: null, notice: null, machine: null }), refused: null });
    flushSync();
    document.querySelector<HTMLButtonElement>('[data-path="plan.md"]')?.click();
    flushSync();
    const block = document.querySelector<HTMLElement>('.doc-block');
    if (block === null) throw new Error('the markdown file drew no block');
    block.click();
    flushSync();
    const commentMic = document.querySelector<HTMLButtonElement>('.files-block .mic');
    if (commentMic === null) throw new Error('the comment box drew no mic');

    vi.useFakeTimers();
    try {
      commentMic.click();
      await opened();
      vi.advanceTimersByTime(SILENT_NOTICE_MS + 1);
      flushSync();
      expect(
        document.querySelector('.files-block .tc .silent')?.textContent,
        'the comment box says the capture is producing nothing',
      ).toContain('nothing is coming through it');
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **A truncated landing warns under the filter row**: the filter box took
   * the words, so the row owes the line naming what is missing.
   */
  it('warns under the filter row when a landed take was truncated', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    filterMic().click();
    await waitForCommand(fake.sent, 'dictate_stream');
    filterMic().click();
    await vi.waitFor(
      () => {
        expect(
          stops(fake.sent).some((stop) => stop['submit'] === true),
          'the take never submitted',
        ).toBe(true);
      },
      { timeout: 2000 },
    );
    flushSync();

    push({
      wire: wireOf({
        take: null,
        notice: { kind: 'landed', text: 'src', truncated: true, generation: 1 },
        machine: null,
      }),
      refused: null,
    });
    flushSync();

    const line = document.querySelector<HTMLElement>('.files-dictateline.warn');
    expect(line, 'the filter row drew no truncated warning').not.toBeNull();
    expect(line?.textContent, 'the warning does not say the take was cut').toBe(TRUNCATED);
    expect(filterInput().value, 'the words did not land in the filter').toBe('src');
  });

  /** **A live take consumes Escape** on a wide page, where the sheet handler
   *  never runs, the filter input returns when the take goes, and the caret
   *  comes back to it. */
  it('abandons a live filter take on Escape and returns the filter input', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    filterMic().click();
    await waitForCommand(fake.sent, 'dictate_stream');
    flushSync();
    expect(
      document.querySelector('.files-filterrow .tc'),
      'the card did not take the filter input',
    ).not.toBeNull();

    window.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
    );
    flushSync();

    expect(stops(fake.sent)).toEqual([{ key: SLOT, submit: false }]);
    const filter = filterInput();
    expect(filter, 'the filter input did not come back').not.toBeNull();
    await vi.waitFor(
      () => {
        expect(document.activeElement, 'the caret did not return to the filter').toBe(filter);
      },
      { timeout: 2000 },
    );
  });

  /**
   * **Escape reaches a take whose capture is still opening**: the permission
   *  round trip is seconds long, so the capture listener claims the key and
   *  cancels the take before it exists - one stream once the capture opens,
   *  then one abandoned stop - rather than leaving it recording unwatched.
   */
  it('abandons a filter take that is still opening on Escape', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    mic.held.gated = true;
    try {
      filterMic().click();
      expect(
        fake.sent.some((command) => command['dictate_stream'] !== undefined),
        'a gated open sent its stream before the permission answered',
      ).toBe(false);

      const escape = new KeyboardEvent('keydown', {
        key: 'Escape',
        bubbles: true,
        cancelable: true,
      });
      document.body.dispatchEvent(escape);
      flushSync();
      expect(escape.defaultPrevented, 'the page did not claim the Escape').toBe(true);

      mic.held.release?.();
      await waitForCommand(fake.sent, 'dictate_stop');
      await opened();
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
    }

    const starts = fake.sent.filter((command) => command['dictate_stream'] !== undefined);
    const streamAt = fake.sent.findIndex((command) => command['dictate_stream'] !== undefined);
    const stopAt = fake.sent.findIndex((command) => command['dictate_stop'] !== undefined);
    expect(starts, 'one press is one take').toHaveLength(1);
    expect(stopAt, 'the stop did not follow the open').toBeGreaterThan(streamAt);
    expect(stops(fake.sent)).toEqual([{ key: SLOT, submit: false }]);
  });

  /**
   * **The opening take owns Escape over the narrow tree sheet too**: the
   *  capture listener claims it before the sheet's own Escape door, so the
   *  sheet stays up while the take cancels the moment the capture opens.
   */
  it('keeps the narrow tree sheet open when Escape cancels an opening take', async () => {
    stubMedia(true);
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();
    openTreeSheet();
    expect(
      document.querySelector('.files-side.sheet'),
      'the narrow tree sheet did not open',
    ).not.toBeNull();

    mic.held.gated = true;
    try {
      filterMic().click();
      expect(
        fake.sent.some((command) => command['dictate_stream'] !== undefined),
        'a gated open sent its stream before the permission answered',
      ).toBe(false);

      const escape = new KeyboardEvent('keydown', {
        key: 'Escape',
        bubbles: true,
        cancelable: true,
      });
      document.body.dispatchEvent(escape);
      flushSync();
      expect(escape.defaultPrevented, 'the page did not claim the Escape').toBe(true);

      mic.held.release?.();
      await waitForCommand(fake.sent, 'dictate_stop');
      await opened();
    } finally {
      mic.held.gated = false;
      mic.held.release = null;
    }

    // Give a fall-through close a turn to land before deciding it did not.
    await new Promise((resolve) => setTimeout(resolve, 0));
    flushSync();
    expect(
      document.querySelector('.files-side.sheet'),
      'the Escape fell through and closed the tree sheet',
    ).not.toBeNull();
    expect(stops(fake.sent)).toEqual([{ key: SLOT, submit: false }]);
  });

  /**
   * **The narrow tree sheet takes the next Escape once the take is gone**: the
   *  first Escape cancels the live unsent filter take and leaves the sheet
   *  open with its history entry intact; the second, with no take in flight,
   *  closes the sheet through that entry.
   */
  it('cancels a live filter take on the first Escape and closes the tree sheet on the second', async () => {
    stubMedia(true);
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();
    openTreeSheet();
    expect(
      document.querySelector('.files-side.sheet'),
      'the narrow tree sheet did not open',
    ).not.toBeNull();
    expect(
      (history.state as Record<string, unknown> | null)?.['forgeFilesSheet'],
      'opening the tree sheet pushed no history entry',
    ).toBe(true);

    filterMic().click();
    await waitForCommand(fake.sent, 'dictate_stream');
    await opened();
    expect(
      document.querySelector('.files-filterrow .tc'),
      'the card did not take the filter input',
    ).not.toBeNull();

    const back = vi.spyOn(window.history, 'back');
    try {
      const first = new KeyboardEvent('keydown', {
        key: 'Escape',
        bubbles: true,
        cancelable: true,
      });
      document.body.dispatchEvent(first);
      flushSync();

      expect(first.defaultPrevented, 'the take did not claim the first Escape').toBe(true);
      expect(stops(fake.sent), 'the first Escape did not cancel the take').toEqual([
        { key: SLOT, submit: false },
      ]);
      await new Promise((resolve) => setTimeout(resolve, 0));
      flushSync();
      expect(
        document.querySelector('.files-side.sheet'),
        'the first Escape closed the tree sheet',
      ).not.toBeNull();
      expect(
        (history.state as Record<string, unknown> | null)?.['forgeFilesSheet'],
        'the first Escape popped the sheet history entry',
      ).toBe(true);
      expect(back, 'the first Escape stepped the history').not.toHaveBeenCalled();

      const second = new KeyboardEvent('keydown', {
        key: 'Escape',
        bubbles: true,
        cancelable: true,
      });
      document.body.dispatchEvent(second);
      flushSync();

      expect(second.defaultPrevented, 'the second Escape was claimed with no take in flight').toBe(
        false,
      );
      await vi.waitFor(
        () => {
          expect(
            document.querySelector('.files-side.sheet'),
            'the second Escape left the tree sheet open',
          ).toBeNull();
          expect(
            (history.state as Record<string, unknown> | null)?.['forgeFilesSheet'],
            'the second Escape did not pop the sheet history entry',
          ).not.toBe(true);
        },
        { timeout: 2000 },
      );
      expect(
        back,
        'the second Escape did not step back through the sheet entry',
      ).toHaveBeenCalledTimes(1);
    } finally {
      back.mockRestore();
    }
  });

  /**
   * **A record take this page never began does not swallow Escape**: the
   *  record shows a take for another surface of this connection, but the
   *  page's own Escape doors stay live and no stop is sent for a take this
   *  page does not own.
   */
  it('lets Escape close the tree sheet while a record take is showing', async () => {
    stubMedia(true);
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: takeRecord(), notice: null, machine: null }), refused: null });
    flushSync();
    openTreeSheet();
    expect(
      document.querySelector('.files-side.sheet'),
      'the narrow tree sheet did not open',
    ).not.toBeNull();

    const escape = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    document.body.dispatchEvent(escape);
    flushSync();

    expect(escape.defaultPrevented, 'the page swallowed an Escape it did not own').toBe(false);
    await vi.waitFor(
      () => {
        expect(
          document.querySelector('.files-side.sheet'),
          'the Escape did not close the tree sheet',
        ).toBeNull();
      },
      { timeout: 2000 },
    );
    expect(stops(fake.sent), 'the page cancelled a take it never began').toEqual([]);
  });

  /**
   * **A submitted filter take is not the Escape's to cancel**: its words are
   *  still on their way to the filter, so an Escape on the Conversation tab
   *  leaves it alone and the words still land when Files returns.
   */
  it('leaves a submitted filter take alone on Escape and lands its words', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    filterMic().click();
    await waitForCommand(fake.sent, 'dictate_stream');
    filterMic().click();
    await vi.waitFor(
      () => {
        expect(
          stops(fake.sent).some((stop) => stop['submit'] === true),
          'the take never submitted',
        ).toBe(true);
      },
      { timeout: 2000 },
    );
    flushSync();
    clickTab('Conversation');
    // The record still shows the submitted take transcribing while the tab
    // is elsewhere.
    push({
      wire: wireOf({
        take: takeRecord({ phase: 'transcribing' }),
        notice: null,
        machine: null,
      }),
      refused: null,
    });
    flushSync();

    const escape = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    document.body.dispatchEvent(escape);
    flushSync();

    expect(escape.defaultPrevented, 'the page swallowed an Escape it did not own').toBe(false);
    expect(stops(fake.sent), 'the submitted filter take was abandoned').toEqual([
      { key: SLOT, submit: true },
    ]);

    push({
      wire: wireOf({
        take: null,
        notice: { kind: 'landed', text: 'src', truncated: false, generation: 1 },
        machine: null,
      }),
      refused: null,
    });
    flushSync();
    clickTab('Files');
    expect(filterInput().value, "the submitted take's words did not land in the query").toBe('src');
  });

  /**
   * **A box that goes takes its focus with it**: cancelling the filter take
   *  by switching tabs must not pull the caret into the filter input when
   *  the tab comes back.
   */
  it('does not focus the hidden filter when a tab switch cancels the take', async () => {
    stubMedia();
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();

    filterMic().click();
    await waitForCommand(fake.sent, 'dictate_stream');
    await opened();
    expect(
      document.querySelector('.files-filterrow .tc'),
      'the card did not take the filter input',
    ).not.toBeNull();
    clickTab('Conversation');
    await opened();
    expect(document.activeElement, 'focus moved into the hidden filter').toBe(document.body);

    clickTab('Files');
    await opened();
    expect(document.activeElement, 'focus moved into the filter on return').toBe(document.body);
    expect(filterInput(), 'the filter input did not come back').not.toBeNull();
  });

  /**
   * **A sheet that closes takes the box and its focus with it**: cancelling
   *  the filter take by closing the tree sheet must not pull the caret into
   *  the filter under the closed sheet.
   */
  it('does not focus the filter when the tree sheet closes a live take', async () => {
    stubMedia(true);
    const fake = fakeConnection();
    mountPage(fake);
    push({ wire: wireOf({ take: null, notice: null, machine: null }), refused: null });
    flushSync();
    openTreeSheet();
    filterMic().click();
    await waitForCommand(fake.sent, 'dictate_stream');
    await opened();
    expect(
      document.querySelector('.files-filterrow .tc'),
      'the card did not take the filter input',
    ).not.toBeNull();
    const done = document.querySelector<HTMLButtonElement>('.files-side .files-sheetclose');
    if (done === null) throw new Error('the tree sheet drew no done door');
    done.click();
    flushSync();
    expect(stops(fake.sent)).toEqual([{ key: SLOT, submit: false }]);
    await vi.waitFor(
      () => {
        expect(document.querySelector('.files-side.sheet'), 'the sheet did not close').toBeNull();
      },
      { timeout: 2000 },
    );
    await opened();
    expect(document.activeElement, 'focus moved into the filter under the closed sheet').toBe(
      document.body,
    );
  });
});
