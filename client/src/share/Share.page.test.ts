// @vitest-environment jsdom
/**
 * The share sheet's box: what a landed take does with its words.
 *
 * **The seat's read is mocked**, as the review and files pages mock it: what
 * this file is about is what the sheet does with a carried notice, not the
 * subscription that carries the record (`session/live.test.ts` covers that
 * over a real socket).
 */

import { flushSync, mount, unmount } from 'svelte';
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

/** A microphone that opens without an audio stack; the take's wire is not
 *  the subject here. */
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

import type { Connection } from '../socket';
import type { SessionSlot } from '../wire/types';
import Share from './Share.svelte';

const SLOT: SessionSlot = { org: 'Busytools', project: 'forge', label: 'orchestrator' };

/** The key the landing memory stores one seat's last take under. */
const TAKE_KEY = `forge.dictate.take.${[SLOT.org, SLOT.project, SLOT.label].join('\u0000')}`;

/** Hand the page the record it would have folded out of a frame. */
function push(read: unknown): void {
  for (const fn of [...seat.listeners]) fn(read);
}

/** One seat's record with a landed notice (and the take it may show), as the sheet reads it. */
function record(
  notice: Record<string, unknown> | null,
  take: Record<string, unknown> | null = null,
): unknown {
  return { wire: { composer: { take, notice, machine: null } }, refused: null };
}

let app: Record<string, unknown> | null = null;

/** A socket that records the commands the sheet sends, and pushes frames on demand. */
function fakeConnection(): {
  sent: Record<string, unknown>[];
  connection: Connection;
  emit: (message: unknown) => void;
  emitStatus: (status: string) => void;
} {
  const sent: Record<string, unknown>[] = [];
  const listeners = new Set<(message: unknown) => void>();
  const statusListeners = new Set<(status: string) => void>();
  let status = 'open';
  return {
    sent,
    emit: (message: unknown) => {
      for (const fn of [...listeners]) fn(message);
    },
    emitStatus: (next: string) => {
      status = next;
      for (const fn of [...statusListeners]) fn(next);
    },
    connection: {
      settings: () => null,
      dispatch(command: unknown): null {
        sent.push(command as Record<string, unknown>);
        return null;
      },
      status: () => status,
      onStatus: (fn: (status: string) => void) => {
        statusListeners.add(fn);
        return () => {
          statusListeners.delete(fn);
        };
      },
      onMessage: (fn: (message: unknown) => void) => {
        listeners.add(fn);
        return () => {
          listeners.delete(fn);
        };
      },
      frame: () => true,
    } as unknown as Connection,
  };
}

function mountSheet(
  connection: Connection,
  dictate = false,
  over: {
    seats?: SessionSlot[];
    files?: { path: string; name: string; size: number; mime: null }[];
    text?: string | null;
    preselect?: SessionSlot | null;
  } = {},
): void {
  app = mount(Share, {
    target: document.body,
    props: {
      connection,
      seats: over.seats ?? [SLOT],
      shared: {
        files: over.files ?? [
          { path: '/cache/share/1/photo.jpg', name: 'photo.jpg', size: 10, mime: null },
        ],
        error: null,
        empty: false,
        text: over.text ?? null,
      },
      preselect: over.preselect ?? null,
      dictate,
      onclose: () => {},
    },
  });
  flushSync();
}

function box(): HTMLTextAreaElement {
  const field = document.querySelector('textarea');
  if (field === null) throw new Error('the sheet drew no box');
  return field;
}

/** The send chip, by its own label. */
function sendChip(): HTMLButtonElement | null {
  return (
    [...document.querySelectorAll<HTMLButtonElement>('button')].find(
      (button) => button.textContent?.trim() === 'send',
    ) ?? null
  );
}

/** Choose a seat through the page-drawn sheet. */
function pick(label: string): void {
  document.querySelector<HTMLButtonElement>('.pick')?.click();
  flushSync();
  const row = [...document.querySelectorAll<HTMLElement>('.pickopt')].find((option) =>
    option.textContent?.includes(label),
  );
  if (row === undefined) throw new Error(`the sheet offers no seat named ${label}`);
  row.click();
  flushSync();
}

beforeEach(() => {
  (globalThis as { matchMedia?: unknown }).matchMedia = () => ({
    matches: false,
    addEventListener: () => {},
    removeEventListener: () => {},
  });
  localStorage.clear();
});

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
  seat.listeners.clear();
  localStorage.clear();
});

describe('the share sheet box', () => {
  /**
   * **The seat's record reaches the box's notice line**, which is what makes
   * the drop below meaningful: a pushed notice is read by the page.
   */
  it('draws a notice the record hands the box', () => {
    mountSheet(fakeConnection().connection);
    push(record({ kind: 'line', tone: 'q', text: 'the take failed' }));
    flushSync();
    expect(document.body.textContent).toContain('the take failed');
  });

  /**
   * **A carried notice for a share this sheet no longer holds is dropped.**
   * The sheet is keyed on the share, so a second share is a fresh box; the
   * record's re-hand of the last share's words must not be guessed into it,
   * even when the stored generation says this client dictated them.
   */
  it('drops a carried notice rather than reusing the last share box', () => {
    // A take this sheet took under the run the page has heard (the empty tag
    // is that run until a boot id arrives): a valid proof, so the sheet's own
    // guard is what drops the words.
    localStorage.setItem(TAKE_KEY, ':7');
    mountSheet(fakeConnection().connection);
    push(record({ kind: 'landed', text: 'hello', generation: 7, carried: true }));
    flushSync();
    expect(box().value, "the previous share's words landed in this one").toBe('');
  });
});

describe('the share seat picker', () => {
  it('draws the page-drawn picker rather than a native select', () => {
    mountSheet(fakeConnection().connection);
    expect(document.querySelector('select'), 'no native select is left').toBeNull();

    const trigger = document.querySelector<HTMLButtonElement>('.pick');
    expect(trigger, 'the seat row is the shared picker').not.toBeNull();
    expect(trigger?.textContent).toContain('forge');
  });

  it('opens the sheet on the picked seat, and a pick moves the seat', () => {
    const seatB: SessionSlot = { org: 'Busytools', project: 'busymail', label: 'growth' };
    app = mount(Share, {
      target: document.body,
      props: {
        connection: fakeConnection().connection,
        seats: [SLOT, seatB],
        shared: {
          files: [{ path: '/cache/share/1/photo.jpg', name: 'photo.jpg', size: 10, mime: null }],
          error: null,
          empty: false,
          text: null,
        },
        dictate: false,
        onclose: () => {},
      },
    });
    flushSync();

    const trigger = document.querySelector<HTMLButtonElement>('.pick');
    trigger?.click();
    flushSync();
    expect(document.querySelector('.sheet'), 'the picker opened its sheet').not.toBeNull();
    expect(document.querySelector('.pickopt[aria-current="true"]')?.textContent).toContain('forge');

    const rows = [...document.querySelectorAll<HTMLElement>('.pickopt')];
    rows[1]?.click();
    flushSync();
    expect(document.querySelector<HTMLButtonElement>('.pick')?.textContent).toContain('busymail');
  });
});

describe('the share take', () => {
  /** A press and its release, which is what a click on the mic delivers. */
  function pressMic(button: HTMLButtonElement): void {
    button.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }));
    button.dispatchEvent(new MouseEvent('pointerup', { bubbles: true }));
    button.click();
  }

  /**
   * **The seat's record re-hand inside the sheet's own take is its landing**
   * (#3193). At a landing the take's own end frame clears the record's take,
   * so the re-handed notice arrives carried with nothing to match its
   * generation against - the arm is what still says the words are this box's.
   * They place once, and the next re-hand appends nothing.
   */
  it('places a carried landing its own take produced, once', async () => {
    mountSheet(fakeConnection().connection, true);

    const start = document.querySelector<HTMLButtonElement>('.acts .mic');
    if (start === null) throw new Error('the idle box drew no mic');
    pressMic(start);
    await vi.waitUntil(() => document.querySelector('.tc') !== null, { timeout: 2_000 });
    // The record shows the take while it runs, which is where the arm keeps
    // the generation that proves the carried re-hand this take's own.
    push(record(null, { phase: 'recording', generation: 7 }));
    flushSync();

    // Finish the take, as the person's second press does: the words land
    // after the microphone is let go.
    const finish = document.querySelector<HTMLButtonElement>('.acts .mic');
    if (finish === null) throw new Error('no mic to finish with');
    pressMic(finish);
    await vi.waitUntil(() => document.querySelector('textarea') !== null, { timeout: 2_000 });
    flushSync();

    const notice = {
      kind: 'landed',
      text: 'hello there',
      truncated: false,
      generation: 7,
      carried: true,
      surface: 'share',
    };
    push(record(notice));
    flushSync();
    expect(box().value, "the sheet's own landing was dropped").toBe('hello there');

    // The record re-hands the same words on every write; the box takes them
    // once.
    push(record(notice));
    flushSync();
    expect(box().value, 'the re-hand appended the words again').toBe('hello there');
  });

  /**
   * **The take's own start frame feeds the arm its generation** (#3193
   * review, U2): on a busy seat whose first whole read has not landed the
   * record drops every take frame, so a landing carried after the take still
   * has to be proved this sheet's - by the generation the started frame
   * named.
   */
  it('places its carried landing from the start frame alone, with no take drawn', async () => {
    const fake = fakeConnection();
    mountSheet(fake.connection, true);

    const start = document.querySelector<HTMLButtonElement>('.acts .mic');
    if (start === null) throw new Error('the idle box drew no mic');
    pressMic(start);
    await vi.waitUntil(() => document.querySelector('.tc') !== null, { timeout: 2_000 });
    // The record never draws the take; only its own start frame arrives.
    fake.emit({
      kind: 'update',
      update: { dictate_started: { key: SLOT, floor_db: -50, generation: 7 } },
    });
    flushSync();

    const finish = document.querySelector<HTMLButtonElement>('.acts .mic');
    if (finish === null) throw new Error('no mic to finish with');
    pressMic(finish);
    await vi.waitUntil(() => document.querySelector('textarea') !== null, { timeout: 2_000 });
    flushSync();

    push(
      record({
        kind: 'landed',
        text: 'from the frame',
        truncated: false,
        generation: 7,
        carried: true,
        surface: 'share',
      }),
    );
    flushSync();
    expect(box().value, 'the arm missed the started generation').toBe('from the frame');
  });

  /**
   * **A mid-take composer patch is not an end, and the core's cancelled frame
   * is** (#3193 review, L1/U3). The test has to prove both directions: the
   * arm survives the patch, so the page's own carried landing still places;
   * and the cancelled frame drops the arm, so a later carried landing of that
   * take places nothing. The old record-inference effect reds the first half,
   * and a missing listener reds the second.
   */
  it('keeps the arm through a composer patch and drops it on the cancelled end', async () => {
    const fake = fakeConnection();
    mountSheet(fake.connection, true);

    const start = document.querySelector<HTMLButtonElement>('.acts .mic');
    if (start === null) throw new Error('the idle box drew no mic');
    pressMic(start);
    await vi.waitUntil(() => document.querySelector('.tc') !== null, { timeout: 2_000 });
    // The record draws the take first, so the arm keeps its generation.
    push(record(null, { phase: 'recording', generation: 7 }));
    flushSync();

    // A record answer arrives with no take (a patch carries none). The local
    // take and the arm must both stand: this is not an end.
    push(record(null));
    flushSync();
    expect(document.querySelector('.tc'), 'the local take is still live').not.toBeNull();

    const own = {
      kind: 'landed',
      text: 'my words',
      truncated: false,
      generation: 7,
      carried: true,
      surface: 'share',
    };
    push(record(own));
    flushSync();

    // End the local take. Its arm is already spent by the landing above, so
    // this frame decides nothing here.
    fake.emit({
      kind: 'update',
      update: {
        dictate_ended: { key: SLOT, outcome: 'cancelled', generation: 7, surface: 'share' },
      },
    });
    await vi.waitUntil(() => document.querySelector('textarea') !== null, { timeout: 2_000 });
    flushSync();
    expect(box().value, 'the patch dropped the arm and lost the landing').toBe('my words');

    // A second take, ended cancelled by the core: its arm goes with the
    // frame, so a carried landing of that take places nothing.
    const again = document.querySelector<HTMLButtonElement>('.acts .mic');
    if (again === null) throw new Error('the box drew no mic for the second take');
    pressMic(again);
    await vi.waitUntil(() => document.querySelector('.tc') !== null, { timeout: 2_000 });
    fake.emit({
      kind: 'update',
      update: { dictate_started: { key: SLOT, floor_db: -50, generation: 8 } },
    });
    fake.emit({
      kind: 'update',
      update: {
        dictate_ended: { key: SLOT, outcome: 'cancelled', generation: 8, surface: 'share' },
      },
    });
    await vi.waitUntil(() => document.querySelector('textarea') !== null, { timeout: 2_000 });
    flushSync();

    push(
      record({
        kind: 'landed',
        text: 'never produced',
        truncated: false,
        generation: 8,
        carried: true,
        surface: 'share',
      }),
    );
    flushSync();
    expect(box().value, 'a cancelled take placed words it never produced').toBe('my words');
  });

  /// **Another surface's cancelled end is not this sheet's** (#3221 review):
  /// the frame names no seat of this page's take, so the arm stands.
  it("ignores another surface's cancelled end", async () => {
    const fake = fakeConnection();
    mountSheet(fake.connection, true);

    const start = document.querySelector<HTMLButtonElement>('.acts .mic');
    if (start === null) throw new Error('the idle box drew no mic');
    pressMic(start);
    await vi.waitUntil(() => document.querySelector('.tc') !== null, { timeout: 2_000 });
    fake.emit({
      kind: 'update',
      update: { dictate_started: { key: SLOT, floor_db: -50, generation: 7 } },
    });
    fake.emit({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SLOT,
          outcome: 'cancelled',
          generation: 7,
          surface: 'composer',
        },
      },
    });
    await vi.waitUntil(() => document.querySelector('textarea') !== null, { timeout: 2_000 });
    flushSync();

    push(
      record({
        kind: 'landed',
        text: 'still mine',
        truncated: false,
        generation: 7,
        carried: true,
        surface: 'share',
      }),
    );
    flushSync();
    expect(box().value, "another surface's cancellation disarmed this take").toBe('still mine');
  });

  /**
   * **A landed end is not a cancellation** (#3221 review, Te2): the arm must
   * stand through the take's own landed frame, or the carried re-hand that
   * follows a fresh install (no stored generation) is refused.
   */
  it('keeps the arm when the take ends landed, so its carried landing places', async () => {
    const fake = fakeConnection();
    mountSheet(fake.connection, true);

    const start = document.querySelector<HTMLButtonElement>('.acts .mic');
    if (start === null) throw new Error('the idle box drew no mic');
    pressMic(start);
    await vi.waitUntil(() => document.querySelector('.tc') !== null, { timeout: 2_000 });
    fake.emit({
      kind: 'update',
      update: { dictate_started: { key: SLOT, floor_db: -50, generation: 7 } },
    });
    fake.emit({
      kind: 'update',
      update: {
        dictate_ended: {
          key: SLOT,
          outcome: { landed: { text: 'landed here', truncated: false } },
          generation: 7,
          surface: 'share',
        },
      },
    });
    await vi.waitUntil(() => document.querySelector('textarea') !== null, { timeout: 2_000 });
    flushSync();

    push(
      record({
        kind: 'landed',
        text: 'landed here',
        truncated: false,
        generation: 7,
        carried: true,
        surface: 'share',
      }),
    );
    flushSync();
    expect(box().value, 'a landed end dropped the arm and refused its own landing').toBe(
      'landed here',
    );
  });

  /**
   * **An arm left on a seat that has gone must not adopt another seat's
   * words** (#3221 review, V3): `place` refuses a carried notice under any
   * standing arm, so the other seat's re-hand reaches nothing even though
   * its stored generation would match the reload path. The shared layer is
   * what holds here, not a page guard.
   */
  it("refuses another seat's carried landing while an arm stands on the old seat", async () => {
    const other: SessionSlot = { org: 'Busytools', project: 'busymail', label: 'growth' };
    const fake = fakeConnection();
    mountSheet(fake.connection, true, { seats: [SLOT, other] });

    const start = document.querySelector<HTMLButtonElement>('.acts .mic');
    if (start === null) throw new Error('the idle box drew no mic');
    pressMic(start);
    await vi.waitUntil(() => document.querySelector('.tc') !== null, { timeout: 2_000 });
    push(record(null, { phase: 'recording', generation: 7 }));
    flushSync();
    const finish = document.querySelector<HTMLButtonElement>('.acts .mic');
    if (finish === null) throw new Error('no mic to finish with');
    pressMic(finish);
    await vi.waitUntil(() => document.querySelector('textarea') !== null, { timeout: 2_000 });
    flushSync();

    // The reader moves to another seat; the old seat's arm still stands.
    pick('busymail');
    localStorage.setItem(
      `forge.dictate.take.${[other.org, other.project, other.label].join('\u0000')}`,
      ':7',
    );
    push(
      record({
        kind: 'landed',
        text: 'their words',
        truncated: false,
        generation: 7,
        carried: true,
        surface: 'share',
      }),
    );
    flushSync();
    expect(box().value, "another seat's carried words were adopted").toBe('');
  });

  /**
   * **The picked seat's stale take cannot carry another seat's words**
   * (#3221 review, final): the arm stands on the old seat, the picked seat's
   * record draws a take carrying the same generation, and its carried notice
   * matches it - the exception in `place` is the arm's seat's alone, so the
   * box stays empty.
   */
  it("refuses another seat's stale take carrying its words", async () => {
    const other: SessionSlot = { org: 'Busytools', project: 'busymail', label: 'growth' };
    const fake = fakeConnection();
    mountSheet(fake.connection, true, { seats: [SLOT, other] });

    const start = document.querySelector<HTMLButtonElement>('.acts .mic');
    if (start === null) throw new Error('the idle box drew no mic');
    pressMic(start);
    await vi.waitUntil(() => document.querySelector('.tc') !== null, { timeout: 2_000 });
    push(record(null, { phase: 'recording', generation: 7 }));
    flushSync();
    const finish = document.querySelector<HTMLButtonElement>('.acts .mic');
    if (finish === null) throw new Error('no mic to finish with');
    pressMic(finish);
    await vi.waitUntil(() => document.querySelector('textarea') !== null, { timeout: 2_000 });
    flushSync();

    pick('busymail');
    push(
      record(
        {
          kind: 'landed',
          text: 'their words',
          truncated: false,
          generation: 7,
          carried: true,
          surface: 'share',
        },
        { phase: 'recording', generation: 7 },
      ),
    );
    flushSync();
    expect(
      box().value,
      "a stale take on the picked seat let another seat's words into the box",
    ).toBe('');
  });

  /**
   * **A preselect that is gone leaves no pick** (#3221 review, V3): the
   * sheet was opened for that session, and falling back to the roster's
   * first seat would bind the share to one the person never chose.
   */
  it('opens with no pick when its preselected seat is gone', () => {
    const gone: SessionSlot = { org: 'Busytools', project: 'gone', label: 'orchestrator' };
    mountSheet(fakeConnection().connection, false, { preselect: gone });
    expect(sendChip()?.disabled, 'a share with no chosen seat can send').toBe(true);
  });

  /**
   * **Closing the sheet abandons its live take** (#3221 review, V2): Android
   * Back or close unmounts the page, and a take left recording would stream
   * until the server's cap and strand its words.
   */
  it('abandons a live take when the sheet closes', async () => {
    const fake = fakeConnection();
    mountSheet(fake.connection, true);

    const start = document.querySelector<HTMLButtonElement>('.acts .mic');
    if (start === null) throw new Error('the idle box drew no mic');
    pressMic(start);
    await vi.waitUntil(() => document.querySelector('.tc') !== null, { timeout: 2_000 });

    await unmount(app as Record<string, unknown>);
    app = null;
    const stop = fake.sent.find((command) => 'dictate_stop' in command);
    expect(stop, 'the sheet went without ending its take').toBeDefined();
    expect((stop?.dictate_stop as { submit?: boolean } | undefined)?.submit).toBe(false);
  });

  /**
   * **A take the socket kills lands nothing, so its arm goes with the
   * socket** (#3193 review, S1). The server drops a take whose reader went
   * away without a frame while it was still capturing; a submitted take is
   * left to land. After a restart another client's first take can even
   * carry the same generation, so a standing arm would place their words.
   */
  it('drops the arm when the socket leaves during a take', async () => {
    const fake = fakeConnection();
    mountSheet(fake.connection, true);

    const start = document.querySelector<HTMLButtonElement>('.acts .mic');
    if (start === null) throw new Error('the idle box drew no mic');
    pressMic(start);
    await vi.waitUntil(() => document.querySelector('.tc') !== null, { timeout: 2_000 });
    // The record draws the take, so the arm keeps generation 7.
    push(record(null, { phase: 'recording', generation: 7 }));
    flushSync();

    fake.emitStatus('connecting');
    await vi.waitUntil(() => document.querySelector('textarea') !== null, { timeout: 2_000 });
    flushSync();

    push(
      record({
        kind: 'landed',
        text: 'their words',
        truncated: false,
        generation: 7,
        carried: true,
        surface: 'share',
      }),
    );
    flushSync();
    expect(box().value, 'a dropped take left an arm that placed another take').toBe('');
  });

  /**
   * **A cancelled take takes its arm with it** (#3193 review). The core ends
   * a cancelled take with no notice at all, so nothing spends the arm unless
   * the sheet does: left standing, it would accept a later carried landing
   * the sheet's own take never produced.
   */
  it('drops the arm with a cancelled take, so a carried landing places nothing', async () => {
    mountSheet(fakeConnection().connection, true);

    const start = document.querySelector<HTMLButtonElement>('.acts .mic');
    if (start === null) throw new Error('the idle box drew no mic');
    pressMic(start);
    await vi.waitUntil(() => document.querySelector('.tc') !== null, { timeout: 2_000 });
    push(record(null, { phase: 'recording', generation: 7 }));
    flushSync();

    const abandon = document.querySelector<HTMLButtonElement>('.tc .x');
    if (abandon === null) throw new Error('the card drew no abandon control');
    abandon.click();
    await vi.waitUntil(() => document.querySelector('textarea') !== null, { timeout: 2_000 });
    flushSync();

    push(
      record({
        kind: 'landed',
        text: 'someone else',
        truncated: false,
        generation: 7,
        carried: true,
        surface: 'share',
      }),
    );
    flushSync();
    expect(box().value, 'a cancelled take placed words it never produced').toBe('');
  });

  /**
   * **The arm belongs to its seat and its generation** (#3193 review). A
   * carried re-hand after the picker moves is another seat's words, and one
   * with a different generation is another take's; the sheet's own seat and
   * take still place after the picker comes back.
   */
  it('places its own carried landing only for its own seat and generation', async () => {
    const other: SessionSlot = { org: 'Busytools', project: 'busymail', label: 'growth' };
    mountSheet(fakeConnection().connection, true, { seats: [SLOT, other] });

    const start = document.querySelector<HTMLButtonElement>('.acts .mic');
    if (start === null) throw new Error('the idle box drew no mic');
    pressMic(start);
    await vi.waitUntil(() => document.querySelector('.tc') !== null, { timeout: 2_000 });
    push(record(null, { phase: 'recording', generation: 7 }));
    flushSync();
    const finish = document.querySelector<HTMLButtonElement>('.acts .mic');
    if (finish === null) throw new Error('no mic to finish with');
    pressMic(finish);
    await vi.waitUntil(() => document.querySelector('textarea') !== null, { timeout: 2_000 });
    flushSync();

    const own = {
      kind: 'landed',
      text: 'my words',
      truncated: false,
      generation: 7,
      carried: true,
      surface: 'share',
    };
    // Another generation is another take's words, even on this seat.
    push(record({ ...own, generation: 8 }));
    flushSync();
    expect(box().value, "a different take's carried words placed").toBe('');

    // Another seat is not the arm's, whichever generation it carries.
    pick('busymail');
    push(record(own));
    flushSync();
    expect(box().value, 'another seat placed the landing').toBe('');

    // The sheet's own seat and take still place after the picker returns.
    pick('forge');
    push(record(own));
    flushSync();
    expect(box().value, "the sheet's own landing was dropped after a picker change").toBe(
      'my words',
    );
  });

  /**
   * **The card is not the whole row.** A take started on the share page is
   * finished by the same mic that started it, drawn beside the unchanged
   * card - the composer's rule, and the defect issue #2968 names.
   */
  it('keeps the standard mic beside the unchanged card, and its press finishes', async () => {
    const fake = fakeConnection();
    mountSheet(fake.connection, true);

    const start = document.querySelector<HTMLButtonElement>('.acts .mic');
    if (start === null) throw new Error('the idle box drew no mic');
    pressMic(start);
    await vi.waitUntil(() => document.querySelector('.tc') !== null, { timeout: 2_000 });
    flushSync();

    expect(document.querySelector('.tc'), 'the take card is drawn, as it was').not.toBeNull();
    expect(
      document.querySelector('.tc .x'),
      "the card's own abandon control is unchanged",
    ).not.toBeNull();

    const finish = document.querySelector<HTMLButtonElement>('.acts .mic');
    expect(finish, 'the mic stays beside the card').not.toBeNull();
    expect(finish?.getAttribute('aria-label')).toBe('stop dictating');
    expect(
      document.querySelector('.acts')?.classList.contains('on'),
      'the live row is marked, which is what turns the mic orange',
    ).toBe(true);
    expect(
      document.querySelector<HTMLButtonElement>('.pick')?.disabled,
      'the seat cannot change under a running take',
    ).toBe(true);
    expect(
      document.querySelector<HTMLButtonElement>('.acts .chip.add')?.disabled,
      'and the send chip is frozen while the take runs',
    ).toBe(true);

    if (finish === null) throw new Error('no mic to finish with');
    pressMic(finish);
    await vi.waitUntil(() => fake.sent.some((command) => 'dictate_stop' in command), {
      timeout: 2_000,
    });
    const stop = fake.sent.find((command) => 'dictate_stop' in command);
    expect((stop?.dictate_stop as { submit?: boolean } | undefined)?.submit).toBe(true);
  });
});
