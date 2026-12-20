// @vitest-environment jsdom
import { readFileSync } from 'node:fs';

import { flushSync, mount, unmount } from 'svelte';
import { get, writable } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { ServerMessage } from '../protocol';
import type { Connection } from '../socket';
import type { SessionSlot } from '../wire/types';

/**
 * The list is a stub, because what has to be seen is what the column HANDS it.
 *
 * The follow is a decision about the reader's place, and the only thing it
 * does is scroll - so the calls are the whole of the behaviour, and a real
 * list would hide them behind its own measurement. The stub's element reports
 * the size a test gives it and clamps what it is asked for, the way a browser
 * clamps a scroll, so a test can say where a pin LANDS rather than only what
 * it asked for.
 */
vi.mock('virtua/svelte', async () => {
  const { default: List } = await import('./testing/List.svelte');
  return { VList: List };
});

// The column's record is frozen where it is handed out, so a write into any
// part of it - the scroll and resize paths included - throws here too.
vi.mock('./conversation', async (importOriginal) => {
  const { frozenConversation } = await import('./testing/frozen');
  return frozenConversation(await importOriginal<typeof import('./conversation')>());
});

// The perf surface, observed: the give-up's only record outside the column is
// its scroll line, and the marker it writes is what the desktop log reads.
vi.mock('../perf', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../perf')>();
  return { ...actual, noteScrollMove: vi.fn() };
});

const {
  cacheChanges,
  caches,
  clear,
  element,
  gate,
  layout,
  list,
  measured,
  moved,
  pinned,
  quantised,
  reported,
  setElement,
  setMeasured,
  setModel,
  stuckRangeOnce,
} = await import('./testing/records');
const { conversationsFor, places, releaseConversation, rowHeightsFor, splitsFor, turnSizesFor } =
  await import('./conversations');
const { echoes } = await import('./echoes.svelte');
const { noteScrollMove } = await import('../perf');
const { subjectKey } = await import('../protocol');
const { pileExtent } = await import('./pile-extent.svelte');
const { followBottom } = await import('./follow-lift');
const { default: Chat } = await import('./Chat.svelte');
const { default: ChatProbe } = await import('./testing/ChatProbe.svelte');
const { default: Seats } = await import('./testing/Seats.svelte');
const { default: SeatSwitch } = await import('./testing/seat-switch.svelte');
const { default: WakeSwitch } = await import('./testing/wake-switch.svelte');

const { clearObservers, installResizeObserver, resized } = await import('./testing/viewport');

installResizeObserver();

const ORCHESTRATOR: SessionSlot = { org: 'Busytools', project: 'forge', label: 'orchestrator' };
/** The seat the column is moved to, for the test that changes it under a reader. */
const OTHER: SessionSlot = { org: 'Busytools', project: 'forge', label: 'other' };

/**
 * One turn as a page carries it: one row of the reader's own words.
 *
 * The placeholder carries words because a turn that folds to no rows is no
 * list item at all - the column's zero-row guard - and these cases lay the
 * column out over turns that are rows.
 */
const turn = (key: string): unknown => ({
  key,
  messages: [
    {
      type: 'user',
      uuid: `u-${key}`,
      message: { role: 'user', content: [{ type: 'text', text: `${key} said` }] },
    },
  ],
});

/**
 * One turn carrying words, which is what draws a row the anchor can hold.
 * (The `turn` placeholder above draws the same one row; `spoken` names the
 * intent at the call sites that anchor on the row.)
 */
const spoken = (key: string): unknown => ({
  key,
  messages: [
    {
      type: 'user',
      uuid: `u-${key}`,
      message: { role: 'user', content: [{ type: 'text', text: `${key} said` }] },
    },
  ],
});

/**
 * A turn the list takes apart, so its rows are several items.
 *
 * `calls` answered calls draw one row each in a single run, which is what
 * crosses the split; the reader's own words stay one row of their own.
 */
const splitTurn = (key: string, calls: number): unknown => ({
  key,
  messages: [
    {
      type: 'user',
      uuid: `u-${key}`,
      message: { role: 'user', content: [{ type: 'text', text: `${key} said` }] },
    },
    ...Array.from({ length: calls }, (_, at) => [
      {
        type: 'assistant',
        uuid: `a-${key}-${at}`,
        message: {
          id: `m-${key}-${at}`,
          role: 'assistant',
          model: 'claude-opus-5',
          content: [
            {
              type: 'tool_use',
              id: `toolu_${key}_${at}`,
              name: 'Read',
              input: { file_path: `src/${at}.rs` },
            },
          ],
        },
      },
      {
        type: 'user',
        uuid: `r-${key}-${at}`,
        message: {
          role: 'user',
          content: [{ type: 'tool_result', tool_use_id: `toolu_${key}_${at}`, content: `${at}` }],
        },
      },
    ]).flat(),
  ],
});

/**
 * One frame as the live path first had it: no id, so `fold` keys its row by
 * its position in the turn.
 */
const idless = (role: 'user' | 'assistant', text: string): unknown => ({
  type: role,
  message: { role, content: [{ type: 'text', text }] },
});

/**
 * One turn carrying a message big enough to put the held window over its
 * 8 MiB budget, which is the only way the client's own trim drops a page.
 */
const huge = (key: string, bytes: number): unknown => ({
  key,
  messages: [
    {
      type: 'user',
      uuid: `u-${key}`,
      message: { role: 'user', content: [{ type: 'text', text: 'x'.repeat(bytes) }] },
    },
  ],
});

/** The same frame as the read carries it, with the id the CLI minted. */
const identified = (uuid: string, role: 'user' | 'assistant', text: string): unknown => ({
  type: role,
  uuid,
  message: { role, content: [{ type: 'text', text }] },
});

/**
 * Lay the drawn rows out by hand, because jsdom performs no layout.
 *
 * Each row gets a box `height` tall from the column's own top, in the order the
 * document holds them, less the reader's offset - which is what a rect is, and
 * read LIVE off the element, because the offset moves after this is called and
 * a browser's box is whatever it is at the moment it is asked. The first row can
 * be given a different height, which is how one above the reader grows under
 * them.
 */
function layOut(height: number, leader = height): void {
  const root = document.querySelector('.conv');
  if (root === null) return;
  const live = (): Element[] => [...root.querySelectorAll('.turn [data-k]')];
  live().forEach((row) => {
    // The place is read at ASK time, not at assignment time: a row that
    // reorders with its key keeps its element (the list is keyed), so a
    // position captured here would go stale the moment the order moved.
    row.getBoundingClientRect = () => {
      // **Counted, because a box read is what a parked pass COSTS** - the
      // same measurement the perf rig takes (its gbcr counter) - and the
      // "not on every frame" half of #1734's acceptance is pinned on it.
      rectReads += 1;
      const at = live().indexOf(row);
      const tall = at === 0 ? leader : height;
      const top = at * height + (at === 0 ? 0 : leader - height);
      return {
        top: top - element.offset,
        bottom: top + tall - element.offset,
        height: tall,
        width: 0,
        left: 0,
        right: 0,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      };
    };
  });
}

/** How many row boxes the column has read, reset with the suite's records. */
let rectReads = 0;

/** What each drawn row's wrapper reserves as a min-height, in row order. */
function reserved(): number[] {
  return [...document.querySelectorAll<HTMLElement>('.conv [data-t]')].map(
    (row) => Number.parseFloat(row.style.minHeight) || 0,
  );
}

/**
 * A console a thousand pixels tall, so a reader can be anywhere in it.
 *
 * **Fractional on purpose.** `virtua` reports its size as a fraction of a
 * pixel and the browser clamps the scroll to a whole one, so a list whose total
 * is a round number is the one case where comparing the two straight happens to
 * work - which is how the follow came to switch itself off at the foot.
 */
const TOTAL = 1000.31;
const VIEWPORT = 300;
/** What the column asks for when it pins the foot, and what that lands on. */
const ASKED = Math.floor(TOTAL);
const FOOT = ASKED - VIEWPORT;

/** The pin a column at the foot makes, which both of its passes are. */
const PIN = { asked: ASKED, landed: FOOT };
/** The pin a column whose whole history fits makes: it asks for the end and the clamp puts it at the start. */
const FITS = { asked: VIEWPORT, landed: 0 };

function stub() {
  const listeners = new Set<(message: ServerMessage) => void>();
  const watchers = new Set<(status: 'closed' | 'open') => void>();
  /** Every ask for older turns the column made, by the cursor it asked from. */
  const asks: Array<string | null> = [];
  /** How many results this seat has sent, so each settles its own turn. */
  let results = 0;
  const connection = {
    subscribe: () => ({ state: () => ({ kind: 'ready' as const }) }),
    unsubscribe: () => undefined,
    refresh: () => undefined,
    dispatch: () => null,
    more: (_conversation: SessionSlot, before: string | null, _turns: number) => {
      asks.push(before);
      return true;
    },
    onMessage: (fn: (message: ServerMessage) => void) => {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
    onStatus: (fn: (status: 'closed' | 'open') => void) => {
      watchers.add(fn);
      return () => watchers.delete(fn);
    },
    store: () => undefined,
    settings: () => null,
    status: () => 'open' as const,
    close: () => undefined,
  } as unknown as Connection;

  const send = (message: ServerMessage): void => {
    for (const fn of listeners) fn(message);
    flushSync();
  };
  /** One frame arriving on the seat, the way a running turn's do. */
  const frameMessage = (): ServerMessage => ({
    kind: 'update',
    update: { chat_appended: { key: ORCHESTRATOR, msg: said('a line arriving') } },
  });
  /** The reader's own prompt, as the dispatch forges it on the seat. */
  const promptMessage = (): ServerMessage => ({
    kind: 'update',
    update: {
      chat_appended: {
        key: ORCHESTRATOR,
        source: 'you',
        msg: {
          type: 'user',
          uuid: 'said-once',
          message: { role: 'user', content: [{ type: 'text', text: 'what is this' }] },
        },
      },
    },
  });

  /**
   * The press this client makes before its command goes.
   *
   * The composer posts the echo with the prompt id it minted, and the
   * conversation reads a frame's id against it to tell this client's own send
   * from the reader's send on another client. A test that models a local send
   * has to make that press, or the frame is a stranger's.
   */
  const localPress = (running: boolean): void => {
    echoes.post(
      subjectKey({ session: ORCHESTRATOR }),
      'said-once',
      'what is this',
      running,
      echoes.mint(),
    );
  };

  return {
    connection,
    /** Every ask for older turns the column made, by the cursor it asked from. */
    asks,
    /** The socket drops, the way it does mid-ask. */
    drop(): void {
      for (const fn of watchers) fn('closed');
      flushSync();
    },
    /**
     * A page landing. `cursor` says there are older turns above it, which is
     * what lets the column ask for them at all - `null` is a page with nothing
     * behind it, and no ask follows.
     */
    page(turns: unknown[], seat: SessionSlot = ORCHESTRATOR, cursor: string | null = null): void {
      send({ kind: 'page', conversation: seat, turns, cursor });
    },
    /**
     * The desktop's catch-up record, which carries its own newest page
     * (#3199): the landing a return's held tail has to be reached from, and
     * the one whose page may start the history walk.
     */
    catchUp(turns: unknown[], cursor: string | null = null): void {
      send({
        kind: 'snapshot',
        subject: { session: ORCHESTRATOR },
        push: 'session',
        data: {
          header: {},
          conversation: { turns, cursor, compaction_count: 0 },
        },
      });
    },
    /**
     * The shell's handoff record for another occupant, carrying its own page:
     * the swap the page missed, landing in one message.
     */
    handoff(occupant: string, turns: unknown[], cursor: string | null = null): void {
      send({
        kind: 'snapshot',
        subject: { session: ORCHESTRATOR },
        push: 'replacement',
        data: {
          header: { session_id: occupant },
          conversation: { turns, cursor, compaction_count: 0 },
        },
      });
    },
    /** The seat changes occupant under the column, the way `/new` lands. */
    replaced(to = 'new-occupant'): void {
      send({
        kind: 'update',
        update: { session_replaced: { key: ORCHESTRATOR, session_id: to } },
      });
    },
    /**
     * A refusal of an ask. `seat` is what the server names where the refusal is
     * about a seat; an older server names none.
     */
    refuse(seat?: SessionSlot): void {
      send({
        kind: 'error',
        what: 'more',
        why: 'forge holds no session for this seat',
        ...(seat === undefined ? {} : { seat }),
      });
    },
    /** One frame arriving on the seat, the way a running turn's do. */
    frame(): void {
      send(frameMessage());
    },
    /** The turn's own result, which ends the row a prompt opened. */
    result(): void {
      results += 1;
      send({
        kind: 'update',
        update: {
          chat_appended: {
            key: ORCHESTRATOR,
            msg: { type: 'result', uuid: `result-${results}` },
          },
        },
      });
    },
    /**
     * A prompt the reader sends, as the dispatch forges it on the seat.
     *
     * `source` rides the forged frame and says whose words it carries - the
     * same vocabulary the queued row uses - so the two frames that announce
     * one prompt agree about its sender.
     */
    prompt(): void {
      localPress(false);
      send(promptMessage());
    },
    /**
     * The reader's send and the turn's next frame in ONE task, so the fold
     * takes both before any pass runs between them.
     */
    promptThenFrame(): void {
      localPress(false);
      for (const fn of listeners) {
        fn(promptMessage());
        fn(frameMessage());
      }
      flushSync();
    },
    /**
     * A frame this client's own press put on the wire, by the id it minted.
     *
     * No echo is posted: the surfaces that answer a takeover or send from the
     * palette carry no row of their own, and the id is what says the words are
     * this client's.
     */
    ownFrame(uuid: string, text: string, seat: SessionSlot = ORCHESTRATOR): void {
      send({
        kind: 'update',
        update: {
          chat_appended: {
            key: seat,
            source: 'you',
            msg: {
              type: 'user',
              uuid,
              message: { role: 'user', content: [{ type: 'text', text }] },
            },
          },
        },
      });
    },
    /** A prose turn on another seat, as the one connection carries the fleet. */
    forgedOn(seat: SessionSlot, source = 'cron'): void {
      send({
        kind: 'update',
        update: {
          chat_appended: {
            key: seat,
            source,
            msg: {
              type: 'user',
              uuid: `forged-${source}-${seat.label}`,
              message: { role: 'user', content: [{ type: 'text', text: 'keep going' }] },
            },
          },
        },
      });
    },
    /**
     * A prose turn the core forged for words that are nobody's send: forge's
     * own machinery writing as a user row - an auto-continue, a thread kick,
     * a board notice. It rides the frame a person's own send does, and the
     * source is the one thing that tells the two apart.
     */
    forged(source = 'forge'): void {
      send({
        kind: 'update',
        update: {
          chat_appended: {
            key: ORCHESTRATOR,
            source,
            msg: {
              type: 'user',
              uuid: `forged-${source}`,
              message: { role: 'user', content: [{ type: 'text', text: 'keep going' }] },
            },
          },
        },
      });
    },
    /**
     * A repaired stretch, in answer to a range ask: the frames the seat
     * emitted while the reader was away, numbered as they were.
     */
    repaired(...texts: string[]): void {
      send({
        kind: 'seat_frames',
        slot: ORCHESTRATOR,
        epoch: null,
        ask: 0,
        frames: texts.map((text, at) => ({
          seq: at + 1,
          update: {
            chat_appended: {
              key: ORCHESTRATOR,
              source: 'you',
              msg: {
                type: 'user',
                uuid: `repaired-${text}`,
                message: { role: 'user', content: [{ type: 'text', text }] },
              },
            },
          },
        })),
      });
    },
    /** The CLI took the queued prompt: the drain draws its held row. */
    started(): void {
      send({
        kind: 'update',
        update: {
          prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'said-once', state: 'sent', source: 'cli' },
        },
      });
    },
    /** The same lifecycle for a prompt the read's queue named under another id. */
    startedFor(uuid: string): void {
      send({
        kind: 'update',
        update: { prompt_lifecycle: { key: ORCHESTRATOR, uuid, state: 'sent', source: 'cli' } },
      });
    },
    /** The seat's own record naming its occupant, the way a subscribe does. */
    session(id: string): void {
      send({
        kind: 'snapshot',
        subject: { session: ORCHESTRATOR },
        ask: 0,
        data: { header: { session_id: id } },
      });
    },
    /** The core's answer on whether a turn is in flight, which a page alone cannot say. */
    inflight(on = true): void {
      send({
        kind: 'snapshot',
        subject: { session: ORCHESTRATOR },
        ask: 0,
        data: { header: { turn_in_flight: on } },
      });
    },
    /**
     * The read's own queue, which the snapshot carries.
     *
     * **For a client that attaches mid-queue this is the only word it ever
     * gets about those prompts**: the pending backlog of `prompt_queued`
     * frames goes to the first-ever subscriber alone, so the sender of these
     * words is knowable here and nowhere else.
     */
    readQueue(rows: Array<{ uuid: string; source: string; text: string }>): void {
      send({
        kind: 'snapshot',
        subject: { session: ORCHESTRATOR },
        ask: 0,
        data: { header: { turn_in_flight: true }, state: { queue: rows } },
      });
    },
    /**
     * The core saying that prompt is waiting in the CLI's queue, which retracts
     * its row into the hold. `source` rides every queued row on the wire and
     * says who sent it: the reader's own send is `you`, and a cron fire, a
     * peer message, a delivery or forge's own continuation each carry its
     * own.
     */
    queued(source = 'you'): void {
      // The reader's own mid-turn press is this client's, so the echo goes
      // first; a queue announcement from anyone else carries another id.
      if (source === 'you') localPress(true);
      send({
        kind: 'update',
        update: {
          prompt_queued: { key: ORCHESTRATOR, uuid: 'said-once', source, text: 'what is this' },
        },
      });
    },
    /**
     * A prompt the reader sent from ANOTHER client: the wire says `you`, and
     * the id is one this client never minted.
     */
    remotePrompt(): void {
      send({
        kind: 'update',
        update: {
          chat_appended: {
            key: ORCHESTRATOR,
            source: 'you',
            msg: {
              type: 'user',
              uuid: 'from-the-phone',
              message: { role: 'user', content: [{ type: 'text', text: 'sent from the phone' }] },
            },
          },
        },
      });
    },
  };
}

function said(text: string): unknown {
  return {
    type: 'assistant',
    uuid: `live-${text}`,
    message: { role: 'assistant', content: [{ type: 'text', text }] },
  };
}

/** Let the list mount, the frame's layout run, and every deferred pass land. */
async function settle(): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, 0));
  await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
  // **Two painted frames, because the fold's draw lands on one.** A frame's
  // update publishes the record on the painted frame after it arrives; the
  // effects that respond run behind that publish; and the passes they defer -
  // the pin's second measure, the observer's restore - are the next paint's.
  await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
  flushSync();
}

/**
 * One animation frame, exactly.
 *
 * `drained` waits for the landing's passes to stop by condition; a test about
 * what a frame SAW - the capture's two-frame agreement, the give-up's budget
 * - needs each frame's layout to be the one the test set, so it pumps one at
 * a time.
 */
async function frame(): Promise<void> {
  await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
  flushSync();
}

/**
 * Wait until the landing's passes have stopped landing.
 *
 * **`settle`'s pumps are a race with the machine.** The page's publish, the
 * pin it lands and the pass that re-measures it each take a paint, and a slow
 * first transform - a cold cache, a loaded box - can push the last of them
 * past the fixed pumps, where it lands after a test's `clear()` and reads as
 * the change under test: a spurious foot pin (#2174's flake, one file over).
 * So the landing is drained by CONDITION instead: wait for its pin, then pump
 * until no further pass lands.
 */
async function drained(): Promise<void> {
  for (let i = 0; i < 100 && pinned().length === 0; i += 1) {
    await new Promise((resolve) => setTimeout(resolve, 0));
    await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
    flushSync();
  }
  let stable = 0;
  let seen = -1;
  for (let i = 0; i < 10 && stable < 2; i += 1) {
    const now = pinned().length;
    stable = now === seen ? stable + 1 : 0;
    seen = now;
    await new Promise((resolve) => setTimeout(resolve, 0));
    await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
    flushSync();
  }
}

let app: Record<string, unknown> | null = null;

/** Put the column at `offset`, which is where the reader's own move leaves it. */
function scrolledAt(offset: number): void {
  list()?.scrolledTo(offset, TOTAL, VIEWPORT);
  flushSync();
}

/**
 * Where the reader is, on their own hand.
 *
 * **A reader's own move carries a hand**, and the column hears it: a wheel in
 * the direction they moved, a moment before the scroll it causes, exactly as
 * a browser delivers the pair. A case that names the gesture itself dispatches
 * it in place of this, so the named input is the only hand.
 */
function readerAt(offset: number): void {
  if (offset !== element.offset) {
    document
      .querySelector('.conv')
      ?.dispatchEvent(new WheelEvent('wheel', { deltaY: offset < element.offset ? -120 : 120 }));
  }
  scrolledAt(offset);
}

/**
 * Where the column is when nobody's hand moved it.
 *
 * **A machine move carries no input**, and the column must not read one as the
 * reader leaving: a layout correction, the browser's clamp, a jump the app
 * makes, or a nudge whose named gesture the test dispatches for itself. The
 * name says which side of the rule the move is on, so the call site needs no
 * apart boolean to explain it.
 */
function machineAt(offset: number): void {
  scrolledAt(offset);
}

/** A clamp with no scroll event, which is what a resize can do to the reader. */
function clamped(at: number, total = TOTAL, height = VIEWPORT): void {
  list()?.settled(at, total, height);
}

/**
 * Put a hand heard under real timers behind the faked clock's own window.
 *
 * The column reads a hand with `performance.now()`, and faking time starts
 * that clock at the fake clock's own origin - which can sit behind a stamp
 * taken under real timers, so the hand would read as recent forever and a
 * machine move after it as the reader's. Advancing past the stamp's own value
 * makes it stale whatever the two origins are. Called with `performance.now()`
 * read just before the clocks were faked.
 */
function expireHand(stampedAt: number): void {
  vi.advanceTimersByTime(stampedAt + 1000);
}

/**
 * A column on a seat with two turns, left where the landing put it.
 *
 * The list only mounts once there is something to draw, so the page has to
 * land before the reader has a place at all - and what the column does with
 * that landing is one of the things under test, so this does not touch it.
 */
async function draw(server: ReturnType<typeof stub>): Promise<void> {
  clear();
  clearObservers();
  // A list has measured its rows before a column asks it anything, so the
  // landing's own pin reads a list of a real height rather than of none.
  setMeasured(TOTAL, VIEWPORT);
  app = mount(Chat, {
    target: document.body,
    props: { slot: ORCHESTRATOR, connection: server.connection },
  });
  // The column listens on the effect that mounts it, so the page has to go out
  // after that has run.
  flushSync();
  server.page([turn('t1'), turn('t2')]);
  await settle();
  // The landing is drained before any test measures: a pass still on its way
  // would otherwise land inside the window a test is reading.
  await drained();
  expect(list(), 'the list is mounted once there are turns to draw').not.toBeNull();
}

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
});

beforeEach(() => {
  clear();
  clearObservers();
  rectReads = 0;
  // **The saved places outlive the connection**, so they outlive a test too.
  // Every case starts from no place of its own: a place is a fact about a
  // conversation, and two tests are two app runs.
  for (const which of [ORCHESTRATOR, OTHER]) {
    const seat = subjectKey({ session: which });
    places.forget(seat);
    echoes.clearSeat(seat);
  }
  // **The suite runs as a reader who asked for less motion.** The glide has
  // its own cases, which turn the query off; every other case is about where
  // the column lands and reads the one write that landing is.
  vi.stubGlobal('matchMedia', (query: string) => ({
    matches: query === '(prefers-reduced-motion: reduce)',
  }));
});

describe('whether the column follows the newest end', () => {
  it('opens at the foot of the newest page, with nobody having scrolled', async () => {
    const server = stub();
    await draw(server);

    // Nothing has touched the list here: this pin is the landing's own, and it
    // is what says the column OPENS following rather than following once the
    // reader has moved. One pass, because this frame's layout did not move the
    // height: a second look finding the same foot is a write and an event per
    // frame, which is the cost issue #1710 measured.
    expect(pinned(), 'the page landing pins the foot by itself').toEqual([PIN]);
  });

  it('lands a catch-up page over a forge-minted tail without walking it', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    // The seat's held page ends in the machinery's own row: a nudge queued
    // into a running turn, which the transcript carries on an attachment row
    // whose attachment.source_uuid names the prompt id - not a user row under
    // that id (2026-12-06's orchestrator seat). The page has no cursor, so no fill
    // follows it.
    server.page([
      {
        key: 'nudge',
        messages: [
          {
            type: 'user',
            uuid: 'forge_nudge_12_ab12cd34',
            message: { role: 'user', content: [{ type: 'text', text: 'task board: feed it' }] },
          },
        ],
      },
    ]);
    await settle();
    await drained();

    // The return's catch-up page shares no frame with the held nudge. Before
    // the target rule the walk chased that turn down the whole history, one
    // page per landing, and every landing moved the foot.
    clear();
    server.catchUp([turn('t2'), turn('t3')], 'c1');
    await settle();
    await drained();

    expect(
      server.asks.filter((before) => before !== null),
      'a forge-minted tail is no walk target, so no cursor page is asked',
    ).toEqual([]);
    // **The landing's own pin is what makes the quiet below mean something**:
    // a column that never pinned would pass a 0 === 0 compare while a real
    // regression wrote the scroll on every pass.
    expect(pinned().length, 'the catch-up landing pins the foot').toBeGreaterThan(0);
    clear();
    await settle();
    await settle();
    expect(pinned(), 'and no later pass writes the scroll again').toEqual([]);
  });

  it('pins the foot again when a frame lands below the reader', async () => {
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    server.frame();
    await settle();

    // One pass, because this frame carried no layout change: the second look
    // is for a row laid out after this update's effects ran, and its own test
    // below moves the height between the two passes to see it land.
    expect(pinned(), 'the frame is what put these here').toEqual([PIN]);
  });

  it('re-pins the foot when the observer reports a late layout', async () => {
    // **The observer owns the post-layout pass** (#1710, #1734): a row laid
    // out after this update's effects ran moves the foot a moment later, and
    // a size change is the one way the layout reports itself - so the pass is
    // the observer's, fired here as a browser fires it, rather than an rAF
    // scheduled on every frame that arrived.
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    server.frame();
    await settle();
    // The late layout, after the frame's own pin has landed: the row reported
    // its height, so the list's measurement and the element move together.
    setModel(TOTAL + 80);
    element.height = TOTAL + 80;
    resized();
    await settle();

    const grown = Math.floor(TOTAL + 80);
    expect(pinned(), 'the late layout lands one more pin, at the new foot').toEqual([
      PIN,
      { asked: grown, landed: grown - VIEWPORT },
    ]);
  });

  /**
   * A layout move that carries a following column toward the foot, short of
   * it: the content grows and the offset moves down with the rows above.
   * `shortBy` is how far past the move the new foot sits.
   */
  function layoutMovesShort(shortBy = 300): number {
    const grown = Math.floor(TOTAL + 400);
    setElement(grown, VIEWPORT);
    list()?.scrolledTo(grown - VIEWPORT - shortBy, grown, VIEWPORT);
    flushSync();
    return grown;
  }

  it('keeps the foot when a layout move carries the reader short of it, with no hand', async () => {
    // **The browser's own scroll anchoring, at an entry.** Rows above measure
    // while the page settles, the offset moves down with them, and the foot
    // moves further still - nobody touched the column, so the hold must not
    // die here and leave every later growth behind it.
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    const grown = layoutMovesShort();

    // **The move's own pass is the one under test.** The observer's pass that
    // follows it also lands the foot, so a branch that only re-armed the hold
    // would read green if this read waited for the resize.
    expect(pinned(), 'the layout move itself lands the foot').toEqual([
      { asked: grown, landed: grown - VIEWPORT },
    ]);

    clear();
    resized();
    await settle();

    expect(pinned(), 'and the observer keeps it there').toEqual([
      { asked: grown, landed: grown - VIEWPORT },
    ]);
  });

  it('does not re-land a reader whose own touch moved them short', async () => {
    // The move is the layout's, but the hand is theirs: a touch aims at
    // nothing and arms the whole gesture, so a move it could have made is the
    // reader's, not one to correct.
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    document.querySelector('.conv')?.dispatchEvent(new Event('touchstart'));
    layoutMovesShort();

    expect(pinned(), 'their own touch made the move').toEqual([]);
  });

  it('does not re-land a down-wheel that lands short of the foot', async () => {
    // A wheel down aims at the foot without touching the reader's arm, so the
    // aimed token is the only thing that can say the move was theirs.
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    document.querySelector('.conv')?.dispatchEvent(new WheelEvent('wheel', { deltaY: 120 }));
    layoutMovesShort();

    expect(pinned(), 'their own wheel made the move').toEqual([]);
  });

  it('leaves a reader inside the notch alone, where a re-land would move them', async () => {
    // **The foot's own nearness.** A landing inside `FOOT_NEAR` counts as
    // standing at the foot, so there is nothing for the re-land to correct -
    // and without its own check the branch would write the foot for a move
    // the column already treats as the end.
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    layoutMovesShort(24);

    expect(pinned(), 'inside the notch is the foot').toEqual([]);
  });

  it("holds the pin at the list's own end while the browser counts a row it has not measured", async () => {
    // **The blink while a turn is live.** A row that grows is in the browser's
    // scrollHeight at once, and the list measures it a callback later. A scroll
    // written past the measured end is read by the list as a position beyond
    // its content, and it answers by dropping the rows on screen until the
    // measurement lands - the whole conversation flickering frame after frame.
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    // The row grew in the DOM; the list has not measured it yet.
    setElement(TOTAL + 40, VIEWPORT);
    server.frame();
    await settle();

    // **The pin stops at the measured end, exactly.** The model's foot is
    // `TOTAL - VIEWPORT` plus the viewport's top padding, which jsdom reports
    // as none today, so the exact number is also what pins that premise.
    expect(pinned().length, 'the lagging pin still lands').toBeGreaterThan(0);
    for (const pin of pinned()) {
      expect(pin.asked, 'the pin holds at the end the list measured').toBe(TOTAL - VIEWPORT);
    }

    // **The budget bounds the retries, not the hold.** Frames past it, with
    // the measurement still behind, still ask the model's end and never the
    // browser's - the fallback a give-up write would be.
    for (let at = 0; at < 3; at += 1) {
      await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
      flushSync();
    }
    for (const pin of pinned()) {
      expect(pin.asked, 'the exhausted budget still holds at the measured end').toBe(
        TOTAL - VIEWPORT,
      );
    }
  });

  it('lands the foot again when the list measures what the browser already counted', async () => {
    // **No size report follows the growth.** The row's own measurement is the
    // list's, not the column's, so the deferred pin is the only thing that can
    // land the reader on the real foot - which is what makes this the retry's
    // own test.
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    setElement(TOTAL + 40, VIEWPORT);
    server.frame();
    await settle();

    const before = pinned().length;
    setModel(TOTAL + 40);
    await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
    flushSync();

    const grown = Math.floor(TOTAL + 40);
    expect(pinned().slice(before), 'the deferred pin lands on the measured end').toEqual([
      { asked: grown, landed: grown - VIEWPORT },
    ]);
  });

  it('keeps following when a fractional pin reads back below its target', async () => {
    // **The browser rounds the offset it lands on**, so a pin that holds at
    // the list's fractional model foot can read back a half pixel short of
    // it. Latching that as "the reader is not at the foot" stops the follow
    // for good while the stream keeps growing - the opposite of the fix.
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();
    quantised(0.5);

    // The browser counts a row the list has not measured, and the model foot
    // is 700.2, which lands on the half-pixel grid at 700.
    setModel(1000.2);
    setElement(TOTAL + 400, VIEWPORT);
    server.frame();
    await settle();
    // `clear` resets the stub's grid, so the second half opts in again.
    clear();
    quantised(0.5);

    server.frame();
    await settle();

    // One pin, for the model foot: a stray repin or an empty list would not
    // say the follow survived.
    const landed = pinned();
    expect(landed, 'the frame after a short read-back writes one pin').toHaveLength(1);
    expect(landed[0]?.asked, 'and it asks for the model foot').toBeCloseTo(700.2, 5);
    expect(landed[0]?.landed, 'which the browser rounds onto the grid').toBe(FOOT);
  });

  it('does not pin onto a slot the list has reserved for the newest turn but not drawn', async () => {
    // **The foot a send lands on.** An appended turn is reserved a slot at the
    // list's estimate and drawn a frame later, so for that frame the element's
    // foot runs past the content: pinning to it lands the reader on empty
    // space, and the clamp back - the row measures shorter than the estimate -
    // sweeps the window down and up again, dropping and re-creating every row
    // in the band. The pass waits for the draw; the size change the
    // measurement lands re-fires it.
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    // The list's own boxes: two turns drawn, and the arriving third reserved
    // at 300 with 60 of it drawn - the element's foot counts the reservation.
    const reserved = [
      { top: 0, height: TOTAL / 2 },
      { top: TOTAL / 2, height: TOTAL / 2 },
    ];
    measured(TOTAL + 300, [...reserved, { top: TOTAL, height: 60 }]);
    element.height = TOTAL + 300;

    server.prompt();
    await settle();

    expect(pinned(), 'the reserved slot is not a foot to pin onto').toEqual([]);

    // The measurement lands and the slot corrects to what the row drew.
    setModel(TOTAL + 60);
    measured(TOTAL + 60, [...reserved, { top: TOTAL, height: 60 }]);
    element.height = TOTAL + 60;
    resized();
    await settle();

    const drawn = Math.floor(TOTAL + 60);
    expect(pinned(), 'the corrected foot is pinned once the row is drawn').toEqual([
      { asked: drawn, landed: drawn - VIEWPORT },
    ]);
  });

  it("does not pin onto a queued prompt's held row either, which draws nothing at all", async () => {
    // The queue hold is the same reservation with nothing in it: the prompt's
    // row is retracted into the pile, so the turn stands empty at the list's
    // estimate - a row of zero drawn under a slot of a few hundred. A send
    // mid-turn is exactly this, and its shake is the same sweep.
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    const reserved = [
      { top: 0, height: TOTAL / 2 },
      { top: TOTAL / 2, height: TOTAL / 2 },
    ];
    measured(TOTAL + 300, [...reserved, { top: TOTAL, height: 0 }]);
    element.height = TOTAL + 300;

    server.prompt();
    server.queued();
    await settle();

    expect(pinned(), 'a held row is not a foot to pin onto').toEqual([]);

    // The row measures as the nothing it draws, and the foot corrects to it.
    measured(TOTAL, [...reserved, { top: TOTAL, height: 0 }]);
    element.height = TOTAL;
    resized();
    await settle();

    const foot = Math.floor(TOTAL);
    expect(pinned(), 'the corrected foot is pinned once the hold is measured').toEqual([
      { asked: foot, landed: foot - VIEWPORT },
    ]);
  });

  it('lands the reader who takes the way back while a row is still reserved', async () => {
    // **The click is the arm, and the reservation can outlast it.** The
    // way-back control unmounts the moment the follow is on, and a reserved
    // row holds the pin back before it writes - so a click that does not
    // leave the column armed makes the next pass read a reader who never
    // reached the foot, refuse, and strand them with the control gone.
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();

    // A third turn opens without arming the follow, its slot reserved and not
    // drawn - the row a send lands just before it draws.
    server.forged('forge');
    await settle();
    const reserved = [
      { top: 0, height: TOTAL / 2 },
      { top: TOTAL / 2, height: TOTAL / 2 },
    ];
    clear();
    measured(TOTAL + 300, [...reserved, { top: TOTAL, height: 60 }]);
    element.height = TOTAL + 300;

    const back = document.querySelector('button.follow');
    expect(back, 'precondition: the way back is drawn').not.toBeNull();
    back?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    await settle();
    expect(pinned(), 'the reserved row holds the pin back').toEqual([]);

    // The row draws, and the pass that can write lands the reader the click
    // asked for.
    setModel(TOTAL + 60);
    measured(TOTAL + 60, [...reserved, { top: TOTAL, height: 60 }]);
    element.height = TOTAL + 60;
    resized();
    await settle();

    const drawn = Math.floor(TOTAL + 60);
    expect(pinned(), 'the click lands once the row it waited for is drawn').toEqual([
      { asked: drawn, landed: drawn - VIEWPORT },
    ]);
    expect(element.offset, 'and the reader is at the foot').toBe(drawn - VIEWPORT);
  });

  /**
   * **A repaired stretch fills in underneath, and moves nobody.**
   *
   * A gap the client read in the seat's sequence is repaired silently: the
   * frames fold through the same path a live one does - into their turns -
   * while the reader stays where they were standing. A repair that pinned the
   * foot would drag a reader who scrolled up away from the row they were
   * reading, for frames written before they left.
   */
  it('folds a repaired stretch in without moving a parked reader', async () => {
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();
    const anchored = element.offset;

    server.repaired('said before the gap', 'and answered, too');
    await settle();

    expect(document.body.textContent ?? '', 'the repaired stretch draws its rows').toContain(
      'said before the gap',
    );
    expect(
      element.offset,
      '**and the anchor holds**: the repair lands under the reader rather than moving them',
    ).toBe(anchored);
    expect(pinned(), 'and the follow is not armed by a repair').toEqual([]);
  });

  /**
   * **A repaired frame the READER wrote is not a send.** The source on the
   * frame says whose words it carries, and a live frame with `you` arms the
   * follow - but a repaired one was written before the reader left, so the
   * arm would carry a parked reader to the foot for their own old words.
   */
  it('does not arm the follow on a repaired frame the reader wrote', async () => {
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();

    server.repaired('what is this');
    await settle();

    expect(pinned(), 'a repair is not news, whatever it carries').toEqual([]);
  });

  it('does not move a reader who has scrolled up', async () => {
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();

    server.frame();
    // **The settle is what makes this bite**: the frame draws a painted frame
    // after it arrives, and an assertion read before that draw passes for any
    // follow behaviour at all - an emptiness assertion is the one shape that
    // reads true from a frame that never landed.
    await settle();

    expect(pinned(), 'nothing that lands below them moves the column').toEqual([]);
  });

  it('does not move a parked reader for a follow an arrival armed', async () => {
    // **The pin's own rule, apart from the arm that broke it.** The column
    // cannot depend on every arm being right: a follow turned on while the
    // reader is parked is not theirs to travel on unless their own send armed
    // it. This is the change that catches a NEW arrival path arming the
    // follow - the class this fix is about.
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();
    const parked = element.offset;

    const chat = conversationsFor(server.connection).live.get(
      subjectKey({ session: ORCHESTRATOR }),
    )?.chat;
    expect(chat, 'precondition: the column holds the seat conversation').toBeDefined();
    chat?.following(true);
    await settle();
    clear();

    server.frame();
    await settle();

    expect(pinned(), 'a follow nobody at the foot armed may not move the reader').toEqual([]);
    expect(element.offset, 'the reader stays where they put themselves').toBe(parked);
  });

  it('draws the way back while the follow is on but the foot is out of reach', async () => {
    // **A follow that is not pinning is not a reader at the end.** The flag
    // can be on while the column holds position - the state the gate above
    // builds - and the control is the only way back, so it follows the pin's
    // condition rather than the flag alone.
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();

    const chat = conversationsFor(server.connection).live.get(
      subjectKey({ session: ORCHESTRATOR }),
    )?.chat;
    expect(chat, 'precondition: the column holds the seat conversation').toBeDefined();
    chat?.following(true);
    await settle();

    expect(
      document.querySelector('button.follow'),
      'the way back is drawn while nothing is pinning',
    ).not.toBeNull();
  });

  it('follows again once the reader is back at the very end', async () => {
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();

    // Back at the end: the follow re-arms, and what it does with the next
    // frame is the thing under test rather than the re-arm's own pin.
    readerAt(FOOT);
    await settle();
    clear();

    server.frame();
    await settle();

    expect(pinned(), 'the end they came back to is followed again').toEqual([PIN]);
  });

  it('does not arm the token for a write that moved nobody, so the clamp is read', async () => {
    // **The exact shape #1710's re-read measured.** A write that lands where
    // the element already is fires no event of its own - and a token armed
    // for it sits there to be eaten by the clamp event the browser fires a
    // moment later. The height bookkeeping then keeps the pre-clamp height,
    // the reader's next scroll reads as a clamp, and the frame after yanks
    // them back to the foot.
    const server = stub();
    await draw(server);
    await settle();
    // The grow, with the reader riding it to the new foot, so the bookkeeping
    // holds the taller height - which is what makes the stale read visible.
    setElement(TOTAL + 400, VIEWPORT);
    resized();
    await settle();
    readerAt(FOOT + 400);
    await settle();
    clear();

    // The correction: the browser clamps the reader to the foot the content
    // has now (no event yet), the observer's land writes the value they
    // already hold - no move, so nothing of its own comes back - and THEN
    // the clamp's own event arrives.
    setElement(TOTAL, VIEWPORT);
    clamped(FOOT);
    resized();
    list()?.scrolledTo(FOOT, TOTAL, VIEWPORT);
    flushSync();

    // The reader leaves the foot: on a correct read of the clamp they are the
    // one moving, and the follow lets them go.
    readerAt(FOOT - 100);
    await settle();
    clear();

    server.frame();
    await settle();

    expect(pinned(), 'the token ate the clamp, and the follow yanked them back').toEqual([]);
  });

  it("keeps the reach ask the landing's own echo carried", async () => {
    // **A consumed echo is still an event the ask rides**, and this is the
    // silent loss the delta restored: a history shorter than a screen and a
    // half, whose landing PIN moves the reader (0 to the clamped 200) so the
    // stub delivers an echo at all - and 200 is inside REACH, which is where
    // the base app asked for the turns above from.
    const server = stub();
    clear();
    clearObservers();
    setMeasured(500, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    // A cursor: there IS something above this page to ask for.
    server.page([turn('t1')], ORCHESTRATOR, 'older');
    await settle();

    // The mount's own first load asks with no cursor; the ask under test is
    // the one from the page's own cursor, and it is the echo's.
    expect(
      server.asks.filter((before) => before !== null),
      'the landing echo did not ask for the turns above it',
    ).toEqual(['older']);
  });

  it('skips the layout read for the event its own pin wrote', async () => {
    // **#1710's actual property, guarded hermetically.** jsdom measures no
    // layout, but the stub's element counts what the column READ - and the
    // echo's whole saving is the read it does not make. The token-disabling
    // simplification arms the foot ASKED for, which `scrollTop` can never
    // equal, so no event matches it again: the echo reads the layout back and
    // this counts it.
    const server = stub();
    await draw(server);
    await settle();
    clear();

    // The content grows under a reader at the foot and the frame's pin rides
    // them down: the write moved, so its echo is on the way. The list's
    // measurement is the row's own report, so it moves with the element.
    setModel(TOTAL + 80);
    setElement(TOTAL + 80, VIEWPORT);
    server.frame();
    flushSync();
    const before = layout.reads;
    await settle();

    // The frame's own pass reads the height once - the pin's land; the
    // post-layout look is the observer's now (#1734) - and the echo reads it
    // none. Were the echo read, this would count two.
    expect(layout.reads - before, 'a read the frame did not owe').toBe(1);
  });

  it('follows again when a parked reader comes back inside the notch', async () => {
    // **The notch is the follow's boundary, not the exact end** (the rule the
    // book states): a reader who comes back within 48px of the bottom is at
    // the latest as far as the column's own gate is concerned, so the follow
    // comes back with them and the next append lands.
    const server = stub();
    await draw(server);
    // The park is nobody's gesture; the wheel below is the only hand, or the
    // notch could re-arm on this setup's own up-wheel.
    machineAt(0);
    await settle();
    clear();

    // Four pixels short, on the reader's own down-wheel: inside the notch.
    document.querySelector('.conv')?.dispatchEvent(new WheelEvent('wheel', { deltaY: 120 }));
    machineAt(FOOT - 4);
    await settle();

    expect(following(server), 'the notch resumed the follow').toBe(true);
    expect(document.querySelector('button.follow'), 'the circle goes with it').toBeNull();
    expect(element.offset, 'and the column holds the foot').toBe(FOOT);
  });

  it('leaves a parked reader past the notch alone', async () => {
    // The control: the same return, sixty pixels short, is a reader reading.
    const server = stub();
    await draw(server);
    // The park is nobody's gesture; the return below is the reader's own.
    machineAt(0);
    await settle();
    clear();

    readerAt(FOOT - 60);
    server.frame();
    await settle();

    expect(pinned(), 'past the notch the reader is reading').toEqual([]);
    expect(following(server), 'and the follow stays off').toBe(false);
  });

  it('does not re-arm on a machine move that lands inside the notch', async () => {
    // **The notch re-arm is the READER's, not the layout's.** A correction
    // that happens to land inside the notch leaves the column standing at the
    // foot (`footHeld`), and that must not turn a parked reader into a
    // follower: there is no returning hand behind it.
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();

    // No wheel, no touch, no key: the column itself moved. **The hand that
    // parked the reader has to be stale for that to be true** - the window is
    // a time, not a one-shot - so the clock steps past it before the move.
    const parked = performance.now();
    vi.useFakeTimers();
    try {
      expireHand(parked);
      list()?.scrolledTo(FOOT - 20, TOTAL, VIEWPORT);
      flushSync();
    } finally {
      vi.useRealTimers();
    }
    await settle();

    expect(following(server), 'a layout move does not re-arm the follow').toBe(false);
    expect(pinned(), 'and nothing lands the foot').toEqual([]);
  });

  it('leaves a reader who just scrolled away alone, for the frame in their own breath', async () => {
    // **The disarm is a decision, and it publishes at once.** The reader's
    // scroll away and the frame land in ONE task, with no paint between them;
    // a follow decision deferred to a painted frame would let the frame's own
    // draw read the side before it - the reader back at the foot they just
    // left, pinned by whatever arrived. This is the shape that keeps
    // `following()` on the at-once side of the split.
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    readerAt(FOOT - 120);
    server.frame();
    await settle();

    expect(pinned(), 'the reader who just scrolled away stays where they put themselves').toEqual(
      [],
    );
  });

  it('does not disarm on a move too small for a reader, with no input behind it', async () => {
    // **The drift's own arm.** A re-measure nudges the scroll by a couple of
    // pixels with no reader behind it, and judging that as the reader turned
    // the follow off - every growth after that left them further behind.
    const server = stub();
    await draw(server);
    // The setup parks the column without a hand, so the nudge below stands
    // alone: this case is about a move with no input behind it at all.
    machineAt(FOOT);
    await settle();
    clear();

    machineAt(FOOT - 2);
    server.frame();
    await settle();

    expect(pinned(), 'a couple of pixels is not a reader moving').toEqual([PIN]);
  });

  it('does not disarm on a layout move past the slack, with no input behind it', async () => {
    // **The phone's own event.** A row above corrects itself a pixel longer
    // while the column's correction carries a following reader 60px up - past
    // `DISARM_SLACK` - and no hand is behind the move. The disarm read the
    // distance as the reader's and switched the follow off, parking them just
    // above the foot: the way back drawn over a column that never left the
    // end, the state the phone showed (#2970). The reported hand-off flows
    // held in those runs; this is the no-hand layout move they carry, which
    // is why the witness is shaped like this rather than like a doctored
    // hand-off.
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    setElement(TOTAL + 1, VIEWPORT);
    machineAt(FOOT - 60);
    server.frame();
    await settle();

    expect(following(server), 'a layout move past the slack switched the follow off').toBe(true);
    expect(
      document.querySelector('button.follow'),
      'a layout move past the slack parked a following reader',
    ).toBeNull();
    expect(pinned().at(-1)?.landed, 'the column did not carry the reader back').toBe(
      TOTAL - VIEWPORT,
    );
  });

  it('lands the foot when a layout carries an aiming reader up from it', async () => {
    // **The aim does not explain a move away from the end.** A reader's
    // down-wheel is heard, and before their own scroll lands the layout
    // carries them 60px UP - the one direction their gesture cannot have
    // moved them. Skipping the layout's re-land for every aimed event parked
    // them there, the way back drawn and nothing pinned: #2970's symptom with
    // the follow flag still on.
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    document.querySelector('.conv')?.dispatchEvent(new WheelEvent('wheel', { deltaY: 120 }));
    setElement(TOTAL + 1, VIEWPORT);
    list()?.scrolledTo(FOOT - 60, TOTAL + 1, VIEWPORT);
    flushSync();
    server.frame();
    await settle();

    expect(following(server), 'the aim switched the follow off').toBe(true);
    expect(document.querySelector('button.follow'), 'the aim parked the column').toBeNull();
    expect(pinned().at(-1)?.landed, 'the layout move did not carry the reader back').toBe(
      Math.floor(TOTAL + 1) - VIEWPORT,
    );
  });

  it('reads the column taking room as a layout move too', async () => {
    // **The room is part of the layout.** The composer takes 60px back under
    // a following reader and the column corrects 60px up with no hand; the
    // content height never moved, so a gate watching only the height would
    // read the move as the reader's and switch the follow off.
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    setElement(TOTAL, VIEWPORT - 60);
    list()?.scrolledTo(FOOT - 60, TOTAL, VIEWPORT - 60);
    flushSync();
    server.frame();
    await settle();

    expect(following(server), 'the room change switched the follow off').toBe(true);
    expect(pinned().at(-1)?.landed, 'the column did not land the foot the room left').toBe(
      Math.floor(TOTAL) - (VIEWPORT - 60),
    );
  });

  it('keeps a following column its own layout already left short', async () => {
    // **The gate the arm cannot cover.** The follow is on while the column
    // sits above the foot - the aimed down-wheel landed short, or a no-hand
    // move left the reader there with `wasFoot` false - so the arm has no
    // foot to land; only the disarm's own layout test keeps the follow on
    // when the next correction moves them again with no hand. The old slack
    // read the distance as theirs and switched it off.
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    // The follow armed with the column away from the foot: the state a down
    // gesture aimed at the foot leaves when its landing lands short.
    machineAt(FOOT - 100);
    await settle();
    const chat = conversationsFor(server.connection).live.get(
      subjectKey({ session: ORCHESTRATOR }),
    )?.chat;
    expect(chat, 'precondition: the column holds the seat conversation').toBeDefined();
    chat?.following(true);
    await settle();
    expect(following(server), 'precondition: the follow is on').toBe(true);
    expect(element.offset, 'precondition: the column is above the foot').toBeLessThan(FOOT);
    clear();

    // A correction carries them 60px further up, with no hand.
    setElement(TOTAL + 1, VIEWPORT);
    machineAt(FOOT - 160);
    await settle();

    expect(following(server), 'a layout move switched the follow off').toBe(true);
  });

  it('re-arms when a wheel was heard and the clamp lands at the foot carrying a shrink', async () => {
    // **The tokened half.** A wheel-up is heard, then the browser clamps the
    // reader DOWN to the foot the content has after a shrink - the event
    // carries the shrink and the offset FELL, so the direction reads away and
    // the token is the only thing that makes the event theirs. (The old shape
    // this test used to dispatch read as a return; the down-scroll return has
    // its own pin below.)
    const server = stub();
    await draw(server);
    readerAt(FOOT - 100);
    await settle();
    clear();

    document.querySelector('.conv')?.dispatchEvent(new WheelEvent('wheel', { deltaY: -120 }));
    const shrunk = TOTAL - 120;
    setElement(shrunk, VIEWPORT);
    const foot = Math.floor(shrunk) - VIEWPORT;
    list()?.scrolledTo(foot, shrunk, VIEWPORT);
    flushSync();
    clear();

    server.frame();
    await settle();

    expect(pinned(), 'the tokened clamp re-armed the follow').toEqual([
      { asked: Math.floor(shrunk), landed: foot },
    ]);
  });

  it('re-arms when the reader comes back DOWN to the foot in a shrinking event', async () => {
    // **the maintainer's gesture verbatim** (2026-10-11): "I scroll up and come back
    // down... the arrow does not go until I press it". A down-scroll arms no
    // up-capable token - wheel-up, ArrowUp, PageUp, Home and shift-space are
    // what do - so the return is read from the event's own direction: it
    // moved the reader toward the foot. Without this the fix covered only
    // the clamp shape and their own gesture still stuck the arrow.
    const server = stub();
    await draw(server);
    machineAt(0);
    await settle();
    clear();

    // The return, landing at the foot in an event that carries a shrink - a
    // row settling to its drawn height as the scroll lands.
    const shrunk = TOTAL - 120;
    setElement(shrunk, VIEWPORT);
    const foot = Math.floor(shrunk) - VIEWPORT;
    list()?.scrolledTo(foot, shrunk, VIEWPORT);
    flushSync();
    clear();

    server.frame();
    await settle();

    expect(pinned(), 'the down-return re-armed the follow over the shrink').toEqual([
      { asked: Math.floor(shrunk), landed: foot },
    ]);
  });

  it('keeps an untokened shrink away from the foot from moving the follow', async () => {
    // **The clamp guard's other half, and the control for both tests above.**
    // A shrink nobody made with the reader short of the foot: nothing moves
    // either way. Re-arming there would carry a reader back down with
    // whatever arrived, which is the mistake the shrink skip exists for.
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();

    const shrunk = TOTAL - 120;
    setElement(shrunk, VIEWPORT);
    // A hundred short of the foot: past the 48px notch, which is where a
    // reader is reading rather than standing at the latest.
    list()?.scrolledTo(Math.floor(shrunk) - VIEWPORT - 100, shrunk, VIEWPORT);
    flushSync();
    clear();

    server.frame();
    await settle();

    expect(pinned(), 'nothing moved').toEqual([]);
  });

  it("disarms on the reader's own move at any distance", async () => {
    // The other half of the rule: when the reader's own wheel was just heard,
    // even a two-pixel move is theirs, and the follow lets them go.
    const server = stub();
    await draw(server);
    // The wheel below is the hand; the reader model adds none, or the test
    // would pass with the wheel listener deleted.
    machineAt(FOOT);
    await settle();
    clear();

    document.querySelector('.conv')?.dispatchEvent(new WheelEvent('wheel', { deltaY: -120 }));
    machineAt(FOOT - 2);
    server.frame();
    await settle();

    expect(pinned(), 'their own wheel moved them, at any distance').toEqual([]);
  });

  it('does not arm on a wheel that can only move the reader down', async () => {
    // **A gesture that cannot move the reader up cannot have moved them up.**
    // A wheel-down at the foot scrolls nothing, and arming on it would excuse
    // the next adjuster write as the reader's - the drift in a narrower window.
    const server = stub();
    await draw(server);
    machineAt(FOOT);
    await settle();
    clear();

    document.querySelector('.conv')?.dispatchEvent(new WheelEvent('wheel', { deltaY: 120 }));
    machineAt(FOOT - 2);
    server.frame();
    await settle();

    expect(pinned(), 'a wheel-down did not move them').toEqual([PIN]);
  });

  it('hears the press that starts a scrollbar drag', async () => {
    // **The gesture the wheel, touch and keys cannot name.** A scrollbar drag
    // fires none of them, so its moves were read only past `DISARM_SLACK`
    // above the pin's landing - and while the follow is on, the pin re-writes
    // the foot on every arriving update, so a slow drag has to out-run the pin
    // before the disarm can land (the maintainer, 2026-10-16: "I have to make an effort
    // to actually move it up, and it is still fighting me"). The press that
    // starts the drag lands on the pane's own box - the scrollbar is not a row
    // - so it is heard where the drag begins.
    //
    // **The stub stands in for the geometry the browser computes.** The pane
    // is given a width and the press a `clientX` past it, in the scrollbar's
    // strip; jsdom reports `offsetX` as `clientX`, so the values carry what a
    // browser measures - on the live seat with real input, the bar reads 854
    // against 850 in Chromium and 934 against 930 in WebKit. What the stub
    // cannot model is the fall-through below (its rows hang directly off the
    // pane, with no `pointer-events` state), so that case is the one the two
    // clauses divide on.
    const server = stub();
    await draw(server);
    // The press below is the hand; the reader model adds none, or the test
    // would pass with the pointerdown listener deleted.
    machineAt(FOOT);
    await settle();
    clear();

    element.width = 400;
    const pane = document.querySelector('.conv');
    pane?.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, clientX: 500 }));
    machineAt(FOOT - 2);
    server.frame();
    await settle();

    expect(pinned(), 'their own hand on the scrollbar moved them').toEqual([]);
  });

  it('does not arm on a press that lands on a row', async () => {
    // The control for the press above: a click inside the conversation is not
    // a hand on the scrollbar, and a click that shifts the layout by a couple
    // of pixels is the adjuster the slack exists for. Its offset is in the
    // content box, so the target clause is the one that has to refuse it.
    const server = stub();
    await draw(server);
    machineAt(FOOT);
    await settle();
    clear();

    element.width = 400;
    const row = document.querySelector('.conv .turn');
    row?.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, clientX: 500 }));
    machineAt(FOOT - 2);
    server.frame();
    await settle();

    expect(pinned(), 'a press on a row is not a scrollbar press').toEqual([PIN]);
  });

  it('does not arm on a press inside the content box while the list is scrolling', async () => {
    // **Virtua's `pointer-events: none` window.** While the list is scrolling
    // it takes the content out of hit-testing for 150ms after the last scroll,
    // so a press on a ROW then arrives with the PANE as its target - measured
    // in Chromium (offset 200 against a clientWidth of 850) - and the offset
    // is the only thing that tells it from a hand on the bar. Without the
    // clause the click arms the token, and a nudge the slack exists to absorb
    // turns the follow off for a reader who never touched the bar.
    const server = stub();
    await draw(server);
    machineAt(FOOT);
    await settle();
    clear();

    element.width = 400;
    const pane = document.querySelector('.conv');
    pane?.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, clientX: 300 }));
    machineAt(FOOT - 2);
    server.frame();
    await settle();

    expect(pinned(), 'a fall-through press is not a bar press').toEqual([PIN]);
  });

  it('holds a pressed scrollbar past the token window, until the release', async () => {
    // **The press-then-pause drag.** A reader who presses the thumb, aims for
    // a second and only then drags gets nothing from a 250ms token, and a drag
    // fires no second pointerdown to re-arm - measured in both engines, where
    // a real drag delivers pointerdown and pointerup and NO moves between
    // them. So the press holds until the release does.
    const server = stub();
    await draw(server);
    machineAt(FOOT);
    await settle();
    clear();

    vi.useFakeTimers();
    try {
      element.width = 400;
      const pane = document.querySelector('.conv');
      pane?.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, clientX: 500 }));
      // Past the window the press armed on its own.
      vi.advanceTimersByTime(300);

      machineAt(FOOT - 2);
      // A size change is the observer's pass, which is where a pin runs when
      // the follow is still on: with the press held, the disarm above means
      // there is none to run.
      resized();
      flushSync();

      expect(pinned(), 'a held press is the reader, however long it waits').toEqual([]);

      // The release gives the hand back: with the follow on again (the reader
      // pressing the way-back, which is how they return), the same move is the
      // nudge the slack exists for and the follow takes them down again.
      window.dispatchEvent(new MouseEvent('pointerup'));
      const back = document.querySelector('button.follow');
      back?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
      flushSync();
      clear();

      machineAt(FOOT - 2);
      resized();
      flushSync();

      expect(pinned(), 'and a released bar is not a hand').toEqual([PIN]);
    } finally {
      vi.useRealTimers();
    }
  });

  it('gives the hand back when the window is lost with no release', async () => {
    // **The press let go outside the app.** A pointerup released over another
    // window belongs to that window, so nothing arrives here - and a hold left
    // standing makes every later nudge the reader's for the life of the seat:
    // it turns the slack off and lets a clamp carry a parked reader back to
    // the foot. The token this replaced self-healed in 250ms; the hold cannot,
    // so every exit clears it - the release, the window going, the attachment
    // ending, the seat changing.
    const server = stub();
    await draw(server);
    machineAt(FOOT);
    await settle();
    clear();

    vi.useFakeTimers();
    try {
      element.width = 400;
      const pane = document.querySelector('.conv');
      pane?.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, clientX: 500 }));
      vi.advanceTimersByTime(300);

      // Lost with no pointerup, as a release over another app is.
      window.dispatchEvent(new Event('blur'));

      machineAt(FOOT - 2);
      resized();
      flushSync();

      expect(pinned(), 'a lost window is not a hand').toEqual([PIN]);
    } finally {
      vi.useRealTimers();
    }
  });

  it('does not carry a hold across a list that unmounted mid-press', async () => {
    // **The list goes while the hand is down.** An occupant swap empties the
    // conversation, so the pane - and with it the window listeners - tears
    // down under the press, and the release that would have cleared the hold
    // lands after they are gone. The component instance survives, so the flag
    // is still standing when the new occupant's list comes back: every later
    // nudge reads as the reader's, the slack stops protecting them and a clamp
    // carries them to the foot.
    const server = stub();
    await draw(server);
    machineAt(FOOT);
    await settle();
    clear();

    vi.useFakeTimers();
    try {
      element.width = 400;
      const pane = document.querySelector('.conv');
      pane?.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, clientX: 500 }));
      vi.advanceTimersByTime(300);

      // The swap: the held turns go, the list unmounts with the hold set, and
      // the release arrives where no listener is left to hear it.
      server.replaced();
      await vi.advanceTimersByTimeAsync(0);
      flushSync();
      window.dispatchEvent(new MouseEvent('pointerup'));

      // The new occupant's own page, and the list with it. Its landing gets
      // its painted frames before the records are cleared, or the landing's
      // own pin would land among the ones under test.
      server.page([turn('t1'), turn('t2')]);
      await vi.advanceTimersByTimeAsync(120);
      flushSync();
      clear();

      machineAt(FOOT - 2);
      flushSync();

      // The disarm is the thing the stuck hold would cause, and the way-back
      // button is the disarm's own mark: with the hold cleared, the move is
      // the nudge the slack absorbs and the follow stays on. (The pin itself
      // is not the assertion here: a remount leaves the harness's stale
      // observer firing beside the new one, so a count would read two.)
      expect(
        document.querySelector('button.follow'),
        'a handle lost with the pane is not a hand',
      ).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("disarms on the reader's own key at any distance", async () => {
    // The keys are the vocabulary the view this client replaced used: the
    // ones that scroll the column up are the ones that may let the follow go.
    const server = stub();
    await draw(server);
    // The key below is the hand; the reader model adds none, or the test
    // would pass with the keydown listener deleted.
    machineAt(FOOT);
    await settle();
    clear();

    document
      .querySelector('.conv')
      ?.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowUp' }));
    // The key is the hand; the reader model adds none.
    machineAt(FOOT - 2);
    server.frame();
    await settle();

    expect(pinned(), 'their own key moved them, at any distance').toEqual([]);
  });

  it('does not arm on a key that cannot scroll the column up', async () => {
    const server = stub();
    await draw(server);
    machineAt(FOOT);
    await settle();
    clear();

    document.querySelector('.conv')?.dispatchEvent(new KeyboardEvent('keydown', { key: 'a' }));
    machineAt(FOOT - 2);
    server.frame();
    await settle();

    expect(pinned(), 'a letter key was not a scroll').toEqual([PIN]);
  });

  it('does not arm on a space without shift, which scrolls the column down', async () => {
    // The down-key class the narrowing exists for: a plain space pages the
    // column toward the end, so it cannot have moved the reader up.
    const server = stub();
    await draw(server);
    machineAt(FOOT);
    await settle();
    clear();

    document.querySelector('.conv')?.dispatchEvent(new KeyboardEvent('keydown', { key: ' ' }));
    machineAt(FOOT - 2);
    server.frame();
    await settle();

    expect(pinned(), 'a plain space was not the reader moving up').toEqual([PIN]);
  });

  it('disarms on shift-space, the key that scrolls the column up', async () => {
    const server = stub();
    await draw(server);
    // The key below is the hand; the reader model adds none.
    machineAt(FOOT);
    await settle();
    clear();

    document
      .querySelector('.conv')
      ?.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', shiftKey: true }));
    // The key is the hand; the reader model adds none.
    machineAt(FOOT - 2);
    server.frame();
    await settle();

    expect(pinned(), 'shift-space scrolled them up, at any distance').toEqual([]);
  });

  it("disarms on the reader's own touch at any distance", async () => {
    // Touch arms whole - a touch carries no direction - and Android is the
    // other half of this client.
    const server = stub();
    await draw(server);
    // The touch below is the hand; the reader model adds none, or the touch
    // listener could be deleted with this green.
    machineAt(FOOT);
    await settle();
    clear();

    document.querySelector('.conv')?.dispatchEvent(new Event('touchstart'));
    // The touch is the hand; the reader model adds none.
    machineAt(FOOT - 2);
    server.frame();
    await settle();

    expect(pinned(), 'their own touch moved them, at any distance').toEqual([]);
  });

  it('disarms on a moving touch too', async () => {
    const server = stub();
    await draw(server);
    // The moving touch below is the hand; the reader model adds none.
    machineAt(FOOT);
    await settle();
    clear();

    document.querySelector('.conv')?.dispatchEvent(new Event('touchmove'));
    // The moving touch is the hand; the reader model adds none.
    machineAt(FOOT - 2);
    server.frame();
    await settle();

    expect(pinned(), 'a moving touch is still their hand').toEqual([]);
  });

  it('disarms just past the notch', async () => {
    // The boundary the slack draws: inside it a move is not the reader's.
    const server = stub();
    await draw(server);
    machineAt(FOOT);
    await settle();
    clear();

    // A move past the slack with no hand is the slot's own boundary: a wheel
    // would replace the slack with a disarm at any distance.
    machineAt(FOOT - 49);
    server.frame();
    await settle();

    expect(pinned(), "past the notch the move is the reader's").toEqual([]);
  });

  it('keeps following at exactly the notch', async () => {
    // The other edge of the same boundary: 48 is inside it, so a flip at the
    // comparison now dies here.
    const server = stub();
    await draw(server);
    machineAt(FOOT);
    await settle();
    clear();

    // The move is the layout's: a hand's own 48px would be a reader parking.
    machineAt(FOOT - 48);
    server.frame();
    await settle();

    expect(pinned(), 'the notch is a distance a move must exceed').toEqual([PIN]);
  });

  it('keeps the input window open across its own events', async () => {
    // The window is a time, not a one-shot the first event spends: an event
    // of the same gesture that is not the move does not take it away.
    const server = stub();
    await draw(server);
    // The wheel below is the hand; the reader model adds none.
    machineAt(FOOT);
    await settle();
    clear();

    document.querySelector('.conv')?.dispatchEvent(new WheelEvent('wheel', { deltaY: -120 }));
    // An event of the same gesture that lands on the pin rather than moving.
    list()?.scrolledTo(FOOT, TOTAL, VIEWPORT);
    flushSync();
    machineAt(FOOT - 2);
    server.frame();
    await settle();

    expect(pinned(), 'the window held across the gesture, not for one event').toEqual([]);
  });

  it('keeps the token through an event that reads it without disarming', async () => {
    // A second place a token could be spent: the read in the disarm arm
    // itself. This event sits at the pin while the content below it has
    // grown, so it reads the token and does not disarm - and the move after
    // it still must.
    const server = stub();
    await draw(server);
    // The wheel below is the hand; the reader model adds none.
    machineAt(FOOT);
    await settle();
    clear();

    document.querySelector('.conv')?.dispatchEvent(new WheelEvent('wheel', { deltaY: -120 }));
    setElement(TOTAL + 200, VIEWPORT);
    list()?.scrolledTo(FOOT, TOTAL + 200, VIEWPORT);
    flushSync();
    machineAt(FOOT - 2);
    server.frame();
    await settle();

    expect(pinned(), 'the token survived the read that did not disarm').toEqual([]);
  });

  it('opens at the foot after the seat changes under a scrolled-up reader', async () => {
    const seat = writable(ORCHESTRATOR);
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Seats, {
      target: document.body,
      props: { seat, connection: server.connection },
    });
    flushSync();
    server.page([turn('t1'), turn('t2')]);
    await settle();

    // The reader scrolls up on the seat they are on, so the column's own last
    // placement is in that seat's offsets.
    readerAt(0);
    await settle();
    clear();

    // The seat changes under the same column, and the page of the new one
    // lands: the follow owes that seat an opening at its own foot.
    seat.set(OTHER);
    flushSync();
    expect(list(), 'the handle goes with the list the column left').toBeNull();
    server.page([turn('o1'), turn('o2')], OTHER);
    await settle();

    expect(pinned(), 'the new conversation opens at its foot').toEqual([PIN]);
  });

  it('lands a kept seat at its foot after the reader parked on another', async () => {
    // **Each seat mounts its own list, so the entry's own arm is what puts
    // the reader at the foot.** Visited seats are kept, and a switch back
    // mounts a fresh list for the returning seat - a reader parked on the
    // seat they are leaving would otherwise open the kept conversation at the
    // new element's start.
    const seat = writable(ORCHESTRATOR);
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Seats, {
      target: document.body,
      props: { seat, connection: server.connection },
    });
    flushSync();
    server.page([turn('t1'), turn('t2')]);
    await settle();

    // Visit the other seat and let its page land, then park on it. The offset
    // has to MOVE for the reader's place to be read: the switch left it at 0.
    seat.set(OTHER);
    flushSync();
    server.page([turn('o1'), turn('o2')], OTHER);
    await settle();
    readerAt(100);
    await settle();
    clear();

    // Back to the first, whose conversation is kept and whose list is the one
    // already mounted.
    seat.set(ORCHESTRATOR);
    flushSync();
    await settle();

    expect(pinned(), 'the kept seat opens at its foot').toEqual([PIN]);
    expect(element.offset, 'and the reader is there').toBe(FOOT);
  });

  it('opens a kept conversation at the element foot when the model lags on the way back', async () => {
    // **The entry's own lag.** A kept conversation's rows are already in the
    // element, and the list measures them a pass later - so on the way back
    // the element's scrollHeight runs ahead of the model's size. A first pin
    // that holds at the model lands the reader near the top of the
    // conversation and then follows the growth down in view: "it starts
    // somewhere up and then it scrolls down to the bottom". An open PLACES
    // its reader rather than following a foot that moved, so the first pin
    // must write the element's own foot, not the model's short one.
    const seat = writable(ORCHESTRATOR);
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Seats, {
      target: document.body,
      props: { seat, connection: server.connection },
    });
    flushSync();
    server.page([turn('t1'), turn('t2')]);
    await settle();
    readerAt(FOOT);
    await settle();
    clear();

    seat.set(OTHER);
    flushSync();
    server.page([turn('o1'), turn('o2')], OTHER);
    await settle();
    clear();

    // The way back: the element counts the kept conversation's rows before
    // the list has measured them.
    setElement(TOTAL + 2000, VIEWPORT);
    seat.set(ORCHESTRATOR);
    flushSync();
    await settle();

    const grown = Math.floor(TOTAL + 2000);
    expect(pinned(), "the entry places the reader at the element's foot").toEqual([
      { asked: grown, landed: grown - VIEWPORT },
    ]);
    expect(element.offset, 'and the reader is there, not near the top').toBe(grown - VIEWPORT);
  });

  it('keeps placing a switch entry on the pass after it, while the model still lags', async () => {
    // **The settle is more than one pass.** A kept conversation's rows are in
    // the element while the list measures them a pass later, so the pin after
    // the entry must write the element's foot again rather than hold at the
    // model's short one and walk the reader down as the measurement lands.
    // The entry tests above see only the first pin, which the fresh mount's
    // own clear already explains; this is the pass after it.
    const seat = writable(ORCHESTRATOR);
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Seats, {
      target: document.body,
      props: { seat, connection: server.connection },
    });
    flushSync();
    server.page([turn('t1'), turn('t2')]);
    await settle();
    readerAt(FOOT);
    await settle();
    clear();

    seat.set(OTHER);
    flushSync();
    server.page([turn('o1'), turn('o2')], OTHER);
    await settle();
    clear();

    // The way back: the element counts the kept conversation's rows before
    // the list has measured them.
    setElement(TOTAL + 2000, VIEWPORT);
    seat.set(ORCHESTRATOR);
    flushSync();
    await settle();
    clear();

    // One more frame, which moves neither measured size: what lands now can
    // only be the settle re-measuring the same lagging model.
    server.frame();
    await settle();

    const grown = Math.floor(TOTAL + 2000);
    expect(pinned(), "the settle places the reader at the element's foot again").toEqual([
      { asked: grown, landed: grown - VIEWPORT },
    ]);
    expect(element.offset, 'and the reader never left it').toBe(grown - VIEWPORT);
  });

  it('never pulls the reader back to the model after an entry placed past it', async () => {
    // **The hold is a ceiling on a forward write, not a drag.** An entry
    // places at the element's foot while the model still lags, and rows
    // arriving below grow the element further. Holding at the model's short
    // foot would pull the reader up and then glide them back down as it
    // measured - the entry walk again, one pass later.
    const seat = writable(ORCHESTRATOR);
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Seats, {
      target: document.body,
      props: { seat, connection: server.connection },
    });
    flushSync();
    server.page([turn('t1'), turn('t2')]);
    await settle();
    readerAt(FOOT);
    await settle();
    clear();

    seat.set(OTHER);
    flushSync();
    server.page([turn('o1'), turn('o2')], OTHER);
    await settle();
    clear();

    // The model is AHEAD at the entry, which is what settles the mount and
    // makes the column a follower from here on.
    setModel(TOTAL + 3000);
    setElement(TOTAL + 2000, VIEWPORT);
    seat.set(ORCHESTRATOR);
    flushSync();
    await settle();
    const placedAt = Math.floor(TOTAL + 2000) - VIEWPORT;
    expect(element.offset, 'precondition: the entry placed the reader').toBe(placedAt);
    clear();

    // The model then measures a shorter end than the element already holds -
    // the lag the hold is for. The reader is past the model's foot and stays.
    setModel(TOTAL);
    server.frame();
    await settle();

    expect(
      pinned().filter((pin) => pin.landed < placedAt),
      'the hold did not pull the reader up to the model',
    ).toEqual([]);
    expect(element.offset, 'and the reader stayed where the entry placed them').toBe(placedAt);
  });

  it('places a first-ever entry at the foot instead of gliding down to it', async () => {
    // **An empty column is not a settled one.** On the mount's first pass the
    // element and the list both read zero, so "the model reached the
    // element's end" was trivially true and the first content frame took the
    // follow glide - a conversation opened for the first time travelled from
    // the top of the column down to its foot.
    vi.stubGlobal('matchMedia', () => ({ matches: false }));
    const server = stub();
    clear();
    clearObservers();
    // A live empty column, not an absent one: the element cannot report less
    // than its own height, so "nothing to scroll" is `max === 0`.
    setMeasured(VIEWPORT, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.session('s1');
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    layOut(40);

    // The rows draw before the list has measured them.
    setElement(TOTAL, VIEWPORT);
    server.frame();
    await settle();

    // Under the old condition the empty pass settled, so this pass held at the
    // model's foot and left the reader at the top of the column.
    expect(element.offset, 'the first entry placed the reader at the foot').toBe(FOOT);

    // And the list catching up ends the settle without moving them.
    setModel(TOTAL);
    server.frame();
    await settle();
    expect(element.offset, 'and the settle kept them at the foot').toBe(FOOT);
  });

  it('opens a plain new conversation at the foot for a parked reader', async () => {
    // **A plain swap unmounts the list, and what mounts opens following.**
    // The rows are new and the reader has no place in them, so the column
    // lands at the foot - the list's own attach is the only thing that says a
    // fresh viewport is at its start rather than wherever the old one was
    // left.
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();

    server.replaced();
    await settle();
    clear();

    server.page([turn('n1'), turn('n2')]);
    await settle();

    expect(pinned(), 'the new conversation opens at its foot').toEqual([PIN]);
  });

  it('goes back to the place a seat was left at when the reader switches to it', async () => {
    // **A saved place belongs to the conversation, not to the visit.** A
    // reader who parks on a seat and moves to another one comes back to the
    // row they left, the way the view this client replaced did with its
    // per-session `auto_scroll`.
    const seat = writable(ORCHESTRATOR);
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Seats, {
      target: document.body,
      props: { seat, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2')]);
    await settle();
    layOut(40);

    // The reader scrolls up on the seat they are on, then leaves it.
    readerAt(50);
    await settle();
    expect(element.offset, 'precondition: the reader parked').toBe(50);
    clear();

    seat.set(OTHER);
    flushSync();
    server.page([turn('o1'), turn('o2')], OTHER);
    await settle();
    clear();

    // And comes back: the kept conversation opens at the row they left. The
    // rows this seat's conversation draws are new elements, and jsdom lays
    // nothing out.
    seat.set(ORCHESTRATOR);
    flushSync();
    layOut(40);
    await settle();
    await settle();

    expect(list(), 'the kept conversation is drawn again').not.toBeNull();
    expect(element.offset, 'the switch back reopened the place the seat was left at').toBe(50);
    expect(
      pinned().filter((pin) => pin.landed === Math.floor(TOTAL) - VIEWPORT),
      'a restored place is not a foot to pin',
    ).toEqual([]);

    // **And a seat left AT its foot still re-pins on the way back.** This leg
    // is that path's own regression guard: the returning seat mounts its own
    // list open following, and the arriving record's publish is what runs the
    // pass that pins its foot.
    await settle();
    clear();
    readerAt(FOOT);
    await settle();
    clear();

    seat.set(OTHER);
    flushSync();
    await settle();
    readerAt(0);
    await settle();
    clear();

    seat.set(ORCHESTRATOR);
    flushSync();
    await settle();

    expect(pinned(), 'a return to a seat left at its foot lands there too').toEqual([PIN]);
  });

  it('stands the scroll handler aside while a return is placing its reader', async () => {
    // **A return's own scroll events are not the reader's.** The returning
    // seat's fresh list reports its position before its rows measure - and a
    // short element reads as the foot. Without the guard the handler re-arms
    // the follow over the place being restored and deletes it before the
    // restore's first frame runs, so the reader lands at the foot instead of
    // the row they left.
    const seat = writable(ORCHESTRATOR);
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Seats, {
      target: document.body,
      props: { seat, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2')]);
    await settle();
    layOut(40);

    readerAt(50);
    await settle();
    expect(element.offset, 'precondition: the reader parked').toBe(50);
    clear();

    seat.set(OTHER);
    flushSync();
    server.page([turn('o1'), turn('o2')], OTHER);
    await settle();
    clear();

    seat.set(ORCHESTRATOR);
    flushSync();
    // The transient the returning mount reports: a short element at its start,
    // which the foot arithmetic reads as the end. Its rows then measure and
    // the element takes its real height before the restore's frame runs.
    setElement(VIEWPORT, VIEWPORT);
    list()?.scrolledTo(0, VIEWPORT, VIEWPORT);
    flushSync();
    setElement(TOTAL, VIEWPORT);
    layOut(40);
    await settle();
    await settle();

    expect(element.offset, 'the return kept the place the reader left').toBe(50);
    expect(
      pinned().filter((pin) => pin.landed === 0),
      'the mount event did not pin the foot',
    ).toEqual([]);
  });

  it('keeps the place when a return writes against a short element', async () => {
    // **The restore's own write comes back as an event too.** A returning
    // mount can be short while its big turn has not measured - the element
    // reports the viewport's height, not the transcript's - so the write to
    // the saved row clamps to the element's end and the event it fires reads
    // as the foot. Without the write's own token the handler re-arms the
    // follow over the place being restored and deletes it, and the reader is
    // carried down to the foot as the turn measures: "it starts somewhere up
    // and then it scrolls down to the bottom" (the maintainer, 2026-11-05).
    const seat = writable(ORCHESTRATOR);
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Seats, {
      target: document.body,
      props: { seat, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2')]);
    await settle();
    layOut(40);

    readerAt(50);
    await settle();
    expect(element.offset, 'precondition: the reader parked').toBe(50);
    clear();

    seat.set(OTHER);
    flushSync();
    server.page([turn('o1'), turn('o2')], OTHER);
    await settle();
    clear();

    // The way back, short: the element reports only its viewport while the
    // restore's frame runs, so the write to the saved row clamps.
    setElement(VIEWPORT, VIEWPORT);
    seat.set(ORCHESTRATOR);
    flushSync();
    // **The restore's own passes are drained before the element grows.**
    // `settle` pumps a fixed count of frames, and a loaded machine pushes the
    // restore's last pass past them - so the write against the short element
    // lands after `setElement` below instead of before it, and the case stops
    // exercising the short write it is named for.
    await drained();

    // The element then measures to its real height.
    setElement(TOTAL, VIEWPORT);
    layOut(40);
    // **The growth is the browser's event, not a frame the test can count.**
    // Deliver it as the ResizeObserver does: without it the place is only
    // restored if a deferred pass happens to land on the right frame, which
    // is the order the gate's load changes.
    resized();
    await settle();

    // The short element has nowhere to scroll, so the restore's write lands at
    // its start and is recorded as a pin; what matters is that its own echo was
    // consumed and the place survived to the full measurement.
    expect(element.offset, 'the return kept the place the reader left').toBe(50);
  });

  it('re-arms at the foot the element clamps to while the model reads long', async () => {
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();

    // The model keeps estimates for rows it has never drawn, and they read
    // longer than the element is. The reader is at the foot the browser
    // clamps them to, and that is the end.
    list()?.scrolledTo(FOOT, TOTAL + 400, VIEWPORT);
    flushSync();
    clear();

    server.frame();
    await settle();

    // **The count is the passes, and the value is the property.** A frame's
    // draw now lands on a painted frame rather than at the write (#1670), and
    // the passes that find nothing moved no longer pin at all (issue #1710) -
    // what the test is about is WHICH foot every pin asks for: the element's
    // numbers, never the model's longer ones. A pin asking for anything else
    // fails whichever pass it came from.
    const pins = pinned();
    expect(pins.length, 'the column pinned, over its passes').toBeGreaterThanOrEqual(1);
    expect(
      [...new Set(pins.map((pin) => JSON.stringify(pin)))],
      "and every pin asked for the element's foot, not the model's",
    ).toEqual([JSON.stringify(PIN)]);
  });

  it('keeps following when its own pin lands before the list has measured', async () => {
    const server = stub();
    await draw(server);
    clear();

    // The pin asked for the foot as it was drawn, and its own scroll event
    // follows in the same flush - before the list has measured its viewport.
    // The reader has not moved; the column's own pin did.
    list()?.scrolledTo(FOOT, TOTAL, 0);
    flushSync();
    clear();

    server.frame();
    await settle();

    expect(pinned(), 'the pin is the column moving the reader, not the reader moving').toEqual([
      PIN,
    ]);
  });

  it('keeps following when the rows settle taller than its own pin', async () => {
    const server = stub();
    await draw(server);
    clear();

    // Both the element and the model settle past the height the pin asked
    // for: the pin's scroll event arrives with the reader above the foot it
    // aimed at, having moved nobody.
    setElement(TOTAL + 400, VIEWPORT);
    list()?.scrolledTo(FOOT, TOTAL + 400, VIEWPORT);
    flushSync();
    clear();

    server.frame();
    await settle();

    expect(pinned(), 'the pin left the reader at the foot it could see').toEqual([
      { asked: ASKED + 400, landed: FOOT + 400 },
    ]);
  });

  it('keeps following when a read lands between the pin and its own echo', async () => {
    // **Measured on the switch into the giant seat (2026-10-03): the follow
    // turned itself off mid-open and left the reader 175,859px above the
    // foot.** The column's own effect was re-running while the seat was
    // unchanged - the live page ran it again with the seat, the slot and the
    // connection all identical - and each re-run cleared the placement the
    // landing's pin had just recorded. The pin's echo then read as a reader
    // who had moved, and the follow switched itself off mid-landing.
    //
    // This drives one shape of that re-run: the same three parts, handed
    // over as a fresh object.
    const seat = writable(ORCHESTRATOR);
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Seats, {
      target: document.body,
      props: { seat, connection: server.connection },
    });
    flushSync();
    server.page([turn('t1'), turn('t2')]);
    await settle();
    clear();

    // The same seat, handed over again.
    seat.set({ ...ORCHESTRATOR });
    flushSync();
    await settle();

    // The pin's own echo, with the content that arrived before it dispatched:
    // the pin landed on the total as the list had it, and the reader is above
    // the foot that newer total has - having moved nobody.
    setElement(TOTAL + 400, VIEWPORT);
    list()?.scrolledTo(FOOT, TOTAL + 400, VIEWPORT);
    flushSync();
    clear();

    server.frame();
    await settle();

    expect(pinned(), 'the landing is the column moving the reader, not the reader moving').toEqual([
      { asked: ASKED + 400, landed: FOOT + 400 },
    ]);
  });

  /**
   * **The place a parked reader holds is put back when the layout moves under
   * them.** The boxes are synthetic, since jsdom performs no layout, but the
   * relation is the whole of it: a row above the reader grows by 200 and the
   * column's own scroll follows by 200, holding the row where their eye was.
   *
   * It is also the wiring's arm: with the restore's write disabled this case is
   * the only one in the suite that notices - the math in `anchor.test.ts` pins
   * the relation, but nothing else asks the column to use it.
   *
   * **And this and the three restores beside it are where the capture's revert
   * dies** (measured): restoring the old `if (!held.following)` read AND
   * deferring the follow write turns exactly these four red, because the
   * capture then reads the side before the write and never happens. Under the
   * shipped split the re-read happens to be fresh, so a revert is silent by
   * construction - the fix is fragility removed, and these four are what
   * catches it if the write's timing moves again.
   */
  it('puts a parked reader back on their row when the layout moves above them', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    // No cursor: nothing above this page, so the reader's scroll asks for
    // nothing and the compensation stays off - which is what makes this arm
    // about the restore alone.
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    await settle();
    expect(list(), 'rows to hold').not.toBeNull();

    // Rows 40px tall, the reader 50px down: inside the second row, 10px into it.
    layOut(40);
    readerAt(50);
    await settle();
    clear();

    // The first row grows by 200, so the reader's row starts 200 further
    // down; the observer reports the size change and restores, the way a
    // browser fires it (#1734: the pass is the observer's, not a per-frame
    // rAF's).
    layOut(40, 240);
    resized();
    await settle();

    expect(element.offset, "the reader's row carried them down with it").toBe(250);
  });

  it('takes the place again once the list has re-windowed for a jump', async () => {
    // **A jump can outrun the list's window.** The capture reads the rows the
    // last window left drawn, finds none under the edge, and asks again once
    // the list has re-windowed - and only two frames that agree are a place.
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    await settle();
    layOut(40);
    readerAt(50);
    await settle();
    clear();
    places.forget(subjectKey({ session: ORCHESTRATOR }));

    // Every drawn row sits below the top edge, further than the room: the
    // capture finds no row to hold.
    const root = document.querySelector('.conv');
    const rows = [...(root?.querySelectorAll('.turn [data-k]') ?? [])];
    rows.forEach((row) => {
      row.getBoundingClientRect = () => ({
        top: 2000,
        bottom: 2040,
        height: 40,
        width: 0,
        left: 0,
        right: 0,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      });
    });
    const placeRow = (index: number, top: number): void => {
      const row = rows[index];
      if (row === undefined) return;
      row.getBoundingClientRect = () => ({
        top,
        bottom: top + 40,
        height: 40,
        width: 0,
        left: 0,
        right: 0,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      });
    };
    readerAt(50);
    expect(
      places.of(subjectKey({ session: ORCHESTRATOR })),
      'no row under the edge is no place',
    ).toBeUndefined();

    // **Two frames have to agree, and this gives them different answers.**
    // The layout is a jump's own correction: row A takes the edge for one
    // frame and row B the next two, and only B - the row two frames kept - is
    // the reader's place. A capture that took the first row it saw records A.
    placeRow(0, 0);
    await frame();
    placeRow(0, -40);
    placeRow(1, 0);
    await frame();
    // The second frame at B, which is the agreement.
    await frame();

    expect(
      places.of(subjectKey({ session: ORCHESTRATOR }))?.anchor.key,
      'the retry took the row two frames agreed on, not the first it saw',
    ).toBe(rows[1]?.getAttribute('data-k') ?? undefined);
  });

  it('gives up a capture that never settled instead of restoring the old row', async () => {
    // **A jump whose layout never settles.** Every drawn row sits below the
    // top edge for longer than the capture's budget, so no row is the place.
    // The anchor it still holds names the pre-jump row, and left standing the
    // next pass would restore the reader back to it - undoing the jump.
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    // Rows that draw, so the reader has a row to park on.
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    await settle();
    layOut(40);
    readerAt(50);
    await settle();
    expect(
      places.of(subjectKey({ session: ORCHESTRATOR })),
      'precondition: the reader parked on a row',
    ).toBeDefined();
    clear();

    const root = document.querySelector('.conv');
    const rows = [...(root?.querySelectorAll('.turn [data-k]') ?? [])];
    rows.forEach((row) => {
      row.getBoundingClientRect = () => ({
        top: 2000,
        bottom: 2040,
        height: 40,
        width: 0,
        left: 0,
        right: 0,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      });
    });
    vi.mocked(noteScrollMove).mockClear();
    readerAt(10);
    for (let at = 0; at < 8; at += 1) await frame();

    expect(
      places.of(subjectKey({ session: ORCHESTRATOR })),
      'the capture gave up rather than holding the old row',
    ).toBeUndefined();
    // **The log says which give-up it was.** The desktop shell names the
    // record's `name`, so the marker crossing the page -> shell boundary is
    // what a reader of the log has to see.
    expect(noteScrollMove, 'the give-up is written to the log').toHaveBeenCalledWith(
      expect.objectContaining({ name: 'capture-gave-up' }),
    );

    // The layout comes back and reports itself: a stale anchor would restore
    // the pre-jump row here.
    layOut(40);
    resized();
    await settle();

    expect(element.offset, 'the reader stays where they jumped to').toBe(10);
  });

  it('restores the row of a reader whose follow is on but not pinning', async () => {
    // **The other half of the third state.** A follow can be on while the
    // column holds position; the observer's pass must not read that flag
    // alone and skip the restore, or a parked row moves under the reader
    // whenever the layout above them changes.
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    await settle();

    layOut(40);
    readerAt(50);
    await settle();
    // The follow is turned on by an arrival while the reader stays parked -
    // the state the pin's gate holds.
    const chat = conversationsFor(server.connection).live.get(
      subjectKey({ session: ORCHESTRATOR }),
    )?.chat;
    expect(chat, 'precondition: the column holds the seat conversation').toBeDefined();
    chat?.following(true);
    await settle();
    clear();

    layOut(40, 240);
    resized();
    await settle();

    expect(element.offset, "the reader's row is still their place").toBe(250);
  });

  it('holds the anchor of a following reader who is not at the foot', async () => {
    // **The third state through the pass no observer reports.** An equal-height
    // reorder above the reader is the anchor effect's own trigger, and it used
    // to skip on the follow flag alone - so a following reader whose pin the
    // gate refuses (a handoff after an unpaid send is one wire path there) had
    // neither the pin nor the restore, and the column moved under them.
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('a'), spoken('b'), spoken('c'), spoken('d')]);
    await settle();
    expect(list(), 'precondition: the list has drawn the spoken turns').not.toBeNull();
    layOut(40);
    readerAt(50);
    await settle();
    const chat = conversationsFor(server.connection).live.get(
      subjectKey({ session: ORCHESTRATOR }),
    )?.chat;
    expect(chat, 'precondition: the column holds the seat conversation').toBeDefined();
    chat?.following(true);
    await settle();
    clear();

    // Every row the same height, and the anchor's turn and its neighbour
    // swap: no size report, so only the anchor pass can hold the reader.
    server.page([spoken('a'), spoken('c'), spoken('b'), spoken('d')]);
    flushSync();
    layOut(40);
    await settle();

    expect(element.offset, "the reader's row carried them through the reorder").toBe(90);
  });

  /**
   * **The move no observer event reports** (#1734): an equal-height reorder
   * puts the anchor row somewhere else with every size unchanged - the
   * ResizeObserver fires nothing, and a height check sees the same total. The
   * parked pass is scheduled on exactly this: the signature of the keys above
   * the anchor, a data comparison over the drawn rows that needs no layout
   * read.
   */
  it('holds a parked reader through an equal-height reorder', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('a'), spoken('b'), spoken('c'), spoken('d')]);
    await settle();
    expect(list(), 'precondition: the list has drawn the spoken turns').not.toBeNull();
    layOut(40);
    readerAt(50);
    await settle();
    clear();

    // The reorder as a page that carries it would: the anchor's turn and its
    // neighbour swap places, so every rect stays 40px tall and the total does
    // not move - the keys and the boxes travel together.
    server.page([spoken('a'), spoken('c'), spoken('b'), spoken('d')]);
    flushSync();
    layOut(40);
    await settle();

    expect(element.offset, "the reader's row carried them through the reorder").toBe(90);
  });

  /**
   * **A re-keyed row is still the reader's place.** The read's copy of an
   * exchange can carry the ids the live frames did not, so the rows stay where
   * they are while their keys change - and the anchor, held by the old key,
   * missed on every later restore and left the reader behind (#1834). A miss
   * the conversation no longer holds re-captures from the viewport.
   */
  it('re-captures the anchor when a page re-keys the row the reader holds', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    // One turn of two rows, both keyed by their position: no frame carries an
    // id yet.
    server.page([
      {
        key: 't9',
        messages: [idless('user', 'first line'), idless('user', 'second line')],
      },
    ]);
    await settle();
    layOut(40);
    readerAt(50);
    await settle();
    clear();

    // The read's copy of the same exchange, carrying the ids: same rows, same
    // order, new keys.
    server.page([
      {
        key: 't9',
        messages: [identified('u1', 'user', 'first line'), identified('u2', 'user', 'second line')],
      },
    ]);
    flushSync();
    layOut(40);
    await settle();

    // The move a stale anchor could no longer follow.
    layOut(40, 240);
    resized();
    await settle();

    expect(element.offset, "the reader's row carried them down with it").toBe(250);
  });

  /**
   * **A row taken away is re-captured too, not only a re-keyed one.** The
   * fold can drop the row the reader holds; their place is still whatever
   * row holds the viewport's top edge, and leaving the anchor on a key the
   * conversation no longer draws strands it (#1834).
   */
  it('re-captures the anchor when the row it holds is taken away', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('a'), spoken('b'), spoken('c'), spoken('d')]);
    await settle();
    layOut(40);
    readerAt(50);
    await settle();
    clear();

    // The row the reader holds is gone, and the rows after it close up.
    document.querySelectorAll('.conv .turn [data-k]')[1]?.remove();
    layOut(40);
    resized();
    await settle();

    // A later move above them is carried from the re-captured place.
    layOut(40, 240);
    resized();
    await settle();

    expect(element.offset, "the reader's row carried them down with it").toBe(250);
  });

  it('re-captures the anchor when its turn folds to zero rows', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('a'), spoken('b'), spoken('c')]);
    await settle();
    layOut(40);
    readerAt(50);
    await settle();
    clear();

    // The turn the reader holds folds to no rows: its row is gone with the
    // turn, not waiting outside the window, so the place re-captures.
    server.page([
      spoken('a'),
      {
        key: 'b',
        messages: [
          {
            type: 'system',
            subtype: 'task_notification',
            task_id: 't-in',
            tool_use_id: 'call-inner',
            status: 'completed',
            output_file: '',
            summary: 'done',
            uuid: 'n-b',
            session_id: 's',
            parent_tool_use_id: 'call-dispatch',
          },
        ],
      },
      spoken('c'),
    ]);
    await settle();
    layOut(40);
    resized();
    await settle();

    // A later move above them is carried from the re-captured place.
    layOut(40, 240);
    resized();
    await settle();

    expect(element.offset, "the reader's row carried them down with it").toBe(250);
  });

  /**
   * **A second publish before the paint must not eat the restore.** A
   * reorder's pass is owed on the paint after the detecting run, and the
   * effect's teardown cancels a pending rAF on every re-run - so a publish
   * landing in that window (every synchronous fold publish does: a page, a
   * refusal, a follow decision) used to drop the debt with the signature
   * already stamped, and no pass ever fired again.
   */
  it('still restores when a second publish lands before the paint', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('a'), spoken('b'), spoken('c'), spoken('d')]);
    await settle();
    expect(list(), 'precondition: the list has drawn the spoken turns').not.toBeNull();
    layOut(40);
    readerAt(50);
    await settle();
    server.frame();
    await settle();
    clear();

    server.page([spoken('a'), spoken('c'), spoken('b'), spoken('d')]);
    // The second publish, in the window between the first one's schedule and
    // the paint the pass was for: no tick between them.
    server.page([spoken('a'), spoken('c'), spoken('b'), spoken('d')]);
    flushSync();
    layOut(40);
    await settle();

    expect(element.offset, "the reader's row carried them through both publishes").toBe(90);
  });

  /**
   * **The negative half of the acceptance: a frame that changed nothing above
   * the anchor pays for no pass.** The parked pass's whole cost is the row box
   * it reads, so the observable is the box reads themselves - the same number
   * the perf rig counts - and a slice running wider than "above the anchor"
   * would schedule for churn that moved nothing above them.
   */
  it('reads no row box for a frame that changed nothing above the anchor', async () => {
    const server = stub();
    await draw(server);
    server.page([spoken('a'), spoken('b'), spoken('c'), spoken('d')]);
    await settle();
    layOut(40);
    readerAt(50);
    await settle();
    clear();
    rectReads = 0;

    // The stream's own frame: it appends under the newest turn, so nothing
    // above the parked anchor moved.
    server.frame();
    await settle();

    expect(rectReads, 'a quiet frame paid for a parked pass').toBe(0);
  });

  /**
   * **A size change with an ask in flight is the compensation's business.**
   * Near the top a page of older turns is asked for, and while that ask is out
   * the restore stands aside - the list is holding the reader by its own
   * compensation, and a row above them growing is not theirs to compensate.
   * (Before the guard this path restored anyway: the offset would read 250
   * here.)
   */
  it('leaves a prepend in flight to the list, not to the restore', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')], ORCHESTRATOR, 'c1');
    await settle();

    // 40px rows, the reader 50 down - inside the second row, near enough to the
    // top that the column asks for the turns above.
    layOut(40);
    readerAt(50);
    await settle();
    clear();

    // The first row grows by 200 and the browser reports a size change: the
    // observer's own path, while the ask is out.
    layOut(40, 240);
    resized();
    await settle();

    expect(element.offset, 'the compensation is still on').toBe(50);
  });

  /**
   * **And when the ask is gone, the restores come back.** A dropped socket
   * takes a page in flight with it and the reconnect asks again - so the
   * conversation says it forgot the ask, and the column's own count drains.
   * Without that drain the count outlives the ask, `compensating` stays on for
   * the life of the seat, and this PR's own hold quietly stops working: the
   * offset left at 50 where the row above the reader had moved it to 250.
   */
  it('drains a dropped ask, and the row holds the reader again', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')], ORCHESTRATOR, 'c1');
    await settle();

    layOut(40);
    readerAt(50);
    await settle();
    clear();

    // The socket drops with that ask in flight, and the reader stays put.
    server.drop();
    await settle();

    layOut(40, 240);
    resized();
    await settle();

    expect(element.offset, 'the row carried them down once the ask was drained').toBe(250);
  });

  /**
   * **A crossing landing settles its ask without moving the list head.** A
   * catch-up snapshot supersedes the older ask and moves the held cursor; the
   * late answer then folds into position instead of prepending, so `prepends`
   * stays put while the settlement count still drains the column's ask and
   * lets the restore run again.
   */
  it('drains a superseded ask whose late answer folds in place', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')], ORCHESTRATOR, 'c1');
    await settle();

    layOut(40);
    readerAt(50);
    await settle();
    expect(document.querySelector('.older-loading'), 'the older ask is out').not.toBeNull();
    clear();

    // The catch-up supersedes the ask and moves the held cursor past the one
    // the ask carried.
    server.catchUp([spoken('n1')], 'c2');
    await settle();
    const key = subjectKey({ session: ORCHESTRATOR });
    const chat = conversationsFor(server.connection).live.get(key)?.chat;
    expect(chat, 'precondition: the seat has a live Chat').toBeDefined();
    if (chat === undefined) throw new Error('the seat opened no Chat');
    const held = get(chat.value);
    expect(held.cursor, 'the catch-up moved the held cursor').toBe('c2');
    const prepends = held.prepends;
    expect(
      document.querySelector('.older-loading'),
      'the superseded ask still waits on its answer',
    ).not.toBeNull();

    // The late answer's cursor disagrees with the held cursor: it folds into
    // position by key instead of prepending, leaving `prepends` untouched.
    server.page([spoken('z0')], ORCHESTRATOR, 'c0');
    await settle();
    expect(get(chat.value).prepends, 'the mismatched crossing moved no head').toBe(prepends);
    expect(document.querySelector('.older-loading'), 'the late answer settled the ask').toBeNull();

    // The compensation is gone: the parked reader's row holds them again.
    layOut(40, 280);
    resized();
    await settle();
    expect(element.offset, 'the restored row carried them down').toBe(290);
  });

  /**
   * **An internal ask settling ahead of the column ask does not drain the
   * column's count.** A superseded refresh answer folds as a crossing landing
   * while the column's own older ask is still in flight; the loading line
   * stays until the column ask itself is answered.
   */
  it('keeps the loading line while an internal ask settles ahead of the column ask', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')], ORCHESTRATOR, 'c1');
    await settle();
    const key = subjectKey({ session: ORCHESTRATOR });
    const chat = conversationsFor(server.connection).live.get(key)?.chat;
    expect(chat, 'precondition: the seat has a live Chat').toBeDefined();
    if (chat === undefined) throw new Error('the seat opened no Chat');

    // An internal ask goes out and a catch-up supersedes it into a tombstone.
    expect(chat.refresh(), 'precondition: an internal newest ask goes out').toBe(true);
    server.catchUp([spoken('t2'), spoken('t3')], 'c2');
    await settle();

    // The column asks for the turns above; the loading line is out.
    layOut(40);
    readerAt(50);
    await settle();
    expect(document.querySelector('.older-loading'), 'the column ask is out').not.toBeNull();

    // The superseded internal ask answers first: the column ask is still in
    // flight and the line stays.
    server.page([spoken('late-internal')], ORCHESTRATOR, 'c0');
    await settle();
    expect(get(chat.value).settledAsks, 'the internal answer settled no column ask').toBe(0);
    expect(chat.readOwed(), 'precondition: the column ask is still in flight').toBe(true);
    expect(
      document.querySelector('.older-loading'),
      'the loading line stays for the column ask',
    ).not.toBeNull();

    // A catch-up moves the cursor and supersedes the column ask so its late
    // answer folds as a crossing landing without moving the list head.
    server.catchUp([spoken('n1'), spoken('n2')], 'c9');
    await settle();
    expect(
      document.querySelector('.older-loading'),
      'the column ask is still owed after the catch-up',
    ).not.toBeNull();
    server.page([spoken('late-column')], ORCHESTRATOR, 'c0');
    await settle();
    expect(get(chat.value).settledAsks, 'the column crossing answer settled the column ask').toBe(
      1,
    );
    expect(
      document.querySelector('.older-loading'),
      'the column answer cleared the line',
    ).toBeNull();
  });

  /**
   * **A catch-up superseded ask left owing clears on a socket drop.** The
   * catch-up moved the ask out of flight with its token still owed; the drop
   * forgets the owed token, bumps `dropped`, and the whole debt - the loading
   * line included - clears.
   */
  it('clears a catch-up superseded column ask when the socket drops', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')], ORCHESTRATOR, 'c1');
    await settle();
    const key = subjectKey({ session: ORCHESTRATOR });
    const chat = conversationsFor(server.connection).live.get(key)?.chat;
    expect(chat, 'precondition: the seat has a live Chat').toBeDefined();
    if (chat === undefined) throw new Error('the seat opened no Chat');

    layOut(40);
    readerAt(50);
    await settle();
    expect(document.querySelector('.older-loading'), 'the column ask is out').not.toBeNull();

    // A catch-up landing that reaches the held rows supersedes the older ask
    // without arming a walk; no ask is in flight and the token is still owed.
    server.catchUp([spoken('t2'), spoken('t3')], 'c2');
    await settle();
    expect(chat.readOwed(), 'precondition: no ask is in flight').toBe(false);
    expect(
      document.querySelector('.older-loading'),
      'the superseded ask still waits on its answer',
    ).not.toBeNull();

    server.drop();
    await settle();
    expect(get(chat.value).dropped, 'the drop forgot the owed token').toBe(1);
    expect(get(chat.value).settledAsks, 'and settled the column ask once').toBe(1);
    expect(document.querySelector('.older-loading'), 'the drop cleared the line').toBeNull();
  });

  it('clears a catch-up superseded column ask when the occupant swaps', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')], ORCHESTRATOR, 'c1');
    await settle();
    const key = subjectKey({ session: ORCHESTRATOR });
    const chat = conversationsFor(server.connection).live.get(key)?.chat;
    expect(chat, 'precondition: the seat has a live Chat').toBeDefined();
    if (chat === undefined) throw new Error('the seat opened no Chat');

    layOut(40);
    readerAt(50);
    await settle();
    expect(document.querySelector('.older-loading'), 'the column ask is out').not.toBeNull();

    // A catch-up landing that reaches the held rows supersedes the older ask
    // without arming a walk; no ask is in flight and the token is still owed.
    server.catchUp([spoken('t2'), spoken('t3')], 'c2');
    await settle();
    expect(chat.readOwed(), 'precondition: no ask is in flight').toBe(false);
    expect(
      document.querySelector('.older-loading'),
      'the superseded ask still waits on its answer',
    ).not.toBeNull();

    server.replaced();
    await settle();
    expect(get(chat.value).dropped, 'the swap forgot the owed token').toBe(1);
    expect(get(chat.value).settledAsks, 'and settled the column ask once').toBe(1);
    expect(document.querySelector('.older-loading'), 'the swap cleared the line').toBeNull();
  });

  /**
   * **A cut's failed re-fetch retries through the beat timer as a column ask.**
   * A trim cut leaves an overflowing column, so the fill refuses; the reask
   * beat's timer is what retries the cut page, and that retry is the column's
   * own ask: it holds the loading line until its page lands and drains the
   * count when settled.
   */
  it('retries a failed cut from the beat timer and counts the retry as a column ask', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    // The newest page is over the held window, so the follow's own settle
    // trims its oldest row and arms the cut.
    server.page([huge('n1', 9 << 20), huge('n2', 128)], ORCHESTRATOR, 'c1');
    await settle();
    const key = subjectKey({ session: ORCHESTRATOR });
    const chat = conversationsFor(server.connection).live.get(key)?.chat;
    expect(chat, 'precondition: the seat has a live Chat').toBeDefined();
    if (chat === undefined) throw new Error('the seat opened no Chat');

    // The reader's scroll at the top asks for the cut page whole.
    layOut(40);
    readerAt(50);
    await settle();
    expect(document.querySelector('.older-loading'), 'the cut ask is out').not.toBeNull();
    expect(server.asks.at(-1), 'the cut page is asked as the newest page (no cursor)').toBe(null);

    // The cut re-fetch fails empty. Its empty-page beat arms `reaskAt`.
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] });
    try {
      server.page([], ORCHESTRATOR, null);
      await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
      flushSync();
      await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
      flushSync();
      expect(get(chat.value).reaskAt, 'precondition: the empty beat armed a retry').not.toBeNull();
      expect(get(chat.value).settledAsks, 'the empty answer settled the column cut ask').toBe(1);
      expect(
        document.querySelector('.older-loading'),
        'the empty answer cleared the first line',
      ).toBeNull();

      vi.advanceTimersByTime(2_001);
    } finally {
      vi.useRealTimers();
    }
    flushSync();
    await settle();

    expect(server.asks.at(-1), 'the beat timer asked the cut page again').toBe(null);
    expect(
      document.querySelector('.older-loading'),
      'the retried cut ask holds the line',
    ).not.toBeNull();
    expect(get(chat.value).settledAsks, 'the retried cut ask has not settled yet').toBe(1);

    // The retry's page lands: it settles the column ask once and clears the
    // line, and the cut is paid.
    server.page([spoken('restored')], ORCHESTRATOR, 'c0');
    await settle();
    expect(get(chat.value).settledAsks, 'the retry page settled the column ask').toBe(2);
    expect(document.querySelector('.older-loading'), 'the retry page cleared the line').toBeNull();
  });

  /**
   * **An occupant swap forgets an ask too, and has to say so.** The swap resets
   * the conversation (a page for it can name no occupant), and its whole-debt
   * clear is what drains the column's count; the column's prepend
   * compensation depends on this count draining.
   */
  it('reports the ask an occupant swap forgot, so the drain fires', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')], ORCHESTRATOR, 'c1');
    await settle();

    // Parked near the top with an ask in flight, then the seat changes
    // occupant under them and the new one's page lands.
    layOut(40);
    readerAt(50);
    await settle();
    server.replaced();
    await settle();
    // **Two pages, because a swap is owed one it must drop**: a page carries
    // neither an id nor an occupant, so the count of asks told to forget is
    // what tells the old occupant's late answer from the new one's, and the
    // first page after a swap is spent on it. No cursor on the new occupant's
    // page: nothing above it, so the re-park below asks for nothing and only
    // the swap's forgotten ask is in play.
    server.page([spoken('stale1'), spoken('stale2')]);
    await settle();
    server.page([spoken('o1'), spoken('o2'), spoken('o3')]);
    await settle();
    layOut(40);
    readerAt(50);
    await settle();
    clear();

    layOut(40, 280);
    resized();
    await settle();

    expect(element.offset, 'the row carried them down once the swap was drained').toBe(290);
  });

  /**
   * **And a refusal for another seat is not this seat's.** Every chat on the
   * shared connection hears every error, and a background seat's refusal is the
   * everyday no-session-yet state, re-asked every couple of seconds - draining
   * this seat's count on it would let the restore run in the middle of a
   * prepend it must leave alone. Both directions: the other seat's refusal
   * leaves this count armed, and this seat's own drains it.
   */
  it("keeps another seat's refusal out of this seat's count", async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')], ORCHESTRATOR, 'c1');
    await settle();

    layOut(40);
    readerAt(50);
    await settle();
    clear();

    // A background seat's refusal, then a row above the reader grows.
    server.refuse(OTHER);
    await settle();
    layOut(40, 280);
    resized();
    await settle();
    expect(element.offset, 'the ask this seat is holding is still armed').toBe(50);

    // This seat's own refusal drains it, and the observer's path restores.
    server.refuse(ORCHESTRATOR);
    await settle();
    resized();
    await settle();
    expect(element.offset, 'the row carried them down once their own refusal landed').toBe(290);
  });

  it('brings the reader back for their own prompt', async () => {
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();

    server.prompt();
    await settle();

    expect(pinned(), 'a prompt is where the reader wants to be, wherever they were').toEqual([PIN]);
  });

  it("keeps a send's arm through the frame that follows it", async () => {
    // **The turn's next frame must not spend the arm.** A send arms the
    // follow, and the frame that lands before the pin's pass folds through
    // the same append path - rebuilding the arm from that frame's own
    // `source` alone would drop the reader's send and leave a parked reader
    // where they were.
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();

    server.promptThenFrame();
    await settle();

    expect(pinned(), "the reader's own send still lands the foot").toEqual([PIN]);
  });

  it('brings the reader back for their own send the CLI queued', async () => {
    // A prompt the CLI queues never folds as a user unit, so a mid-turn send
    // is announced by the queue alone - and the pile's card IS that message's
    // row, so their own words still put the foot under their eyes.
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();

    server.queued('you');
    await settle();

    expect(pinned(), 'their own queued send still comes back to the foot').toEqual([PIN]);
  });

  it('does not bring a parked reader back for a prompt that is not theirs', async () => {
    // **The #1614 snap, named by its arm.** The same `prompt_queued` frame
    // announces a cron fire, a peer message, a delivery and forge's own
    // continuation - none of them the reader's words - and a re-arm for one
    // of them carries a reader parked above the foot to the bottom on the
    // next pass (measured live: a cron-sourced queue frame moved the reader
    // 6268 -> 9208 mid-stream). Only `source` tells the two apart.
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();

    server.queued('cron');
    await settle();

    expect(pinned(), 'a cron fire is not the reader words and may not carry them').toEqual([]);
  });

  it('does not bring a parked reader back for a prose turn the core forged', async () => {
    // **The append half of #1614's snap, named by its arm.** forge's own
    // machinery writes prose as a user row - an auto-continue, a thread kick,
    // a board notice - on the same frame a person's send uses, and a re-arm
    // for one of them carries a reader parked above the foot to the bottom on
    // the next pass. Only the frame's `source` tells the two apart.
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();

    server.forged('forge');
    await settle();

    expect(pinned(), "forge's own words are not the reader's and may not carry them").toEqual([]);
  });

  it('does not bring a parked reader back when a forged prompt leaves the queue', async () => {
    // The drain is the append path's other arm: a prompt the CLI queues draws
    // its row when the CLI takes it, and a re-arm there carries the reader
    // just as a fresh frame does. Its sender is the queue announcement's, and
    // only `you` may arm.
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();

    server.queued('forge');
    server.started();
    await settle();

    expect(pinned(), 'a queued continuation is forge talking to itself').toEqual([]);
  });

  it('brings the reader back for their own queued words that only the read carried', async () => {
    // **The drain's positive arm, and the one case nothing else covers.** A
    // client that reconnects onto a seat whose own prompt is still waiting
    // gets no `prompt_queued` frame - the pending backlog goes to the
    // first-ever subscriber alone - so the snapshot's queue is the only thing
    // that knows the words are this reader's press, and the echo it kept
    // across the drop is what says the row is this client's. The drain at
    // `started` is then the one place they can put the foot back under them.
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();

    // The press this client made before the drop: the echo carries its prompt
    // id, and the read's queue row names the same one.
    echoes.post(
      subjectKey({ session: ORCHESTRATOR }),
      'said-once',
      'what is this',
      false,
      echoes.mint(),
    );
    server.readQueue([{ uuid: 'said-once', source: 'you', text: 'what is this' }]);
    await settle();
    server.started();
    await settle();

    expect(pinned(), 'their own queued words come back to the foot off the read alone').toEqual([
      PIN,
    ]);
  });

  it('does not bring a parked reader back for queued words this client never pressed', async () => {
    // **The read's queue is not a press either.** A row the snapshot carries
    // under an id this client never minted is the reader's own words from
    // somewhere else - the phone's send while they read here - so it lands in
    // the badge rather than under their eyes.
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();

    server.readQueue([{ uuid: 'phone-queued', source: 'you', text: 'from the phone' }]);
    await settle();
    // The turn that held the queue ends, and the CLI takes the next prompt:
    // that started prompt opens the row the reader was away for.
    server.inflight(false);
    await settle();
    server.startedFor('phone-queued');
    await settle();

    expect(pinned(), "the phone's queued words may not carry the reader").toEqual([]);
    expect(badge(), 'and they ride the badge, as every turn they missed does').toBe('1');
  });

  it('re-pins when the content changes size under a reader at the foot', async () => {
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    // A row laid out late, a disclosure opened, a code block measured: the
    // browser reports the size change, and the foot moved with it.
    resized();

    expect(pinned(), 'a size change moves the foot, so it re-pins it').toEqual([PIN]);
  });

  it('leaves a scrolled-up reader alone when the content changes size', async () => {
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();

    resized();

    expect(
      pinned(),
      'a reader who scrolled away is not yanked to the end by anything arriving',
    ).toEqual([]);
  });

  it('leaves a scrolled-up reader alone when the column grows under them', async () => {
    // The column's own height is not only the conversation's: the composer
    // below it changes shape - a dictation row appearing, a panel closing, the
    // box getting taller - and the reader's offset does not move with it. A
    // reader a little way up then measures as being at the very end, because
    // they are at the end of what now fits. The arithmetic is right and the
    // conclusion is wrong: they did not move, and the end is not where they
    // put themselves.
    const server = stub();
    await draw(server);
    readerAt(620);
    await settle();
    // The landing's own pin has been and gone, and the reader's scroll up has
    // left nothing following.
    clear();
    expect(pinned(), 'the reader is scrolled up, so nothing is pinned').toEqual([]);

    setElement(TOTAL, 400);
    resized();
    await settle();
    clear();

    server.frame();
    await settle();

    expect(
      pinned(),
      'following is the reader own decision, and only their own moving changes it',
    ).toEqual([]);
  });

  it('leaves a scrolled-up reader alone when a clamp fires the scroll event', async () => {
    // **The same size change, through the other channel.** A row corrected to
    // its drawn height takes height out of the column, and the browser clamps
    // the reader down with the content AND fires a scroll event landing at the
    // foot - so a resize that no longer re-arms through the observer can still
    // re-arm here, and the reader is carried back by whatever arrived.
    const server = stub();
    await draw(server);
    readerAt(620);
    await settle();
    clear();

    // **The clamping event is the layout's, which means the hand that parked
    // them is stale**: its window closes before a correction lands.
    const parked = performance.now();
    vi.useFakeTimers();
    try {
      expireHand(parked);
      const shorter = TOTAL - 200;
      setElement(shorter, VIEWPORT);
      list()?.scrolledTo(shorter - VIEWPORT, shorter, VIEWPORT);
      flushSync();
    } finally {
      vi.useRealTimers();
    }
    await settle();
    clear();

    server.frame();
    await settle();

    expect(pinned(), 'the event a clamp fires is not a reader arriving at the end').toEqual([]);
  });

  it('leaves the follow off on a clamp the column height made', async () => {
    // **The clamp with no content behind it.** The composer below collapses -
    // a dictation row going, a panel closing - and the column takes the room,
    // so the foot comes up under a reader parked just above it and the
    // browser clamps them down to it. The content height never moved, so the
    // shrink guard reads this as a reader arriving at the end, and the next
    // frame pins them back to a foot they never asked for.
    const server = stub();
    await draw(server);
    readerAt(FOOT - 60);
    await settle();
    clear();

    // **The clamp is the column's, so the hand that parked them is stale.**
    const roomier = VIEWPORT + 100;
    const parked = performance.now();
    vi.useFakeTimers();
    try {
      expireHand(parked);
      setElement(TOTAL, roomier);
      list()?.scrolledTo(TOTAL - roomier, TOTAL, roomier);
      flushSync();
    } finally {
      vi.useRealTimers();
    }
    await settle();
    clear();

    // The next frame lands a row below them, so a follow that re-armed has
    // somewhere to carry them to.
    setElement(TOTAL + 120, roomier);
    server.frame();
    await settle();

    expect(pinned(), 'a clamp the column height made is not a reader arriving at the end').toEqual(
      [],
    );
  });

  it("re-arms when the reader's own down gesture meets a room-gain clamp", async () => {
    // **The same clamp, with a hand behind it.** A down gesture arms no
    // up-token - it cannot be the hand that took the reader away - and the
    // foot rising past their target leaves the clamp's landing below the
    // offset they came from, so the event's direction reads away. Unless the
    // down gesture is heard as its own arm, the return is swallowed and the
    // way-back arrow sticks until pressed: the 2026-10-11 symptom, one clamp
    // over.
    const server = stub();
    await draw(server);
    // The wheel-down below is the hand; the reader model adds none, or the
    // aim could be deleted with this green.
    machineAt(FOOT - 100);
    await settle();
    clear();

    document.querySelector('.conv')?.dispatchEvent(new WheelEvent('wheel', { deltaY: 120 }));
    const roomier = VIEWPORT + 200;
    setElement(TOTAL, roomier);
    list()?.scrolledTo(TOTAL - roomier, TOTAL, roomier);
    await settle();
    clear();

    server.frame();
    await settle();

    expect(pinned(), 'their own down gesture re-armed the follow across the clamp').toEqual([
      { asked: Math.floor(TOTAL), landed: Math.floor(TOTAL) - roomier },
    ]);
  });

  it('re-arms from a down key meeting a room-gain clamp', async () => {
    // **The key half of the aimed arm.** A down key is the same gesture as a
    // wheel-down through a different listener, and the branch is shared: this
    // is the sibling that dies if the keydown aim goes.
    const server = stub();
    await draw(server);
    // The down key below is the hand; the reader model adds none.
    machineAt(FOOT - 100);
    await settle();
    clear();

    document
      .querySelector('.conv')
      ?.dispatchEvent(new KeyboardEvent('keydown', { key: 'PageDown' }));
    const roomier = VIEWPORT + 200;
    setElement(TOTAL, roomier);
    list()?.scrolledTo(TOTAL - roomier, TOTAL, roomier);
    await settle();
    clear();

    server.frame();
    await settle();

    expect(pinned(), 'their own down key re-armed the follow across the clamp').toEqual([
      { asked: Math.floor(TOTAL), landed: Math.floor(TOTAL) - roomier },
    ]);
  });

  it('lets an aimed gesture expire before the clamp lands', async () => {
    // **A sticky aim is the round-one bug wearing the hand's badge.** The
    // token is a 250ms window like the disarm's, and a hand heard long before
    // a clamp cannot make that clamp the reader's: without the expiry every
    // later room-gain clamp for the life of the seat re-arms.
    const server = stub();
    await draw(server);
    readerAt(FOOT - 100);
    await settle();
    clear();

    const parked = performance.now();
    vi.useFakeTimers();
    try {
      // The hand that parked the reader is long past its window before the
      // aimed gesture below is the only hand left.
      expireHand(parked);
      document.querySelector('.conv')?.dispatchEvent(new WheelEvent('wheel', { deltaY: 120 }));
      vi.advanceTimersByTime(300);

      const roomier = VIEWPORT + 200;
      setElement(TOTAL, roomier);
      list()?.scrolledTo(TOTAL - roomier, TOTAL, roomier);
      flushSync();

      expect(pinned(), 'an expired aim is not a hand on this clamp').toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it('keeps following when a clamp moves the reader with the content', async () => {
    // The mirror of the case above: a row corrected SHORTER leaves a following
    // reader above the foot, and a scroll event that reads as them scrolling
    // away is a column that stops following mid-stream and stays stopped.
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    const shorter = TOTAL - 200;
    setElement(shorter, VIEWPORT);
    list()?.scrolledTo(shorter - VIEWPORT, shorter, VIEWPORT);
    await settle();
    clear();

    server.frame();
    await settle();

    expect(pinned(), 'the column is still following, and pins the foot again').not.toEqual([]);
  });

  it('re-arms when a size change leaves the reader at the very end', async () => {
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    clear();

    // A window grown until the history fits: the whole of it is on screen at
    // once, so the browser leaves the reader at the end of it and fires no
    // scroll event to say so. Nothing is left to scroll, so being at the end is
    // not a position anybody chose - which is the one size change that may put
    // the follow back on.
    setElement(VIEWPORT, VIEWPORT);
    clamped(0, VIEWPORT, VIEWPORT);
    resized();
    await settle();
    clear();

    server.frame();
    await settle();

    expect(pinned(), 'the end they are sitting at is followed again').toEqual([FITS]);
  });
});

/**
 * **The heights the follow pass never ran on.**
 *
 * A turn's row grows after the frame that grew it has published, the beat
 * hands its report row back with no publish at all, and the composer takes
 * room without one message changing - each a way the newest end ends up below
 * the fold. The size notification that reports one of them is also a thing a
 * browser drops under load (#1759 measured it).
 */
describe('the heights a turn ends at', () => {
  /** How much the finished turn's report row adds to the turn, in the test's own layout. */
  const ROW = 120;
  /** One assistant frame, which is where the running row's figures come from. */
  const spoke = (uuid: string): unknown => ({
    type: 'assistant',
    uuid,
    timestamp: '2026-10-01T06:00:00Z',
    message: {
      id: `m-${uuid}`,
      role: 'assistant',
      model: 'claude-opus-5',
      content: [{ type: 'text', text: 'working' }],
      usage: { input_tokens: 100, output_tokens: 20 },
    },
  });
  /** The reader's own message, which is what opens a turn. */
  const asked = {
    type: 'user',
    uuid: 'u-t2',
    message: { role: 'user', content: [{ type: 'text', text: 'go' }] },
  };
  /** The newest turn as the seat says it is running: its row is the pin's. */
  const live = { key: 't2', running: true, messages: [asked, spoke('a1')] };
  /** The same turn, settled by the core's own result. */
  const settled = {
    key: 't2',
    running: false,
    messages: [
      asked,
      spoke('a1'),
      {
        type: 'result',
        uuid: 'r1',
        duration_ms: 42_000,
        duration_api_ms: 20_000,
        total_cost_usd: 0.1,
        usage: {},
      },
    ],
  };

  /** A column whose newest turn is running, so its report row is the pin's. */
  async function running(server: ReturnType<typeof stub>): Promise<void> {
    await draw(server);
    server.inflight(true);
    server.page([turn('t1'), live]);
    await settle();
    expect(
      document.querySelectorAll('details.turninfo'),
      'the running row is pinned, not drawn in the turn',
    ).toHaveLength(0);
  }

  /**
   * Finish the running turn, and let the beat hand its row back to the turn.
   *
   * `grow` is the layout the hand-over makes: the turn is taller by the row
   * the moment the beat lets it go, so it is written between the timer and
   * the flush that runs the pass - the way a browser paints the row into the
   * turn and then lays it out.
   */
  async function beat(server: ReturnType<typeof stub>, grow = 0): Promise<void> {
    server.inflight(false);
    server.page([turn('t1'), settled]);
    await vi.advanceTimersByTimeAsync(34);
    flushSync();
    expect(
      document.querySelectorAll('details.turninfo'),
      'the pin holds the finished row for its beat',
    ).toHaveLength(0);
    vi.advanceTimersByTime(450);
    if (grow > 0) {
      // The row is laid out in the turn: the browser's count and the list's
      // measurement move together, which is what a real row's growth is.
      setModel(TOTAL + grow);
      element.height = TOTAL + grow;
    }
    // The page landing and the completion each pinned the old foot; what the
    // beat itself lands is the only pin the cases below are about.
    clear();
    flushSync();
    expect(
      document.querySelectorAll('details.turninfo'),
      'and the beat hands it back to the turn',
    ).toHaveLength(1);
  }

  it('lands the row the beat hands back, with no size report at all', async () => {
    // **The turn-end metadata below the fold.** The finished row moves out of
    // the pin and into the turn at the beat with no publish behind it, so the
    // beat itself is the signal - not a size notification.
    const server = stub();
    await running(server);
    readerAt(element.height - element.viewport);
    await settle();
    clear();

    vi.useFakeTimers();
    try {
      // The timer and the layout it causes land together: the row is in the
      // turn, the turn is taller, and nothing reports a size.
      await beat(server, ROW);

      const foot = Math.floor(TOTAL + ROW);
      expect(pinned(), 'the foot the beat handed back needs is pinned').toEqual([
        { asked: foot, landed: foot - VIEWPORT },
      ]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("lands the newest row's own growth when the column's size report is the one dropped", async () => {
    // **The row has its own observer, and that is the redundancy.** A turn
    // grown after its frame's publish measures later than the pass ran, and
    // the column's content observer is the notification a browser drops under
    // load - so the row's own report, on a different node, is what lands it.
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    setModel(TOTAL + ROW);
    setElement(TOTAL + ROW, VIEWPORT);
    // Only the newest turn's own observer: every other node is skipped, the
    // column's watcher included, so the height reaches the key by that row
    // alone rather than by any row or by the content around them.
    resized(TOTAL + ROW, (node) => node.getAttribute('data-t') !== 't2');
    await settle();

    const foot = Math.floor(TOTAL + ROW);
    expect(pinned(), 'the foot the row moved is followed').toEqual([
      { asked: foot, landed: foot - VIEWPORT },
    ]);
  });

  it('lands the foot the composer took room from', async () => {
    // **The column's room is not the conversation's size.** The composer below
    // it grows on its own - a dock opening, a take's row appearing - and the
    // column's foot moves without one row of the conversation changing.
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    const roomier = VIEWPORT - 120;
    setElement(TOTAL, roomier);
    resized();
    await settle();

    expect(pinned(), 'the column re-lands on the foot its own room leaves').toEqual([
      { asked: ASKED, landed: ASKED - roomier },
    ]);
  });

  it('leaves a reader away from the foot alone through the beat and the room', async () => {
    // **The control**: both signals are heights, and a height is not a reason
    // to carry a reader who put themselves somewhere else.
    const server = stub();
    await running(server);
    readerAt(0);
    await settle();
    clear();

    vi.useFakeTimers();
    try {
      await beat(server, ROW);
      setElement(TOTAL + ROW, VIEWPORT - 120);
      resized();
      await vi.advanceTimersByTimeAsync(34);
      flushSync();

      expect(pinned(), 'a reader away from the foot stays where they left it').toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });
});

/**
 * **A document return is not a seat switch** (#2834).
 *
 * The document and the session are separate branches of the router, so opening
 * one unmounts the column and returning mounts a fresh one. The entry effect
 * re-arms the follow - #1673's rule for a seat switch - so a reader parked
 * mid-conversation is dropped to the foot on the same seat, the same
 * conversation, and a place they never left.
 *
 * The page unmounting is the router's half and the column is the one under
 * test: the return is this mount, over a conversation the connection kept.
 */
describe('a return to the seat the reader left', () => {
  /** How far a returned reader is put back: 40px rows and 10px into the second. */
  const PLACE = 50;

  /** The column, mounted, with a page on it and the reader parked mid-history. */
  async function parked(server: ReturnType<typeof stub>): Promise<void> {
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    await settle();
    layOut(40);
    readerAt(PLACE);
    await settle();
    expect(list(), 'the column is mounted with rows to hold').not.toBeNull();
    expect(element.offset, 'precondition: the reader is parked, not at the foot').toBe(PLACE);
  }

  /** The document opening: the route unmounts the column, and the browser
   *  throws the element holding the reader's offset away with it. */
  async function ontoDocument(): Promise<void> {
    if (app !== null) await unmount(app);
    app = null;
    document.body.innerHTML = '';
    element.offset = 0;
    clear();
  }

  /** The return: the same seat, a fresh column over the conversation kept. */
  function returned(server: ReturnType<typeof stub>): void {
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    // The fresh list's rows are new elements, and jsdom lays nothing out.
    layOut(40);
  }

  it('puts a parked reader back at their place, and pins nothing', async () => {
    const server = stub();
    await parked(server);

    await ontoDocument();
    returned(server);
    await settle();
    await settle();

    const foot = Math.floor(TOTAL) - VIEWPORT;
    expect(element.offset, 'the return dropped the reader to the foot').toBe(PLACE);
    // **The list moved to the row's turn before the place was held.** A fresh
    // list mounts at its start, so a row the reader left further down is
    // outside the drawn window until this scroll draws it; the stub draws
    // every row, so the call is the only half it can see.
    expect(moved(), 'the return did not scroll the list to the row it restores').toEqual([
      { at: 1, align: 'start' },
    ]);
    expect(
      pinned().filter((pin) => pin.landed === foot),
      'a return is not a seat switch: no foot pin',
    ).toEqual([]);
    expect(
      document.querySelector('button.follow'),
      'the returned reader is away from the foot, and the way back says so',
    ).not.toBeNull();
  });

  /**
   * **An ask answered before the reader leaves is not a place.**
   *
   * Following, the reader answers a prompt in the dock: the card takes the
   * column's room and the answer gives it back, with the browser carrying
   * them onto the foot the room leaves. The return then lands them at the
   * newest, still following. There was no place to begin with - a following
   * reader captures no anchor - so what this pins is that the answer's room
   * change did not make one: nothing about the round trip may park a column
   * that was at the end before it.
   */
  it('a prompt answered while following lands at the newest on the return', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    await settle();
    layOut(40);
    readerAt(FOOT);
    await settle();
    expect(following(server), 'precondition: the reader is following').toBe(true);

    setElement(TOTAL, VIEWPORT - 200);
    resized();
    await settle();
    setElement(TOTAL, VIEWPORT);
    list()?.scrolledTo(TOTAL - VIEWPORT, TOTAL, VIEWPORT);
    resized();
    await settle();

    await ontoDocument();
    returned(server);
    await settle();
    await settle();

    expect(element.offset, 'the return did not land at the newest').toBe(FOOT);
    expect(following(server), 'the return left the follow off').toBe(true);
    expect(
      document.querySelector('button.follow'),
      'a following reader was handed the way back',
    ).toBeNull();
  });

  /** The other half: a parked reader's place survives the same round trip. */
  it('a prompt answered while parked keeps the place on the return', async () => {
    const server = stub();
    await parked(server);

    setElement(TOTAL, VIEWPORT - 200);
    resized();
    await settle();
    setElement(TOTAL, VIEWPORT);
    resized();
    await settle();
    expect(element.offset, 'precondition: the parked reader held their row').toBe(PLACE);

    await ontoDocument();
    returned(server);
    await settle();
    await settle();

    expect(element.offset, 'the return lost the parked place').toBe(PLACE);
    expect(following(server), 'the return armed the follow under a parked reader').toBe(false);
    expect(
      document.querySelector('button.follow'),
      'the returned reader is away from the foot, and the way back says so',
    ).not.toBeNull();
  });

  it('leaves a restore in flight alone when the layout moves the reader short', async () => {
    // **A restore in flight is not a foot for the pin to land.** The mount
    // re-arms the hold while `restoring` still names the row to place, and a
    // re-land there writes the foot with no anchor and forgets the place the
    // reader left, so a later return cannot take them back.
    const server = stub();
    await parked(server);
    await ontoDocument();
    returned(server);

    // The follow can be armed while the restore is still placing the reader.
    const chat = conversationsFor(server.connection).live.get(
      subjectKey({ session: ORCHESTRATOR }),
    )?.chat;
    expect(chat, 'precondition: the column holds the seat conversation').toBeDefined();
    chat?.following(true);

    // The layout moves toward the foot and lands short of it, before the
    // restore's own frame runs.
    const grown = Math.floor(TOTAL + 400);
    setElement(grown, VIEWPORT);
    list()?.scrolledTo(FOOT + 100, grown, VIEWPORT);
    flushSync();

    expect(
      pinned().filter((pin) => pin.landed === grown - VIEWPORT),
      'the restore in flight is not a pin to the foot',
    ).toEqual([]);

    // Let the follow go again so the restore can finish its own placement,
    // then come back: the place has to still be the reader's.
    chat?.following(false);
    await settle();
    await ontoDocument();
    returned(server);
    await settle();
    await settle();

    expect(element.offset, 'the place survived the restore').toBe(PLACE);
  });

  /**
   * **The place is where the reader stopped, not where they first parked.**
   * Once the follow is off, another nudge changes nothing that publishes -
   * `following(false)` on an already-off flag is the same record - so a place
   * written from a publish would stay at the first nudge while the reader
   * keeps scrolling.
   */
  it('records where the reader stopped, not where they first parked', async () => {
    const server = stub();
    await parked(server);

    readerAt(30);
    await settle();

    await ontoDocument();
    returned(server);
    await settle();
    await settle();

    expect(element.offset, 'the return went to the first place the reader left').toBe(30);
  });

  /**
   * **A send that lands the foot leaves no place behind.** The reader was
   * parked, then their own message took them to the latest; the pin is where
   * that move is made, and a place left standing would drag a later document
   * return back up to the row they left.
   */
  it('keeps no place for a reader their own send carried to the foot', async () => {
    const server = stub();
    await parked(server);

    server.prompt();
    await settle();
    expect(element.offset, 'precondition: the send landed the foot').toBe(FOOT);
    clear();

    await ontoDocument();
    returned(server);
    await settle();
    await settle();

    expect(element.offset, 'the return restored the row the send left').toBe(FOOT);
  });

  /**
   * **The other direction: a place the reader gave up is not restored.** A
   * reader who scrolls back to the latest is done with their place, and the
   * foot branch that notices is what clears it; a later document return lands
   * at the latest rather than reopening the row.
   */
  it('forgets a place the reader gave up by returning to the latest', async () => {
    const server = stub();
    await parked(server);

    // An arrival arms the follow while the reader stays parked, so the trip to
    // the foot changes no published state and no pin follows it - the foot
    // branch's own clear is the only thing that can drop the place.
    const chat = conversationsFor(server.connection).live.get(
      subjectKey({ session: ORCHESTRATOR }),
    )?.chat;
    expect(chat, 'precondition: the column holds the seat conversation').toBeDefined();
    chat?.following(true);
    await settle();
    clear();

    readerAt(FOOT);
    await settle();
    clear();

    await ontoDocument();
    returned(server);
    await settle();
    await settle();

    expect(element.offset, 'the return reopened a place the reader had left').toBe(FOOT);
  });

  /**
   * The membership guard's other case: a `/new` empties the conversation under
   * the place, so the row it names is no longer one this seat holds. The return
   * lands at the latest rather than scrolling to a row the new occupant never
   * wrote.
   */
  it('lands a /new at the foot on the next document return', async () => {
    const server = stub();
    await parkedWith(server, 's1');

    // `/new` on the seat: a different claude session.
    server.replaced('s2');
    await settle();
    clear();

    await ontoDocument();
    returned(server);
    // The new occupant's page reuses the fold's own turn keys, which is what
    // makes the row's name collide: without the entry's membership guard the
    // restore would find a turn to scroll to and take the place back.
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    layOut(40);
    await settle();
    await settle();

    expect(element.offset, 'the return restored the old occupant place').toBe(
      Math.floor(TOTAL) - VIEWPORT,
    );
    expect(moved(), 'the emptied conversation has no row to scroll the list to').toEqual([]);
  });

  /**
   * **The follow flag is not the test** (#1673's own gate): an arrival re-arms
   * the follow, and the pin's condition holds the reader where they are rather
   * than carrying them down. That reader still holds a place, and a document
   * return owes it back - and the place is where they stopped, so a nudge after
   * the arm is recorded even though no publish follows it.
   */
  it('puts a parked reader back when an arrival armed the follow', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    // Enough rows to park below the disarm slack without reaching the foot.
    server.page(Array.from({ length: 30 }, (_, at) => spoken(`t${at}`)));
    await settle();
    layOut(40);

    // A first nudge parks the reader, and the follow turns off with it.
    readerAt(PLACE);
    await settle();
    expect(following(server), 'precondition: the reader parked, so the follow is off').toBe(false);

    // An arrival re-arms the follow while the reader stays parked.
    const chat = conversationsFor(server.connection).live.get(
      subjectKey({ session: ORCHESTRATOR }),
    )?.chat;
    expect(chat, 'precondition: the column holds the seat conversation').toBeDefined();
    chat?.following(true);
    await settle();
    expect(following(server), 'precondition: the arrival armed the follow').toBe(true);

    clear();

    // The return takes the place back and parks the reader, whatever the
    // follow flag said when they left. (A place inside the 48px notch is not
    // a place - the notch follows - so this reader is parked clear of it.)
    await ontoDocument();
    returned(server);
    await settle();
    await settle();

    expect(element.offset, 'the return went to the place the reader left').toBe(PLACE);
    expect(following(server), 'the return turns the follow off under the parked reader').toBe(
      false,
    );
    expect(
      pinned().filter((pin) => pin.landed === Math.floor(TOTAL) - VIEWPORT),
      'a return is not a seat switch: no foot pin',
    ).toEqual([]);
  });

  /**
   * **A restore that cannot land falls back to the foot.** An arrival arms the
   * follow under the return, and the placer will not put a following reader
   * back mid-history - so rather than stranding them at the turn's start with
   * the follow off, the column re-arms the foot and lands there.
   */
  it('falls back to the foot when the follow is armed under a return', async () => {
    const server = stub();
    await parked(server);

    await ontoDocument();
    returned(server);
    // The restore's scroll runs on the first frame; the follow is armed
    // between it and the frame that would put the row back.
    await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
    flushSync();
    const chat = conversationsFor(server.connection).live.get(
      subjectKey({ session: ORCHESTRATOR }),
    )?.chat;
    expect(chat, 'precondition: the column holds the seat conversation').toBeDefined();
    chat?.following(true);
    await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
    flushSync();
    await settle();

    expect(element.offset, 'the dropped restore left the reader at the turn start').toBe(FOOT);

    // And the return is finished with: the next one takes a fresh place, at an
    // offset the pre-fallback one does not hold.
    readerAt(30);
    await settle();
    await ontoDocument();
    returned(server);
    await settle();
    await settle();
    expect(element.offset, 'the dropped restore outlived its return').toBe(30);
  });

  /**
   * **A returning list has not measured when its first observer delivery
   * arrives.** Its estimate can fit the column while the drawn conversation
   * overflows, and a fit branch reading that estimate would re-arm the foot
   * and drop the recorded place under the restore - a short session with a few
   * long turns, exactly where a reader scrolls up, would land at the foot.
   */
  it('leaves a returning list to its restore until it has measured', async () => {
    const server = stub();
    await parked(server);

    await ontoDocument();
    // The return's list has not reported its viewport yet, and the element's
    // own box fits while the drawn rows overflow it.
    reported.viewport = 0;
    setElement(VIEWPORT, VIEWPORT);
    returned(server);
    // The observer's first delivery lands before the restore's own frame.
    resized();
    flushSync();
    // The real measure arrives, and the restore finishes.
    setMeasured(TOTAL, VIEWPORT);
    await settle();
    await settle();

    expect(element.offset, 'the unmeasured fit carried the return to the foot').toBe(PLACE);
  });

  /**
   * **And the same fit is refused on a list that HAS measured.** The restore's
   * placer owns the entry until it lands, whatever the list reports: a fit
   * that arrives between the mount and the placer's frame would otherwise
   * re-arm the foot over a reader the return is putting back.
   */
  it('does not re-arm the foot from a fit delivered under the restore', async () => {
    const server = stub();
    await parked(server);

    await ontoDocument();
    setElement(VIEWPORT, VIEWPORT);
    returned(server);
    resized();
    flushSync();
    setMeasured(TOTAL, VIEWPORT);
    await settle();
    await settle();

    expect(element.offset, 'the fit under the restore carried the reader to the foot').toBe(PLACE);
  });

  /**
   * **And a fit is no fit on a list that has not reported its viewport**,
   * after a return has landed: the estimate is not the drawn column, and
   * re-arming on it would carry a restored reader to the foot.
   */
  it('does not re-arm the foot from an unmeasured fit after the return', async () => {
    const server = stub();
    await parked(server);

    await ontoDocument();
    returned(server);
    await settle();
    await settle();
    expect(element.offset, 'precondition: the return put the reader back').toBe(PLACE);

    // The list stops reporting a viewport, and its element briefly fits.
    reported.viewport = 0;
    setElement(VIEWPORT, VIEWPORT);
    resized();
    flushSync();
    setMeasured(TOTAL, VIEWPORT);
    resized();
    await settle();

    expect(element.offset, 'the unmeasured fit reopened the foot').toBe(PLACE);
  });

  /**
   * **The restore's ladder is walked to its last rung.** A place whose turn is
   * still held but whose row is gone cannot be put back: the placer moves the
   * list to the turn once, waits its retries for the row, then gives up to the
   * foot. (The half where the row lands on a later frame needs a live list:
   * the stub draws every row it holds.)
   */
  /**
   * A place inside a LATER slice of a split turn is restored to that slice.
   *
   * The first item of a taken-apart turn is its head, tens of thousands of
   * pixels above rows further down: a restore that asked for the turn's head
   * would leave the reader at the top of the turn with the follow off, which
   * is the failure this pins. (The RESTORE_MS wait the placer does while a
   * slice draws is live-only: the test list draws every item it holds, so the
   * withheld-item timing cannot be produced here.)
   */
  it('restores a place inside a later slice of a split turn to that slice', async () => {
    const server = stub();
    clear();
    clearObservers();
    const total = 6000;
    setMeasured(total, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([splitTurn('t-big', 130)]);
    await settle();

    // The row the reader left: a unit of the fourth slice's run. The reader's
    // own words are item 0, so the run's slices are items 1 onwards.
    const items = [...document.querySelectorAll('.conv [data-t]')];
    expect(items.length, 'precondition: the turn is taken apart').toBe(6);
    const anchor = items[4]?.querySelector('.unit')?.getAttribute('data-k');
    expect(anchor, 'precondition: the fourth slice draws a row').toBeTruthy();
    if (anchor === null || anchor === undefined) return;

    // The place is the harness's own seam: what a parked reader would have
    // recorded, without the follow's disarm arithmetic in the way.
    places.keep(subjectKey({ session: ORCHESTRATOR }), null, { key: anchor, into: 10 });

    await ontoDocument();
    returned(server);
    await settle();
    await settle();

    // The restore asked the list for the slice that draws the row, not for
    // the turn's head - the whole of what the placer's item lookup does.
    expect(moved().at(-1)?.at, 'the restore asked for the slice, not the head').toBe(4);
  });

  it('gives up a place whose row is gone while its turn survives', async () => {
    const server = stub();
    await parked(server);

    // The place keeps a turn this conversation still holds, but names a row it
    // no longer draws - the re-key a fold can make in place.
    const which = subjectKey({ session: ORCHESTRATOR });
    const place = places.of(which);
    expect(place, 'precondition: the column recorded a place').toBeDefined();
    if (place !== undefined) {
      const turn = place.anchor.key.slice(0, place.anchor.key.indexOf(':'));
      places.keep(which, place.session, { key: `${turn}:gone`, into: place.anchor.into });
    }

    await ontoDocument();
    returned(server);
    await settle();
    await settle();
    await settle();

    expect(moved(), 'the placer moved the list to the surviving turn once').toEqual([
      { at: 1, align: 'start' },
    ]);
    expect(element.offset, 'the missing row ended the restore at the foot').toBe(FOOT);
  });

  /**
   * The guard on the other side: a seat the reader has never parked on opens
   * at the latest, and a seat that holds a place reopens it. The switch is
   * the same mounted column taking a different slot, which is what the app
   * does.
   */
  it('opens an unvisited seat at the foot and a parked one at its place', async () => {
    const server = stub();
    const seat = writable(ORCHESTRATOR);
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Seats, {
      target: document.body,
      props: { seat, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    await settle();
    layOut(40);
    readerAt(PLACE);
    await settle();
    clear();

    seat.set(OTHER);
    flushSync();
    server.page([spoken('o1'), spoken('o2')], OTHER);
    await settle();

    expect(element.offset, 'the switch did not open the new seat at its latest').toBe(
      Math.floor(TOTAL) - VIEWPORT,
    );

    // **And back to the seat that holds a place.** A seat switch is an entry
    // like any other now: the conversation was parked at `PLACE`, so the
    // switch back puts the reader there rather than at the foot. The rows
    // this seat's conversation draws are new elements, and jsdom lays nothing
    // out.
    seat.set(ORCHESTRATOR);
    flushSync();
    layOut(40);
    await settle();
    await settle();

    expect(element.offset, 'the switch back reopened the place the seat was left at').toBe(PLACE);
  });
});

/**
 * A conversation parked mid-history, over a column the test can then drive.
 *
 * Three turns with words, so the rows the anchor names exist, and a 40px row
 * the place arithmetic is read against.
 */
async function parkedColumn(server: ReturnType<typeof stub>): Promise<void> {
  clear();
  clearObservers();
  setMeasured(TOTAL, VIEWPORT);
  app = mount(Chat, {
    target: document.body,
    props: { slot: ORCHESTRATOR, connection: server.connection },
  });
  flushSync();
  server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
  await settle();
  layOut(40);
  readerAt(50);
  await settle();
  expect(list(), 'the column is mounted with rows to hold').not.toBeNull();
  expect(element.offset, 'precondition: the reader is parked').toBe(50);
}

/** A column parked mid-history with its occupant's id already known. */
async function parkedWith(server: ReturnType<typeof stub>, session: string): Promise<void> {
  clear();
  clearObservers();
  setMeasured(TOTAL, VIEWPORT);
  app = mount(Chat, {
    target: document.body,
    props: { slot: ORCHESTRATOR, connection: server.connection },
  });
  flushSync();
  server.session(session);
  server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
  await settle();
  layOut(40);
  readerAt(50);
  await settle();
  expect(element.offset, 'precondition: the reader is parked').toBe(50);
  expect(
    places.of(subjectKey({ session: ORCHESTRATOR }))?.session,
    'precondition: the place is tagged with the occupant',
  ).toBe(session);
}

/** The count drawn on the circle, or null while it draws none. */
function badge(): string | null {
  return document.querySelector('button.follow .n')?.textContent?.trim() ?? null;
}

/** The seat's follow flag, which the entry, a send and a notch return change. */
function following(server: ReturnType<typeof stub>): boolean | undefined {
  const chat = conversationsFor(server.connection).live.get(
    subjectKey({ session: ORCHESTRATOR }),
  )?.chat;
  return chat === undefined ? undefined : get(chat.value).following;
}

/** The viewport offset of the row the reader's top edge is on. */
function topRowTop(): number | null {
  const root = document.querySelector('.conv');
  const live = root === null ? [] : [...root.querySelectorAll('.turn [data-k]')];
  for (const row of live) {
    const box = row.getBoundingClientRect();
    if (box.bottom > 0) return box.top;
  }
  return null;
}

describe('a saved place outliving the connection', () => {
  it('keeps the place a conversation was left at across a new connection', async () => {
    const first = stub();
    await parkedColumn(first);
    expect(
      places.of(subjectKey({ session: ORCHESTRATOR })),
      'the place is recorded while the reader is parked',
    ).toBeDefined();

    // The document goes, and the socket comes back as a NEW connection: the
    // conversation it held went with the old one, and so did every map the
    // connection owned. The production release step runs first, so the test
    // exercises the path a closed seat takes rather than only the unmount.
    if (app !== null) await unmount(app);
    app = null;
    releaseConversation(first.connection, subjectKey({ session: ORCHESTRATOR }));
    document.body.innerHTML = '';
    element.offset = 0;
    clear();

    const second = stub();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: second.connection },
    });
    flushSync();
    second.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    layOut(40);
    await settle();
    await settle();

    expect(element.offset, 'the reconnect reopened the place the reader left').toBe(50);
  });

  it("releases a seat's conversation and keeps its place", async () => {
    const server = stub();
    await parkedColumn(server);
    const key = subjectKey({ session: ORCHESTRATOR });
    const held = conversationsFor(server.connection);
    const live = held.live.get(key);
    expect(live, 'precondition: the seat is live').toBeDefined();
    expect(held.kept.get(key), 'precondition: the conversation is kept').toBeDefined();
    expect(places.of(key), 'precondition: the place is recorded').toBeDefined();
    if (live === undefined) return;
    const before = get(live.chat.value);

    // **A second seat is the rest of the fleet.** The release must take only
    // the one seat's entries: a clear of the whole map reads identically on a
    // connection that held only this seat.
    const other = subjectKey({ session: OTHER });
    held.kept.set(other, get(live.chat.value));
    held.live.set(other, { connection: server.connection, chat: live.chat, stop: () => undefined });
    const splits = splitsFor(server.connection, key);
    expect(held.splitTracking.get(key), 'precondition: the seat tracks its turns').toBe(splits);
    expect(splits.whole.size, 'precondition: the seat recorded its whole turns').toBeGreaterThan(0);
    const otherSplits = splitsFor(server.connection, other);

    releaseConversation(server.connection, key);

    expect(held.live.get(key), "the released seat's entry is gone").toBeUndefined();
    expect(held.kept.get(key), 'the conversation went with the seat').toBeUndefined();
    expect(held.splitTracking.get(key), 'the split tracking went with the seat').toBeUndefined();
    expect(places.of(key), 'the place stays for a reconnect').toBeDefined();
    expect(held.kept.get(other), "another seat's conversation stays").toBeDefined();
    expect(held.live.get(other), 'and its open conversation too').toBeDefined();
    expect(held.splitTracking.get(other), 'and its split tracking stays').toBe(otherSplits);

    // **The listeners stop with it, which is what `stop` is for.** A frame on
    // the seat must not move the released conversation: without the call it
    // keeps folding a successor's frames into an object nothing draws.
    server.frame();
    await settle();
    expect(get(live.chat.value), 'the released conversation stopped folding the successor').toBe(
      before,
    );
  });

  it('opens a different claude session at the latest, whatever the slot was left holding', async () => {
    const server = stub();
    await parkedWith(server, 's1');

    // `/resume` to another claude session id: the same slot, a new
    // conversation. The place belonged to the occupant that left.
    server.replaced('another-session');
    await settle();
    expect(
      places.of(subjectKey({ session: ORCHESTRATOR })),
      'the old place is gone',
    ).toBeUndefined();

    clear();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    layOut(40);
    await settle();

    expect(element.offset, 'the new session opened at the old place').toBe(
      Math.floor(TOTAL) - VIEWPORT,
    );
  });

  it('keeps the place through a re-spawn that resumes the same claude session', async () => {
    const server = stub();
    await parkedWith(server, 's1');

    // A replacement with the SAME claude session is the same conversation,
    // so the place is not the outgoing occupant's to lose.
    server.replaced('s1');
    await settle();
    expect(
      places.of(subjectKey({ session: ORCHESTRATOR })),
      'the place survived its own',
    ).toBeDefined();

    // The successor's page, then a document return: the row is owed back.
    // **The element starts at the top**, or the offset the outgoing list left
    // would read as the place whether or not the reload restored one.
    element.offset = 0;
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    layOut(40);
    await settle();
    await settle();

    // **The reload places the reader on the seat, not only on a later
    // return.** The same-id replacement is the conversation reloading, so the
    // row it draws first must be the place the reader left.
    expect(element.offset, 'the re-spawn put the reader back on their row').toBe(50);

    if (app !== null) await unmount(app);
    app = null;
    document.body.innerHTML = '';
    element.offset = 0;
    clear();
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    layOut(40);
    await settle();
    await settle();

    expect(element.offset, 'the return reopened the place it kept').toBe(50);
  });

  it('arms the restore when a same-id reload lacks the parked row', async () => {
    // **The reload's first page can start below the reader's row.** Arming the
    // restore on the replacement is what asks for the page above; without it
    // the column treats the row as gone and goes to the latest.
    const server = stub();
    await parkedWith(server, 's1');
    element.offset = 0;
    server.replaced('s1');
    await settle();
    clear();

    server.page([spoken('n1'), spoken('n2'), spoken('n3')], ORCHESTRATOR, 'cursor-above');
    layOut(40);
    await settle();
    await settle();

    expect(server.asks, 'the reload asked for the page that carries the parked row').toContain(
      'cursor-above',
    );
  });

  it('does not re-arm an older-page walk for a given-up place on a same-id reload', async () => {
    // A place whose restore exhausted reachable history is not reopened by a
    // same-id reload: the reload still asks its newest page, but no older
    // page is walked for the given-up row.
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.session('s1');
    server.page([spoken('t1'), spoken('t2')]);
    layOut(40);
    await settle();
    expect(element.offset, 'precondition: the reader is at the foot').toBe(FOOT);

    const which = subjectKey({ session: ORCHESTRATOR });
    places.keep(which, 's1', { key: 't-gone:u-gone#0', into: 10 });
    places.markGivenUp(which);
    element.offset = 0;
    server.replaced('s1');
    await settle();
    clear();

    server.page([spoken('n1'), spoken('n2'), spoken('n3')], ORCHESTRATOR, 'cursor-above');
    layOut(40);
    await settle();
    await settle();

    expect(server.asks, 'the reload does not walk older pages for a given-up place').not.toContain(
      'cursor-above',
    );
    expect(places.of(which), 'the given-up place stays recorded for a held row').toBeDefined();
    expect(element.offset, 'the reader lands at the latest').toBe(FOOT);
  });

  it('opens a same-id reload at the element foot when the model lags', async () => {
    // **The merge-holder.** A re-spawn that resumes the same claude session
    // reloads the record and mounts a new list, and the model has not
    // measured the rows already in the element. A first pin that holds at the
    // model's short foot lands the reader above the conversation and walks
    // them down as the measurement catches up - the maintainer's "starts somewhere up
    // and then scrolls down". The open must write the element's own foot.
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.session('s1');
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    await settle();
    expect(element.offset, 'precondition: the reader is at the foot').toBe(FOOT);
    clear();

    // The element already counts the successor's rows; the list has not
    // measured them.
    setModel(TOTAL);
    setElement(TOTAL + 2000, VIEWPORT);
    server.replaced('s1');
    await settle();
    clear();

    server.page([spoken('n1'), spoken('n2'), spoken('n3')]);
    layOut(40);
    await settle();

    const grown = Math.floor(TOTAL + 2000);
    expect(pinned(), "the reload placed the reader at the element's foot").toEqual([
      { asked: grown, landed: grown - VIEWPORT },
    ]);
    expect(element.offset, 'and the reader is there').toBe(grown - VIEWPORT);
  });

  it('keeps placing a same-id reload on the pass after it, while the model still lags', async () => {
    // **A remount re-opens the walk one pass later.** The reload places its
    // reader on the first pin; the pass after it is the settle's, and it must
    // not hold at the model's short foot. Clearing the settle only on a seat
    // switch is how this came back on `/resume` and on a re-spawn.
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.session('s1');
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    await settle();
    expect(element.offset, 'precondition: the reader is at the foot').toBe(FOOT);
    clear();

    setModel(TOTAL);
    setElement(TOTAL + 2000, VIEWPORT);
    server.replaced('s1');
    await settle();
    clear();

    server.page([spoken('n1'), spoken('n2'), spoken('n3')]);
    layOut(40);
    await settle();
    clear();

    server.frame();
    await settle();

    const grown = Math.floor(TOTAL + 2000);
    expect(pinned(), 'the settle after the reload places the reader again').toEqual([
      { asked: grown, landed: grown - VIEWPORT },
    ]);
    expect(element.offset, 'and the reader never left it').toBe(grown - VIEWPORT);
  });

  it('restores the same row and offset after a live turn grows while the reader is away', async () => {
    // **The reported defect's shape.** The reader parks mid-history while the
    // newest turn is still being written, leaves the seat, and the turn keeps
    // growing under them. The return owes the row they stopped on, at the
    // offset they held - the growing turn is below it and may not move them.
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    await settle();
    layOut(40);

    // A live turn opens and streams, so the newest row is being written.
    server.forged('stream');
    server.frame();
    await settle();
    layOut(40);

    // The reader parks on a page row, five pixels into it.
    readerAt(50);
    await settle();
    const which = subjectKey({ session: ORCHESTRATOR });
    const place = places.of(which);
    expect(place, 'the park recorded a place').toBeDefined();
    if (place === undefined) return;
    expect(place.anchor.into, 'the place is the row under the edge').toBe(10);
    clear();

    // The document goes; the live turn keeps growing while the reader is away.
    if (app !== null) await unmount(app);
    app = null;
    document.body.innerHTML = '';
    element.offset = 0;
    clear();
    server.frame();
    server.frame();
    server.frame();
    await settle();

    // The return puts them on the same row, at the same offset.
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    layOut(40);
    await settle();
    await settle();

    expect(element.offset, 'the return moved the reader off their row').toBe(50);
    const row = document.querySelector(`[data-k="${CSS.escape(place.anchor.key)}"]`);
    expect(row, 'the row the place names is on screen').not.toBeNull();
    if (row !== null) {
      const box = document.querySelector('.conv')?.getBoundingClientRect();
      expect(
        Math.round(((row.getBoundingClientRect().top ?? 0) - (box?.top ?? 0)) * 100) / 100,
        'the row sits where the reader left it',
      ).toBe(-10);
    }
  });

  it('pages above a new connection until it reaches the parked row', async () => {
    // **A new connection's first page is the newest turns.** A reader parked
    // deeper than that page is not a reader whose row is gone: the place is
    // kept, the history above is asked for, and the page that carries the row
    // places them on it. Deleting the place here was the silent loss the book
    // now rules out.
    const first = stub();
    await parkedWith(first, 's1');
    if (app !== null) await unmount(app);
    app = null;
    document.body.innerHTML = '';
    element.offset = 0;
    clear();

    const second = stub();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: second.connection },
    });
    flushSync();
    // The newest page starts above the row the reader held, and says there is
    // more above it.
    second.session('s1');
    second.page([spoken('n1'), spoken('n2'), spoken('n3')], ORCHESTRATOR, 'cursor-above');
    layOut(40);
    await settle();
    await settle();

    expect(
      second.asks,
      'the restore asked for the page above instead of forgetting the place',
    ).toContain('cursor-above');
    expect(
      places.of(subjectKey({ session: ORCHESTRATOR })),
      'and the place is still held',
    ).toBeDefined();

    // The page above carries the row, and the reader is placed on it.
    second.page([spoken('t1'), spoken('t2'), spoken('t3')], ORCHESTRATOR, null);
    layOut(40);
    await settle();
    await settle();

    expect(element.offset, 'the page that carried the row placed the reader on it').toBe(50);
  });

  it('keeps the place when the restore budget runs out above the row', async () => {
    // **A page that never carries the row inside the budget.** The history
    // above is still loadable, so the place is not the conversation's to
    // forget: the reader goes to the latest, and the stored place stays for
    // the next return. The old entry forgot it through the landing's own pin.
    const first = stub();
    await parkedWith(first, 's1');
    if (app !== null) await unmount(app);
    app = null;
    document.body.innerHTML = '';
    element.offset = 0;
    clear();

    const second = stub();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: second.connection },
    });
    flushSync();
    second.session('s1');
    second.page([spoken('n1'), spoken('n2'), spoken('n3')], ORCHESTRATOR, 'cursor-above');
    layOut(40);
    await settle();
    await settle();

    // The budget is 1200ms; jump the clock past it and hand the restore a
    // page that still does not carry the row.
    const clock = vi.spyOn(Date, 'now').mockReturnValue(Date.now() + 2_000);
    try {
      second.page([spoken('n4'), spoken('n5')], ORCHESTRATOR, 'cursor-above');
      layOut(40);
      await settle();
      await settle();
    } finally {
      clock.mockRestore();
    }

    expect(
      places.of(subjectKey({ session: ORCHESTRATOR })),
      'the give-up kept the place for the next return',
    ).toBeDefined();
    expect(element.offset, 'and carried the reader to the latest').toBe(
      Math.floor(TOTAL) - VIEWPORT,
    );
  });

  it('keeps a place when a reconnect names the same claude session', async () => {
    const first = stub();
    await parkedWith(first, 's1');
    if (app !== null) await unmount(app);
    app = null;
    document.body.innerHTML = '';
    element.offset = 0;
    clear();

    const second = stub();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: second.connection },
    });
    flushSync();
    // The occupant first, as a subscribe answers, then the page.
    second.session('s1');
    second.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    layOut(40);
    await settle();
    await settle();

    expect(element.offset, 'the same occupant took its place back').toBe(50);
  });

  it('drops a place when a reconnect names a different claude session', async () => {
    const first = stub();
    await parkedWith(first, 's1');
    if (app !== null) await unmount(app);
    app = null;
    document.body.innerHTML = '';
    element.offset = 0;
    clear();

    const second = stub();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: second.connection },
    });
    flushSync();
    second.session('s2');
    second.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    layOut(40);
    await settle();
    await settle();

    expect(element.offset, 'a different occupant opened at the latest').toBe(
      Math.floor(TOTAL) - VIEWPORT,
    );
    expect(
      places.of(subjectKey({ session: ORCHESTRATOR })),
      'and the place went with the occupant that left',
    ).toBeUndefined();
  });

  it('lands a same-seat occupant change at once, not on a glide', async () => {
    // **A successor's first pin is a first pin.** The previous conversation's
    // foot is not this one's, so the new conversation lands at once rather
    // than sliding in from the old offset (the book's "a first pin, a
    // switch's or a return's, lands at once").
    const server = stub();
    await parkedWith(server, 's1');
    clear();

    vi.stubGlobal('matchMedia', () => ({ matches: false }));
    server.replaced('another-session');
    await settle();
    clear();

    server.page([spoken('n1'), spoken('n2'), spoken('n3')]);
    layOut(40);
    await settle();

    expect(element.offset, 'the successor opened at the latest').toBe(FOOT);
    expect(pinned().length, 'the first pin was one write, not a glide').toBe(1);
  });
});

describe('the badge on the way back', () => {
  it('counts the turns appended since parking once each, and clears on the way back', async () => {
    const server = stub();
    await parkedColumn(server);
    expect(badge(), 'nothing has been appended yet').toBeNull();

    // A turn appended while the reader is parked.
    server.forged('cron');
    await settle();
    expect(badge(), 'the appended turn is counted').toBe('1');

    // A chunk joining the turn that opened is not a second turn.
    server.frame();
    await settle();
    expect(badge(), 'a streamed chunk is not a turn of its own').toBe('1');

    // A prompt opens the next turn only once the one before it settled.
    server.result();
    server.forged('peer');
    await settle();
    expect(badge(), 'the second turn is counted').toBe('2');

    // Nine or more reads as 9+, which is the cap the circle draws.
    for (const source of ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h']) {
      server.result();
      server.forged(source);
      await settle();
    }
    expect(badge(), 'the count caps at nine or more').toBe('9+');

    const back = document.querySelector('button.follow');
    expect(back, 'precondition: the way back is drawn').not.toBeNull();
    back?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    await settle();

    expect(badge(), 'following clears the badge').toBeNull();
    expect(element.offset, 'and the circle lands the foot').toBe(FOOT);

    // **A count that was cleared does not come back with the next park.**
    // The circle is gone at the foot, so reading its absence there proves
    // nothing; the park after it is what says the count itself was reset.
    readerAt(50);
    await settle();
    expect(badge(), 'the cleared count reopened with the next park').toBeNull();
  });

  it('does not count a zero-row turn appended while parked', async () => {
    const server = stub();
    await parkedColumn(server);
    expect(badge(), 'nothing appended yet').toBeNull();

    server.page([
      spoken('t1'),
      spoken('t2'),
      spoken('t3'),
      {
        key: 't-zero',
        messages: [
          {
            type: 'system',
            subtype: 'task_notification',
            task_id: 't-in',
            tool_use_id: 'call-inner',
            status: 'completed',
            output_file: '',
            summary: 'done',
            uuid: 'n-zero',
            session_id: 's',
            parent_tool_use_id: 'call-dispatch',
          },
        ],
      },
    ]);
    await settle();
    expect(badge(), 'a turn with no item is not announced').toBeNull();
  });

  it('counts a zero-row turn once it draws its first row', async () => {
    const server = stub();
    await parkedColumn(server);
    expect(badge(), 'nothing appended yet').toBeNull();

    server.page([
      spoken('t1'),
      spoken('t2'),
      spoken('t3'),
      {
        key: 't-zero',
        messages: [
          {
            type: 'system',
            subtype: 'task_notification',
            task_id: 't-in',
            tool_use_id: 'call-inner',
            status: 'completed',
            output_file: '',
            summary: 'done',
            uuid: 'n-zero',
            session_id: 's',
            parent_tool_use_id: 'call-dispatch',
          },
        ],
      },
    ]);
    await settle();
    expect(badge(), 'a turn with no item is not announced').toBeNull();

    // A frame that draws joins the newest turn, giving it its first row.
    server.frame();
    await settle();
    expect(badge(), 'the turn is counted once it draws a row').toBe('1');
  });

  it('counts a send the reader made on another client, and does not carry them to it', async () => {
    // **`source: 'you'` is every client of the reader, not this one.** The
    // press that carries a parked reader to the foot is the one made here,
    // under their own eye; the phone's message lands below them and rides the
    // badge like any other turn they were away for.
    const server = stub();
    await parkedColumn(server);
    expect(badge(), 'nothing appended yet').toBeNull();

    server.remotePrompt();
    await settle();

    expect(badge(), "the phone's send is counted").toBe('1');
    expect(element.offset, 'and the reader stays where they are').toBe(50);
  });

  it('counts the first turn after a switch into a seat left parked', async () => {
    // **The marker is the column's, not the seat's.** The arriving seat is
    // already parked and keeps its turns, so the badge's `!parked` clear
    // never runs on it: the switch's own run must arm its marker before the
    // first arrival, or that arrival is the run that arms it and the badge
    // never counts the turn that woke it.
    const seat = writable(ORCHESTRATOR);
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Seats, {
      target: document.body,
      props: { seat, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2')]);
    await settle();
    layOut(40);

    // An earlier visit parks the other seat, so it is already parked when the
    // reader comes back to it.
    seat.set(OTHER);
    flushSync();
    server.page([spoken('o1'), spoken('o2')], OTHER);
    await settle();
    layOut(40);
    readerAt(0);
    await settle();

    // Back to the first seat, and park it: its marker is the one the next
    // switch has to drop.
    seat.set(ORCHESTRATOR);
    flushSync();
    await settle();
    layOut(40);
    readerAt(0);
    await settle();
    expect(badge(), 'nothing has been appended yet').toBeNull();

    // The switch into the parked seat, and one arrival.
    seat.set(OTHER);
    flushSync();
    server.forgedOn(OTHER);
    await settle();

    expect(badge(), 'the first turn after the switch is counted').toBe('1');
  });

  it('keeps a parked reader where they scrolled when a frame lands', async () => {
    // **The re-arm is the replacement's, not every publish's.** With an id
    // known, a run on any publish would take the viewport back to the place
    // the reader left: they scroll to 200 as a frame lands, and the return
    // placer drags them to 50.
    const server = stub();
    await parkedWith(server, 's1');
    clear();

    readerAt(70);
    server.frame();
    await settle();

    expect(element.offset, 'the reader keeps the row they scrolled to').toBe(70);
    expect(following(server), 'and the follow stays off').toBe(false);
  });

  it('carries the reader for a send whose echo it never held', async () => {
    // **The id is the send's own, wherever it left from.** A takeover answer,
    // a palette command and a review or document nudge carry no echo of their
    // own, and the echo the composer posts can be cleared by a word match
    // before its frame arrives. The minted id is what still says the words
    // are this client's, so a parked reader is carried to the foot instead of
    // counting their own send in the badge.
    const server = stub();
    // **An id is known here on purpose.** A same-id re-arm that ran on every
    // publish would switch the follow off and take the reader back to their
    // old place as this send lands, which is how the bug hid behind the
    // id-less parked fixtures.
    await parkedWith(server, 's1');
    readerAt(0);
    await settle();
    expect(following(server), 'precondition: the reader is parked').toBe(false);
    clear();

    echoes.remember(subjectKey({ session: ORCHESTRATOR }), 'pressed-here');
    server.ownFrame('pressed-here', 'what is this');
    await settle();

    expect(following(server), "the reader's own send carried them to the foot").toBe(true);
    expect(element.offset, 'and the column is there').toBe(FOOT);
  });
});

describe('the motion of a following column', () => {
  /**
   * A manual animation clock, so a glide is observed frame by frame rather
   * than waited out in real time. The column publishes on a frame as well,
   * so pumping is what runs the follow's own pass.
   */
  function clock(): { pump: (ms: number) => Promise<void>; stop: () => void } {
    let now = 0;
    const queue = new Map<number, FrameRequestCallback>();
    let next = 1;
    const realRaf = globalThis.requestAnimationFrame;
    const realCancel = globalThis.cancelAnimationFrame;
    const nowSpy = vi.spyOn(performance, 'now').mockImplementation(() => now);
    vi.stubGlobal('requestAnimationFrame', (fn: FrameRequestCallback) => {
      const id = next;
      next += 1;
      queue.set(id, fn);
      return id;
    });
    vi.stubGlobal('cancelAnimationFrame', (id: number) => {
      queue.delete(id);
    });
    return {
      pump: async (ms: number) => {
        now += ms;
        for (const [id, fn] of [...queue]) {
          queue.delete(id);
          fn(now);
        }
        flushSync();
        // **Let the write's scroll event run before the next frame.** A real
        // browser delivers it between frames and the column's guard reads it;
        // a pump that never yields would let a glide that dies on its first
        // clamp read as one that eased all the way.
        await new Promise((resolve) => setTimeout(resolve, 0));
      },
      stop: () => {
        nowSpy.mockRestore();
        vi.stubGlobal('requestAnimationFrame', realRaf);
        vi.stubGlobal('cancelAnimationFrame', realCancel);
      },
    };
  }

  it('glides toward the moving foot on an append and on a stream growth', async () => {
    // The landing that opens the column is the suite's instant one; the
    // motion starts with the append this case is about.
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    await settle();
    layOut(40);
    expect(element.offset, 'precondition: the landing is at the foot').toBe(FOOT);
    clear();

    // No reduced-motion preference: this is the reader the glide is for.
    vi.stubGlobal('matchMedia', () => ({ matches: false }));
    const hand = clock();
    try {
      // The turn appends and the column's own foot moves with it. The element
      // reports whole pixels, so that is the foot the landing reaches.
      const moved = Math.floor(TOTAL + 200) - VIEWPORT;
      reported.size = TOTAL + 200;
      setElement(TOTAL + 200, VIEWPORT);
      server.forged('one');
      await hand.pump(0);
      await hand.pump(16);
      const first = element.offset;
      expect(first, 'the column jumped to the foot instead of gliding').toBeLessThan(moved);
      expect(first, 'and it did move toward it').toBeGreaterThan(FOOT);
      // **The ease is spread across the glide, not spent in its first third.**
      // A tween aimed at the raw `scrollHeight` asks for a value past the
      // clamp from early on: the viewport arrives while most of the duration
      // is still to run and sits there. At 64ms of 160 the column must still
      // be travelling.
      for (let at = 0; at < 3; at += 1) await hand.pump(16);
      expect(element.offset, 'the ease reached the foot before its time').toBeLessThan(moved);
      for (let at = 0; at < 7; at += 1) await hand.pump(16);
      expect(element.offset, 'the glide lands the measured foot').toBe(moved);
      expect(
        pinned().length,
        'the glide wrote its frames rather than dying on the clamp',
      ).toBeGreaterThanOrEqual(6);

      // A row that grows under the finger during a stream is the same glide.
      clear();
      const grown = Math.floor(TOTAL + 400) - VIEWPORT;
      reported.size = TOTAL + 400;
      setElement(TOTAL + 400, VIEWPORT);
      resized(60);
      flushSync();
      await hand.pump(0);
      await hand.pump(16);
      expect(element.offset, 'the stream growth glided rather than jumped').toBeLessThan(grown);
      expect(element.offset, 'and it glided to the foot it measured').toBeGreaterThan(moved);
    } finally {
      hand.stop();
    }
  });

  it("keeps the follow when a layout move interrupts a send's glide", async () => {
    // **A correction half way through the landing is not the reader leaving.**
    // The send armed the follow and the column is gliding to the foot; a
    // hand-less layout move lands mid-travel. Stopping the glide there is
    // right, but reading the stop as the reader would strand them with the
    // follow switched off by a move they never made.
    const server = stub();
    await draw(server);
    layOut(40);
    readerAt(50);
    await settle();
    expect(element.offset, 'precondition: the reader is parked').toBe(50);

    vi.stubGlobal('matchMedia', () => ({ matches: false }));
    const hand = clock();
    try {
      server.prompt();
      await hand.pump(0);
      await hand.pump(16);
      const mid = element.offset;
      expect(mid, 'precondition: the send is gliding to the foot').toBeGreaterThan(50);
      expect(mid, 'precondition: and it has not arrived').toBeLessThan(FOOT);

      // A layout move the glide did not write, with no hand behind it.
      list()?.scrolledTo(mid - 100, TOTAL, VIEWPORT);
      flushSync();
      expect(following(server), 'the layout move switched the follow off').toBe(true);

      for (let at = 0; at < 12; at += 1) await hand.pump(16);
      expect(element.offset, 'the column still carried the reader to the foot').toBe(FOOT);
    } finally {
      hand.stop();
    }
  });

  it('keeps following when the dock gives the column its room back mid-glide', async () => {
    // **An answered ask is a room change, and the foot moves with it.** The
    // composer collapses when the prompt is answered and the column takes the
    // room, so the foot comes up and the browser clamps the reader onto it. A
    // following column has to still be following after that: answering is not
    // the reader leaving, and the next message must carry them.
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    await settle();
    layOut(40);
    expect(element.offset, 'precondition: the landing is at the foot').toBe(FOOT);
    clear();

    vi.stubGlobal('matchMedia', () => ({ matches: false }));
    const hand = clock();
    try {
      // The ask arrives: the dock takes 200px of the column, the foot drops,
      // and the observer follows it down by gliding to the risen end.
      setElement(TOTAL, VIEWPORT - 200);
      resized();
      await hand.pump(0);
      await hand.pump(16);
      const dropped = Math.floor(TOTAL) - (VIEWPORT - 200);
      expect(
        element.offset,
        'precondition: the column is gliding toward the foot the dock left',
      ).toBeGreaterThan(FOOT);
      expect(element.offset, 'precondition: and the glide has not arrived').toBeLessThan(dropped);

      // The reader answers: the dock gives the room back and the browser
      // clamps the reader onto the foot it now leaves. **The clamp is the
      // element's size change alone, and the observer's report comes after
      // the glide has had its frames**: a report before them starts a fresh
      // glide whose completion is the one under test only by accident, and a
      // scroll event of the test's own making is read as a foreign move that
      // stops the tween before its completion ever runs. This is the shape
      // the phone delivers, and it is what fails without the fix.
      setElement(TOTAL, VIEWPORT);
      for (let at = 0; at < 12; at += 1) await hand.pump(16);
      resized();
      await hand.pump(16);

      // The turn carries on, and the next message must carry the reader.
      clear();
      setElement(TOTAL + 120, VIEWPORT);
      setModel(TOTAL + 120);
      server.frame();
      resized();
      for (let at = 0; at < 12; at += 1) await hand.pump(16);
      expect(following(server), 'the answered ask left the follow off').toBe(true);
      expect(element.offset, 'the answered ask did not carry the reader').toBe(
        Math.floor(TOTAL + 120) - VIEWPORT,
      );
      expect(
        pinned().filter((pin) => pin.landed === Math.floor(TOTAL + 120) - VIEWPORT),
        'the answered ask left the column not following',
      ).not.toEqual([]);
    } finally {
      hand.stop();
    }
  });

  it("keeps a glide's landing at the end the list has measured, not the element's", async () => {
    // **The retained half of the landing's condition.** Where the list lags
    // the element - the browser counts a row the measurement has not caught
    // up with - the pin holds at the measured end by design, and the
    // completion must call that a landing at the foot. Judged against the
    // element's own end alone, it reads as short: the same park-at-the-foot
    // with the way back drawn, on the #1710 path rather than a room change.
    const server = stub();
    await draw(server);
    layOut(40);
    readerAt(FOOT);
    await settle();
    clear();

    vi.stubGlobal('matchMedia', () => ({ matches: false }));
    const hand = clock();
    try {
      vi.mocked(noteScrollMove).mockClear();
      // A growth starts the glide toward the end the list measured.
      setElement(TOTAL + 200, VIEWPORT);
      reported.size = TOTAL + 200;
      server.forged('one');
      await hand.pump(0);
      await hand.pump(16);

      // Mid-glide the element runs ahead of the measurement, and no report
      // is delivered: the tween keeps its target and completes on the end
      // the list has, while the element's own end is further down.
      setElement(TOTAL + 400, VIEWPORT);
      for (let at = 0; at < 12; at += 1) await hand.pump(16);
      expect(following(server), 'the landing at the measured end switched the follow off').toBe(
        true,
      );
      // **The echo records the layout the pin landed in, not the one before
      // it**: the element's own count, which the tween's frames were clamped
      // into, rather than the measured end the record cannot see.
      expect(
        noteScrollMove,
        "the landing's echo records the sizes it landed in",
      ).toHaveBeenCalledWith(
        expect.objectContaining({ pin: true, height: Math.floor(TOTAL + 400), room: VIEWPORT }),
      );
      expect(
        document.querySelector('button.follow'),
        'a following reader was parked on the end the list had measured',
      ).toBeNull();

      // The measurement catches up, and the next message must carry them.
      clear();
      setElement(TOTAL + 520, VIEWPORT);
      reported.size = TOTAL + 520;
      server.frame();
      resized();
      for (let at = 0; at < 12; at += 1) await hand.pump(16);
      expect(pinned().at(-1)?.landed, 'the column did not follow the next message').toBe(
        Math.floor(TOTAL + 520) - VIEWPORT,
      );
    } finally {
      hand.stop();
    }
  });

  it('disarms when a small up-scroll stops a glide mid-stream', async () => {
    // **A gesture that stops a glide leaves the reader where it reached.**
    // `placed` is the offset the disarm compares against; a stale foot from
    // before the growth would let a small up-scroll inside the notch fail the
    // disarm, and the next growth would carry the reader back (#1673).
    const server = stub();
    await draw(server);
    layOut(40);
    expect(element.offset, 'precondition: the landing is at the foot').toBe(FOOT);
    clear();

    vi.stubGlobal('matchMedia', () => ({ matches: false }));
    const hand = clock();
    try {
      // A stream growth starts a glide toward the new foot.
      const grown = Math.floor(TOTAL + 200) - VIEWPORT;
      reported.size = TOTAL + 200;
      setElement(TOTAL + 200, VIEWPORT);
      server.forged('one');
      await hand.pump(0);
      await hand.pump(16);
      const mid = element.offset;
      expect(mid, 'precondition: the glide is in flight').toBeGreaterThan(FOOT);
      expect(mid, 'precondition: and it has not arrived').toBeLessThan(grown);

      // The reader wheels up a little, stopping the glide inside the notch.
      document
        .querySelector('.conv')
        ?.dispatchEvent(new WheelEvent('wheel', { deltaY: -10, bubbles: true }));
      list()?.scrolledTo(mid - 10, TOTAL + 200, VIEWPORT);
      await hand.pump(16);

      expect(following(server), 'the small up-scroll disarmed the follow').toBe(false);

      // The next growth must not carry them back.
      reported.size = TOTAL + 400;
      setElement(TOTAL + 400, VIEWPORT);
      server.forged('two');
      for (let at = 0; at < 12; at += 1) await hand.pump(16);
      expect(element.offset, 'the next growth left the reader where they stopped').toBe(mid - 10);
    } finally {
      hand.stop();
    }
  });

  it('keeps following when the column shrinks under a glide', async () => {
    // **The foot a glide aimed at is not the foot it lands on.** A row that
    // corrects itself shorter while the tween is running takes the end away
    // with it, and the browser clamps every remaining frame to the foot that
    // leaves. Judged against the end it aimed at, that landing reads as short
    // of the foot: the reader is parked on the very last pixel, the way back
    // is drawn over a column that is at the end, and nothing pins again. An
    // answered ask is this shape - the dock's card collapsing moves the foot
    // in one breath - which is where a following column was seen to stop
    // following (#2970).
    const server = stub();
    await draw(server);
    layOut(40);
    expect(element.offset, 'precondition: the landing is at the foot').toBe(FOOT);
    clear();

    vi.stubGlobal('matchMedia', () => ({ matches: false }));
    const hand = clock();
    try {
      // A growth starts the glide toward the foot it moved.
      setElement(TOTAL + 200, VIEWPORT);
      reported.size = TOTAL + 200;
      server.forged('one');
      await hand.pump(0);
      await hand.pump(16);
      expect(element.offset, 'precondition: the glide is in flight').toBeGreaterThan(FOOT);
      expect(element.offset, 'precondition: and it has not arrived').toBeLessThan(
        Math.floor(TOTAL + 200) - VIEWPORT,
      );

      // A row above corrects itself shorter while the glide is running: the
      // foot comes up under it, and the browser clamps the tween's frames to
      // the foot it leaves. **No size report is delivered here at all** - the
      // case is the notification a browser drops under load - so the
      // completion is the only thing that can read this landing, which is
      // what the test is for.
      setElement(TOTAL - 200, VIEWPORT);
      reported.size = TOTAL - 200;
      for (let at = 0; at < 12; at += 1) await hand.pump(16);

      expect(following(server), 'the shrink switched the follow off').toBe(true);
      expect(
        document.querySelector('button.follow'),
        'the shrink parked a following reader at the foot',
      ).toBeNull();

      // The next message must carry them.
      clear();
      setElement(TOTAL - 80, VIEWPORT);
      reported.size = TOTAL - 80;
      server.forged('two');
      resized(40);
      for (let at = 0; at < 12; at += 1) await hand.pump(16);
      expect(pinned().at(-1)?.landed, 'the column did not follow the next message').toBe(
        Math.floor(TOTAL - 80) - VIEWPORT,
      );
    } finally {
      hand.stop();
    }
  });

  it('lands at once when the reader asked for less motion', async () => {
    // The suite's own preference is `reduce`, and the landing is one write.
    const server = stub();
    await draw(server);
    clear();

    reported.size = TOTAL + 200;
    setElement(TOTAL + 200, VIEWPORT);
    server.forged('one');
    await settle();

    expect(pinned().at(-1), 'the landing wrote the foot directly').toEqual({
      asked: Math.floor(TOTAL + 200),
      landed: Math.floor(TOTAL + 200) - VIEWPORT,
    });
    expect(element.offset, 'and the reader is there').toBe(Math.floor(TOTAL + 200) - VIEWPORT);
  });

  it('keeps the circle an instant jump', async () => {
    vi.stubGlobal('matchMedia', () => ({ matches: false }));
    const server = stub();
    await parkedColumn(server);
    clear();

    document
      .querySelector('button.follow')
      ?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    flushSync();

    expect(element.offset, 'the circle glided instead of jumping').toBe(FOOT);
  });

  it('a send-armed glide takes the foot and leaves the place behind', async () => {
    // **The completion owns the two writes the instant landing makes**: the
    // foot the reader now holds, and the place they give up by reaching it.
    // A parked reader's own send is the only glide that starts from a place,
    // so it is the shape both land in: the landing's `at` is what clears the
    // anchor and the place, and its `footHeld` is what keeps the column
    // pinnable once the send's own arm is spent.
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    await settle();
    layOut(40);
    readerAt(50);
    await settle();
    expect(following(server), 'precondition: the reader is parked').toBe(false);
    const seat = subjectKey({ session: ORCHESTRATOR });
    expect(places.of(seat), 'precondition: the parked reader holds a place').toBeDefined();
    clear();

    vi.stubGlobal('matchMedia', () => ({ matches: false }));
    const hand = clock();
    try {
      vi.mocked(noteScrollMove).mockClear();
      server.prompt();
      for (let at = 0; at < 14; at += 1) await hand.pump(16);
      expect(element.offset, 'precondition: the send landed the foot').toBe(FOOT);
      expect(places.of(seat), 'the landing at the foot left the place standing').toBeUndefined();
      // **The landing's echo carries the layout it left**: the record's sizes
      // are the ones the next event compares against, so a record from a
      // stale pair would be a claim the log cannot back.
      expect(noteScrollMove, 'the pin echo records the sizes it landed in').toHaveBeenCalledWith(
        expect.objectContaining({
          pin: true,
          height: Math.floor(TOTAL),
          room: VIEWPORT,
        }),
      );

      // The foot branch's own `following(true)` gives the send's arm back, so
      // from here only the landing's `footHeld` can pin.
      list()?.scrolledTo(FOOT, TOTAL, VIEWPORT);
      await hand.pump(16);
      clear();
      setElement(TOTAL + 120, VIEWPORT);
      setModel(TOTAL + 120);
      server.frame();
      resized();
      for (let at = 0; at < 12; at += 1) await hand.pump(16);
      expect(pinned().at(-1)?.landed, 'the completed landing left the column unpinnable').toBe(
        Math.floor(TOTAL + 120) - VIEWPORT,
      );
    } finally {
      hand.stop();
    }
  });
});

/**
 * **An answered ask reaches the column as its room moving, not as a reader
 * moving.**
 *
 * The dock sits under the conversation, so a prompt's card takes the column's
 * room and answering it gives the room back: the foot drops, comes back up,
 * and the browser clamps a reader at the end onto the foot the room leaves.
 * That room round trip is what every case below models - the element's
 * viewport and content height, nothing of the dock or the answer's dispatch,
 * which are their own surfaces' tests. None of it is the reader leaving the
 * column, so neither state may break: a following reader still follows, and
 * a parked reader's row does not move (#2970).
 */
describe('a prompt answered under the column', () => {
  /** A column with three spoken turns, left where the landing put it. */
  async function drawn(server: ReturnType<typeof stub>): Promise<void> {
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    await settle();
    layOut(40);
  }

  /** The prompt's card arrives and takes 200px of the column. */
  async function cardRises(): Promise<void> {
    setElement(TOTAL, VIEWPORT - 200);
    resized();
    await settle();
  }

  /**
   * The reader answers, and the dock gives the room back.
   *
   * `clamped` is the browser's own move: a reader at the end is standing past
   * the foot the shorter room leaves, and the browser carries them onto it. A
   * reader parked further up is beyond that reach and does not move.
   */
  async function cardFalls(clamped: boolean): Promise<void> {
    setElement(TOTAL, VIEWPORT);
    if (clamped) list()?.scrolledTo(TOTAL - VIEWPORT, TOTAL, VIEWPORT);
    resized();
    await settle();
  }

  it("keeps a following reader at the newest end through the card's room round trip", async () => {
    const server = stub();
    await drawn(server);
    readerAt(FOOT);
    await settle();
    expect(following(server), 'precondition: the reader is following').toBe(true);
    clear();

    await cardRises();
    await cardFalls(true);

    expect(following(server), 'the answered ask switched the follow off').toBe(true);
    expect(
      document.querySelector('button.follow'),
      'the answered ask parked a following reader',
    ).toBeNull();

    // The turn carries on: the next message must carry the reader.
    clear();
    setElement(TOTAL + 120, VIEWPORT);
    setModel(TOTAL + 120);
    server.frame();
    resized();
    await settle();
    expect(pinned().at(-1), 'the answered ask left the column not following').toEqual({
      asked: Math.floor(TOTAL + 120),
      landed: Math.floor(TOTAL + 120) - VIEWPORT,
    });
  });

  it("keeps a parked reader on their row through the card's room round trip", async () => {
    const server = stub();
    await drawn(server);
    readerAt(50);
    await settle();
    expect(following(server), 'precondition: the reader is parked').toBe(false);
    const at = element.offset;
    clear();

    await cardRises();
    await cardFalls(false);

    expect(element.offset, 'the answered ask moved the parked reader').toBe(at);
    expect(following(server), 'the answered ask armed the follow').toBe(false);
    expect(
      document.querySelector('button.follow'),
      'a parked reader is still owed the way back',
    ).not.toBeNull();
  });

  it("follows again when the way back is pressed after the card's room round trip", async () => {
    const server = stub();
    await drawn(server);
    readerAt(50);
    await settle();
    await cardRises();
    await cardFalls(false);
    clear();

    document
      .querySelector('button.follow')
      ?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    flushSync();
    await settle();

    expect(following(server), 'the way back resumes the follow').toBe(true);
    expect(element.offset, 'and lands the reader at the foot').toBe(FOOT);

    clear();
    setElement(TOTAL + 120, VIEWPORT);
    setModel(TOTAL + 120);
    server.frame();
    resized();
    await settle();
    expect(pinned().at(-1)?.landed, 'and the next message carries them').toBe(
      Math.floor(TOTAL + 120) - VIEWPORT,
    );
  });
});

describe('the freeze a parked column keeps', () => {
  it('leaves the anchored row at the same sub-pixel offset through a reflow above it', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    await settle();

    // Fractional rows and a fractional offset: the drift a rounding anchor
    // throws away is exactly the half pixel a reader sees.
    layOut(40.5);
    readerAt(50.25);
    await settle();
    const before = topRowTop();
    expect(before, 'precondition: a row holds the top edge').not.toBeNull();
    clear();

    // A row above grows by three quarters of a pixel, and a turn appends
    // below it; neither may move the words under the reader's eye.
    layOut(41.25);
    resized();
    server.forged('below');
    await settle();

    expect(topRowTop(), 'the reflow moved the row under the reader').toBe(before);
  });

  it('keeps the same row at the top when the column is resized under a parked reader', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    await settle();

    layOut(40);
    readerAt(50);
    await settle();
    const before = topRowTop();
    clear();

    // The phone turns: a shorter viewport, and the rows reflow a little.
    setElement(TOTAL, 260);
    layOut(41);
    resized();
    await settle();

    expect(topRowTop(), 'the rotate moved the row under the reader').toBe(before);
    expect(element.offset, 'and the reader is still parked, not carried to the foot').toBe(51);
  });

  it('goes to the latest when a trim takes the row the reader holds', async () => {
    // **The plan's rule 7.** The held window drops whole pages over 8 MiB, and
    // a page dropped out from under a parked reader leaves their anchor naming
    // a row nothing holds. The pass cannot find it and would retry forever, so
    // the column goes to the one place that still exists rather than clamping
    // to whatever row is left.
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1')], ORCHESTRATOR, 'cursor-seed');
    await settle();
    layOut(40);
    const chat = conversationsFor(server.connection).live.get(
      subjectKey({ session: ORCHESTRATOR }),
    )?.chat;
    expect(chat, 'precondition: the column holds the seat conversation').toBeDefined();
    if (chat === undefined) return;
    expect(get(chat.value).loaded, 'precondition: the seed landed').toBe(true);
    expect(get(chat.value).cursor, 'precondition: the seed names the page above').toBe(
      'cursor-seed',
    );

    // Park first, so the page above lands without the follow's own trim. The
    // move near the top is the row's own ask for that page.
    readerAt(10);
    await settle();
    expect(server.asks.length, 'precondition: an older ask went out').toBeGreaterThanOrEqual(1);
    server.page([huge('huge', 9 << 20)], ORCHESTRATOR, 'cursor-older');
    await settle();
    // The rows the older page brought are new elements, and jsdom lays
    // nothing out; then the top edge moves into its huge turn.
    layOut(40);
    readerAt(0);
    await settle();
    expect(
      get(chat.value)
        .turns.map((t) => t.key)
        .includes('huge'),
      'the older page landed',
    ).toBe(true);
    expect(
      places.of(subjectKey({ session: ORCHESTRATOR }))?.anchor.key,
      'precondition: the reader holds a row of the older page',
    ).toMatch(/^huge:/);
    clear();

    // The trim the column runs when a reader returns to the latest.
    chat.trim(null);
    await settle();

    expect(following(server), 'the follow came back with the latest').toBe(true);
    expect(element.offset, 'and so did the reader').toBe(FOOT);
    expect(document.querySelector('button.follow'), 'the circle goes with the place').toBeNull();
  });
});

describe('the circle itself', () => {
  it('is a 44px square on every client, not the oval a raised height makes', () => {
    // The touch rules raise every button's MIN-HEIGHT to 44, which on its own
    // leaves a 34-wide control as an oval. The base rule carries both axes,
    // so the circle is a finger's target whatever raises the height.
    const sheet = readFileSync('src/assets/web.css', 'utf8');
    const body = /\.follow \{([^}]*)\}/.exec(sheet)?.[1] ?? '';
    expect(body, 'the follow button draws a width').toMatch(/width:\s*44px/);
    expect(body, 'the follow button draws a height').toMatch(/height:\s*44px/);
  });
});

/**
 * **The remembered row heights and a viewport that changes size** (B1-B5).
 *
 * A list mounts per seat, so a return is a fresh mount: what keeps it from
 * re-estimating every row is the cache seed built from the seat's own
 * measured heights, and the in-flow composer and queue chrome resize the
 * column's scroller viewport, so a following reader re-lands at the new foot
 * and a parked reader keeps their place.
 */
describe('the remembered row heights and the resized viewport', () => {
  it("seeds a returning seat's list with its measured heights and lands once at the foot", async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    const column = mount(SeatSwitch, {
      target: document.body,
      props: { connection: server.connection, first: ORCHESTRATOR, second: OTHER },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();
    server.page([spoken('a1'), spoken('a2'), spoken('a3')], ORCHESTRATOR);
    await settle();
    expect(caches.length, 'the first list mount recorded its cache seed').toBe(1);
    expect(caches[0]?.sizes, 'nothing measured yet, every row is unknown').toEqual([-1, -1, -1]);

    // Two rows measure at distinct heights; the third stays unmeasured.
    resized(140, (node) => node.getAttribute('data-t') !== 'a1');
    resized(260, (node) => node.getAttribute('data-t') !== 'a2');
    await settle();
    expect(element.offset, 'precondition: the reader stayed at the foot').toBe(FOOT);

    column.flip();
    flushSync();
    server.page([spoken('b1')], OTHER);
    await settle();
    clear();

    column.flip();
    flushSync();
    await settle();

    expect(caches.length, 'the returning seat mounted its own list').toBe(1);
    expect(
      caches[0]?.sizes,
      "A's measured heights land at their row indices and the unmeasured row stays -1",
    ).toEqual([140, 260, -1]);
    expect(
      caches[0]?.defaultSize,
      'the returning mount got ROW_ESTIMATE_PX (120) as its defaultSize',
    ).toBe(120);
    expect(pinned(), 'with the cache seeded the first placement lands at the foot').toEqual([PIN]);
    expect(element.offset, 'and the reader is there').toBe(FOOT);
  });

  it('keeps the remembered heights through a column remount', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    const first = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    app = first;
    flushSync();
    server.page([spoken('a1'), spoken('a2'), spoken('a3')], ORCHESTRATOR);
    await settle();
    // Two rows measure at distinct heights; the third stays unmeasured.
    resized(140, (node) => node.getAttribute('data-t') !== 'a1');
    resized(260, (node) => node.getAttribute('data-t') !== 'a2');
    await settle();
    const key = subjectKey({ session: ORCHESTRATOR });
    const sizes = conversationsFor(server.connection).turnSizes.get(key);
    expect(sizes?.sizeOf('a1'), 'precondition: the turn measured before the leave').toBe(140);

    // Leaving the route unmounts the column and returning mounts a fresh one
    // against the kept conversation.
    await unmount(first);
    app = null;
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    await settle();

    expect(caches.length, 'the returning mount seeded its list').toBeGreaterThanOrEqual(1);
    expect(caches[0]?.sizes, 'the remembered heights survive the remount').toEqual([140, 260, -1]);
    expect(
      conversationsFor(server.connection).turnSizes.get(key)?.sizeOf('a1'),
      'the turn sizes survive the remount as well',
    ).toBe(140);
  });

  it('rebuilds the mount cache seed after a replacement remounts the same list key', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    const column = mount(SeatSwitch, {
      target: document.body,
      props: { connection: server.connection, first: ORCHESTRATOR, second: OTHER },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();
    server.page([spoken('a1'), spoken('a2'), spoken('a3')], ORCHESTRATOR);
    await settle();
    resized(140, (node) => node.getAttribute('data-t') !== 'a1');
    resized(260, (node) => node.getAttribute('data-t') !== 'a2');
    await settle();

    // Leave and return so the mount seed carries the seat's real heights.
    column.flip();
    flushSync();
    server.page([spoken('b1')], OTHER);
    await settle();
    column.flip();
    flushSync();
    await settle();
    expect(caches.at(-1)?.sizes, 'precondition: the returning mount seeded real heights').toEqual([
      140, 260, -1,
    ]);

    // The occupant changes under the column: the record empties, the list
    // leaves the template, and the successor's page mounts it again under the
    // same seat and epoch key.
    clear();
    server.replaced();
    await settle();
    clear();
    server.page([spoken('n1'), spoken('n2')], ORCHESTRATOR);
    await settle();

    expect(caches.length, 'the successor mounted a fresh list').toBeGreaterThanOrEqual(1);
    expect(
      caches[0]?.sizes,
      'the remount seeds from the rows it draws now, not the previous mount',
    ).toEqual([-1, -1]);
  });

  it('drops the whole-turn height from the row cache when the turn splits', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    const first = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    app = first;
    flushSync();
    // Under the fold threshold: the turn draws as one whole item.
    server.page([splitTurn('t-big', 50)], ORCHESTRATOR);
    await settle();
    resized(480, (node) => node.getAttribute('data-t') !== 't-big');
    await settle();
    const heights = conversationsFor(server.connection).rowHeights.get(
      subjectKey({ session: ORCHESTRATOR }),
    );
    expect(heights?.get('t-big'), 'precondition: the whole turn measured').toBe(480);

    // The turn grows past the split, becoming parts whose head shares the
    // whole row's key; no part has reported yet.
    server.page([splitTurn('t-big', 130)], ORCHESTRATOR);
    await settle();
    expect(
      document.querySelectorAll('.conv [data-t]').length,
      'precondition: the turn is taken apart',
    ).toBe(6);
    expect(heights?.get('t-big'), 'the stale whole-row height is dropped').toBeUndefined();

    // A remount inside that window seeds the head part unmeasured rather
    // than at the whole turn's height.
    await unmount(first);
    app = null;
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    await settle();
    expect(caches.length, 'the remount recorded its seed').toBeGreaterThanOrEqual(1);
    expect(
      caches[0]?.sizes?.[0],
      'the head part is seeded unmeasured, not at the whole height',
    ).toBe(-1);
  });

  it('builds the list cache seed once per mount, not on every publish', async () => {
    const server = stub();
    await draw(server);

    server.page([spoken('t1'), spoken('t2'), spoken('t3')], ORCHESTRATOR);
    await settle();
    expect(document.querySelectorAll('.conv [data-t]').length, 'rows changed').toBe(3);
    expect(cacheChanges.length, 'a publish rebuilt the mount cache seed').toBe(0);
  });

  it('prunes the shown seat item heights to the kept rows, leaving a neighbour alone', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('a1'), spoken('a2'), spoken('a3')], ORCHESTRATOR);
    await settle();
    resized(140, (node) => node.getAttribute('data-t') !== 'a1');
    resized(160, (node) => node.getAttribute('data-t') !== 'a2');
    resized(180, (node) => node.getAttribute('data-t') !== 'a3');
    await settle();
    const seat = subjectKey({ session: ORCHESTRATOR });
    const heights = rowHeightsFor(server.connection, seat);
    expect([...heights.keys()].sort(), 'precondition: the shown rows measured').toEqual([
      'a1',
      'a2',
      'a3',
    ]);
    const neighbour = rowHeightsFor(server.connection, subjectKey({ session: OTHER }));
    neighbour.set('b1', 320);

    // A replacement empties the seat, then a smaller page loads: the rows
    // shrink to the one kept turn.
    server.replaced();
    flushSync();
    server.page([spoken('a1')], ORCHESTRATOR);
    await settle();

    expect([...heights.keys()], 'only the kept row remains').toEqual(['a1']);
    expect([...neighbour.entries()], 'the neighbour seat is untouched').toEqual([['b1', 320]]);
  });

  it('skips the turn-size prune when the held turn keys are unchanged', async () => {
    const server = stub();
    await draw(server);
    const seat = subjectKey({ session: ORCHESTRATOR });
    const sizes = turnSizesFor(server.connection, seat);
    const prune = vi.spyOn(sizes, 'prune');
    prune.mockClear();

    // A publish that leaves the seat, count and edge keys as they were spends
    // no prune scan.
    server.page([spoken('t1'), spoken('t2')], ORCHESTRATOR);
    await settle();
    expect(prune, 'an unchanged turn list skips the prune').not.toHaveBeenCalled();

    // A page that moves the turn list prunes against it.
    server.page([spoken('t1'), spoken('t2'), spoken('t3')], ORCHESTRATOR);
    await settle();
    expect(prune, 'a moved turn list prunes').toHaveBeenCalled();
  });

  it("seeds each part of a returning split turn at its own row's height", async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    const column = mount(SeatSwitch, {
      target: document.body,
      props: { connection: server.connection, first: ORCHESTRATOR, second: OTHER },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();
    server.page([splitTurn('t-big', 130)], ORCHESTRATOR);
    await settle();
    const parts = [...document.querySelectorAll('.conv [data-t="t-big"]')];
    expect(parts.length, 'precondition: the turn is taken apart').toBe(6);
    const heights = [211, 223, 235, 247, 259, 271];
    for (const [at, node] of parts.entries()) {
      resized(heights[at] ?? 0, (other) => other !== node);
    }
    await settle();
    const seat = subjectKey({ session: ORCHESTRATOR });
    const remembered = rowHeightsFor(server.connection, seat);
    const keys = [...remembered.keys()];
    expect(keys.length, 'each part recorded its own row key').toBe(6);
    expect(keys[0], 'the head part keeps the turn key').toBe('t-big');
    expect(
      keys.slice(1).every((key) => key.startsWith('t-big#')),
      'tail parts carry their own keys',
    ).toBe(true);

    column.flip();
    flushSync();
    server.page([spoken('b1')], OTHER);
    await settle();
    clear();

    column.flip();
    flushSync();
    await settle();

    expect(caches.length, 'the returning seat mounted its own list').toBe(1);
    expect(caches[0]?.sizes, 'each part lands at its own height in row order').toEqual(heights);
  });

  it('returns to a split turn with its part heights and arms no crossing seed', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    const column = mount(SeatSwitch, {
      target: document.body,
      props: { connection: server.connection, first: ORCHESTRATOR, second: OTHER },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();
    server.page([splitTurn('t-big', 130)], ORCHESTRATOR);
    await settle();
    const parts = [...document.querySelectorAll('.conv [data-t="t-big"]')];
    expect(parts.length, 'precondition: the turn is taken apart').toBe(6);
    const heights = [211, 223, 235, 247, 259, 271];
    for (const [at, node] of parts.entries()) {
      resized(heights[at] ?? 0, (other) => other !== node);
    }
    await settle();
    const seat = subjectKey({ session: ORCHESTRATOR });
    const remembered = rowHeightsFor(server.connection, seat);
    expect([...remembered.values()], 'precondition: each part measured').toEqual(heights);

    column.flip();
    flushSync();
    server.page([spoken('b1')], OTHER);
    await settle();
    clear();

    column.flip();
    flushSync();
    await settle();
    await settle();

    expect(reserved(), 'no crossing seed stretches the returned parts').toEqual([0, 0, 0, 0, 0, 0]);
    expect([...remembered.values()], 'the remembered part heights are kept untouched').toEqual(
      heights,
    );
  });

  it('seeds a turn that split on another seat from its whole height and drops the stale entry', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    const column = mount(SeatSwitch, {
      target: document.body,
      props: { connection: server.connection, first: ORCHESTRATOR, second: OTHER },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();
    server.page([splitTurn('t-big', 50)], ORCHESTRATOR);
    await settle();
    resized(480, (node) => node.getAttribute('data-t') !== 't-big');
    await settle();
    const seat = subjectKey({ session: ORCHESTRATOR });
    const remembered = rowHeightsFor(server.connection, seat);
    expect(remembered.get('t-big'), 'precondition: the whole turn measured').toBe(480);

    column.flip();
    flushSync();
    server.page([spoken('b1')], OTHER);
    await settle();
    // The turn grows past the split while the reader is on the other seat.
    server.page([splitTurn('t-big', 130)], ORCHESTRATOR);
    await settle();
    clear();

    column.flip();
    flushSync();
    await settle();
    await settle();

    expect(caches.length, 'the returning seat mounted its own list').toBeGreaterThanOrEqual(1);
    expect(caches[0]?.sizes, 'the head part is not seeded with the stale whole height').toEqual([
      -1, -1, -1, -1, -1, -1,
    ]);
    expect(remembered.get('t-big'), 'the stale entry was deleted').toBeUndefined();
    const seeded = reserved();
    const sum = seeded.reduce((total, at) => total + at, 0);
    expect(
      seeded.some((at) => at > 0),
      'the crossing seeded the parts',
    ).toBe(true);
    expect(Math.abs(sum - 480), 'the parts reserve the whole height it had').toBeLessThanOrEqual(
      seeded.length,
    );
  });

  it('seeds a turn that split while the column was unmounted from its whole height and drops the stale entry', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    const first = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    app = first;
    flushSync();
    server.page([splitTurn('t-big', 50)], ORCHESTRATOR);
    await settle();
    resized(480, (node) => node.getAttribute('data-t') !== 't-big');
    await settle();
    const seat = subjectKey({ session: ORCHESTRATOR });
    const remembered = rowHeightsFor(server.connection, seat);
    expect(remembered.get('t-big'), 'precondition: the whole turn measured').toBe(480);

    // Leaving the route unmounts the column; the seat keeps folding while the
    // reader is away, and the turn grows past the split into parts.
    await unmount(first);
    app = null;
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    server.page([splitTurn('t-big', 130)], ORCHESTRATOR);
    await settle();

    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    await settle();
    await settle();

    expect(caches.length, 'the returning column mounted its own list').toBeGreaterThanOrEqual(1);
    expect(caches[0]?.sizes, 'the head part is not seeded with the stale whole height').toEqual([
      -1, -1, -1, -1, -1, -1,
    ]);
    expect(remembered.get('t-big'), 'the stale entry was deleted').toBeUndefined();
    const seeded = reserved();
    const sum = seeded.reduce((total, at) => total + at, 0);
    expect(
      seeded.some((at) => at > 0),
      'the crossing seeded the parts',
    ).toBe(true);
    expect(Math.abs(sum - 480), 'the parts reserve the whole height it had').toBeLessThanOrEqual(
      seeded.length,
    );
  });

  it('keeps a measured head part height and arms no seed after a reset over a split turn', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    const first = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    app = first;
    flushSync();
    server.page([splitTurn('t-big', 130)], ORCHESTRATOR);
    await settle();
    const parts = [...document.querySelectorAll('.conv [data-t="t-big"]')];
    expect(parts.length, 'precondition: the turn is taken apart').toBe(6);
    const head = parts[0];
    // Only the head part reports; the tail parts never measured.
    resized(211, (node) => node.getAttribute('data-t') !== 't-big' || node !== head);
    await settle();
    const seat = subjectKey({ session: ORCHESTRATOR });
    const remembered = rowHeightsFor(server.connection, seat);
    expect(remembered.get('t-big'), 'precondition: the head part measured under the turn key').toBe(
      211,
    );
    expect([...remembered.keys()], 'precondition: no tail part measured').toEqual(['t-big']);

    // Leaving and returning mounts a fresh column, whose seat tracking starts
    // empty while the seat's remembered heights survive: the turn is fresh to
    // the new column as parts, not a whole row crossing.
    await unmount(first);
    app = null;
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    await settle();
    await settle();

    expect(
      remembered.get('t-big'),
      'the head height is kept, not deleted as a whole turn total',
    ).toBe(211);
    expect(reserved(), 'no crossing seed stretches the parts').toEqual([0, 0, 0, 0, 0, 0]);
    expect(caches.length, 'the remount recorded its seed').toBeGreaterThanOrEqual(1);
    expect(
      caches[0]?.sizes,
      'the head seeds from its own height and the tails stay unmeasured',
    ).toEqual([211, -1, -1, -1, -1, -1]);

    // A replacement empties the record on the same seat - resetting the
    // column's split history without clearing the remembered heights - and the
    // same split turn lands again: still no crossing, still the head's own
    // height alone.
    server.replaced();
    await settle();
    expect(
      document.querySelectorAll('.conv [data-t]').length,
      'precondition: the replacement emptied the list',
    ).toBe(0);
    clear();
    server.page([splitTurn('t-big', 130)], ORCHESTRATOR);
    await settle();
    await settle();

    expect(remembered.get('t-big'), 'the head height is kept through the empty reload too').toBe(
      211,
    );
    expect(reserved(), 'no crossing seed stretches the reloaded parts').toEqual([0, 0, 0, 0, 0, 0]);
    expect(caches[0]?.sizes, 'the reloaded head seeds from its own height alone').toEqual([
      211, -1, -1, -1, -1, -1,
    ]);
  });

  it('keeps a parked reader on their place through a switch and back', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    const column = mount(SeatSwitch, {
      target: document.body,
      props: { connection: server.connection, first: ORCHESTRATOR, second: OTHER },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();
    server.page([spoken('a1'), spoken('a2'), spoken('a3')], ORCHESTRATOR);
    await settle();
    layOut(40);
    readerAt(50);
    await settle();
    const key = subjectKey({ session: ORCHESTRATOR });
    const before = places.of(key)?.anchor;
    expect(before, 'precondition: the reader parked on a row').toBeDefined();

    column.flip();
    flushSync();
    server.page([spoken('b1'), spoken('b2')], OTHER);
    await settle();
    clear();

    column.flip();
    flushSync();
    layOut(40);
    await settle();
    await settle();

    expect(element.offset, 'the returning seat restored the row the reader left').toBe(50);
    expect(places.of(key)?.anchor, 'and the place is the same row').toEqual(before);
    // The restore's own write to the parked offset is the only scroll move;
    // a foot pin or any other write landing here would fail this list.
    expect(pinned(), 'only the restore to the parked place writes the scroll').toEqual([
      { asked: 50, landed: 50 },
    ]);

    // **The returned place holds like any parked one.** Grow the row above
    // the anchor: the reader's row carries them down with it, the place stays
    // the same, and no foot pin is written over it.
    clear();
    layOut(40, 240);
    resized();
    await settle();

    expect(element.offset, 'the reader follows the row when the layout above grows').toBe(250);
    expect(places.of(key)?.anchor, 'and the place stays the same row').toEqual(before);
    expect(pinned(), 'only the anchored restore writes the scroll, never the foot').toEqual([
      { asked: 250, landed: 250 },
    ]);
  });

  it('lands a following reader at the new foot when the viewport shrinks', async () => {
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    setModel(TOTAL);
    setElement(TOTAL, VIEWPORT - 80);
    resized();
    await settle();

    expect(pinned().at(-1), 'a shorter viewport moves the foot the follower lands on').toEqual({
      asked: Math.floor(TOTAL),
      landed: Math.floor(TOTAL) - (VIEWPORT - 80),
    });
    expect(element.offset, 'and the reader is at the new foot').toBe(
      Math.floor(TOTAL) - (VIEWPORT - 80),
    );
  });

  it('lands a following reader back at the foot when the viewport grows', async () => {
    const server = stub();
    await draw(server);
    readerAt(FOOT);
    await settle();
    clear();

    setModel(TOTAL);
    setElement(TOTAL, VIEWPORT - 80);
    resized();
    await settle();
    clear();

    setElement(TOTAL, VIEWPORT);
    resized();
    await settle();

    expect(pinned().at(-1), 'a taller viewport carries the follower back to the foot').toEqual({
      asked: Math.floor(TOTAL),
      landed: Math.floor(TOTAL) - VIEWPORT,
    });
    expect(element.offset, 'and the reader is at the restored foot').toBe(
      Math.floor(TOTAL) - VIEWPORT,
    );
  });

  it('leaves a parked reader on their place when the viewport shrinks and grows', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.page([spoken('t1'), spoken('t2'), spoken('t3')]);
    await settle();
    layOut(40);
    readerAt(50);
    await settle();
    const key = subjectKey({ session: ORCHESTRATOR });
    const before = places.of(key)?.anchor;
    expect(before, 'precondition: the reader parked on a row').toBeDefined();
    clear();

    setModel(TOTAL);
    setElement(TOTAL, VIEWPORT - 80);
    resized();
    await settle();

    expect(element.offset, 'the reader stays where they were when the viewport shrinks').toBe(50);
    expect(places.of(key)?.anchor, 'and their place is the same row').toEqual(before);

    setElement(TOTAL, VIEWPORT);
    resized();
    await settle();

    expect(element.offset, 'the reader stays where they were when the viewport grows').toBe(50);
    expect(places.of(key)?.anchor, 'and their place is the same row').toEqual(before);
  });

  it('lifts the follow circle above a drawn queue pile and leaves the stylesheet offset otherwise', async () => {
    const server = stub();
    await draw(server);
    readerAt(0);
    resized();
    await settle();
    const key = subjectKey({ session: ORCHESTRATOR });
    const button = document.querySelector<HTMLButtonElement>('button.follow');
    if (button === null) throw new Error('the parked reader drew no follow circle');
    try {
      expect(
        button.getAttribute('style') ?? '',
        'no pile leaves the stylesheet offset in charge',
      ).toBe('');

      pileExtent.set(key, 60);
      flushSync();
      expect(button.style.bottom, 'a drawn pile lifts the circle above its top').toBe('82px');

      // The ending-only pile occupies the same band and lifts the circle too.
      pileExtent.set(key, 25);
      flushSync();
      expect(button.style.bottom, 'the ending-only pile lifts the circle too').toBe('47px');

      // No pile drawn returns to the stylesheet rule with no inline offset.
      pileExtent.clear(key);
      flushSync();
      expect(
        button.getAttribute('style') ?? '',
        'no pile drawn leaves the stylesheet offset in charge again',
      ).toBe('');
    } finally {
      pileExtent.clear(key);
    }
  });

  it('clamps the follow circle inside the conversation box when a tall pile lifts it', async () => {
    const server = stub();
    await draw(server);
    readerAt(0);
    resized();
    await settle();
    const key = subjectKey({ session: ORCHESTRATOR });
    const button = document.querySelector<HTMLButtonElement>('button.follow');
    if (button === null) throw new Error('the parked reader drew no follow circle');
    try {
      expect(
        document.querySelector<HTMLElement>('.conv')?.clientHeight,
        'precondition: the box reported its height',
      ).toBe(VIEWPORT);

      // A pile that still clears the box keeps the whole needed offset.
      pileExtent.set(key, 60);
      flushSync();
      expect(button.style.bottom, 'a pile inside the box keeps the whole offset').toBe('82px');

      // A pile deeper than the column would push the circle past the box top
      // and over the header; the lift stops 14px under the top edge instead.
      setMeasured(TOTAL, 60);
      resized();
      await settle();
      pileExtent.set(key, 200);
      flushSync();
      expect(button.style.bottom, 'a tall pile clamps the circle inside the box').toBe('210px');

      // A box under 72px tall keeps the 14px floor.
      setMeasured(TOTAL, 40);
      resized();
      await settle();
      pileExtent.set(key, 10);
      flushSync();
      expect(button.style.bottom, 'a box under 72px keeps the 14px floor').toBe('14px');

      // A measured zero height is a real measurement and still clamps.
      setMeasured(TOTAL, 0);
      resized();
      await settle();
      pileExtent.set(key, 200);
      flushSync();
      expect(button.style.bottom, 'a measured zero box still clamps').toBe('150px');

      // No pile drawn returns to the stylesheet rule with no inline offset.
      pileExtent.clear(key);
      flushSync();
      expect(
        button.getAttribute('style') ?? '',
        'no pile drawn leaves the stylesheet offset in charge again',
      ).toBe('');
    } finally {
      pileExtent.clear(key);
    }
  });

  it('keeps the plain offset before any viewport measurement and clamps every measured height', () => {
    // `viewHeight === null` is the real pre-measure state (before the scroller
    // attaches or its observer first reads); zero is a measured height.
    expect(followBottom(0, null, null), 'no pile leaves the stylesheet offset').toBeUndefined();
    expect(followBottom(200, null, null), 'unmeasured keeps the plain offset').toBe(
      'bottom: 222px',
    );
    expect(followBottom(200, 0, null), 'a measured zero clamps').toBe('bottom: 150px');
    expect(followBottom(10, 40, null), 'a box under 72px keeps the 14px floor').toBe(
      'bottom: 14px',
    );
    expect(followBottom(200, 60, null), 'a short scroller clamps to the box ceiling').toBe(
      'bottom: 210px',
    );
    expect(followBottom(75, 46, 150), 'the measured room height drives the clamp').toBe(
      'bottom: 92px',
    );
    expect(followBottom(60, 300, null), 'a tall box keeps the plain lift').toBe('bottom: 82px');
  });

  it('hides the follow circle when the conversation box is too short to hold it', async () => {
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    expect(
      document.querySelector('button.follow'),
      'a parked reader draws the circle',
    ).not.toBeNull();
    const conv = document.querySelector<HTMLElement>('.conv');
    if (conv === null) throw new Error('the conversation drew no scroller');
    const box = document.createElement('div');
    box.className = 'conv-body';
    conv.parentNode?.insertBefore(box, conv);
    box.appendChild(conv);
    try {
      Object.defineProperty(box, 'clientHeight', { configurable: true, get: () => 62 });
      resized();
      flushSync();
      expect(
        document.querySelector('button.follow'),
        'a box too short for the 44px circle, its gap and the badge overhang hides the circle',
      ).toBeNull();

      Object.defineProperty(box, 'clientHeight', { configurable: true, get: () => 63 });
      resized();
      flushSync();
      const circle = document.querySelector<HTMLButtonElement>('button.follow');
      expect(circle, 'the circle returns once the box has room').not.toBeNull();
      expect(
        conv.tabIndex,
        'the conversation viewport is a programmatic focus target, not a Tab stop',
      ).toBe(-1);
      expect(conv.hasAttribute('tabindex'), 'the scroller wrote its own tabindex').toBe(true);

      // The viewport carries its own programmatic focus target (tabindex -1,
      // set where the scroller attaches), so the handback works in every
      // engine. When the focused circle hides, the keyboard goes back to the
      // conversation rather than the body.
      circle?.focus();
      flushSync();
      expect(document.activeElement, 'the circle holds focus').toBe(circle);
      Object.defineProperty(box, 'clientHeight', { configurable: true, get: () => 62 });
      resized();
      flushSync();
      expect(document.querySelector('button.follow'), 'the circle hides').toBeNull();
      expect(
        document.activeElement,
        'hiding the focused circle hands focus back to the conversation',
      ).toBe(conv);
    } finally {
      document.body.appendChild(conv);
      box.remove();
    }
  });

  it('hides the follow circle when status lines collapse the measured room', async () => {
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    const conv = document.querySelector<HTMLElement>('.conv');
    if (conv === null) throw new Error('the conversation drew no scroller');
    expect(document.querySelector('button.follow'), 'the circle drew').not.toBeNull();
    const box = document.createElement('div');
    box.className = 'conv-body';
    conv.parentNode?.insertBefore(box, conv);
    box.appendChild(conv);
    try {
      // Status lines taller than the box leave a negative room: the circle
      // hides rather than painting over them at the stylesheet offset.
      Object.defineProperty(box, 'clientHeight', { configurable: true, get: () => 180 });
      Object.defineProperty(conv, 'offsetTop', { configurable: true, get: () => 200 });
      resized();
      flushSync();
      expect(
        document.querySelector('button.follow'),
        'a negative measured room hides the circle',
      ).toBeNull();

      // An exactly zero room is still a measured one and hides too.
      Object.defineProperty(conv, 'offsetTop', { configurable: true, get: () => 180 });
      resized();
      flushSync();
      expect(
        document.querySelector('button.follow'),
        'a zero measured room hides the circle',
      ).toBeNull();

      // A box reporting no layout (height 0, jsdom) still leaves it drawn.
      Object.defineProperty(box, 'clientHeight', { configurable: true, get: () => 0 });
      Object.defineProperty(conv, 'offsetTop', { configurable: true, get: () => 0 });
      resized();
      flushSync();
      expect(
        document.querySelector('button.follow'),
        'a no-layout box leaves the circle drawn',
      ).not.toBeNull();
    } finally {
      document.body.appendChild(conv);
      box.remove();
    }
  });

  it('hands focus to the conversation when the focused follow circle is activated', async () => {
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    const conv = document.querySelector<HTMLElement>('.conv');
    const circle = document.querySelector<HTMLButtonElement>('button.follow');
    if (conv === null || circle === null) throw new Error('the parked reader drew no circle');
    circle.focus();
    flushSync();
    expect(document.activeElement, 'the circle holds focus').toBe(circle);
    circle.click();
    flushSync();
    expect(document.querySelector('button.follow'), 'the jump unmounts the circle').toBeNull();
    expect(document.activeElement, 'the activated circle hands focus to the conversation').toBe(
      conv,
    );
  });

  it('hands focus from the circle through the zero-row hold box to the returning list', async () => {
    const server = stub();
    await parkedWith(server, 's1');
    const circle = document.querySelector<HTMLButtonElement>('button.follow');
    if (circle === null) throw new Error('the parked reader drew no follow circle');
    circle.focus();
    flushSync();
    expect(document.activeElement, 'the circle holds focus').toBe(circle);

    const before = document.querySelector<HTMLElement>('.conv');
    // The successor occupant's handoff record carries one turn that folds to
    // no rows: the list and its button unmount and the zero-row hold box
    // replaces them under the focused circle, taking the focus.
    server.handoff('s2', [
      {
        key: 't-zero',
        messages: [
          {
            type: 'system',
            subtype: 'task_notification',
            task_id: 't-in',
            tool_use_id: 'call-inner',
            status: 'completed',
            output_file: '',
            summary: 'done',
            uuid: 'n-zero',
            session_id: 's',
            parent_tool_use_id: 'call-dispatch',
          },
        ],
      },
    ]);
    await settle();
    const hold = document.querySelector<HTMLElement>('.conv');
    if (hold === null) throw new Error('the zero-row branch drew no conversation box');
    expect(hold, 'the zero-row branch mounted a new box').not.toBe(before);
    expect(document.querySelector('button.follow'), 'no list draws a circle').toBeNull();
    expect(hold.textContent, 'the zero-row branch draws its hold line').toContain(
      'Nothing to show here',
    );
    expect(hold.hasAttribute('tabindex'), 'the zero-row hold box is a focus target').toBe(true);
    expect(hold.getAttribute('tabindex')).toBe('-1');
    expect(document.activeElement, 'the zero-row hold box takes the handback').toBe(hold);

    // Rows return: the hold box gives its focus to the list it is replaced
    // by, so the keyboard is not dropped on the document body.
    server.page([spoken('t4'), spoken('t5')]);
    await settle();
    const conv = document.querySelector<HTMLElement>('.conv');
    if (conv === null) throw new Error('the list re-mounted no scroller');
    expect(conv.hasAttribute('tabindex'), 'the scroller is the focus target').toBe(true);
    expect(document.activeElement, 'the returning list takes the handback').toBe(conv);

    // The focus flag is cleared: once the reader is parked again with a
    // circle and moves focus to another control, a later room drop must not
    // pull focus back from that control.
    layOut(40);
    readerAt(50);
    await settle();
    expect(
      document.querySelector('button.follow'),
      'precondition: the re-parked reader draws the circle',
    ).not.toBeNull();
    const input = document.createElement('input');
    document.body.appendChild(input);
    input.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the reader focused another control').toBe(input);
    const box = document.createElement('div');
    box.className = 'conv-body';
    conv.parentNode?.insertBefore(box, conv);
    box.appendChild(conv);
    try {
      Object.defineProperty(box, 'clientHeight', { configurable: true, get: () => 62 });
      resized();
      flushSync();
      expect(document.querySelector('button.follow'), 'the short room hides the circle').toBeNull();
      expect(document.activeElement, 'a hidden circle does not steal focus').toBe(input);
    } finally {
      input.remove();
      document.body.appendChild(conv);
      box.remove();
    }
  });

  it('removes the focused zero-row hold box without raising when removal fires focusout', async () => {
    // Chromium dispatches focusout with a null relatedTarget when a focused
    // element is removed, before the node disconnects (Queue's pile handback
    // carries the same note). jsdom does not, so this models that event on the
    // removal Svelte actually performs: destroy_effect removes the branch DOM
    // before it runs the attachment teardown. The handback still lands here;
    // without the microtask deferral, the synchronous state write in
    // holdBoxAttach's focusout listener would throw Svelte's
    // state_unsafe_mutation during the block effect's run.
    const server = stub();
    await parkedWith(server, 's1');
    const circle = document.querySelector<HTMLButtonElement>('button.follow');
    if (circle === null) throw new Error('the parked reader drew no follow circle');
    circle.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the circle holds focus').toBe(circle);

    server.handoff('s2', []);
    await settle();
    const hold = document.querySelector<HTMLElement>('.conv');
    if (hold === null) throw new Error('the handoff drew no hold box');
    expect(document.activeElement, 'precondition: the hold box holds focus').toBe(hold);

    const errors: string[] = [];
    const onError = (event: ErrorEvent): void => {
      errors.push(event.message);
      event.preventDefault();
    };
    window.addEventListener('error', onError);
    const descriptor = Object.getOwnPropertyDescriptor(Element.prototype, 'remove');
    if (descriptor === undefined || typeof descriptor.value !== 'function') {
      throw new Error('Element.prototype.remove is missing');
    }
    const original = descriptor.value as (this: Element) => void;
    let fired = 0;
    Element.prototype.remove = function removeWithChromiumFocusOut(this: Element): void {
      const active = document.activeElement;
      if (active instanceof HTMLElement && (this === active || this.contains(active))) {
        fired += 1;
        active.dispatchEvent(new FocusEvent('focusout', { bubbles: true, relatedTarget: null }));
      }
      original.call(this);
    };
    try {
      server.page([spoken('t4'), spoken('t5')]);
      await settle();
    } finally {
      Object.defineProperty(Element.prototype, 'remove', descriptor);
      window.removeEventListener('error', onError);
    }

    expect(fired, 'precondition: the removal model fired focusout').toBeGreaterThan(0);
    expect(errors, 'removing the focused hold box raised an error').toEqual([]);
    const conv = document.querySelector<HTMLElement>('.conv');
    if (conv === null) throw new Error('the list re-mounted no scroller');
    expect(document.activeElement, 'the returning list takes the handback').toBe(conv);
  });

  it('clears a hold box blurred to the body after the deferred focusout settles', async () => {
    const server = stub();
    await parkedWith(server, 's1');
    const circle = document.querySelector<HTMLButtonElement>('button.follow');
    if (circle === null) throw new Error('the parked reader drew no follow circle');
    circle.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the circle holds focus').toBe(circle);

    // A same-occupant replacement empties the record while the reader is
    // still parked: the !loaded hold box takes the handback.
    server.replaced('s1');
    await settle();
    const hold = document.querySelector<HTMLElement>('.conv');
    if (hold === null) throw new Error('the !loaded branch drew no conversation box');
    expect(document.activeElement, 'precondition: the hold box holds focus').toBe(hold);

    // Blur to the body: focusout fires with a null relatedTarget while the
    // node is still connected, so the deferred check is what clears the hold.
    hold.blur();
    expect(document.activeElement, 'precondition: focus fell to the body').toBe(document.body);
    await Promise.resolve();
    await Promise.resolve();

    server.page([spoken('t4')]);
    await settle();
    expect(document.querySelector('.hold'), 'the hold box went with the list landing').toBeNull();
    expect(
      document.activeElement,
      'a hold box blurred to the body does not steal focus back to the conversation',
    ).toBe(document.body);
  });

  it('hands focus through replaced and refused hold boxes and holds nothing after a blur', async () => {
    const server = stub();
    await parkedWith(server, 's1');
    const circle = document.querySelector<HTMLButtonElement>('button.follow');
    if (circle === null) throw new Error('the parked reader drew no follow circle');
    circle.focus();
    flushSync();
    expect(document.activeElement, 'the circle holds focus').toBe(circle);

    // A same-occupant replacement empties the record while the reader is
    // still parked: the !loaded hold box takes the handback.
    server.replaced('s1');
    await settle();
    const loaded = document.querySelector<HTMLElement>('.conv');
    if (loaded === null) throw new Error('the !loaded branch drew no conversation box');
    expect(document.querySelector('button.follow'), 'no list draws a circle').toBeNull();
    expect(loaded.hasAttribute('tabindex'), 'the !loaded box is a focus target').toBe(true);
    expect(loaded.getAttribute('tabindex')).toBe('-1');
    expect(document.activeElement, 'the !loaded hold box takes the handback').toBe(loaded);

    // A refusal with no turns replaces that box; the focused hold box hands
    // focus on to the refusal's box.
    server.refuse();
    await settle();
    const refused = document.querySelector<HTMLElement>('.conv');
    if (refused === null) throw new Error('the refused branch drew no conversation box');
    expect(refused, 'the refused branch mounted a new box').not.toBe(loaded);
    expect(refused.hasAttribute('tabindex'), 'the refused box is a focus target').toBe(true);
    expect(document.activeElement, 'the refusal hold box takes the handback').toBe(refused);

    // Moving focus to another control clears the hold box's hold: a list
    // landing then must not take focus back from that control.
    const input = document.createElement('input');
    document.body.appendChild(input);
    try {
      input.focus();
      flushSync();
      expect(document.activeElement, 'precondition: focus moved to another control').toBe(input);
      server.page([spoken('t4')]);
      await settle();
      expect(document.querySelector('.hold'), 'the hold box went with the list landing').toBeNull();
      expect(document.activeElement, 'a blurred hold box hands nothing back').toBe(input);
    } finally {
      input.remove();
    }
  });

  it('does not hand focus back from a hold box that never held focus', async () => {
    const server = stub();
    await parkedWith(server, 's1');
    const circle = document.querySelector<HTMLButtonElement>('button.follow');
    if (circle === null) throw new Error('the parked reader drew no follow circle');
    circle.focus();
    flushSync();
    expect(document.activeElement, 'the circle holds focus').toBe(circle);

    // First cycle: the focused circle hands focus to the successor's hold
    // box, which hands it on to the returning list.
    server.handoff('s2', []);
    await settle();
    const hold = document.querySelector<HTMLElement>('.conv');
    if (hold === null) throw new Error('the handoff drew no hold box');
    expect(document.activeElement, 'precondition: the hold box holds focus').toBe(hold);
    server.page([spoken('t4')]);
    await settle();
    const conv = document.querySelector<HTMLElement>('.conv');
    if (conv === null) throw new Error('the returning list drew no scroller');
    expect(document.activeElement, 'precondition: the returning list took focus').toBe(conv);

    // The reader moves focus to another control; a later hold box that never
    // held focus must not hand focus back when it leaves.
    const input = document.createElement('input');
    document.body.appendChild(input);
    try {
      input.focus();
      flushSync();
      server.replaced('s2');
      await settle();
      expect(document.activeElement, 'precondition: the replacement left focus alone').toBe(input);
      server.page([spoken('t5')]);
      await settle();
      expect(document.activeElement, 'a never-focused hold box hands nothing back').toBe(input);
    } finally {
      input.remove();
    }
  });

  it('hands focus to the waking hold box when waking replaces the empty hold', async () => {
    const server = stub();
    clear();
    clearObservers();
    setMeasured(TOTAL, VIEWPORT);
    const column = mount(WakeSwitch, {
      target: document.body,
      props: { connection: server.connection, slot: ORCHESTRATOR },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();
    server.page([]);
    await settle();
    const empty = document.querySelector<HTMLElement>('.conv');
    if (empty === null) throw new Error('the empty seat drew no conversation box');
    expect(empty.textContent, 'precondition: the empty seat draws its hold line').toContain(
      'Nothing said yet',
    );
    expect(empty.hasAttribute('tabindex'), 'the empty hold box is a focus target').toBe(true);
    empty.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the empty hold box holds focus').toBe(empty);

    // The seat starts waking: the waking branch replaces the hold with its own
    // empty box, which takes the handback and draws no hold line.
    column.flip();
    flushSync();
    const waking = document.querySelector<HTMLElement>('.conv');
    if (waking === null) throw new Error('the waking branch drew no conversation box');
    expect(waking, 'the waking branch mounted a new box').not.toBe(empty);
    expect(waking.textContent, 'the waking branch draws no hold line').not.toContain(
      'Nothing said yet',
    );
    expect(waking.hasAttribute('tabindex'), 'the waking box is a focus target').toBe(true);
    expect(waking.getAttribute('tabindex')).toBe('-1');
    expect(document.activeElement, 'the waking hold box takes the handback').toBe(waking);
  });

  it('clamps the follow circle against the room below status lines, not the whole box', async () => {
    const server = stub();
    await draw(server);
    readerAt(0);
    await settle();
    const key = subjectKey({ session: ORCHESTRATOR });
    const conv = document.querySelector<HTMLElement>('.conv');
    if (conv === null) throw new Error('the conversation drew no scroller');
    const button = document.querySelector<HTMLButtonElement>('button.follow');
    if (button === null) throw new Error('the parked reader drew no follow circle');
    const box = document.createElement('div');
    box.className = 'conv-body';
    conv.parentNode?.insertBefore(box, conv);
    box.appendChild(conv);
    // A status line and the box's 2px top inset push the scroller 21px down
    // a 150px box, leaving 129px of clear room below the line: the circle's
    // top stops 14px under the scroller top (129 - 58 = 71px bottom offset),
    // not 14px under the box top where it would paint over the line.
    Object.defineProperty(box, 'clientHeight', { configurable: true, get: () => 150 });
    Object.defineProperty(conv, 'clientHeight', { configurable: true, get: () => 46 });
    Object.defineProperty(conv, 'offsetTop', { configurable: true, get: () => 21 });
    try {
      resized();
      await settle();
      pileExtent.set(key, 75);
      flushSync();
      expect(button.style.bottom, 'the room below the status line drives the clamp').toBe('71px');
    } finally {
      pileExtent.clear(key);
      document.body.appendChild(conv);
      box.remove();
    }
  });
});

/**
 * **A forced re-measure replaces the list under the same seat.** The keyed
 * block is the same seat at a fresh epoch, so `listKey` moves while
 * `shownSeat` does not; Svelte 5.58.1 defers that block's commit to the next
 * batch, leaving the outgoing viewport attached through the rest of the
 * flush. A resize delivery landing in that window must not pin the element
 * the commit is about to replace.
 */
describe('a forced re-measure under one seat', () => {
  it('does not pin the outgoing list while the keyed swap is deferred', () => {
    const server = stub();
    clear();
    clearObservers();
    // The outgoing mount reports a healthy viewport but draws no rows (the
    // stuck-range mount the forced re-measure exists for), so the check still
    // owes its one remeasure and its callback is what moves the list epoch.
    stuckRangeOnce();
    setMeasured(TOTAL, VIEWPORT);

    // The column's frames are captured so the remeasure chain runs inside the
    // harness effect rather than on a later paint.
    const realRaf = globalThis.requestAnimationFrame;
    const realCancel = globalThis.cancelAnimationFrame;
    const frames = new Map<number, FrameRequestCallback>();
    let nextId = 1;
    vi.stubGlobal('requestAnimationFrame', (fn: FrameRequestCallback) => {
      const id = nextId;
      nextId += 1;
      frames.set(id, fn);
      return id;
    });
    vi.stubGlobal('cancelAnimationFrame', (id: number) => {
      frames.delete(id);
    });

    let ran = false;
    const observed = { pinsBefore: -1, pinsAfter: -1, topBefore: -1, topAfter: -1 };
    const action = (): void => {
      // The captured callback reaches checkMeasured: it advances listEpoch
      // under the same seat while the outgoing list is still attached.
      for (const [id, fn] of [...frames]) {
        frames.delete(id);
        fn(performance.now());
      }
      const outgoing = document.querySelector<HTMLElement>('.conv');
      if (outgoing === null) throw new Error('the outgoing viewport is not attached');
      observed.pinsBefore = pinned().length;
      observed.topBefore = outgoing.scrollTop;
      // The size observer's delivery runs the watcher's follow pass in this
      // same effect flush, while the keyed block's commit is still deferred.
      resized();
      observed.pinsAfter = pinned().length;
      observed.topAfter = outgoing.scrollTop;
      ran = true;
    };

    try {
      app = mount(ChatProbe, {
        target: document.body,
        props: { connection: server.connection, slot: ORCHESTRATOR, action },
      });
      flushSync();
      server.page([turn('t1'), turn('t2')]);
      // The first frame runs the outer half of the remeasure chain and the
      // lift callback, leaving checkMeasured captured for the harness.
      for (const [id, fn] of [...frames]) {
        frames.delete(id);
        fn(performance.now());
      }
      flushSync();

      const outgoing = document.querySelector<HTMLElement>('.conv');
      if (outgoing === null) throw new Error('the list did not mount');
      expect(gate.mounts, 'the stuck mount is the outgoing list').toBe(1);
      expect(
        outgoing.querySelectorAll('[data-t]').length,
        'the outgoing mount drew no rows, which is what the check measures',
      ).toBe(0);
      expect(element.offset, 'the column is pinned at the foot').toBe(FOOT);
      expect(frames.size, 'one remeasure callback is left for the harness').toBe(1);

      (app as unknown as { fire: () => void }).fire();
      flushSync();

      expect(ran, 'the harness effect ran').toBe(true);
      expect(observed.pinsAfter, 'the outgoing viewport was not pinned').toBe(observed.pinsBefore);
      expect(observed.topAfter, "the outgoing viewport's scroll did not move").toBe(
        observed.topBefore,
      );
      expect(gate.mounts, 'the re-measure mounted its replacement list').toBe(2);
      expect(outgoing.isConnected, 'the deferred commit removed the outgoing list').toBe(false);
      expect(
        document.querySelectorAll('.conv [data-t]').length,
        'the new list drew the held rows',
      ).toBe(2);
    } finally {
      vi.stubGlobal('requestAnimationFrame', realRaf);
      vi.stubGlobal('cancelAnimationFrame', realCancel);
    }
  });
});
