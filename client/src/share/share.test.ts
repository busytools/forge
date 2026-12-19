// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { violationsOf } from '../testing/axe';
import type { Connection } from '../socket';
import { Stores } from '../stores';
import { subjectKey, type Subject } from '../protocol';
import type { SessionSlot } from '../wire/types';
import Share from './Share.svelte';
// The component's own styles, which jsdom never applies: the CSS rules the
// layout-dependent findings need to pin are asserted against the source.
import shareSource from './Share.svelte?raw';
import { shareOf, worthOpening } from './pending';
import {
  MAX_SHARE_BYTES,
  composePrompt,
  sizeLabel,
  type ShareProgress,
  type SharedFile,
  type UploadFn,
} from './upload';

const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
const THREAD: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'w1' };

let app: Record<string, unknown> | null = null;

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
});

/** A connection that records what it was told and holds no record. */
function stub(failing = false) {
  const dispatched: { command: unknown; at?: SessionSlot }[] = [];
  const stores = new Stores();
  /** The subjects the page has actually subscribed, by key. */
  const wanted = new Set<string>();
  const connection = {
    dispatch: (command: unknown, at?: SessionSlot) => {
      dispatched.push(at === undefined ? { command } : { command, at });
      return failing ? Promise.reject(new Error('the socket is not open')) : Promise.resolve(null);
    },
    subscribe: (what: Subject) => {
      wanted.add(subjectKey(what));
      return stores.open(what);
    },
    holds: (what: Subject) => wanted.has(subjectKey(what)),
    release: () => {},
    refresh: () => true,
    relist: () => {},
    declare: () => {},
    onMessage: () => () => {},
    settings: () => null,
    status: () => 'open',
    onStatus: () => () => {},
  } as unknown as Connection;
  return { connection, dispatched };
}

const FILES: SharedFile[] = [
  { path: '/cache/share/1/photo.jpg', name: 'photo.jpg', size: 10, mime: 'image/jpeg' },
];

function draw(
  over: {
    connection?: Connection;
    files?: SharedFile[];
    error?: string | null;
    empty?: boolean;
    text?: string | null;
    preselect?: SessionSlot | null;
    upload?: UploadFn;
    /** Make the connection refuse the prompt, for the failure's own copy. */
    failing?: boolean;
    /** The seats the roster carries, which a share page draws from. */
    seats?: SessionSlot[];
  } = {},
) {
  const { connection: fresh, dispatched } = stub(over.failing === true);
  const connection = over.connection ?? fresh;
  app = mount(Share, {
    target: document.body,
    props: {
      connection,
      seats: over.seats ?? [ORCHESTRATOR, THREAD],
      shared: {
        files: over.files ?? FILES,
        error: over.error ?? null,
        empty: over.empty ?? false,
        text: over.text ?? null,
      },
      preselect: over.preselect ?? null,
      onclose: () => {},
      upload: over.upload ?? (() => Promise.resolve({ paths: ['/inbox/photo.jpg'] })),
    },
  });
  flushSync();
  return { connection, dispatched };
}

/** The seat picker's trigger, which names the chosen seat. */
const picker = () => document.querySelector<HTMLButtonElement>('.pick');

/** Choose a seat through the page-drawn sheet. */
function pick(label: string): void {
  picker()?.click();
  flushSync();
  const row = [...document.querySelectorAll<HTMLElement>('.pickopt')].find((option) =>
    option.textContent?.includes(label),
  );
  if (row === undefined) throw new Error(`the sheet offers no seat named ${label}`);
  row.click();
  flushSync();
}

const sendButton = () =>
  [...document.querySelectorAll<HTMLButtonElement>('button')].find(
    (button) => button.textContent?.trim() === 'send',
  ) ?? null;
const retryButton = () =>
  [...document.querySelectorAll<HTMLButtonElement>('button')].find(
    (button) => button.textContent?.trim() === 'retry',
  ) ?? null;
const lines = () =>
  [...document.querySelectorAll<HTMLElement>('.line')].map((line) => line.textContent ?? '');

describe('the share sheet', () => {
  it('preselects the seat the reader was last on', () => {
    draw({ preselect: THREAD });
    expect(picker()?.getAttribute('aria-label')).toBe('to: proj \u{b7} w1');
  });

  it('opens on the first seat when there is no last one', () => {
    draw();
    // **The exact name is what pins the first seat**: the old `toContain('proj')`
    // passed for the thread too, because both seats share the project word.
    expect(picker()?.getAttribute('aria-label')).toBe('to: proj');
  });

  it('sends to the seat the picker was moved to', async () => {
    const upload = vi.fn(
      (_connection: Connection, _seat: SessionSlot, _files: SharedFile[], _id: number | null) =>
        Promise.resolve({ paths: ['/inbox/photo.jpg'] }),
    );
    const { connection, dispatched } = draw({ upload });
    pick('proj \u{b7} w1');

    sendButton()?.click();
    await vi.waitFor(() => {
      flushSync();
      expect(dispatched).toHaveLength(1);
    });
    expect(upload.mock.calls[0]?.[0]).toBe(connection);
    expect(upload.mock.calls[0]?.[1]).toEqual(THREAD);
    expect(dispatched[0]?.at).toEqual(THREAD);
  });

  it('draws the resume line and the progress the upload reports', async () => {
    let report: (progress: ShareProgress) => void = () => {};
    const upload = vi.fn(
      (
        _connection: Connection,
        _seat: SessionSlot,
        _files: unknown,
        _id: number | null,
        onProgress: (p: ShareProgress) => void,
      ) => {
        report = onProgress;
        return new Promise<{ paths: string[] }>(() => {});
      },
    );
    draw({ upload });
    sendButton()?.click();
    flushSync();
    report({ kind: 'begin', upload_id: 7, attempted: true, resumed: true, received: [0] });
    report({ kind: 'progress', file: 0, sent: 5, total: 10 });
    flushSync();
    expect(lines().some((line) => line.includes("resuming from the server's offsets"))).toBe(true);
    expect(lines().some((line) => line.includes('50%'))).toBe(true);
    expect(await violationsOf(document.body.innerHTML)).toEqual([]);
  });

  it('says when it is starting over', () => {
    let report: (progress: ShareProgress) => void = () => {};
    const upload = vi.fn(
      (
        _connection: Connection,
        _seat: SessionSlot,
        _files: unknown,
        _id: number | null,
        onProgress: (p: ShareProgress) => void,
      ) => {
        report = onProgress;
        return new Promise<{ paths: string[] }>(() => {});
      },
    );
    draw({ upload });
    sendButton()?.click();
    flushSync();
    report({ kind: 'begin', upload_id: 7, attempted: true, resumed: false, received: [0] });
    flushSync();
    expect(lines().some((line) => line.includes('starting over from the first byte'))).toBe(true);
  });

  /// **A first send draws no resume line.** `attempted: false` is the fresh
  /// begin, and a "starting over" line over it would describe an attempt
  /// that never happened.
  it('draws no resume line on a first send', () => {
    let report: (progress: ShareProgress) => void = () => {};
    const upload = vi.fn(
      (
        _connection: Connection,
        _seat: SessionSlot,
        _files: unknown,
        _id: number | null,
        onProgress: (p: ShareProgress) => void,
      ) => {
        report = onProgress;
        return new Promise<{ paths: string[] }>(() => {});
      },
    );
    draw({ upload });
    sendButton()?.click();
    flushSync();
    report({ kind: 'begin', upload_id: 7, attempted: false, resumed: false, received: [0] });
    flushSync();
    expect(lines().some((line) => line.includes('starting over'))).toBe(false);
    expect(lines().some((line) => line.includes('resuming'))).toBe(false);
  });

  it('draws the reason and a retry when the upload fails', async () => {
    const upload = vi.fn(() => Promise.reject(new Error('the socket is not open')));
    draw({ upload });
    sendButton()?.click();
    await Promise.resolve();
    await Promise.resolve();
    flushSync();
    expect(lines().some((line) => line.includes('the socket is not open'))).toBe(true);
    expect(retryButton()).not.toBeNull();
    expect(await violationsOf(document.body.innerHTML)).toEqual([]);
  });

  it('retries a held upload from its own id', async () => {
    const ids: (number | null)[] = [];
    let attempt = 0;
    const upload = vi.fn(
      (
        _connection: Connection,
        _seat: SessionSlot,
        _files: unknown,
        id: number | null,
        onProgress: (p: ShareProgress) => void,
      ) => {
        ids.push(id);
        attempt += 1;
        if (attempt === 1) {
          onProgress({
            kind: 'begin',
            upload_id: 42,
            attempted: true,
            resumed: false,
            received: [0],
          });
          return Promise.reject(new Error('the connection dropped'));
        }
        return Promise.resolve({ paths: ['/inbox/photo.jpg'] });
      },
    );
    draw({ upload });
    sendButton()?.click();
    await Promise.resolve();
    await Promise.resolve();
    flushSync();
    retryButton()?.click();
    await Promise.resolve();
    await Promise.resolve();
    flushSync();
    expect(ids).toEqual([null, 42]);
  });

  it('sends no prompt until the upload has answered its paths', async () => {
    let settle: (answer: { paths: string[] }) => void = () => {};
    const upload = vi.fn(
      () =>
        new Promise<{ paths: string[] }>((resolve) => {
          settle = resolve;
        }),
    );
    const { dispatched } = draw({ upload });
    sendButton()?.click();
    flushSync();
    expect(dispatched).toHaveLength(0);
    settle({ paths: ['/inbox/photo.jpg'] });
    await Promise.resolve();
    await Promise.resolve();
    flushSync();
    expect(dispatched).toHaveLength(1);
    const command = dispatched[0]?.command as Record<string, Record<string, unknown>>;
    expect(command['prompt_under']?.['text']).toBe('file: /inbox/photo.jpg');
    expect(dispatched[0]?.at).toEqual(ORCHESTRATOR);
  });

  it('retries only the prompt when the upload already landed', async () => {
    const upload = vi.fn(() => Promise.resolve({ paths: ['/inbox/photo.jpg'] }));
    const { connection, dispatched } = stub();
    let fail = true;
    // **A no-op until the dispatch takes it**: TypeScript cannot see an
    // assignment made inside the promise executor, so a plain callable keeps
    // the release callable without a narrowing it would reject.
    let release: () => void = () => {};
    const flaky = {
      ...connection,
      dispatch: (command: unknown, at?: SessionSlot) => {
        if (fail) {
          fail = false;
          return Promise.reject(new Error('the connection is down'));
        }
        dispatched.push(at === undefined ? { command } : { command, at });
        return new Promise<void>((resolve) => {
          release = resolve;
        });
      },
    } as unknown as Connection;
    draw({ connection: flaky, upload });
    sendButton()?.click();
    await vi.waitFor(() => {
      flushSync();
      expect(lines().some((line) => line.includes('the files are uploaded'))).toBe(true);
    });
    retryButton()?.click();
    flushSync();
    // **The landed upload is not drawn as uploading again**: only the message
    // is in flight, so the last attempt's line and bar stay gone.
    expect(lines().some((line) => line.includes('Uploading'))).toBe(false);
    expect(lines().some((line) => line.includes('Sending the message'))).toBe(true);
    release();
    await vi.waitFor(() => {
      flushSync();
      expect(lines().some((line) => line.includes('Sent to'))).toBe(true);
    });
    expect(upload).toHaveBeenCalledTimes(1);
    expect(dispatched).toHaveLength(1);
  });

  it('names the limit and sends nothing over it', () => {
    draw({
      files: [{ path: '/cache/big.bin', name: 'big.bin', size: MAX_SHARE_BYTES + 1, mime: null }],
    });
    expect(document.querySelector('.total')?.textContent).toContain('at most');
    expect(sendButton()?.disabled).toBe(true);
  });

  it('draws the reason a share carried no files', () => {
    draw({ files: [], error: 'the provider refused it' });
    expect(lines().some((line) => line.includes('the provider refused it'))).toBe(true);
    expect(sendButton()).toBeNull();
  });

  /// **A share of nothing is drawn neutrally, not as a failure.** A SEND
  /// with no stream is a share the app took and that carried no file; the
  /// sheet says that rather than accusing a share nothing went wrong with.
  it('draws a share of nothing as the neutral line', () => {
    draw({ files: [], empty: true });
    expect(lines()).toEqual(['This share carried no files.']);
    expect(document.querySelector('.line.bad')).toBeNull();
    expect(sendButton()).toBeNull();
  });

  /// **A visit to the route with no share behind it draws the same line**,
  /// which is what the book's empty state quotes.
  it('draws the neutral line on a route visit with no share', () => {
    draw({ files: [] });
    expect(lines()).toEqual(['This share carried no files.']);
  });
});

describe('the share progress', () => {
  /**
   * **Every chunk's report moves the bar.** The shell emits one per 64 KiB
   * frame; a page that drew only the endpoints would show 0 then 100 for a
   * file that crossed in three (#3193).
   */
  it('draws each per-chunk report, from the begin onwards', () => {
    let report: (progress: ShareProgress) => void = () => {};
    const upload = vi.fn(
      (
        _connection: Connection,
        _seat: SessionSlot,
        _files: unknown,
        _id: number | null,
        onProgress: (p: ShareProgress) => void,
      ) => {
        report = onProgress;
        return new Promise<{ paths: string[] }>(() => {});
      },
    );
    draw({
      files: [
        { path: '/cache/share/1/video.mp4', name: 'video.mp4', size: 152 * 1024, mime: null },
      ],
      upload,
    });
    sendButton()?.click();
    flushSync();
    report({ kind: 'begin', upload_id: 1, attempted: false, resumed: false, received: [0] });
    flushSync();
    expect(
      lines().some((line) => line.includes('- 0%')),
      'the begin draws its own reading rather than no bar at all',
    ).toBe(true);

    const seen: string[] = [];
    for (const sent of [64 * 1024, 128 * 1024, 152 * 1024]) {
      report({ kind: 'progress', file: 0, sent, total: 152 * 1024 });
      flushSync();
      seen.push(lines().find((line) => line.includes('Uploading')) ?? '');
    }
    expect(seen[0]).toContain('42%');
    expect(seen[1]).toContain('84%');
    expect(seen[2]).toContain('100%');
  });

  /**
   * **The bar keeps its own classes** (#3193 design review): the global
   * `.bar` is a padded flex row, and the sheet's bar borrowing that name
   * collapsed its fill to nothing. jsdom performs no layout, so the pin is
   * the namespaced structure that keeps the global rule off the element (the
   * design axis measures the drawn rect).
   */
  it("draws the bar with the sheet's own classes, off the global .bar", () => {
    let report: (progress: ShareProgress) => void = () => {};
    const upload = vi.fn(
      (
        _connection: Connection,
        _seat: SessionSlot,
        _files: unknown,
        _id: number | null,
        onProgress: (p: ShareProgress) => void,
      ) => {
        report = onProgress;
        return new Promise<{ paths: string[] }>(() => {});
      },
    );
    draw({ upload });
    sendButton()?.click();
    flushSync();
    report({ kind: 'begin', upload_id: 1, attempted: false, resumed: false, received: [0] });
    report({ kind: 'progress', file: 0, sent: 5, total: 10 });
    flushSync();

    const bar = document.querySelector('.upload-bar');
    const fill = bar?.querySelector('.upload-fill');
    expect(bar, 'the bar borrows the global class name').not.toBeNull();
    expect(fill, "the fill is the sheet's own class too").not.toBeNull();
    expect(document.querySelector('.bar'), 'the global .bar rule still reaches it').toBeNull();
  });

  /**
   * **A multi-file share never drops at a file boundary** (#3193 design
   * review): the report's `sent` counts within its file, so the percentage
   * is the sum over all files and reaches 100.
   */
  it('never drops the percentage at a file boundary and reaches 100', () => {
    let report: (progress: ShareProgress) => void = () => {};
    const upload = vi.fn(
      (
        _connection: Connection,
        _seat: SessionSlot,
        _files: unknown,
        _id: number | null,
        onProgress: (p: ShareProgress) => void,
      ) => {
        report = onProgress;
        return new Promise<{ paths: string[] }>(() => {});
      },
    );
    draw({
      files: [
        { path: '/cache/share/1/a.bin', name: 'a.bin', size: 100, mime: null },
        { path: '/cache/share/1/b.bin', name: 'b.bin', size: 50, mime: null },
      ],
      upload,
    });
    sendButton()?.click();
    flushSync();
    report({ kind: 'begin', upload_id: 1, attempted: false, resumed: false, received: [0, 0] });

    const seen: number[] = [];
    for (const [file, sent] of [
      [0, 60],
      [0, 100],
      [1, 10],
      [1, 50],
    ] as const) {
      report({ kind: 'progress', file, sent, total: file === 0 ? 100 : 50 });
      flushSync();
      const line = lines().find((text) => text.includes('Uploading')) ?? '';
      const percent = Number(/- (\d+)%/.exec(line)?.[1] ?? -1);
      seen.push(percent);
    }
    expect(seen, `the percentage dropped across files: ${seen.join(', ')}`).toEqual(
      [...seen].sort((a, b) => a - b),
    );
    expect(seen.at(-1), 'a finished share must read 100%').toBe(100);
  });

  /// **A resumed upload starts where the server stands**, so the bar reads
  /// the begin's own offsets rather than a constant 0 until the first chunk.
  it('starts the bar at the offsets a resume already holds', () => {
    let report: (progress: ShareProgress) => void = () => {};
    const upload = vi.fn(
      (
        _connection: Connection,
        _seat: SessionSlot,
        _files: unknown,
        _id: number | null,
        onProgress: (p: ShareProgress) => void,
      ) => {
        report = onProgress;
        return new Promise<{ paths: string[] }>(() => {});
      },
    );
    draw({
      files: [
        { path: '/cache/share/1/video.mp4', name: 'video.mp4', size: 152 * 1024, mime: null },
      ],
      upload,
    });
    sendButton()?.click();
    flushSync();
    report({
      kind: 'begin',
      upload_id: 2,
      attempted: true,
      resumed: true,
      received: [64 * 1024],
    });
    flushSync();
    expect(lines().find((line) => line.includes('Uploading'))).toContain('42%');
  });
});

describe('a words-only share', () => {
  /**
   * **Words alone are the prompt.** The sheet opens with them in the box, no
   * file list is drawn, and send dispatches them with no upload at all.
   */
  it('opens the words in the box and sends them without an upload', async () => {
    const upload = vi.fn(() => Promise.resolve({ paths: [] as string[] }));
    const { dispatched } = draw({ files: [], text: 'look at this', upload });

    const field = document.querySelector<HTMLTextAreaElement>('textarea');
    expect(field?.value, 'the share words open in the box').toBe('look at this');
    expect(document.querySelector('.files'), 'no file list is drawn').toBeNull();

    sendButton()?.click();
    await vi.waitFor(() => {
      flushSync();
      expect(dispatched).toHaveLength(1);
    });
    expect(upload, 'a words-only share uploads nothing').not.toHaveBeenCalled();
    const command = dispatched[0]?.command as { prompt_under?: { text?: string } } | undefined;
    expect(command?.prompt_under?.text).toBe('look at this');
    await vi.waitFor(() => {
      flushSync();
      expect(lines().some((line) => line.includes('Sent to'))).toBe(true);
    });
  });

  /**
   * **Clearing the box must not unmount the form** (#3193 review). The
   * carried-nothing branch is keyed on the share, not the live draft: a
   * reader selecting all and deleting keeps the field, the mic and the send
   * chip, with send merely disabled.
   */
  it('keeps the form when the reader clears the box', () => {
    draw({ files: [], text: 'look at this' });
    const field = document.querySelector<HTMLTextAreaElement>('textarea');
    if (field === null) throw new Error('the sheet drew no box');
    field.value = '';
    field.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    expect(document.querySelector('textarea'), 'the form unmounted with the draft').not.toBeNull();
    expect(sendButton(), 'the send chip went with the draft').not.toBeNull();
    expect(sendButton()?.disabled, 'empty words cannot send').toBe(true);
    expect(lines()).not.toContain('This share carried no files.');
  });

  /**
   * **A words-only share with no seat still says so** (#3221 review): the
   * roster's emptiness outranks the form, rather than drawing an inert box
   * nothing can send from.
   */
  it('says no seat is running when a words-only share has none', () => {
    draw({ files: [], text: 'words', seats: [] });
    expect(lines()).toContain('No seat is running to send to.');
    expect(document.querySelector('textarea'), 'an inert form drew under no seat').toBeNull();
  });

  /// **A failed words-only send claims no upload**: nothing was uploaded, and
  /// saying the files were describes a step that never ran.
  it('names only the message when a words-only send fails', async () => {
    draw({ files: [], text: 'look at this', failing: true });
    sendButton()?.click();
    await vi.waitFor(() => {
      flushSync();
      expect(lines().some((line) => line.includes('the message did not send'))).toBe(true);
    });
    const failure = lines().find((line) => line.includes('the message did not send')) ?? '';
    expect(failure, 'a words-only failure claimed an upload').not.toContain('the files are');
  });
});

/**
 * The declarations that actually win in one selector's blocks: comments
 * stripped, every block in source order, the last one taken - the same
 * cascade the browser applies for a plain selector. `null` when none.
 */
function winningBlock(source: string, selector: RegExp): string | null {
  const stripped = source.replace(/\/\*[\s\S]*?\*\//g, '');
  let block: string | null = null;
  for (const match of stripped.matchAll(selector)) block = match[1] ?? null;
  return block;
}

describe('the share box focus', () => {
  /**
   * **The box says the focus** (#3193 design review, WCAG 2.4.7): the
   * textarea drops its outline, so the surface holding the caret draws the
   * accent ring - the composer's own rule. jsdom applies no component CSS,
   * so the pin resolves the winning rule from the source; the design axis
   * checks the drawn ring.
   */
  it('declares the accent ring on the box that holds the caret', () => {
    draw();
    const ring = winningBlock(shareSource, /\.box\s*:focus-within\s*\{([^}]*)\}/g);
    expect(ring, 'no focus-within rule is declared for the box').not.toBeNull();
    expect(ring, 'the border-colour change is gone').toMatch(/border-color:\s*var\(--accent\)/);
    // **2 CSS px, not the border alone**: WCAG 2.2 AA 2.4.11 wants a 3:1
    // mark, and the 1px slate->accent border is 2.06:1 on the same pixels.
    expect(ring, 'the focus mark is thinner than the house ring').toMatch(
      /outline:\s*2px solid var\(--accent\)/,
    );
    expect(ring, 'a later declaration removes the ring').not.toMatch(/outline:\s*none/);
  });

  /**
   * **The inner field draws no outline of its own** (#3221 review): the
   * box's ring is the mark, and a UA ring inside it would draw the focus
   * twice.
   */
  it('leaves the textarea without an outline of its own', () => {
    draw();
    const field = winningBlock(shareSource, /\.box\s*:global\(textarea\)\s*\{([^}]*)\}/g);
    expect(field, 'no textarea rule is declared for the box').not.toBeNull();
    expect(field, 'the textarea draws its own focus ring').toMatch(/outline:\s*none/);
  });
});

describe('a share with files and words', () => {
  /// **A caption rides with its files** (#3193 review): the box opens with
  /// the shared words and the prompt carries them above the file lines.
  it('sends the caption and the file paths together', async () => {
    const { dispatched } = draw({ text: 'a caption' });
    const field = document.querySelector<HTMLTextAreaElement>('textarea');
    expect(field?.value, 'the caption opens in the box').toBe('a caption');

    sendButton()?.click();
    await vi.waitFor(() => {
      flushSync();
      expect(dispatched).toHaveLength(1);
    });
    const command = dispatched[0]?.command as { prompt_under?: { text?: string } } | undefined;
    expect(command?.prompt_under?.text).toBe('a caption\n\nfile: /inbox/photo.jpg');
  });
});

describe('the share prompt', () => {
  it('is the words, a blank line, then one file line per path', () => {
    expect(composePrompt('look at these', ['/a.jpg', '/b.pdf'])).toBe(
      'look at these\n\nfile: /a.jpg\nfile: /b.pdf',
    );
  });

  it('leaves the file lines alone when there are no words', () => {
    expect(composePrompt('   ', ['/a.jpg'])).toBe('file: /a.jpg');
  });
});

describe('a share payload', () => {
  it('narrows to the files it carries', () => {
    const shared = shareOf({
      files: [{ path: '/cache/1/a.jpg', name: 'a.jpg', size: 4, mime: 'image/jpeg' }],
      error: null,
    });
    expect(shared?.files).toEqual([
      { path: '/cache/1/a.jpg', name: 'a.jpg', size: 4, mime: 'image/jpeg' },
    ]);
    expect(shared?.error).toBeNull();
    expect(shared?.empty).toBe(false);
  });

  it('drops a row that is not a file', () => {
    const shared = shareOf({ files: [{ name: 'no path' }, { path: '/a', name: 'a' }] });
    expect(shared?.files).toHaveLength(1);
  });

  /// **A payload whose rows all failed the narrowing is a refusal, not an
  /// empty share**: the sheet draws the reason rather than the neutral line.
  it('refuses a payload whose rows are all unreadable', () => {
    const shared = shareOf({ files: [{ name: 'no path' }, { size: 3 }] });
    expect(shared?.files).toEqual([]);
    expect(shared?.error).toBe('this share named files this client cannot read');
    expect(shared?.empty).toBe(false);
  });

  it('keeps a share of nothing as its own fact', () => {
    const shared = shareOf({ files: [], error: null, empty: true });
    expect(shared?.empty).toBe(true);
  });

  it('is not a share worth opening when it names nothing', () => {
    expect(worthOpening({ files: [], error: null, empty: false, text: null })).toBe(false);
    expect(worthOpening({ files: [], error: 'refused', empty: false, text: null })).toBe(true);
    expect(worthOpening({ files: [], error: null, empty: true, text: null })).toBe(true);
    expect(shareOf({ nothing: true })).toBeNull();
  });

  /// **Words alone are a share worth opening**: the sheet is the prompt.
  it('opens a share that carried only words', () => {
    const shared = shareOf({ files: [], error: null, empty: false, text: 'hello' });
    expect(shared?.text).toBe('hello');
    expect(shared?.empty).toBe(false);
    expect(worthOpening(shared ?? { files: [], error: null, empty: true, text: null })).toBe(true);
  });

  /// **Blank text is no text**, as a sender's empty `EXTRA_TEXT` beside a
  /// photo must not turn a share of nothing into a prompt.
  it('drops blank words', () => {
    expect(shareOf({ files: [], error: null, empty: true, text: '   ' })?.text).toBeNull();
    expect(shareOf({ files: [], error: null, empty: true, text: 7 })?.text).toBeNull();
  });
});

describe('a size label', () => {
  it('uses the units the limit is stated in', () => {
    expect(sizeLabel(512)).toBe('512 B');
    expect(sizeLabel(2048)).toBe('2.0 KB');
    expect(sizeLabel(5 * 1024 * 1024)).toBe('5.0 MB');
  });
});
