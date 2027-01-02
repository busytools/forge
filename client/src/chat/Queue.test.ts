// @vitest-environment jsdom
import { readFileSync } from 'node:fs';

import axe from 'axe-core';
import { JSDOM } from 'jsdom';
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { subjectKey } from '../protocol';
import type { Connection } from '../socket';
import type { QueueEnding, QueuedPromptRow } from '../session/wire';
import type { SessionSlot } from '../wire/types';
import { echoes } from './echoes.svelte';
import Queue from './Queue.svelte';
import { faceAt, NO_WORD_AFTER_MS, walk } from './queue';
import Composed from './testing/Composed.svelte';
import { pileExtent } from './pile-extent.svelte';

/**
 * The pile: the rows the core holds, the walk's arithmetic, and what this
 * view does with them.
 *
 * **What leaves the pile is the core's answer, not this view's**: a cancel
 * dispatches and the row stays until the stream settles it, which is why the
 * cancel tests assert the DISPATCH rather than an empty pile.
 */

const SLOT: SessionSlot = { org: 'Busytools', project: 'forge', label: 'orchestrator' };

/** The component's own style block: the test environment does not inject it
 * beside the mount, so the cascade is read against the source. */
const QUEUE_STYLE =
  /<style>([\s\S]*?)<\/style>/.exec(readFileSync('src/chat/Queue.svelte', 'utf8'))?.[1] ?? '';

/** The app's sheet, in case the rule moves out of the component. */
const SHEET = readFileSync('src/assets/web.css', 'utf8');

const row = (uuid: string): QueuedPromptRow => ({ uuid, source: 'you', text: uuid });

const rows = (...texts: string[]): QueuedPromptRow[] =>
  texts.map((text, at) => ({ uuid: `u${at}`, source: 'you', text }));

/**
 * A connection that records what the component dispatched.
 *
 * `crossing` is the promise the transport answers with: a retry settles its
 * card on it, so the fake answers like the real transports - resolved once
 * the frame is on the wire, rejected with the shell's reason when it is not.
 */
function recording(crossing: 'settles' | 'refused' = 'settles'): {
  sent: unknown[];
  connection: Connection;
} {
  const sent: unknown[] = [];
  const connection = {
    dispatch: (command: unknown): Promise<unknown> => {
      sent.push({ command });
      return crossing === 'refused'
        ? Promise.reject(new Error('the socket is open but the frame did not go'))
        : Promise.resolve(null);
    },
    // No store: a retry's running check falls back to what the caller read.
    store: () => undefined,
  } as unknown as Connection;
  return { sent, connection };
}

let host: HTMLElement;

beforeEach(() => {
  // Inside a landmark: axe's `region` rule is about the page, and a bare body
  // with one component on it is a finding about this harness rather than
  // about the pile.
  const main = document.createElement('main');
  host = document.createElement('div');
  main.append(host);
  document.body.append(main);
});

afterEach(() => {
  document.body.innerHTML = '';
  echoes.clearSeat(subjectKey({ session: SLOT }));
});

describe('the reader own words in the pile', () => {
  const seat = subjectKey({ session: SLOT });

  it('draws a press the core has not answered as a sending card', () => {
    const { connection } = recording();
    echoes.post(seat, 'p-live', 'on its way', false, echoes.mint());
    draw([], connection);

    expect(host.textContent, 'the press lives in the pile from the press').toContain('on its way');
    expect(host.textContent, 'and its line says so').toContain('sending');
  });

  it('draws one card when the core lists the send the press already holds', () => {
    const { connection } = recording();
    echoes.post(seat, 'p-live', 'on its way', false, echoes.mint());
    draw([{ uuid: 'p-live', source: 'you', text: 'on its way' }], connection);

    expect(
      host.querySelectorAll('.qcard'),
      'the core row took the press over; one message is one card',
    ).toHaveLength(1);
  });

  it('says it has no word yet when an accepted send hears nothing for the bound', () => {
    const { connection } = recording();
    echoes.post(seat, 'p-quiet', 'the quiet one', false, echoes.mint());
    echoes.accept(seat, 'p-quiet', Date.now() - NO_WORD_AFTER_MS - 1_000);
    draw([], connection);

    expect(
      host.textContent,
      'uncertainty, not failure: the next authoritative read settles it',
    ).toContain('no word yet');
  });

  /**
   * **A crossing that never resolves is bounded from the press.** The clock
   * used to start only at acceptance, so a link that stopped answering left
   * the card on `sending` with no word about the silence.
   */
  it('says it has no word yet when the press never crossed for the bound', () => {
    vi.useFakeTimers();
    try {
      vi.setSystemTime(new Date(2026, 0, 1, 12, 0, 0));
      const { connection } = recording();
      echoes.post(seat, 'p-stuck', 'a press the link never took', false, echoes.mint());
      vi.setSystemTime(new Date(2026, 0, 1, 12, 0, 30));
      draw([], connection);

      expect(host.textContent, "the words are still the reader's").toContain(
        'a press the link never took',
      );
      expect(host.textContent, 'and the silence has a word').toContain('no word yet');
      expect(host.textContent, 'not the stale sending line').not.toContain('sending');
    } finally {
      vi.useRealTimers();
    }
  });

  it('gives a refused send its reason and a retry, under a fresh id', async () => {
    const { connection, sent } = recording();
    echoes.post(seat, 'p-dead', 'the words that did not go', false, echoes.mint());
    echoes.refuse(seat, 'p-dead', 'the connection is down');
    draw([], connection);

    expect(host.textContent, 'the words are still there').toContain('the words that did not go');
    expect(host.textContent, "and the reason is the item's own").toContain(
      'not sent · the connection is down',
    );

    const retry = host.querySelector<HTMLButtonElement>('.ended .retry');
    if (retry === null) throw new Error('the refusal drew no way to send it again');
    retry.click();
    flushSync();

    const resent = sent.at(-1) as { command?: { prompt_under?: { uuid?: string; text?: string } } };
    expect(resent.command?.prompt_under?.text, 'the row sends the same words again').toBe(
      'the words that did not go',
    );
    expect(
      resent.command?.prompt_under?.uuid,
      'under a fresh id, which is what the pile settles by',
    ).not.toBe('p-dead');
    expect(
      echoes.of(seat).some((held) => held.uuid === 'p-dead'),
      'the refused row went with the retry',
    ).toBe(false);
    const pending = echoes.of(seat);
    expect(pending, 'only the retried row stands in the pile').toHaveLength(1);
    expect(pending[0]?.uuid, 'and it is the retried row').toBe(resent.command?.prompt_under?.uuid);

    // **The crossing settles the card.** A retry that dropped it left the
    // card on `sending`/`no word yet` for ever, because nothing else takes a
    // pending row this view posted.
    await vi.waitFor(() =>
      expect(echoes.of(seat).at(-1)?.acceptedAt, 'the crossing is taken').not.toBeNull(),
    );
  });

  it('leaves another seat refused row standing when this seat retries', () => {
    const otherSeat = subjectKey({ session: { ...SLOT, label: 'w-other' } });
    try {
      const { connection } = recording();
      echoes.post(otherSeat, 'other-row', 'the other seat words', false, echoes.mint());
      echoes.refuse(otherSeat, 'other-row', 'the connection is down');
      echoes.post(seat, 'p-dead', 'the words that did not go', false, echoes.mint());
      echoes.refuse(seat, 'p-dead', 'the connection is down');
      draw([], connection);

      const retry = host.querySelector<HTMLButtonElement>('.ended .retry');
      if (retry === null) throw new Error('the refusal drew no way to send it again');
      retry.click();
      flushSync();

      expect(
        echoes.of(seat).some((held) => held.uuid === 'p-dead'),
        'this seat refused row went with the retry',
      ).toBe(false);
      const other = echoes.of(otherSeat).find((held) => held.uuid === 'other-row');
      expect(other, 'the other seat refused row stands').toBeDefined();
      expect(other?.state, 'still waiting for its own reader').toBe('not_sent');
    } finally {
      echoes.clearSeat(otherSeat);
    }
  });

  /**
   * **A retry the transport refuses is refused on its own card.** The shell
   * answers a reply-less dispatch only when the frame is on the wire, so a
   * write that failed raises a rejection the card has to name - the composer
   * already did, and this is the pile's half.
   */
  it('refuses the retried card when the transport rejects the crossing', async () => {
    const { connection } = recording('refused');
    echoes.post(seat, 'p-dead', 'the words that did not go', false, echoes.mint());
    echoes.refuse(seat, 'p-dead', 'the connection is down');
    draw([], connection);

    const retry = host.querySelector<HTMLButtonElement>('.ended .retry');
    if (retry === null) throw new Error('the refusal drew no way to send it again');
    retry.click();
    flushSync();

    await vi.waitFor(() => {
      const sent = echoes.of(seat).at(-1);
      expect(sent?.state, 'the refused crossing is not left sending').toBe('not_sent');
      expect(sent?.reason, "and the row names the shell's own reason").toBe(
        'the socket is open but the frame did not go',
      );
    });
  });
});

function draw(
  held: QueuedPromptRow[],
  connection: Connection,
  ended: QueueEnding | null = null,
): void {
  const app = mount(Queue, {
    target: host,
    props: { rows: held, ended, slot: SLOT, connection },
  });
  flushSync();
  // The unmount rides the afterEach that empties the host.
  void app;
}

function pile(): HTMLElement {
  const found = host.querySelector<HTMLElement>('.pile [role="listbox"]');
  if (found === null) throw new Error('the pile did not draw');
  return found;
}

/**
 * Stub the pile body's scroll geometry for every element on the prototype
 * chain. jsdom defines `scrollHeight` and `clientHeight` on `Element.prototype`,
 * so an own getter on `HTMLElement.prototype` shadows them until deleted;
 * restoring a captured descriptor does not work because there is none there.
 */
function stubPileGeometry(
  scroll: () => number,
  client: () => number,
  ends: () => number = () => 0,
): () => void {
  Object.defineProperty(HTMLElement.prototype, 'scrollHeight', {
    configurable: true,
    get(this: HTMLElement) {
      return this.classList?.contains('qbody') ? scroll() : 0;
    },
  });
  Object.defineProperty(HTMLElement.prototype, 'clientHeight', {
    configurable: true,
    get(this: HTMLElement) {
      return this.classList?.contains('qbody') ? client() : 0;
    },
  });
  Object.defineProperty(HTMLElement.prototype, 'offsetHeight', {
    configurable: true,
    get(this: HTMLElement) {
      return this.classList?.contains('qends') ? ends() : 0;
    },
  });
  return () => {
    Reflect.deleteProperty(HTMLElement.prototype, 'scrollHeight');
    Reflect.deleteProperty(HTMLElement.prototype, 'clientHeight');
    Reflect.deleteProperty(HTMLElement.prototype, 'offsetHeight');
  };
}

/** A manual ResizeObserver stub for tests that drive a body resize. */
function stubResizeObserver(): { fire: (node: Element) => void; restore: () => void } {
  const Original = Reflect.get(globalThis, 'ResizeObserver');
  const observers: Array<{ callback: ResizeObserverCallback; nodes: Element[] }> = [];
  class Watching {
    record: { callback: ResizeObserverCallback; nodes: Element[] };
    constructor(callback: ResizeObserverCallback) {
      this.record = { callback, nodes: [] };
      observers.push(this.record);
    }
    observe(node: Element): void {
      this.record.nodes.push(node);
    }
    unobserve(): void {
      return undefined;
    }
    disconnect(): void {
      return undefined;
    }
  }
  Reflect.set(globalThis, 'ResizeObserver', Watching);
  return {
    fire: (node: Element): void => {
      for (const record of observers) {
        if (record.nodes.includes(node)) {
          record.callback([], undefined as unknown as ResizeObserver);
        }
      }
    },
    restore: (): void => {
      Reflect.set(globalThis, 'ResizeObserver', Original);
    },
  };
}

/** The composed harness's own state, which a test moves the way a page re-renders. */
function pageOf(instance: Record<string, unknown>): {
  rows: QueuedPromptRow[];
  ended: QueueEnding | null;
} {
  const held = instance['page'];
  if (held === null || typeof held !== 'object') throw new Error('the harness exposed no props');
  return held as { rows: QueuedPromptRow[]; ended: QueueEnding | null };
}

function key(target: HTMLElement, name: string): void {
  target.dispatchEvent(
    new KeyboardEvent('keydown', { key: name, bubbles: true, cancelable: true }),
  );
  flushSync();
}

describe('the walk', () => {
  const three = [row('oldest'), row('middle'), row('newest')];

  it('enters at the newest from the box, and stops on the first queued prompt', () => {
    expect(walk(null, three, 'up')).toBe('newest');
    expect(walk('newest', three, 'up')).toBe('middle');
    expect(walk('middle', three, 'up')).toBe('oldest');
    expect(walk('oldest', three, 'up'), 'the first queued prompt is where it stops').toBe('oldest');
  });

  it('comes back down and lands in the box past the newest', () => {
    expect(walk('oldest', three, 'down')).toBe('middle');
    expect(walk('newest', three, 'down'), 'past the newest is the box').toBeNull();
  });

  it('re-arms at the newest when the pointed row left', () => {
    // The cursor names a row the core settled under the walk: it is no longer
    // in the pile, and a walk that indexed into it would move nothing at all.
    expect(walk('delivered', three, 'up')).toBeNull();
    expect(walk('delivered', three, 'down')).toBeNull();
  });
});

describe('the face', () => {
  const three = [row('oldest'), row('middle'), row('newest')];

  it('is the cursor row when the walk is on it', () => {
    expect(faceAt('middle', three)).toBe(1);
  });

  it('is the newest when the walk is in the box, or on a row that has left', () => {
    expect(faceAt(null, three)).toBe(2);
    expect(faceAt('delivered', three)).toBe(2);
  });
});

describe('the queue pile', () => {
  it('draws nothing when nothing is waiting', () => {
    const { connection } = recording();
    draw([], connection);

    expect(host.querySelector('.pile')).toBeNull();
  });

  it('sits in flow inside the conversation box and shrinks the list', () => {
    // The pile takes its own flow height at the foot of `.conv-body`, after
    // the scroller, so its appearing or leaving resizes the conversation
    // viewport rather than overlaying it. The 50% cap bounds it against
    // `.conv-body`, and its body `.qbody` is the one scroller for the cards
    // and any ending lines under the pinned header.
    const { connection } = recording();
    draw(rows('one'), connection);

    const rule = /\.pile\s*\{[^}]*\}/.exec(QUEUE_STYLE)?.[0] ?? '';
    expect(rule, 'the pile rule is in the component style').not.toBe('');
    for (const declaration of [
      'position: relative',
      'flex: 0 1 auto',
      'min-height: 0',
      'max-height: 50%',
      'overflow: hidden',
      'display: flex',
      'flex-direction: column',
      'z-index: 7',
      'margin: 0 8px 8px 0',
    ]) {
      expect(rule, `the pile rule declares ${declaration}`).toContain(declaration);
    }
    for (const stale of ['position: absolute', 'bottom:', '--composer-live', '--composer-rest']) {
      expect(rule, `the pile rule drops ${stale}`).not.toContain(stale);
    }
    const bodyRule = /\.qbody\s*\{[^}]*\}/.exec(QUEUE_STYLE)?.[0] ?? '';
    expect(bodyRule, 'the pile body rule is in the component style').not.toBe('');
    for (const declaration of ['overflow-y: auto', 'min-height: 0', 'flex: 0 1 auto']) {
      expect(bodyRule, `the pile body rule declares ${declaration}`).toContain(declaration);
    }
    const listRule = /\.qlist\s*\{[^}]*\}/.exec(QUEUE_STYLE)?.[0] ?? '';
    expect(listRule, 'the card list rule is in the component style').not.toBe('');
    expect(listRule, 'the card list is not its own scroller').not.toContain('overflow-y');
    const css = `${SHEET}\n${QUEUE_STYLE}`;
    const followZ = Number(/\.follow \{([^}]*)\}/.exec(css)?.[1]?.match(/z-index:\s*(\d+)/)?.[1]);
    const pileZ = Number(rule.match(/z-index:\s*(\d+)/)?.[1]);
    expect(pileZ, 'the pile paints above the parked reader follow circle').toBeGreaterThan(followZ);
    // The right margin is the 8px gutter clear of the scrollbar; the bottom
    // margin is the 8px gap above the composer.
    expect(rule, 'the pile keeps its 8px right gutter and foot gap').toContain(
      'margin: 0 8px 8px 0',
    );
    const pileRoot = host.querySelector('.pile');
    const kids = pileRoot === null ? [] : [...pileRoot.children];
    const head = kids.find((child) => child.classList.contains('qcount')) ?? null;
    const body = kids.find((child) => child.classList.contains('qbody')) ?? null;
    const list = body?.querySelector('.qlist') ?? null;
    expect(head, 'the queued header is a direct child of the pile').not.toBeNull();
    expect(body, 'the pile body is a direct child of the pile').not.toBeNull();
    expect(list, 'the card list sits inside the pile body').not.toBeNull();
    expect(
      head !== null && body !== null && body.contains(head),
      'the queued header sits inside the scrolling body and would scroll away',
    ).toBe(false);
    expect(
      head !== null && body !== null && (head.compareDocumentPosition(body) & 4) !== 0,
      'the queued header precedes the scrolling body',
    ).toBe(true);
    expect(
      /\.qcount\s*\{[^}]*\}/.exec(QUEUE_STYLE)?.[0] ?? '',
      'the queued header pins its own height instead of shrinking with the body',
    ).toContain('flex: none');
  });

  it('draws the ending-only line in the same in-flow pile', () => {
    // The queue is empty and a card left with a word: that line rides the
    // in-flow pile too, so its appearing shrinks the conversation viewport
    // rather than overlaying the list.
    const { connection } = recording();
    mount(Queue, {
      target: host,
      props: {
        rows: [],
        ended: {
          text: 'the lost one',
          state: 'not_sent',
          reason: 'the session ended before this prompt ran',
          source: 'you',
        },
        slot: SLOT,
        connection,
      },
    });
    flushSync();

    const held = host.querySelector('.pile.endings');
    expect(held, 'the ending-only branch draws inside the pile').not.toBeNull();
    expect(held?.querySelector('.ended')?.textContent, 'and the ending line is in it').toContain(
      'not sent',
    );
    expect(
      held?.classList.contains('pile'),
      'the ending-only branch carries the pile class and its in-flow rule',
    ).toBe(true);
    expect(
      `${SHEET}\n${QUEUE_STYLE}`,
      'no .pile.endings override rule takes the ending pile out of flow',
    ).not.toMatch(/\.pile\.endings\s*\{/);
  });

  it('scrolls a tall stack of ending lines inside the capped pile', () => {
    const { connection } = recording();
    const seat = subjectKey({ session: SLOT });
    for (const id of ['r1', 'r2', 'r3']) {
      echoes.post(seat, id, `refused ${id}`, false, echoes.mint());
    }
    for (const id of ['r1', 'r2', 'r3']) echoes.refuse(seat, id, 'the socket closed');
    draw([], connection);

    const ends = host.querySelector('.qends');
    expect(ends, 'the endings sit in the pile body').not.toBeNull();
    expect(ends?.querySelectorAll('.ended'), 'every ending draws').toHaveLength(3);
    expect(
      ends?.querySelectorAll('.retry'),
      'every refused ending keeps its retry control',
    ).toHaveLength(3);
    const body = host.querySelector('.qbody');
    expect(body?.contains(ends ?? null), 'the endings scroll in the pile body').toBe(true);
    const bodyRule = /\.qbody\s*\{[^}]*\}/.exec(QUEUE_STYLE)?.[0] ?? '';
    expect(bodyRule, 'the pile body scrolls inside the cap').toContain('overflow-y: auto');
    expect(bodyRule, 'the pile body can shrink inside the pile').toContain('min-height: 0');
    expect(bodyRule, 'the pile body takes the pile remainder').toContain('flex: 0 1 auto');
    const endsRule = /\.qends\s*\{[^}]*\}/.exec(QUEUE_STYLE)?.[0] ?? '';
    expect(endsRule, 'the endings do not open a second scroller').not.toContain('overflow-y');
  });

  it('keeps ending lines outside the listbox when cards and endings share the pile', () => {
    const { connection } = recording();
    const seat = subjectKey({ session: SLOT });
    echoes.post(seat, 'r1', 'refused one', false, echoes.mint());
    echoes.refuse(seat, 'r1', 'the socket closed');
    draw(rows('one', 'two'), connection);
    const pileRoot = host.querySelector('.pile');
    const body = pileRoot?.querySelector(':scope > .qbody') ?? null;
    const list = body?.querySelector(':scope > .qlist') ?? null;
    const ends = body?.querySelector(':scope > .qends') ?? null;
    expect(pileRoot, 'the pile drew').not.toBeNull();
    expect(body, 'the pile body is a direct child of the pile').not.toBeNull();
    expect(list, 'the card list is a direct child of the body').not.toBeNull();
    expect(ends, 'the endings are a direct child of the body').not.toBeNull();
    expect(ends?.getAttribute('tabindex'), 'the mixed-branch endings take focus').toBe('0');
    expect(ends?.getAttribute('role'), 'the mixed-branch endings are a named group').toBe('group');
    expect(
      ends?.getAttribute('aria-label'),
      'the mixed-branch endings carry the accessible name',
    ).toBe('Refused sends and queue endings');
    expect(
      list !== null && ends !== null && (list.compareDocumentPosition(ends) & 4) !== 0,
      'the ending lines follow the card list in the body',
    ).toBe(true);
    expect(
      ends !== null && ends.closest('[role="listbox"]') === null,
      'the ending lines sit outside the listbox role',
    ).toBe(true);
    expect(
      list?.querySelector('.ended') ?? null,
      'no ending row is drawn inside the card list',
    ).toBeNull();
  });

  it('makes the ending lines a keyboard focus stop inside the scrolled pile body', () => {
    const { connection } = recording();
    const seat = subjectKey({ session: SLOT });
    echoes.post(seat, 'r1', 'refused one', false, echoes.mint());
    echoes.refuse(seat, 'r1', 'the socket closed');
    draw([], connection);
    const ends = host.querySelector<HTMLElement>('.qends');
    expect(ends, 'the ending lines draw').not.toBeNull();
    expect(ends?.getAttribute('tabindex'), 'the endings take keyboard focus').toBe('0');
    expect(ends?.getAttribute('role'), 'the endings are a named group').toBe('group');
    expect(ends?.getAttribute('aria-label'), 'the group has an accessible name').toBe(
      'Refused sends and queue endings',
    );
    ends?.focus();
    expect(document.activeElement, 'a keyboard reader can land on the endings').toBe(ends);
    const focusRule = /\.qends:focus-visible\s*\{[^}]*\}/.exec(QUEUE_STYLE)?.[0] ?? '';
    expect(
      focusRule,
      'the focus ring draws inside the box so the scroll clip cannot hide it',
    ).toContain('outline-offset: -2px');
  });

  it('focuses the listbox when a card is clicked so the walk keys work', () => {
    const { connection } = recording();
    draw(rows('one', 'two'), connection);
    const list = pile();
    const face = host.querySelector<HTMLElement>('.qcard:not(.back)');
    if (face === null) throw new Error('the pile drew no face card');
    face.click();
    flushSync();
    expect(document.activeElement, 'a click on a card lands focus on the listbox').toBe(list);
    expect(list.querySelector('.qcard.cur')?.getAttribute('id'), 'entering on the newest').toBe(
      'u1',
    );
    key(list, 'ArrowUp');
    expect(
      list.querySelector('.qcard.cur')?.getAttribute('id'),
      'the walk keys reach the focused listbox',
    ).toBe('u0');
  });

  it('parks the pile body at its foot when a new ending line arrives, unless the reader scrolled up', () => {
    const { connection } = recording();
    const seat = subjectKey({ session: SLOT });
    let height = 480;
    const restore = stubPileGeometry(
      () => height,
      () => 120,
      () => 28,
    );
    try {
      draw(rows('one', 'two'), connection);
      const scroller = host.querySelector<HTMLElement>('.qbody');
      if (scroller === null) throw new Error('the pile body did not draw');
      expect(scroller.scrollTop, 'the initial park is at the foot of the 480px stack').toBe(360);

      // A refused send appends a 28px ending line below the cards: the body
      // re-parks at the foot so the new line and its retry are in view, not at
      // the face foot above it.
      height = 530;
      echoes.post(seat, 'r1', 'refused one', false, echoes.mint());
      echoes.refuse(seat, 'r1', 'the socket closed');
      flushSync();
      expect(scroller.scrollTop, 'a new ending line parks the body at its foot').toBe(410);

      // A reader who scrolled the pile up keeps their place on the next ending.
      scroller.scrollTop = 100;
      scroller.dispatchEvent(new Event('scroll'));
      height = 580;
      echoes.post(seat, 'r2', 'refused two', false, echoes.mint());
      echoes.refuse(seat, 'r2', 'the socket closed');
      flushSync();
      expect(scroller.scrollTop, 'a scrolled-up reader keeps their place').toBe(100);
    } finally {
      restore();
    }
  });

  it('parks the card list at its foot as the walk moves so the face card stays visible', () => {
    const { connection } = recording();
    draw(rows('oldest', 'middle', 'newest', 'fourth'), connection);
    const list = pile();
    const scroller = host.querySelector<HTMLElement>('.qbody');
    if (scroller === null) throw new Error('the pile body did not draw');
    Object.defineProperty(scroller, 'scrollHeight', { configurable: true, value: 480 });
    Object.defineProperty(scroller, 'clientHeight', { configurable: true, value: 120 });

    key(list, 'ArrowUp');
    // The walk enters at the newest, which is already the face; the next step
    // moves the face and parks the body at its foot.
    scroller.scrollTop = 0;
    key(list, 'ArrowUp');
    expect(scroller.scrollTop, 'the face card stays visible at the foot of the list').toBe(360);

    scroller.scrollTop = 0;
    key(list, 'ArrowUp');
    expect(scroller.scrollTop, 'and stays parked as the walk reaches the oldest').toBe(360);
  });

  it('parks the walk above ending lines so the face card stays in view', () => {
    const { connection } = recording();
    const seat = subjectKey({ session: SLOT });
    echoes.post(seat, 'r1', 'refused one', false, echoes.mint());
    echoes.refuse(seat, 'r1', 'the socket closed');
    draw(rows('oldest', 'middle', 'newest'), connection);
    const list = pile();
    const scroller = host.querySelector<HTMLElement>('.qbody');
    const ends = host.querySelector<HTMLElement>('.qends');
    if (scroller === null || ends === null) throw new Error('the mixed pile did not draw');
    Object.defineProperty(scroller, 'scrollHeight', { configurable: true, value: 480 });
    Object.defineProperty(scroller, 'clientHeight', { configurable: true, value: 120 });
    Object.defineProperty(ends, 'offsetHeight', { configurable: true, get: () => 56 });

    scroller.scrollTop = 0;
    key(list, 'ArrowUp');
    key(list, 'ArrowUp');
    expect(
      scroller.scrollTop,
      'the face park stops at the card stack foot, 56px above the ending foot',
    ).toBe(304);
  });

  it('re-parks when the walk enters on the newest row and when the list shrinks at the foot', () => {
    const resize = stubResizeObserver();
    try {
      const { connection } = recording();
      draw(rows('oldest', 'middle', 'newest'), connection);
      const list = pile();
      const scroller = host.querySelector<HTMLElement>('.qbody');
      if (scroller === null) throw new Error('the pile body did not draw');
      Object.defineProperty(scroller, 'scrollHeight', { configurable: true, value: 480 });
      Object.defineProperty(scroller, 'clientHeight', { configurable: true, value: 120 });

      // Entering the walk from the composer selects the newest row: the face
      // index does not change, but the active row does and the body re-parks.
      scroller.scrollTop = 200;
      scroller.dispatchEvent(new Event('scroll'));
      key(list, 'ArrowUp');
      expect(scroller.scrollTop, 'entering the walk on the newest parks the body').toBe(360);

      // A body height shrink while the reader is at the foot re-parks it;
      // a reader who scrolled the body up keeps their place.
      resize.fire(scroller);
      scroller.scrollTop = 360;
      scroller.dispatchEvent(new Event('scroll'));
      Object.defineProperty(scroller, 'clientHeight', { configurable: true, value: 60 });
      resize.fire(scroller);
      expect(scroller.scrollTop, 'a resize at the foot re-parks the body').toBe(420);

      scroller.scrollTop = 100;
      scroller.dispatchEvent(new Event('scroll'));
      Object.defineProperty(scroller, 'clientHeight', { configurable: true, value: 40 });
      resize.fire(scroller);
      expect(scroller.scrollTop, 'a reader scrolled up in the list keeps their place').toBe(100);
    } finally {
      resize.restore();
    }
  });

  it('grounds the pile header and ending line on an opaque surface', () => {
    // The pile overlays the conversation's prose and turn summaries; a
    // transparent header or ending line lets the rows behind it show through
    // the text.
    const css = `${SHEET}\n${QUEUE_STYLE}`;
    const ruleOf = (selector: string): string =>
      new RegExp(`\\${selector}\\s*\\{[^}]*\\}`).exec(css)?.[0] ?? '';
    for (const selector of ['.qcount', '.ended']) {
      const rule = ruleOf(selector);
      expect(rule, `${selector} is in one of the sheets`).not.toBe('');
      const background = /background(?:-color)?:\s*([^;]+)/.exec(rule)?.[1]?.trim() ?? '';
      expect(background, `${selector} declares a background`).not.toBe('');
      expect(background, `${selector} is not transparent`).not.toMatch(/transparent|none|rgba?\(/);
      // Grounded on --s2: --dim on --s3 is below AA contrast.
      expect(background, `${selector} grounds on --s2`).toBe('var(--s2)');
    }
    // The header pill meets the card stack with no gap: a margin here is a
    // transparent slit the conversation prose behind the overlay shows through.
    expect(ruleOf('.qcount'), 'no slit between the header pill and the stack').toContain(
      'margin-bottom: 0',
    );
  });

  it('walks from the newest to the oldest and back into the box', () => {
    const { connection } = recording();
    draw(rows('one', 'two'), connection);

    key(pile(), 'ArrowUp');
    expect(
      pile().querySelector('.qcard.cur')?.getAttribute('id'),
      'the first up walks to the newest row',
    ).toBe('u1');

    key(pile(), 'ArrowUp');
    expect(pile().querySelector('.qcard.cur')?.getAttribute('id'), 'the second walks older').toBe(
      'u0',
    );

    key(pile(), 'ArrowUp');
    expect(
      pile().querySelector('.qcard.cur')?.getAttribute('id'),
      'up stops on the first queued prompt',
    ).toBe('u0');

    key(pile(), 'ArrowDown');
    expect(
      pile().querySelector('.qcard.cur')?.getAttribute('id'),
      'down returns to the newest',
    ).toBe('u1');
    key(pile(), 'ArrowDown');
    expect(pile().querySelector('.qcard.cur'), 'down past the newest lands in the box').toBeNull();
  });

  it('walks the face: its words and its place in the pile', () => {
    const { connection } = recording();
    draw(rows('one', 'two', 'three'), connection);

    key(pile(), 'ArrowUp');
    const face = pile().querySelector('.qcard.cur');
    expect(face?.querySelector('.w')?.textContent, 'the face is the walked row').toBe('three');
    expect(face?.querySelector('.pos')?.textContent, 'and says where that row sits').toBe('#3 / 3');

    key(pile(), 'ArrowUp');
    expect(
      pile().querySelector('.qcard.cur .w')?.textContent,
      'the walk steps to the row beside it',
    ).toBe('two');
  });

  it('dispatches a cancel for the row it is on, and leaves the row to the stream', () => {
    const { sent, connection } = recording();
    draw(rows('one'), connection);

    key(pile(), 'ArrowUp');
    key(pile(), 'Backspace');

    expect(sent).toEqual([{ command: { cancel_queued_prompt: { key: SLOT, uuid: 'u0' } } }]);
    expect(
      pile().querySelectorAll('.qcard'),
      'the row leaves when the core says so, not when the key does',
    ).toHaveLength(1);
  });

  it('makes the depth by the step, so a deep queue costs steps and not rows', () => {
    const { connection } = recording();
    draw(rows('one', 'two', 'three', 'four'), connection);

    const stack = host.querySelector<HTMLElement>('.qstack');
    expect(stack?.style.height, 'the face plus one step per older prompt').toBe(`${64 + 3 * 16}px`);

    const drawn = host.querySelectorAll<HTMLElement>('.qcard');
    expect(drawn[3]?.style.transform, 'the newest sits at the foot').toBe('translateY(0px)');
    expect(drawn[0]?.style.transform, 'the oldest is three steps above it').toBe(
      'translateY(-48px)',
    );
    expect(
      drawn[0]?.classList.contains('back'),
      'an older row is an edge: it keeps its words to itself',
    ).toBe(true);
  });

  /**
   * A uuid is unique only while the core keeps it so - the #2195 shape is a
   * duplicated row arriving - and both rows must draw rather than throw.
   */
  it('draws two queued rows that arrive under one uuid', () => {
    const { connection } = recording();
    draw([row('u-dup'), row('u-dup')], connection);

    expect(pile().querySelectorAll('.qcard').length, 'both rows draw').toBe(2);
  });

  it('offers the cancel hint only while a row is walked', () => {
    // Nothing walked means nothing for the key to cancel, so the head must
    // not advertise it (the maintainer, 2026-10-04): a key offered that does nothing
    // reads as broken.
    const { connection } = recording();
    draw(rows('one'), connection);
    const hint = (): string => host.querySelector('.qcount .qhint')?.textContent ?? '';

    expect(hint(), 'the walk is always on offer').toContain('walk');
    expect(hint(), 'with nothing walked, no cancel is').not.toContain('cancel');

    key(pile(), 'ArrowUp');
    expect(hint(), 'walked: the key is on offer').toContain('cancel');
  });

  it('draws a queued envelope as its body alone, with the sender on the meta', () => {
    // The maintainer, live 2026-10-04: the card showed the whole `[Message id=...]` head
    // and a "from X" lead; the sender belongs on the meta, where it explains
    // what the message is - project alone for an orchestrator, project/label
    // for a thread.
    const { connection } = recording();
    draw(
      [
        {
          uuid: 'u0',
          source: 'forge',
          text: "[Message id=m-c154a659 from agent 'forge/client-dev' (org 'Busytools')]\n\nTest peer message from the orchestrator - just a test, nothing needed.",
        },
      ],
      connection,
    );

    const card = host.querySelector('.qcard .w');
    expect(card?.textContent, 'the body alone draws').toBe(
      'Test peer message from the orchestrator - just a test, nothing needed.',
    );
    expect(card?.textContent, 'with no envelope head').not.toContain('Message id=');
    const src = host.querySelector('.qcard .m .src');
    expect(src?.textContent, 'the meta names the sender, not the transport kind').toBe(
      'forge/client-dev',
    );
    expect(src?.getAttribute('class'), 'coloured as peer traffic').toContain('peer');
  });

  it('renders the marks in a queued prompt, not the raw syntax', () => {
    // The three live cron cards, verbatim: marks, a long line, and a text
    // whose first line carries a code span before its list.
    const { connection } = recording();
    draw(
      [
        {
          uuid: 'u0',
          source: 'cron',
          text: '**Queue test:** a bold lead with a `code` span and an *italic* tail - nothing to do, this is a card-rendering marker.',
        },
        {
          uuid: 'u1',
          source: 'cron',
          text: 'Queue test: a first line with `marks`, then the rest behind the open\n\n- the list survives\n- so does the second item',
        },
      ],
      connection,
    );

    const first = host.querySelectorAll('.qcard .w')[0];
    expect(first?.innerHTML, 'emphasis renders').toContain('<strong>Queue test:</strong>');
    expect(first?.innerHTML, 'and code renders').toContain('<code>code</code>');
    expect(first?.textContent, 'with no raw marks left').not.toContain('**Queue test:**');

    const second = host.querySelectorAll('.qcard .w')[1];
    expect(second?.innerHTML, 'a first-line code span renders').toContain('<code>marks</code>');
    expect(second?.textContent, 'with no raw backticks').not.toContain('`marks`');
  });

  it('draws a fenced ending as its words, not the code-span wrappers', () => {
    // The ending line is plain text, but `joinedLine` wraps a fence in a code
    // span for an inline-markdown surface. Drawn as text, the wrapper's
    // backticks would be the only thing the reader saw of the fence.
    const { connection } = recording();
    mount(Queue, {
      target: host,
      props: {
        rows: [],
        ended: {
          text: 'before\n```\nconst x = 1;\n```\nafter',
          state: 'not_sent',
          reason: 'the CLI refused it before it ran',
          source: 'you',
        },
        slot: SLOT,
        connection,
      },
    });
    flushSync();

    const line = host.querySelector('.ended')?.textContent ?? '';
    expect(line, "the fence's words survive").toContain('const x = 1;');
    expect(line, 'and no code-span wrapper reaches the page').not.toContain('`');
  });

  it('keeps a fenced word ending in a backtick from merging with its wrapper', () => {
    // The content's own trailing backtick merges with the code-span
    // delimiter: the closing run parses as longer than the opener, the span
    // fails, and the wrapper's ticks reach the line. The pad keeps the span
    // parseable; the one backtick the content wrote is the only one left.
    const { connection } = recording();
    mount(Queue, {
      target: host,
      props: {
        rows: [],
        ended: {
          text: 'before\n```\nends in a tick`\n```\nafter',
          state: 'not_sent',
          reason: 'the CLI refused it before it ran',
          source: 'you',
        },
        slot: SLOT,
        connection,
      },
    });
    flushSync();

    const line = host.querySelector('.ended')?.textContent ?? '';
    expect(line, 'the words and their tick survive').toContain('ends in a tick`');
    expect(line, 'and no wrapper run reaches the page').not.toMatch(/``/);
    expect(line, "the code span's pad spaces do not reach the page").not.toMatch(/ {2}/);
  });

  it('draws a peer ending with its body, not the envelope head', () => {
    const { connection } = recording();
    mount(Queue, {
      target: host,
      props: {
        rows: [],
        ended: {
          text: "[Message id=m-1 from agent 'forge' (org 'Busytools')]\n\nthe lost body",
          state: 'not_sent',
          reason: 'the target went before this message landed',
          source: 'peer',
        },
        slot: SLOT,
        connection,
      },
    });
    flushSync();

    expect(
      host.querySelector('.ended')?.textContent,
      'the envelope head is plumbing; the body is what the reader lost',
    ).toContain('not sent · the target went before this message landed: the lost body');
    expect(
      host.querySelector('.ended .retry'),
      "a peer's refusal is not this view's to send again",
    ).toBeNull();
  });

  it('says a refused ending and the words it carried', () => {
    const { connection } = recording();
    mount(Queue, {
      target: host,
      props: {
        rows: [],
        ended: {
          text: 'the refused one',
          state: 'not_sent',
          reason: 'the CLI refused it before it ran',
          source: 'cron',
        },
        slot: SLOT,
        connection,
      },
    });
    flushSync();

    expect(
      host.querySelector('.ended')?.textContent,
      'the refusal names the prompt it refused',
    ).toContain('not sent · the CLI refused it before it ran: the refused one');
    expect(
      host.querySelector('.ended .retry'),
      'and a cron refusal is safe to send again',
    ).not.toBeNull();
  });

  /**
   * The pile is the PR's one new interactive surface, and axe has to see it
   * WALKED: the walked markup is where the cursor row, its position and the
   * cancel control all exist, and the server render draws none of them.
   */
  it('walks with no axe violation over the walked markup', async () => {
    const { connection } = recording();
    draw(rows('one', 'two'), connection);
    key(pile(), 'ArrowUp');
    pile().focus();
    flushSync();

    const found = await axe.run(document.body);

    expect(found.violations.map((violation) => violation.id)).toEqual([]);
  });
});

describe('the queue pile extent', () => {
  const seat = subjectKey({ session: SLOT });

  /** What the pile's own ResizeObserver watches, and whether it is live. */
  class WatchingResizeObserver {
    static all: WatchingResizeObserver[] = [];
    run: () => void;
    nodes: Element[] = [];
    active = true;
    constructor(run: () => void) {
      this.run = run;
      WatchingResizeObserver.all.push(this);
    }
    observe(node: Element): void {
      this.nodes.push(node);
    }
    disconnect(): void {
      this.active = false;
    }
  }

  function fire(node: Element): void {
    for (const watcher of WatchingResizeObserver.all) {
      if (watcher.active && watcher.nodes.includes(node)) watcher.run();
    }
  }

  function heightOf(node: Element | null, get: () => number): void {
    if (!(node instanceof HTMLElement)) throw new Error('the pile drew no node to measure');
    node.getBoundingClientRect = () => ({
      top: 0,
      bottom: get(),
      height: get(),
      width: 0,
      left: 0,
      right: 0,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    });
  }

  const original: unknown = Reflect.get(globalThis, 'ResizeObserver');

  beforeEach(() => {
    WatchingResizeObserver.all = [];
    Reflect.set(globalThis, 'ResizeObserver', WatchingResizeObserver);
    pileExtent.clear(seat);
  });

  afterEach(() => {
    Reflect.set(globalThis, 'ResizeObserver', original);
    pileExtent.clear(seat);
  });

  it('keeps a height per seat and clears at zero or on an explicit clear', () => {
    pileExtent.set('pile-a', 60);
    pileExtent.set('pile-b', 90);
    expect(pileExtent.of('pile-a'), 'each seat keeps its own extent').toBe(60);
    expect(pileExtent.of('pile-b')).toBe(90);
    expect(pileExtent.of('never-measured'), 'no pile reads 0').toBe(0);
    pileExtent.set('pile-a', 0);
    expect(pileExtent.of('pile-a'), 'a zero clears the seat extent').toBe(0);
    pileExtent.clear('pile-b');
    expect(pileExtent.of('pile-b'), 'an explicit clear forgets it').toBe(0);
  });

  it('publishes the drawn pile height and clears it when the pile leaves', async () => {
    const { connection } = recording();
    const app = mount(Composed, {
      target: host,
      props: { rows: rows('one'), slot: SLOT, connection },
    });
    flushSync();
    const root = host.querySelector('.pile');
    if (root === null) throw new Error('the pile did not draw');
    let height = 120;
    heightOf(root, () => height);
    fire(root);
    flushSync();
    expect(pileExtent.of(seat), 'the drawn pile publishes its rendered height').toBe(120);

    height = 180;
    fire(root);
    flushSync();
    expect(pileExtent.of(seat), 'a pile that grows moves the extent').toBe(180);

    pageOf(app).rows = [];
    flushSync();
    expect(host.querySelector('.pile'), 'the pile left the DOM').toBeNull();
    expect(pileExtent.of(seat), 'an empty queue clears the seat extent').toBe(0);

    await unmount(app);
  });

  it('publishes an ending-only pile and clears it on unmount', async () => {
    const { connection } = recording();
    const app = mount(Queue, {
      target: host,
      props: {
        rows: [],
        ended: {
          text: 'the lost one',
          state: 'not_sent',
          reason: 'the session ended before this prompt ran',
          source: 'you',
        },
        slot: SLOT,
        connection,
      },
    });
    flushSync();
    const root = host.querySelector('.pile.endings');
    if (root === null) throw new Error('the ending-only pile did not draw');
    heightOf(root, () => 25);
    fire(root);
    flushSync();
    expect(pileExtent.of(seat), 'the ending-only pile publishes its height').toBe(25);

    await unmount(app);
    expect(pileExtent.of(seat), 'unmounting the pile clears the seat extent').toBe(0);
  });
});

/**
 * The key ring, inside the container the page composes - the shape the walk's
 * handbacks are structural about, and the one no mounting test held.
 */
describe('the walk and the box in one composer', () => {
  const composed = (
    initial: QueuedPromptRow[],
    connection: Connection,
    ended: QueueEnding | null = null,
  ) => {
    const app = mount(Composed, {
      target: host,
      props: { rows: initial, ended, slot: SLOT, connection },
    });
    flushSync();
    const page = pageOf(app);
    return {
      page,
      box: () => host.querySelector('textarea'),
      pile: () => pile(),
    };
  };

  it('hands the keyboard back to the box on the last down and on the pile closing', () => {
    const { connection } = recording();
    const harness = composed(rows('one', 'two'), connection);

    harness.pile().focus();
    flushSync();
    expect(document.activeElement, 'the up-entry lands on the pile').toBe(harness.pile());

    // Down past the newest lands in the box - focus included, so the next
    // Enter is the next send.
    key(harness.pile(), 'ArrowDown');
    flushSync();
    expect(document.activeElement, 'the walk out returns the keyboard').toBe(harness.box());

    // Escape is the third handback door, and it must reach the box too.
    harness.pile().focus();
    flushSync();
    key(harness.pile(), 'Escape');
    flushSync();
    expect(document.activeElement, 'Escape returned to the box').toBe(harness.box());

    // And a pile that empties under a focused reader hands it back the same
    // way, rather than dropping it on the body with the next keystroke.
    harness.pile().focus();
    flushSync();
    harness.page.rows = [];
    flushSync();
    expect(document.activeElement, 'the pile going takes nothing with it').toBe(harness.box());
  });

  it('returns to the box from a mixed pile ending stop on Escape and ArrowDown', () => {
    const { connection } = recording();
    const ended: QueueEnding = {
      text: 'a lost prompt',
      state: 'not_sent',
      reason: 'the session ended before this prompt ran',
      source: 'you',
    };
    const harness = composed(rows('one', 'two'), connection, ended);
    const ends = host.querySelector<HTMLElement>('.pile .qends');
    if (ends === null) throw new Error('the mixed pile drew no ending focus stop');
    ends.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the ending stop holds focus').toBe(ends);

    key(ends, 'Escape');
    expect(document.activeElement, 'Escape returns to the box').toBe(harness.box());

    ends.focus();
    flushSync();
    key(ends, 'ArrowDown');
    expect(document.activeElement, 'ArrowDown returns to the box').toBe(harness.box());
  });

  it('keeps the ending retry control a native enabled button whose keys the pile leaves alone', () => {
    const { connection } = recording();
    const harness = composed([], connection, {
      text: 'a lost prompt',
      state: 'not_sent',
      reason: 'the session ended before this prompt ran',
      source: 'you',
    });
    expect(harness.page.ended?.text, 'precondition: the ending carries words to retry').toBe(
      'a lost prompt',
    );
    const retry = host.querySelector<HTMLButtonElement>('.qends button.retry');
    if (retry === null) throw new Error('the ending drew no retry control');
    expect(retry.tagName, 'the retry is a native button').toBe('BUTTON');
    expect(retry.type, 'and a plain button').toBe('button');
    expect(retry.disabled, 'and enabled').toBe(false);
    retry.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the retry holds focus').toBe(retry);

    for (const name of ['Enter', ' ']) {
      const event = new KeyboardEvent('keydown', { key: name, bubbles: true, cancelable: true });
      retry.dispatchEvent(event);
      flushSync();
      expect(event.defaultPrevented, `${name} is left for the button's own activation`).toBe(false);
    }
    expect(document.activeElement, 'focus stays on the retry control').toBe(retry);
  });

  it('hands focus back to the box when the ending region is replaced by the drawn pile', () => {
    const { connection } = recording();
    const seat = subjectKey({ session: SLOT });
    echoes.post(seat, 'r1', 'refused one', false, echoes.mint());
    echoes.refuse(seat, 'r1', 'the socket closed');
    const harness = composed([], connection);
    const ends = host.querySelector<HTMLElement>('.qends');
    if (ends === null) throw new Error('the ending-only pile drew no endings');
    ends.focus();
    flushSync();
    expect(document.activeElement, 'the ending region took focus').toBe(ends);
    harness.page.rows = rows('arrived');
    flushSync();
    expect(document.activeElement, 'the replaced ending region hands focus to the box').toBe(
      harness.box(),
    );
  });

  it('does not steal focus from another control after the pile was blurred to the body', async () => {
    const { connection } = recording();
    const seat = subjectKey({ session: SLOT });
    const harness = composed(rows('one', 'two'), connection);
    const other = document.createElement('button');
    document.body.append(other);
    try {
      const list = harness.pile();
      list.focus();
      flushSync();
      expect(document.activeElement, 'the listbox holds focus').toBe(list);
      list.blur();
      other.focus();
      await Promise.resolve();
      echoes.post(seat, 'p1', 'arriving', false, echoes.mint());
      flushSync();
      expect(document.activeElement, 'an outside control keeps focus').toBe(other);
      echoes.clearSeat(seat);
      flushSync();
      expect(document.activeElement, 'an emptied pile does not steal focus').toBe(other);
    } finally {
      other.remove();
    }
  });

  it('parks a freshly mounted deep pile at its foot and keeps a scrolled-up reader on a non-face arrival', () => {
    const restore = stubPileGeometry(
      () => 480,
      () => 120,
    );
    try {
      const { connection } = recording();
      const harness = composed(rows('oldest', 'middle', 'newest'), connection);
      const list = harness.pile();
      const scroller = host.querySelector<HTMLElement>('.qbody');
      if (scroller === null) throw new Error('the pile body did not draw');
      expect(scroller.scrollTop, 'a freshly mounted capped pile parks at its face foot').toBe(360);

      // The walk sits on the newest row; a new prompt arrives below it while
      // the face row is unchanged: the stack did not grow, so a reader who
      // scrolled the list up keeps their place instead of being yanked.
      key(list, 'ArrowUp');
      scroller.scrollTop = 100;
      scroller.dispatchEvent(new Event('scroll'));
      harness.page.rows = rows('oldest', 'middle', 'newest', 'arrived');
      flushSync();
      expect(scroller.scrollTop, 'an arrival while walking keeps the list place').toBe(100);
    } finally {
      restore();
    }
  });

  it('re-parks the pile body when an arrival changes the face while the walk is in the box', () => {
    const restore = stubPileGeometry(
      () => 480,
      () => 120,
    );
    try {
      const { connection } = recording();
      const harness = composed(rows('oldest', 'middle'), connection);
      const scroller = host.querySelector<HTMLElement>('.qbody');
      if (scroller === null) throw new Error('the pile body did not draw');
      scroller.scrollTop = 100;
      scroller.dispatchEvent(new Event('scroll'));
      harness.page.rows = rows('oldest', 'middle', 'newest');
      flushSync();
      expect(scroller.scrollTop, 'an arrival in the box re-parks at the face foot').toBe(360);
    } finally {
      restore();
    }
  });

  it('parks the ending-only pile at its foot when the last card leaves for ending lines', () => {
    const { connection } = recording();
    const seat = subjectKey({ session: SLOT });
    echoes.post(seat, 'r1', 'refused one', false, echoes.mint());
    echoes.post(seat, 'r2', 'refused two', false, echoes.mint());
    let height = 480;
    const restore = stubPileGeometry(
      () => height,
      () => 120,
      () => 56,
    );
    try {
      draw([], connection);
      expect(host.querySelectorAll('.qcard'), 'two pending cards drew').toHaveLength(2);
      echoes.refuse(seat, 'r1', 'the socket closed');
      flushSync();
      expect(host.querySelectorAll('.qcard'), 'one card remains').toHaveLength(1);
      expect(host.querySelectorAll('.qends .ended'), 'the first ending draws').toHaveLength(1);
      height = 560;
      echoes.refuse(seat, 'r2', 'the socket closed');
      flushSync();
      expect(host.querySelectorAll('.qcard'), 'no cards remain').toHaveLength(0);
      expect(host.querySelectorAll('.qends .ended'), 'both endings draw').toHaveLength(2);
      const scroller = host.querySelector<HTMLElement>('.qbody');
      if (scroller === null) throw new Error('the ending-only body did not draw');
      expect(scroller.scrollTop, 'the ending-only pile parks at its foot').toBe(440);
    } finally {
      restore();
    }
  });

  it('parks the pile body at its foot when the queue-ended line arrives on a drawn pile', () => {
    const { connection } = recording();
    let height = 480;
    const restore = stubPileGeometry(
      () => height,
      () => 120,
      () => 28,
    );
    try {
      const harness = composed(rows('one', 'two'), connection);
      const scroller = host.querySelector<HTMLElement>('.qbody');
      if (scroller === null) throw new Error('the pile body did not draw');
      expect(scroller.scrollTop, 'the mount park is at the foot').toBe(360);
      height = 505;
      harness.page.ended = {
        text: 'the lost one',
        state: 'not_sent',
        reason: 'the session ended before this prompt ran',
        source: 'you',
      };
      flushSync();
      expect(scroller.scrollTop, 'the queue-ended line parks the body at its foot').toBe(385);
    } finally {
      restore();
    }
  });

  it('parks the face and the foot on fractional layout metrics', () => {
    const { connection } = recording();
    const restoreGeometry = stubPileGeometry(
      () => 152,
      () => 64,
      () => 56,
    );
    const rect = (height: number): DOMRect => ({
      height,
      width: 0,
      top: 0,
      left: 0,
      right: 0,
      bottom: 0,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    });
    const descriptor = Object.getOwnPropertyDescriptor(Element.prototype, 'getBoundingClientRect');
    const original =
      descriptor === undefined ? undefined : (descriptor.value as (this: Element) => DOMRect);
    Object.defineProperty(HTMLElement.prototype, 'getBoundingClientRect', {
      configurable: true,
      value(this: HTMLElement) {
        if (this.classList?.contains('qbody')) return rect(64.25);
        if (this.classList?.contains('qlist')) return rect(96);
        if (this.classList?.contains('qends')) return rect(56.1);
        return original === undefined ? rect(0) : original.call(this);
      },
    });
    try {
      const harness = composed(rows('oldest', 'middle', 'newest'), connection);
      const scroller = host.querySelector<HTMLElement>('.qbody');
      if (scroller === null) throw new Error('the pile body did not draw');
      expect(scroller.scrollTop, 'the face park rounds the fractional target up').toBe(32);
      harness.page.ended = {
        text: 'ended',
        state: 'not_sent',
        reason: 'the session ended before this prompt ran',
        source: 'you',
      };
      flushSync();
      expect(scroller.scrollTop, 'the foot park rounds the fractional target up').toBe(88);
      key(harness.pile(), 'ArrowUp');
      key(harness.pile(), 'ArrowUp');
      expect(
        scroller.scrollTop,
        'the face park above the ending rounds the fractional target up',
      ).toBe(32);
    } finally {
      Reflect.deleteProperty(HTMLElement.prototype, 'getBoundingClientRect');
      restoreGeometry();
    }
  });

  it('keeps the face park when a body growth clamps the scroll to the new foot', () => {
    const ro = stubResizeObserver();
    const { connection } = recording();
    const seat = subjectKey({ session: SLOT });
    echoes.post(seat, 'r1', 'refused one', false, echoes.mint());
    echoes.refuse(seat, 'r1', 'the socket closed');
    let client = 120;
    const restore = stubPileGeometry(
      () => 480,
      () => client,
      () => 56,
    );
    try {
      draw(rows('oldest', 'middle', 'newest'), connection);
      const list = pile();
      const scroller = host.querySelector<HTMLElement>('.qbody');
      if (scroller === null) throw new Error('the pile body did not draw');
      key(list, 'ArrowUp');
      key(list, 'ArrowUp');
      expect(scroller.scrollTop, 'the walk parks the face above the ending').toBe(304);
      // The body grows: the old face position clamps to the new foot before
      // the resize observer answers.
      client = 200;
      scroller.scrollTop = 280;
      scroller.dispatchEvent(new Event('scroll'));
      ro.fire(scroller);
      expect(scroller.scrollTop, 'the clamp keeps the face park').toBe(224);
    } finally {
      restore();
      ro.restore();
    }
  });

  it('keeps the foot park when the reader scrolls to the foot and then resizes', () => {
    const ro = stubResizeObserver();
    const { connection } = recording();
    const seat = subjectKey({ session: SLOT });
    echoes.post(seat, 'r1', 'refused one', false, echoes.mint());
    echoes.refuse(seat, 'r1', 'the socket closed');
    let client = 120;
    const restore = stubPileGeometry(
      () => 480,
      () => client,
      () => 56,
    );
    try {
      draw(rows('oldest', 'middle', 'newest'), connection);
      const list = pile();
      const scroller = host.querySelector<HTMLElement>('.qbody');
      if (scroller === null) throw new Error('the pile body did not draw');
      key(list, 'ArrowUp');
      key(list, 'ArrowUp');
      expect(scroller.scrollTop, 'the walk parks the face above the ending').toBe(304);
      scroller.scrollTop = 360;
      scroller.dispatchEvent(new Event('scroll'));
      client = 80;
      ro.fire(scroller);
      expect(scroller.scrollTop, 'the resize keeps the foot the reader scrolled to').toBe(400);
    } finally {
      restore();
      ro.restore();
    }
  });

  it('treats the top of an overflowing ending-only pile as scrolled away', () => {
    const { connection } = recording();
    const seat = subjectKey({ session: SLOT });
    echoes.post(seat, 'r1', 'refused one', false, echoes.mint());
    echoes.refuse(seat, 'r1', 'the socket closed');
    let height = 300;
    const restore = stubPileGeometry(
      () => height,
      () => 120,
      () => height,
    );
    try {
      const harness = composed([], connection);
      const scroller = host.querySelector<HTMLElement>('.qbody');
      if (scroller === null) throw new Error('the ending-only body did not draw');
      expect(scroller.scrollTop, 'the ending-only pile mounts at its foot').toBe(180);
      scroller.scrollTop = 0;
      scroller.dispatchEvent(new Event('scroll'));
      height = 330;
      harness.page.ended = {
        text: 'ended',
        state: 'not_sent',
        reason: 'the session ended before this prompt ran',
        source: 'you',
      };
      flushSync();
      expect(scroller.scrollTop, 'the scrolled-up reader keeps the top').toBe(0);
    } finally {
      restore();
    }
  });

  it('keeps a scrolled-up reader place when the first ending line mounts', () => {
    const { connection } = recording();
    const seat = subjectKey({ session: SLOT });
    let height = 480;
    const restore = stubPileGeometry(
      () => height,
      () => 120,
      () => 56,
    );
    try {
      draw(rows('one', 'two'), connection);
      const scroller = host.querySelector<HTMLElement>('.qbody');
      if (scroller === null) throw new Error('the pile body did not draw');
      scroller.scrollTop = 100;
      scroller.dispatchEvent(new Event('scroll'));
      height = 530;
      echoes.post(seat, 'r1', 'refused one', false, echoes.mint());
      echoes.refuse(seat, 'r1', 'the socket closed');
      flushSync();
      expect(scroller.scrollTop, 'a scrolled-up reader keeps their place').toBe(100);
    } finally {
      restore();
    }
  });

  it('parks a remounted mixed pile at its foot like a fresh mount', () => {
    const { connection } = recording();
    const restore = stubPileGeometry(
      () => 480,
      () => 120,
      () => 28,
    );
    const ended: QueueEnding = {
      text: 'the lost one',
      state: 'not_sent',
      reason: 'the session ended before this prompt ran',
      source: 'you',
    };
    try {
      const harness = composed(rows('one', 'two'), connection);
      harness.page.ended = ended;
      flushSync();
      // Empty the pile completely, then remount cards and an ending together.
      harness.page.rows = [];
      harness.page.ended = null;
      flushSync();
      expect(host.querySelector('.pile'), 'the empty pile unmounts').toBeNull();
      harness.page.rows = rows('one', 'two');
      harness.page.ended = ended;
      flushSync();
      const scroller = host.querySelector<HTMLElement>('.qbody');
      if (scroller === null) throw new Error('the remounted pile drew no body');
      expect(scroller.scrollTop, 'the remount parks at the foot like a first mount').toBe(360);
    } finally {
      restore();
    }
  });

  it('parks a freshly mounted mixed pile at its foot when ending lines draw', () => {
    const { connection } = recording();
    const seat = subjectKey({ session: SLOT });
    echoes.post(seat, 'r1', 'refused one', false, echoes.mint());
    echoes.refuse(seat, 'r1', 'the socket closed');
    const restore = stubPileGeometry(
      () => 480,
      () => 120,
      () => 56,
    );
    try {
      draw(rows('one', 'two'), connection);
      const scroller = host.querySelector<HTMLElement>('.qbody');
      if (scroller === null) throw new Error('the pile body did not draw');
      expect(scroller.scrollTop, 'the mixed mount parks at the body foot').toBe(360);
    } finally {
      restore();
    }
  });

  it('re-parks the face above ending lines on a body resize while the reader has not scrolled away', () => {
    const ro = stubResizeObserver();
    const { connection } = recording();
    const seat = subjectKey({ session: SLOT });
    echoes.post(seat, 'r1', 'refused one', false, echoes.mint());
    echoes.refuse(seat, 'r1', 'the socket closed');
    let client = 120;
    const restore = stubPileGeometry(
      () => 480,
      () => client,
      () => 56,
    );
    try {
      draw(rows('oldest', 'middle', 'newest'), connection);
      const list = pile();
      const scroller = host.querySelector<HTMLElement>('.qbody');
      if (scroller === null) throw new Error('the pile body did not draw');
      key(list, 'ArrowUp');
      key(list, 'ArrowUp');
      expect(scroller.scrollTop, 'the walk parks the face above the 56px ending').toBe(304);
      client = 80;
      ro.fire(scroller);
      expect(scroller.scrollTop, 'a body shrink re-parks the face above the ending').toBe(344);
    } finally {
      restore();
      ro.restore();
    }
  });

  it('parks the body at its foot when an ending arrives while the reader is face-parked', () => {
    const ro = stubResizeObserver();
    const { connection } = recording();
    const seat = subjectKey({ session: SLOT });
    echoes.post(seat, 'r1', 'refused one', false, echoes.mint());
    echoes.refuse(seat, 'r1', 'the socket closed');
    let height = 480;
    let client = 120;
    const restore = stubPileGeometry(
      () => height,
      () => client,
      () => 56,
    );
    try {
      const harness = composed(rows('oldest', 'middle', 'newest'), connection);
      const scroller = host.querySelector<HTMLElement>('.qbody');
      if (scroller === null) throw new Error('the pile body did not draw');
      key(harness.pile(), 'ArrowUp');
      key(harness.pile(), 'ArrowUp');
      expect(scroller.scrollTop, 'the walk parks the face above the ending').toBe(304);
      height = 505;
      harness.page.ended = {
        text: 'ended',
        state: 'not_sent',
        reason: 'the session ended before this prompt ran',
        source: 'you',
      };
      flushSync();
      expect(scroller.scrollTop, 'the new ending parks the body at its foot').toBe(385);
      client = 80;
      ro.fire(scroller);
      expect(scroller.scrollTop, 'the resize after the ending keeps the foot park').toBe(425);
    } finally {
      restore();
      ro.restore();
    }
  });

  it('the row revealed behind a cancelled one draws its words', () => {
    // The walked row settles and leaves: the row behind it takes the face,
    // and a face that draws nothing is a cancel that reads as a loss.
    const { connection } = recording();
    const harness = composed(rows('one', 'two', 'three'), connection);

    key(harness.pile(), 'ArrowUp');
    expect(harness.pile().querySelector('.qcard.cur .w')?.textContent, 'the walk is on three').toBe(
      'three',
    );

    // The core settles the walked row and it leaves the pile.
    harness.page.rows = rows('one', 'two');
    flushSync();

    const cards = [...harness.pile().querySelectorAll('.qcard')];
    const face = cards.find((card) => !card.classList.contains('back'));
    expect(face?.querySelector('.w')?.textContent, 'the revealed row draws its words').toBe('two');
  });
});

/**
 * The pile's vocabulary is its own.
 *
 * **A namespace, not a preference.** The sheet carries bare `.row` (the home
 * list's own grid: `display: grid; grid-template-columns: var(--cols)`) and
 * bare `.hint` (the composer's), and a card that shared a name let a rule it
 * never declared - `display` - shrink its word line to a single character:
 * measured in the real engine against the maintainer's screenshot, `.w` drew 13px inside
 * a 498px card (#1705). The mock keeps the same namespaced set (`.qcard`,
 * `.qcount`, `.qstack`, `web-queue.html`), and this is the guard that the
 * sheet never grows a rule over one of them again.
 *
 * **The one shared name is `.ic`, on purpose**: `Icon.svelte` applies it to
 * every icon the app draws. Every other name the sheet could reach the pile
 * by, the pile must not carry.
 */
describe("the pile's own vocabulary", () => {
  /** The sheet's icon name, which `Icon.svelte` gives every icon there is. */
  const SHARED = new Set(['ic']);

  it('keeps every named rule off the pile, in the walked state too', () => {
    // The walked state is the one the walk's own marks draw in, and the ended
    // line belongs to the same check: guarding only the states the app draws
    // for a frame is how a live reach passed this test.
    draw(rows('one', 'two'), recording().connection, {
      text: 'gone',
      state: 'not_sent',
      reason: 'the session ended before this prompt ran',
      source: 'you',
    });
    key(pile(), 'ArrowUp');

    // From the suite's own root, which the runner sets to the client: jsdom
    // rewrites `import.meta.url` to a non-file URL, so the sheet has no file
    // URL to be read by, and vitest hands a css `?raw` import back empty.
    const sheet = readFileSync('src/assets/web.css', 'utf8');
    // Inside the composer, where the page mounts the pile: a rule anchored on
    // an ancestor the snapshot omits would pass a flatter tree.
    const dom = new JSDOM(`<style>${sheet}</style><div class="composer">${host.innerHTML}</div>`);
    const styles = dom.window.document.styleSheets[0];
    if (styles === undefined) throw new Error('the sheet did not parse');

    const reached: string[] = [];
    const check = (selectorText: string): void => {
      for (const part of selectorText.split(',')) {
        const selector = part.trim();
        // An element-only selector is the sheet's touch and type rules, not a
        // name the pile carries by accident - and it is where the reset and
        // its `*::before` companions sit, so they leave by the same door.
        if (!selector.includes('.') && !selector.includes('#') && !selector.includes('[')) {
          continue;
        }
        const names = selector.match(/\.[A-Za-z0-9_-]+/g) ?? [];
        if (names.length > 0 && names.every((name) => SHARED.has(name.slice(1)))) continue;
        for (const element of dom.window.document.querySelectorAll('.pile, .pile *')) {
          try {
            if (element.matches(selector)) {
              reached.push(
                `${selector} reaches ${element.getAttribute('class') ?? element.tagName}`,
              );
            }
          } catch {
            // A selector this reader cannot place is not evidence of a reach.
          }
        }
      }
    };
    // Counted at the walk, not read from the sheet: the sheet's own nested-rule
    // count stays greater than zero even when the descent below is removed, so
    // a denominator read off the sheet cannot die.
    let nested = 0;
    const visit = (rules: CSSRuleList, depth: number): void => {
      for (const rule of rules) {
        if (depth > 0) nested += 1;
        if ('selectorText' in rule) check((rule as CSSStyleRule).selectorText);
        const inner = 'cssRules' in rule ? (rule as CSSGroupingRule).cssRules : undefined;
        if (inner !== undefined && inner.length > 0) visit(inner, depth + 1);
      }
    };
    visit(styles.cssRules, 0);

    // Coverage assertions for the ways this check went blind: the snapshot
    // must hold the walked row the check exists for, the pile must sit in
    // the composer an anchored rule could otherwise hide behind, the ended
    // line belongs to the drawn states, and the walk must have entered the
    // at-rule bodies a bare `.row` already hides in.
    expect(
      dom.window.document.querySelector('.qcard.cur .pos'),
      'the walked row is the case this check reads',
    ).not.toBeNull();
    expect(
      dom.window.document.querySelector('.composer .pile'),
      'the check must read the pile inside its composer',
    ).not.toBeNull();
    expect(
      dom.window.document.querySelector('.pile .ended'),
      'the ended line is one of the states this check reads',
    ).not.toBeNull();
    expect(nested, "the walk read the sheet's at-rule bodies").toBeGreaterThan(0);
    expect(reached, 'the sheet must not reach into the pile').toEqual([]);
  });
});
