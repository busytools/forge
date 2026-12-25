// @vitest-environment jsdom
import { createRawSnippet, flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { pendingAsksFor } from '../ask-ledger.testing';
import { scrollAsk } from '../session/scroll-ask';
import { Chat as HandedChat, HISTORY_WINDOW_BYTES, type Conversation } from './conversation';
import { conversationsFor, places } from './conversations';
import { dispatches } from './dispatches.svelte';
import parityEvents from './testing/parity-events.json';
import { fold, pageFactsOf } from './units';
import { echoes } from './echoes.svelte';
import { git } from './git.svelte';
import { freeze } from './testing/frozen';
import { MORE_TURNS, subjectKey } from '../protocol';
import type { ClientMessage, ServerMessage, SessionUpdate, Subject } from '../protocol';
import type { Connection } from '../socket';
import { Stores, type Store } from '../stores';
import type { SessionSlot } from '../wire/types';
import Chat from './Chat.svelte';
import { pinnedRow } from './pinnedRow.svelte';
import { runningMs } from './report';
import { subagents } from './subagents.svelte';
import { PRE_RESUME, RESUME, RESUME_END, RESUME_KEY } from './testing/resume-2503';
import SeatSwitch from './testing/seat-switch.svelte';
import SeatRotation from './testing/seat-rotation.svelte';
import VaultSwitch from './testing/vault-switch.svelte';
import { installResizeObserver, resized } from './testing/viewport';
import {
  clear,
  gate,
  list,
  measured as listMeasured,
  moved,
  moves,
  pinned,
  setElement,
  setMeasured,
  stuckEveryMount,
  stuckOnce,
  stuckRangeOnce,
} from './testing/records';

installResizeObserver();

/**
 * The list is a stub, as it is for the scroll tests: what has to be seen here
 * is what the column hands the rows, and `virtua` measures through APIs jsdom
 * does not implement.
 */
vi.mock('virtua/svelte', async () => {
  const { default: List } = await import('./testing/List.svelte');
  return { VList: List };
});

vi.mock('./conversation', async (importOriginal) => {
  const { frozenConversation } = await import('./testing/frozen');
  return frozenConversation(await importOriginal<typeof import('./conversation')>());
});

// The switch marks (#2374) are the probe's to write; the column's half is
// opening the mark where a conversation actually opens and calling the
// drawn mark where its terminal state actually draws, which is what these
// watch.
const drawnMark = vi.hoisted(() =>
  vi.fn<(state: string, geometry?: () => ColumnMeasure | undefined) => void>(),
);
const openedMark = vi.hoisted(() => vi.fn());
const paintedMark = vi.hoisted(() => vi.fn());
const scrollMark = vi.hoisted(() => vi.fn());
vi.mock('../perf', () => ({
  noteDrawn: drawnMark,
  noteConversationOpened: openedMark,
  notePainted: paintedMark,
  noteScrollMove: scrollMark,
  // The conversation's own window machinery writes through this; a factory
  // without it throws the first time a case reaches it.
  noteChatMove: vi.fn(),
}));

const ORCHESTRATOR: SessionSlot = { org: 'Busytools', project: 'forge', label: 'orchestrator' };

/** A second seat in the same project, which a switch moves the column to. */
const W1: SessionSlot = { ...ORCHESTRATOR, label: 'w1' };

/** The column's own measure, as the drawn mark carries it. */
interface ColumnMeasure {
  scroll_top: number;
  scroll_height: number;
  client_height: number;
  rows: number;
  rows_visible: number;
  pin_refused: boolean;
}

/** jsdom lays nothing out: the turns are in the DOM and none of them has a box. */
const NOTHING_LAID_OUT: ColumnMeasure = {
  scroll_top: 0,
  scroll_height: 0,
  client_height: 0,
  rows: 1,
  rows_visible: 0,
  pin_refused: false,
};

/**
 * The column's own measure off the last drawn mark, read by calling the thunk
 * the column hands over - the mark itself is written once per open, so the
 * measure is deferred to that write.
 */
function columnMeasure(mark: typeof drawnMark): ColumnMeasure | undefined {
  const last = mark.mock.calls.at(-1);
  return last?.[1]?.();
}

/** The seat key the pinned-row store is read under, which is what the composer draws from. */
const PIN = subjectKey({ session: ORCHESTRATOR });

/**
 * A connection a test drives by hand.
 *
 * The chat reaches it for two things - the page it asks for, and the frames it
 * is sent - so those are what this answers with. It is not a socket test:
 * `socket.test.ts` covers the wire, against a real stub server.
 */
function stub() {
  const listeners = new Set<(message: ServerMessage) => void>();
  const watchers = new Set<(status: 'closed' | 'open') => void>();
  let open = true;
  const asks: ClientMessage[] = [];
  const dispatchAsks: ClientMessage[] = [];
  const dispatched: ClientMessage[] = [];
  const stores = new Stores();
  /**
   * Stores a test hands the column directly, for the states `Stores` cannot
   * reach on its own - a tail the ceiling dropped, a record never answered.
   */
  const seeded = new Map<string, Store>();
  const unsubscribed: unknown[] = [];
  const released: unknown[] = [];
  const connection = {
    subscribe: () => ({ state: () => ({ kind: 'loading' }) }),
    unsubscribe: (what: unknown) => {
      unsubscribed.push(what);
      stores.close(what as Subject);
    },
    holds: (what: Subject) => stores.count(what) > 0,
    release: (what: unknown) => {
      released.push(what);
      while (stores.count(what as Subject) > 0) stores.close(what as Subject);
    },
    refresh: () => undefined,
    dispatch: (message: ClientMessage) => {
      dispatched.push(message);
      return null;
    },
    more: (conversation: SessionSlot, before: string | null, turns: number) => {
      if (!open) return false;
      asks.push({ kind: 'more', conversation, before, turns });
      return true;
    },
    dispatchPage: (conversation: SessionSlot, dispatch: string, before: string | null) => {
      if (!open) return false;
      dispatchAsks.push({ kind: 'dispatch', conversation, dispatch, before, turns: MORE_TURNS });
      return true;
    },
    watchDispatch: (conversation: SessionSlot, dispatch: string, watch: boolean) => {
      if (!open) return false;
      dispatchAsks.push({ kind: 'watch_dispatch', conversation, dispatch, watch });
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
    store: (what: Parameters<Connection['store']>[0]) =>
      seeded.get(subjectKey(what)) ?? stores.get(what),
    settings: () => null,
    status: () => (open ? 'open' : 'closed'),
    close: () => undefined,
  } as unknown as Connection;

  return {
    connection,
    asks,
    dispatchAsks,
    dispatched,
    unsubscribed,
    released,
    /** How many subscription holds the stub's store map keeps for a seat. */
    holds(slot: SessionSlot): number {
      return stores.count({ session: slot });
    },
    /** Every subject the stub's store map still holds. */
    subjects(): Subject[] {
      return stores.subjects();
    },
    send(message: ServerMessage): void {
      for (const fn of listeners) fn(message);
      flushSync();
    },
    /** The page the server would answer `more` with. */
    answer(turns: unknown[], cursor: string | null = null): void {
      this.send({ kind: 'page', conversation: ORCHESTRATOR, turns, cursor });
    },
    /** The socket drops, the way it does mid-ask. */
    drop(): void {
      open = false;
      for (const fn of watchers) fn('closed');
      flushSync();
    },
    /** The socket comes back, which asks for what a drop lost. */
    reconnect(): void {
      open = true;
      for (const fn of watchers) fn('open');
      flushSync();
    },
    /**
     * The seat's record as a visited seat already holds it: the store's
     * snapshot, which a column mounting on a seat the client knows seeds from.
     */
    seed(slot: SessionSlot, data: unknown): void {
      stores.open({ session: slot }).set(data);
    },
    /** A store whose subscription was refused, which holds no snapshot at all. */
    seedRefused(slot: SessionSlot, why: string): void {
      stores.open({ session: slot }).refuse(why);
    },
    /** A store whose subscription has not been answered yet: loading, no page. */
    openStore(slot: SessionSlot): void {
      stores.open({ session: slot });
    },
    /**
     * A store holding `data` and `updates` as `Stores` would, with a head the
     * ceiling dropped when `dropped` says so - the states a real store reaches
     * only through its bound.
     */
    seedStore(slot: SessionSlot, data: unknown, updates: SessionUpdate[], dropped = 0): void {
      const held = {
        subject: { session: slot },
        value: { subscribe: () => () => undefined },
        snapshot: () => data,
        updates: () => updates,
        state: () => ({ kind: 'ready' as const }),
        dropped: () => dropped,
        compacted: () => false,
        generation: () => 0,
        set: () => undefined,
        push: () => undefined,
        takeAudio: () => [],
        refuse: () => undefined,
      } as unknown as Store;
      seeded.set(subjectKey({ session: slot }), held);
    },
    /**
     * A frame the connection holds for a seat: folded into the store, not yet
     * painted into any record this page draws - the gap a send reads across.
     */
    hold(slot: SessionSlot, ...updates: SessionUpdate[]): void {
      const store = stores.open({ session: slot });
      for (const update of updates) store.push(update);
    },
  };
}

let app: Record<string, unknown> | null = null;

function draw(props: Record<string, unknown>, server: ReturnType<typeof stub>): void {
  app = mount(Chat, {
    target: document.body,
    props: { slot: ORCHESTRATOR, connection: server.connection, ...props },
  });
  flushSync();
}

/** What the column reads as, which is what a reader has to go on. */
const drawn = (): string => document.body.textContent ?? '';

/**
 * The painted frame a stream frame's draw lands on (#1670).
 *
 * A stream frame is folded the moment it arrives and DRAWN on the next
 * painted frame - the burst a return delivers is one draw of the latest, not
 * a replay - so a test that reads the column after one waits for that frame.
 * A page or a refusal is a state rather than a step, and is drawn at once.
 */
async function painted(): Promise<void> {
  // A test on fake timers owns the clock the frames are on, so the frames are
  // advanced rather than waited for.
  if (vi.isFakeTimers()) {
    await vi.advanceTimersByTimeAsync(34);
    flushSync();
    return;
  }
  await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
  await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
  flushSync();
}

/** An assistant frame carrying prose, for the parity event list. */
const prose = (words: string, uuid: string): unknown => ({
  type: 'assistant',
  uuid,
  message: {
    id: `m-${uuid}`,
    role: 'assistant',
    model: 'claude-opus-5',
    content: [{ type: 'text', text: words }],
  },
});

/** What a person typed. */
const typed = (words: string): unknown => ({
  type: 'user',
  uuid: 'u-prompt',
  message: { role: 'user', content: [{ type: 'text', text: words }] },
});

const saidWord = (text: string): unknown => ({
  type: 'assistant',
  message: {
    id: `m-${text}`,
    role: 'assistant',
    model: 'claude-opus-5',
    content: [{ type: 'text', text }],
  },
});

/**
 * The live carrier of a background completion: the CLI's own
 * `system/task_notification`, which is what the wire sends. The read's carrier
 * of the same event is the user notice row the CLI persists.
 */
const completed = (call: string, task: string): unknown => ({
  type: 'system',
  subtype: 'task_notification',
  task_id: task,
  tool_use_id: call,
  status: 'completed',
  summary: 'Background command "Watch CI" completed',
});

/**
 * A turn the server's fold opened at a background sub-agent's own
 * `task_notification`: the notification and the frames after it carry the
 * dispatch in `parent_tool_use_id`, and the only unparented frame is a
 * lifecycle tick the chat draws nothing for. Taken from the 12:25 IST probe's
 * turn 1 (`/tmp/chat-empty-gaps-probe-out.json`), so the client folds it to
 * zero units.
 */
const subAgentOnlyTurn = (): unknown[] => {
  const child = 'call-d74bf265-5fec-4a71-ae75-b1dc45e05123';
  return [
    {
      type: 'system',
      subtype: 'task_notification',
      task_id: 't-in',
      status: 'completed',
      output_file: '',
      summary: 'Test Omada controller API paths directly',
      uuid: 'n-in',
      session_id: 's',
      tool_use_id: 'call-a1a5905e-c544-43cd-b7ae-945c074e5504',
      parent_tool_use_id: child,
    },
    {
      type: 'user',
      parent_tool_use_id: child,
      uuid: 'u-in',
      session_id: 's',
      message: { role: 'user', content: [{ type: 'text', text: 'continue' }] },
    },
    {
      type: 'assistant',
      parent_tool_use_id: child,
      uuid: 'a-in',
      session_id: 's',
      message: { role: 'assistant', content: [{ type: 'text', text: 'still checking' }] },
    },
    {
      type: 'system',
      subtype: 'task_progress',
      task_id: 't-in',
      tool_use_id: child,
      uuid: 'p-in',
      session_id: 's',
    },
    {
      type: 'system',
      subtype: 'thinking_tokens',
      uuid: 'th-in',
      estimated_tokens_delta: 12,
      session_id: 's',
    },
    {
      type: 'system',
      subtype: 'task_updated',
      task_id: 't-in',
      uuid: 'up-in',
      session_id: 's',
    },
    {
      type: 'system',
      subtype: 'background_tasks_changed',
      tasks: [],
      uuid: 'bt-in',
      session_id: 's',
    },
  ];
};

/**
 * A zero-row turn whose JSON still counts against the held window: one
 * dispatched assistant frame, parented so the chat fold draws no row for it.
 */
const bigZeroRowTurn = (name: string, chars: number): unknown => ({
  key: name,
  messages: [
    {
      type: 'assistant',
      uuid: `a-${name}`,
      parent_tool_use_id: 'call-dispatch',
      message: {
        id: `m-${name}`,
        role: 'assistant',
        model: 'claude-opus-5',
        content: [{ type: 'text', text: 'x'.repeat(chars) }],
      },
    },
  ],
});

/** A drawable turn whose text sizes the held window, stamped so turns order. */
const bigRowTurn = (name: string, chars: number): unknown => ({
  key: name,
  messages: [
    {
      type: 'assistant',
      uuid: `a-${name}`,
      timestamp: '2026-10-01T06:00:00Z',
      message: {
        id: `m-${name}`,
        role: 'assistant',
        model: 'claude-opus-5',
        content: [{ type: 'text', text: 'x'.repeat(chars) }],
      },
    },
  ],
});

/**
 * The parity event list, shared with the read fold: one background story.
 *
 * **The twin lives in `crates/forge-server/src/transcript.rs`**
 * (`background_completion_opens_the_read_turn_at_the_same_boundary`), and both
 * read the SAME BYTES - `testing/parity-events.json`. Each event carries the
 * carriers it has (`live` for the wire's `system/task_notification`, `read`
 * for the notice row a transcript persists, `frame` for both), and says
 * `head` when the event opens a turn. Neither side restates the boundaries:
 * each is asked to find exactly the events marked as heads.
 */
interface ParityEvent {
  head?: boolean;
  frame?: unknown;
  live?: unknown;
  read?: unknown;
}

const PARITY: ParityEvent[] = parityEvents;

/** The events this fold consumes, in order, and the ones that head a turn. */
function paritySide(side: 'live' | 'read'): { events: unknown[]; heads: number[] } {
  const events: unknown[] = [];
  const heads: number[] = [];
  for (const event of PARITY) {
    const frame = event.frame ?? (side === 'live' ? event.live : event.read);
    if (frame === undefined) continue;
    if (event.head === true) heads.push(events.length);
    events.push(frame);
  }
  return { events, heads };
}

/** One assistant frame, whose usage the running row draws. */
const frame = (uuid: string, input: number): unknown => ({
  type: 'assistant',
  uuid,
  timestamp: '2026-10-01T06:00:00Z',
  message: {
    id: `m-${uuid}`,
    role: 'assistant',
    model: 'claude-opus-5',
    content: [{ type: 'text', text: 'working' }],
    usage: { input_tokens: input, output_tokens: 20 },
  },
});

/** One assistant frame calling a tool, whose row draws as work in flight. */
const toolCall = (id: string, name: string): unknown => ({
  type: 'assistant',
  uuid: `a-${id}`,
  timestamp: '2026-10-01T06:00:01Z',
  message: {
    id: `m-${id}`,
    role: 'assistant',
    model: 'claude-opus-5',
    content: [{ type: 'tool_use', id, name, input: {} }],
  },
});

/**
 * The reader's own frame, which is the one kind a turn opens at: the
 * transcript fold answers false for every Assistant frame, so a turn of the
 * frames needs its prompt first (#2405).
 */
const prompting = (text: string): unknown => ({
  type: 'user',
  uuid: `u-${text}`,
  message: { role: 'user', content: [{ type: 'text', text }] },
});

/** The frame a turn ends on, which is the only carrier of a session cost. */
const settledFrame = (uuid = 'r1', total = 12.5): unknown => ({
  type: 'result',
  uuid,
  duration_ms: 42_000,
  duration_api_ms: 20_000,
  total_cost_usd: total,
  usage: {},
});

/** A frame arriving on the seat, which is how a turn opens. */
const appended = (msg: unknown): ServerMessage => ({
  kind: 'update',
  update: { chat_appended: { key: ORCHESTRATOR, msg } },
});

/** The core saying the turn is over; its settled rows arrive as a `settled_turns` delta. */
const ended = (): ServerMessage => ({
  kind: 'update',
  update: { turn_complete: { key: ORCHESTRATOR } },
});

afterEach(async () => {
  // One page per test: the column is read off the document, so a mount left
  // behind is read as part of the next test's page.
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
  git.sync(null);
  // The publish store is one per client, so a pin left behind is read by the
  // next test as its own.
  pinnedRow.set(PIN, null);
  subagents.sync(null);
  // The list's model is module state, so one test's measurement would be the
  // next test's opening geometry unless it is put back.
  clear();
  setMeasured(0, 0);
  // And the reader's own words are held per seat by the client, so a send one
  // test posts would draw in the next test's column.
  echoes.clearSeat(PIN);
});

describe('the chat column as it draws', () => {
  /**
   * **The queue sits at the column's foot, and the foot surface follows it.**
   * The queue's DATA is the page's, but its place is the column's: what is
   * waiting reads against what is running. The strip (and the box) are the
   * composer surface's first lane now, so the column draws the queue and
   * hands the foot over.
   */
  it('draws the queue snippet at the column foot, and no strip of its own', () => {
    const server = stub();
    const queue = createRawSnippet(() => ({ render: () => '<span class="pile"></span>' }));
    git.sync({
      label: 'feat/x',
      head: "the project's tree",
      ahead: null,
      uncommitted: null,
      pr: null,
      gate: null,
    });
    draw({ queue }, server);
    // A page with a turn on it: the column's empty state owns a seat with no
    // history, and the queue lives in the drawn column.
    server.answer([{ key: 't1', messages: [] }]);

    expect(document.querySelector('.pile'), 'the queue snippet did not draw').not.toBeNull();
    expect(
      document.querySelector('.live-row'),
      'the strip lives in the composer surface now, not in the column',
    ).toBeNull();
  });

  // **The strip stands in every conversation state** - a seat coming up,
  // refused, not yet read or empty holds the same tree, tasks and watchers as
  // one mid-turn. It is the composer surface's first lane now, so that pin -
  // "the strip lane stands on a seat with no conversation state to speak of" -
  // lives in `Composer.test.ts`.

  it('asks for no page of its own before it draws: the subscribe answers', () => {
    const server = stub();
    draw({}, server);

    // The subscribe's snapshot carries the newest page, so the switch asks no
    // `more` beside it (#2420) - the ask fetched the same page a second time,
    // 0.66-9.02 MB on the live seats.
    expect(server.asks).toEqual([]);
  });

  /**
   * **A turn end asks the column for no page.** The settled rows arrive as
   * the server's `settled_turns` delta, never a column-level `more` pull, so
   * a mounted column hearing the core's turn end keeps its ask count flat.
   */
  it('asks for no page when a mounted column hears the turn end', async () => {
    const server = stub();
    draw({}, server);
    server.answer([{ key: 't1', messages: [frame('a1', 100)] }]);
    server.send(appended(prompting('go')));
    // The CLI's own `init` head marks the turn running first, so the turn end
    // below has a mark of its own to clear.
    server.send(appended({ type: 'system', subtype: 'init', session_id: 's', uuid: 'init-1' }));
    server.send(appended(frame('a-run', 100)));
    await painted();

    const held = conversationsFor(server.connection).live.get(
      subjectKey({ session: ORCHESTRATOR }),
    );
    if (held === undefined) throw new Error('the column opened no conversation');
    const newestRunning = (): boolean | undefined => {
      let running: boolean | undefined;
      const stop = held.chat.value.subscribe((value) => {
        running = value.turns.at(-1)?.running;
      });
      stop();
      return running;
    };
    expect(newestRunning(), 'precondition: the live turn carries the running mark').toBe(true);

    // The store's running answer turns false while the conversation has not
    // heard it, so the turn end below is what reads the record and clears the
    // mark - a column that dropped turn_complete leaves it standing.
    server.hold(ORCHESTRATOR, { chat_appended: { key: ORCHESTRATOR, msg: settledFrame() } });
    const before = server.asks.filter((ask) => ask.kind === 'more').length;
    const dispatchedBefore = server.dispatched.length;

    server.send(ended());
    await painted();

    expect(newestRunning(), 'the turn end cleared the running mark it carried').toBe(false);
    expect(
      server.asks.filter((ask) => ask.kind === 'more').length,
      'the turn end asks for no page',
    ).toBe(before);
    expect(server.dispatched.length, 'and dispatches no command for the turn end').toBe(
      dispatchedBefore,
    );
  });

  /**
   * A seat the reader has left keeps FOLDING while its conversation is held,
   * and the return draws what was kept current.
   *
   * **The state is lossless for every held seat; shown-ness gates only the
   * draw** (the maintainer, 2026-10-09). The frames arrive through the home
   * feed anyway, and a left seat's value is kept without being drawn -
   * dropping them made the state the place a conversation was lost. An
   * evicted seat folds nothing and is restored by its newest-page read.
   */
  it('folds a left seat and draws it current on the return', () => {
    const say = (text: string): unknown => ({
      type: 'assistant',
      message: {
        id: `m-${text}`,
        role: 'assistant',
        model: 'claude-opus-5',
        content: [{ type: 'text', text }],
      },
    });
    const server = stub();
    // The wrapper's own handle, typed: `mount` hands back the component's
    // exports, and the test drives the switch through them.
    const column = mount(SeatSwitch, {
      target: document.body,
      props: {
        connection: server.connection,
        first: ORCHESTRATOR,
        second: { ...ORCHESTRATOR, label: 'w1' },
      },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();

    server.answer([{ key: 't1', messages: [say('kept')] }]);
    expect(drawn(), 'the seat drew').toContain('kept');

    // The switch: another seat on screen, and a frame for the seat left
    // arrives through the home feed while it is away.
    column.flip();
    flushSync();
    server.send({
      kind: 'update',
      update: { chat_appended: { key: ORCHESTRATOR, msg: say('arrived while away') } },
    });

    const asked = server.asks.filter((ask) => ask.kind === 'more').length;
    column.flip();
    flushSync();
    expect(
      server.asks.filter((ask) => ask.kind === 'more').length,
      'the return reads nothing: the seat stayed subscribed',
    ).toBe(asked);
    expect(drawn(), 'what was kept still draws').toContain('kept');
    expect(drawn(), 'and the frame that arrived while away draws on the return').toContain(
      'arrived while away',
    );
  });

  /**
   * **A seat whose subscribe answer is an empty tail window still draws its
   * conversation, and a switch back keeps drawing it.** The column sends the
   * below-floor read, draws the transcript's newest page, and holds it across
   * a switch away and back with no further ask.
   */
  it('walks the floor cursor of an empty subscribe answer and keeps the rows on a switch back', () => {
    const server = stub();
    const column = mount(SeatSwitch, {
      target: document.body,
      props: { connection: server.connection, first: ORCHESTRATOR, second: W1 },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();

    // The subscribe's snapshot for a seat whose answer is an empty tail window.
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: {}, conversation: { turns: [], cursor: '1', compaction_count: 0 } },
    });
    const floorAsk = server.asks.filter(
      (ask): ask is Extract<ClientMessage, { kind: 'more' }> => ask.kind === 'more',
    );
    expect(floorAsk, 'the empty tail window sends the below-floor read').toHaveLength(1);
    expect(floorAsk[0]).toEqual(
      expect.objectContaining({ kind: 'more', conversation: ORCHESTRATOR, before: '1' }),
    );
    expect(floorAsk[0]?.turns).toBeGreaterThan(0);
    expect(drawn(), 'the column does not claim the seat has no history').not.toContain(
      'Nothing said yet',
    );

    // The below-floor read answers from the transcript.
    server.answer([{ key: 't1', messages: [saidWord('the whole conversation')] }], null);
    expect(drawn(), 'the transcript page draws').toContain('the whole conversation');
    const asks = server.asks.length;

    // Away and back: the held conversation draws with no new ask.
    column.flip();
    flushSync();
    column.flip();
    flushSync();
    expect(drawn(), 'the switch back keeps drawing the conversation').toContain(
      'the whole conversation',
    );
    expect(server.asks.length, 'the held return asks nothing').toBe(asks);
  });

  it('says a seat has no history rather than drawing a blank column', () => {
    const server = stub();
    draw({}, server);
    server.answer([]);

    expect(drawn()).toContain('Nothing said yet');
    expect(drawn()).toContain('no history');
  });

  /**
   * **A switch leaves the old seat's conversation behind.** The column is the
   * page's one window on a conversation, and a switch that kept drawing the
   * seat it left says the reader is somewhere they are not - reported live
   * 2026-10-10, on both the desktop app and the browser.
   */
  it('draws the seat it was switched to, not the one it left', () => {
    const say = (text: string): unknown => ({
      type: 'assistant',
      message: {
        id: `m-${text}`,
        role: 'assistant',
        model: 'claude-opus-5',
        content: [{ type: 'text', text }],
      },
    });
    const server = stub();
    const column = mount(SeatSwitch, {
      target: document.body,
      props: {
        connection: server.connection,
        first: ORCHESTRATOR,
        second: { ...ORCHESTRATOR, label: 'w1' },
      },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();

    server.answer([{ key: 't1', messages: [say('the orchestrator said this')] }]);
    expect(drawn(), 'precondition: the first seat drew').toContain('the orchestrator said this');

    column.flip();
    flushSync();

    expect(drawn(), 'the column kept drawing the conversation of the seat it left').not.toContain(
      'the orchestrator said this',
    );
    // And the new seat's own state is what draws, not a blank page: the
    // column is there, it does not claim the seat is empty, and the read wait
    // is the band's rather than the column's.
    expect(drawn(), 'the empty copy stood in for a page still on its way').not.toContain(
      'Nothing said yet',
    );
    expect(drawn(), 'the switched column drew a wait the band carries').not.toContain(
      'Reading the conversation',
    );
    expect(document.querySelector('.conv'), 'the column went with the switch').not.toBeNull();
  });

  it('claims neither an empty seat nor a wait of its own while the page is out', () => {
    const server = stub();
    draw({}, server);

    // A page that has not answered yet is not an empty conversation: saying
    // "nothing said yet" here tells the reader the seat is new when the truth
    // is that nothing has come back. **The band says the wait**, like every
    // other narrative state, so the column draws no line of its own - but it
    // must not claim the seat is empty either.
    expect(drawn(), 'the column claimed a seat whose page is still out').not.toContain(
      'Nothing said yet',
    );
    expect(drawn(), 'the column kept a wait the band carries').not.toContain(
      'Reading the conversation',
    );
    expect(document.querySelector('.conv'), 'the column went missing').not.toBeNull();
  });

  it('reports its loaded flag, which the band draws the read wait from', () => {
    // **The band cannot read the column's state**, so the column tells it: the
    // first report is the wait, and the page landing is the second. A wiring
    // that never reports keeps the band reading forever.
    const server = stub();
    const reports: boolean[] = [];
    draw({ onloaded: (loaded: boolean) => reports.push(loaded) }, server);
    expect(reports.at(-1), 'the column did not report its read wait').toBe(false);

    server.answer([{ key: 't1', messages: [{ type: 'assistant', uuid: 'a1' }] }]);
    flushSync();
    expect(reports.at(-1), 'the column did not report the page landing').toBe(true);
  });

  it('keeps reporting the read wait for an empty tail window above a floor until the below-floor page lands', async () => {
    // **A floor-waiting window is not a landed conversation.** The column
    // sends the below-floor read while the band's wait stays up and the empty
    // copy makes no claim about a seat that has a history.
    const server = stub();
    const reports: boolean[] = [];
    drawnMark.mockClear();
    draw({ onloaded: (loaded: boolean) => reports.push(loaded) }, server);
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: {}, conversation: { turns: [], cursor: '1', compaction_count: 0 } },
    });
    flushSync();
    expect(reports.at(-1), 'the empty tail window above a floor is still a read wait').toBe(false);
    expect(drawn(), 'the empty copy is not drawn for a floor-waiting window').not.toContain(
      'Nothing said yet',
    );
    expect(document.querySelector('.conv'), 'the loading column is mounted').not.toBeNull();
    expect(drawnMark, 'a wait is not the empty answer').not.toHaveBeenCalled();

    server.answer([{ key: 't1', messages: [saidWord('the history below the floor')] }], null);
    await painted();
    expect(reports.at(-1), 'the transcript page is the landing').toBe(true);
    expect(drawn()).toContain('the history below the floor');
    expect(drawnMark, 'the transcript page drew the conversation').toHaveBeenCalledWith(
      'conversation',
      expect.any(Function),
    );
  });

  it('draws the empty copy when the below-floor read answers nothing', async () => {
    const server = stub();
    const reports: boolean[] = [];
    drawnMark.mockClear();
    draw({ onloaded: (loaded: boolean) => reports.push(loaded) }, server);
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: {}, conversation: { turns: [], cursor: '1', compaction_count: 0 } },
    });
    flushSync();
    expect(reports.at(-1), 'precondition: the floor read is a wait').toBe(false);

    server.answer([], null);
    await painted();
    expect(drawn(), 'the ended floor draws the empty copy').toContain('Nothing said yet');
    expect(reports.at(-1), 'the ended floor ends the read wait').toBe(true);
    expect(drawnMark, 'the empty state is the mark').toHaveBeenCalledWith('empty', undefined);
  });

  it('draws the empty copy when the below-floor read repeats its cursor', async () => {
    const server = stub();
    const reports: boolean[] = [];
    drawnMark.mockClear();
    draw({ onloaded: (loaded: boolean) => reports.push(loaded) }, server);
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: {}, conversation: { turns: [], cursor: '1', compaction_count: 0 } },
    });
    flushSync();
    expect(reports.at(-1), 'precondition: the floor read is a wait').toBe(false);

    server.answer([], '1');
    await painted();
    expect(drawn(), 'the repeated cursor draws the empty copy').toContain('Nothing said yet');
    expect(reports.at(-1), 'the stopped floor ends the read wait').toBe(true);
    expect(drawnMark, 'the empty state is the mark').toHaveBeenCalledWith('empty', undefined);
  });

  it('keeps the floor read wait when a repeated-cursor page carries only the held prompt row', async () => {
    // A repeated-cursor page whose only row is held back by the queue leaves
    // the window floor-waiting with askedFor on the cursor and the read
    // settled. With every other guard cleared, only the floor-waiting branch
    // keeps the open unmarked and the column off the empty copy.
    const server = stub();
    const reports: boolean[] = [];
    drawnMark.mockClear();
    draw({ onloaded: (loaded: boolean) => reports.push(loaded) }, server);
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: {}, conversation: { turns: [], cursor: '1', compaction_count: 0 } },
    });
    flushSync();
    expect(reports.at(-1), 'precondition: the floor read is a wait').toBe(false);

    const queued = 'u-prompt';
    server.send({
      kind: 'update',
      update: {
        prompt_queued: { key: ORCHESTRATOR, uuid: queued, source: 'you', text: 'queued' },
      },
    });
    await painted();

    server.answer(
      [
        {
          key: null,
          messages: [
            {
              type: 'user',
              uuid: queued,
              message: { role: 'user', content: [{ type: 'text', text: 'queued' }] },
            },
          ],
        },
      ],
      '1',
    );
    await painted();

    const held = conversationsFor(server.connection).live.get(
      subjectKey({ session: ORCHESTRATOR }),
    );
    if (held === undefined) throw new Error('the column opened no conversation');
    let value: Conversation | undefined;
    const stopReading = held.chat.value.subscribe((next) => {
      value = next;
    });
    stopReading();
    if (value === undefined) throw new Error('the conversation published no record');
    expect(value.turns, 'precondition: the held-back row leaves no turns').toEqual([]);
    expect(value.cursor, 'precondition: the repeated cursor keeps the floor').toBe('1');
    expect(value.askedFor, 'precondition: the repeated cursor is marked asked').toBe('1');
    expect(held.chat.readOwed(), 'precondition: the repeated-cursor read is settled').toBe(false);

    expect(drawnMark, 'the floor wait is not the empty answer').not.toHaveBeenCalled();
    expect(reports.at(-1), 'the band keeps its read wait').toBe(false);
    expect(drawn(), 'the empty copy is not drawn').not.toContain('Nothing said yet');
  });

  it('leaves the floor read wait when the below-floor page lands turns that draw no rows', async () => {
    // A below-floor page whose turns all belong to a sub-agent leaves the
    // window floor-waiting no longer: the turns landed, the cursor moved on,
    // and the column draws the zero-row hold line instead of staying in the
    // band's read wait.
    const server = stub();
    const reports: boolean[] = [];
    draw({ onloaded: (loaded: boolean) => reports.push(loaded) }, server);
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: {}, conversation: { turns: [], cursor: '1', compaction_count: 0 } },
    });
    flushSync();
    expect(reports.at(-1), 'precondition: the floor read is a wait').toBe(false);

    server.answer([{ key: 't-child', messages: subAgentOnlyTurn() }], '2');
    await painted();

    expect(drawn(), 'the zero-row below-floor page draws the hold line').toContain(
      'Nothing to show here',
    );
    expect(drawn(), 'not the empty-seat copy').not.toContain('Nothing said yet');
    expect(reports.at(-1), 'the column leaves the read wait').toBe(true);
    expect(
      document.querySelector('.conv .hold'),
      'the hold line stands in the column',
    ).not.toBeNull();
  });

  it('draws the refusal when the below-floor read is refused', () => {
    const server = stub();
    const reports: boolean[] = [];
    draw({ onloaded: (loaded: boolean) => reports.push(loaded) }, server);
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: {}, conversation: { turns: [], cursor: '1', compaction_count: 0 } },
    });
    flushSync();
    expect(reports.at(-1), 'precondition: the floor read is a wait').toBe(false);

    server.send({
      kind: 'error',
      what: 'more',
      why: 'the conversation is not held yet; asking again may find it',
      seat: ORCHESTRATOR,
    });
    flushSync();
    expect(drawn(), 'the refusal line takes the column').toContain(
      'the conversation is not held yet',
    );
    expect(reports.at(-1), 'a refused floor is no longer a read wait').toBe(true);
  });

  it('retries a refused below-floor read at its floor cursor from its retry control', async () => {
    vi.useFakeTimers();
    try {
      const server = stub();
      const reports: boolean[] = [];
      draw({ onloaded: (loaded: boolean) => reports.push(loaded) }, server);
      server.send({
        kind: 'snapshot',
        subject: { session: ORCHESTRATOR },
        ask: 0,
        data: { header: {}, conversation: { turns: [], cursor: '1', compaction_count: 0 } },
      });
      flushSync();
      expect(reports.at(-1), 'precondition: the floor read is a wait').toBe(false);

      server.send({
        kind: 'error',
        what: 'more',
        why: 'the conversation is not held yet; asking again may find it',
        seat: ORCHESTRATOR,
      });
      flushSync();
      expect(drawn(), 'the refusal line takes the column').toContain(
        'the conversation is not held yet',
      );
      expect(reports.at(-1), 'a refused floor is no longer a read wait').toBe(true);
      const asked = server.asks.filter((ask) => ask.kind === 'more').length;

      // A refusal makes no timed re-ask: the reader's retry control is the
      // door back, and it walks the floor cursor.
      await vi.advanceTimersByTimeAsync(2_000);
      flushSync();
      expect(
        server.asks.filter((ask) => ask.kind === 'more').length,
        'a refused floor makes no timed re-ask',
      ).toBe(asked);

      const retry = [...document.querySelectorAll('button')].find(
        (button) => button.textContent?.trim() === 'Retry',
      );
      expect(retry, 'the refused floor window offers a retry control').toBeDefined();
      retry?.click();
      flushSync();
      const more = server.asks.filter(
        (ask): ask is Extract<ClientMessage, { kind: 'more' }> => ask.kind === 'more',
      );
      expect(more, 'the retry sends one read').toHaveLength(asked + 1);
      expect(more.at(-1), 'and it walks the floor cursor, not the newest page').toEqual(
        expect.objectContaining({ kind: 'more', conversation: ORCHESTRATOR, before: '1' }),
      );
      expect(drawn(), 'the retry control draws its working state').toContain('Retrying…');
      expect(reports.at(-1), 'the band keeps its read finished').toBe(true);
      expect(drawn(), 'the column does not flip back to a wait').not.toContain('Nothing said yet');

      server.answer([{ key: 't1', messages: [saidWord('the history below the floor')] }], null);
      await painted();
      expect(drawn(), 'the retried below-floor page draws').toContain(
        'the history below the floor',
      );
      expect(reports.at(-1), 'the transcript page is loaded').toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it('hands back the words the server turned the conversation down with', () => {
    const server = stub();
    draw({}, server);
    server.send({ kind: 'error', what: 'more', why: 'forge holds no session for that seat' });

    expect(drawn()).toContain('forge holds no session for that seat');
  });

  it('offers a retry control on a zero-turn refused conversation, and it pulls', () => {
    const server = stub();
    draw({}, server);
    server.send({ kind: 'error', what: 'more', why: 'forge holds no session for that seat' });

    const retry = [...document.querySelectorAll('button')].find(
      (button) => button.textContent?.trim() === 'Retry',
    );
    expect(retry, 'the refused empty conversation offered no retry control').toBeDefined();
    const before = server.asks.length;
    retry?.click();
    flushSync();

    expect(server.asks.length, 'the retry did not ask').toBe(before + 1);
    expect(server.asks.at(-1), 'the retry asks the newest page').toMatchObject({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: null,
    });
  });

  it('shows a working state on the zero-turn retry control until its answer lands', () => {
    const server = stub();
    draw({}, server);
    server.send({ kind: 'error', what: 'more', why: 'forge holds no session for that seat' });

    const retry = (): HTMLButtonElement | undefined =>
      [...document.querySelectorAll('button')].find(
        (button) => button.textContent?.trim() === 'Retry',
      );
    expect(drawn(), 'precondition: the refusal sentence drew').toContain(
      'forge holds no session for that seat',
    );
    const press = retry();
    expect(press, 'the refused empty conversation offered no retry control').toBeDefined();
    press?.click();
    flushSync();

    expect(retry()?.disabled, 'the retry control stayed enabled while its ask was in flight').toBe(
      true,
    );
    expect(drawn(), 'the retry control drew no working state').toContain('Retrying…');
    expect(
      document.querySelector('[role="status"]')?.textContent,
      'the working state is not announced',
    ).toContain('Retrying…');
    expect(drawn(), 'the prior refusal sentence stood beside the working state').not.toContain(
      'forge holds no session for that seat',
    );

    // The same refusal comes back: the control returns and reads as a fresh
    // answer rather than the prior refusal standing through the ask.
    server.send({ kind: 'error', what: 'more', why: 'forge holds no session for that seat' });
    expect(retry()?.disabled, 'the retry control did not return after the refusal').toBe(false);
    expect(drawn(), 'the refusal sentence did not return').toContain(
      'forge holds no session for that seat',
    );
    expect(drawn(), 'the working state outlived the answer').not.toContain('Retrying…');

    const before = server.asks.length;
    retry()?.click();
    flushSync();
    expect(server.asks.length, 'a repeated press did not ask again').toBe(before + 1);
    expect(retry()?.disabled, 'the repeated retry ask drew no working state').toBe(true);
  });

  it('keeps keyboard focus through the zero-turn retry working state and back', () => {
    const server = stub();
    draw({}, server);
    const why = 'forge holds no session for that seat';
    server.send({ kind: 'error', what: 'more', why });
    const retry = (): HTMLButtonElement | undefined =>
      [...document.querySelectorAll('button')].find(
        (button) => button.textContent?.trim() === 'Retry',
      );
    const press = retry();
    if (press === undefined) {
      throw new Error('the refused empty conversation drew no Retry control');
    }
    press.focus();
    flushSync();
    expect(document.activeElement, 'precondition: Retry holds focus').toBe(press);

    // Enter on a focused button activates it through the click event the
    // browser synthesises.
    press.click();
    flushSync();
    expect(retry()?.disabled, 'the working control is disabled').toBe(true);
    expect(drawn(), 'the working state draws').toContain('Retrying…');
    const box = document.querySelector<HTMLElement>('.conv');
    if (box === null) throw new Error('the refused branch drew no conversation box');
    expect(
      box.contains(document.activeElement),
      'focus stays in the conversation box while the control is disabled',
    ).toBe(true);

    // A browser may blur a control when it turns disabled. Dropping focus to
    // the body must not lose the keyboard: the return brings Retry back.
    (document.activeElement as HTMLElement | null)?.blur();
    flushSync();
    expect(document.activeElement, 'precondition: focus fell to the body').toBe(document.body);

    server.send({ kind: 'error', what: 'more', why });
    const returned = retry();
    expect(returned?.disabled, 'the refusal returned the control enabled').toBe(false);
    expect(document.activeElement, 'the returned refusal puts focus back on Retry').toBe(returned);

    const before = server.asks.length;
    returned?.click();
    flushSync();
    expect(server.asks.length, 'the restored Retry control is operable again').toBe(before + 1);
  });

  it('hands focus from the zero-turn Retry to the conversation when rows land', () => {
    const server = stub();
    draw({}, server);
    server.send({ kind: 'error', what: 'more', why: 'forge holds no session for that seat' });
    const retry = (): HTMLButtonElement | undefined =>
      [...document.querySelectorAll('button')].find(
        (button) => button.textContent?.trim() === 'Retry',
      );
    const press = retry();
    if (press === undefined) {
      throw new Error('the refused empty conversation drew no Retry control');
    }
    press.focus();
    flushSync();
    expect(document.activeElement, 'precondition: Retry holds focus').toBe(press);

    press.click();
    flushSync();
    expect(retry()?.disabled, 'precondition: the working control is disabled').toBe(true);

    server.answer([{ key: 't1', messages: [saidWord('the page landed')] }]);
    flushSync();
    expect(drawn(), 'the page landed').toContain('the page landed');
    const conv = document.querySelector<HTMLElement>('.conv');
    expect(conv, 'the returning conversation drew no box').not.toBeNull();
    expect(
      document.activeElement,
      'the returning conversation takes the keyboard focus the refused branch held',
    ).toBe(conv);
  });

  it('counts focus on the Retry control toward the refused hold box handback', () => {
    const server = stub();
    draw({}, server);
    server.send({ kind: 'error', what: 'more', why: 'forge holds no session for that seat' });
    const press = [...document.querySelectorAll('button')].find(
      (button) => button.textContent?.trim() === 'Retry',
    );
    if (press === undefined) {
      throw new Error('the refused empty conversation drew no Retry control');
    }
    press.focus();
    flushSync();
    expect(document.activeElement, 'precondition: Retry holds focus').toBe(press);

    server.answer([{ key: 't1', messages: [saidWord('the page landed')] }]);
    flushSync();
    const conv = document.querySelector<HTMLElement>('.conv');
    expect(conv, 'the returning conversation drew no box').not.toBeNull();
    expect(
      document.activeElement,
      'focus on the inner Retry control hands back to the returning conversation',
    ).toBe(conv);
  });

  /**
   * **A reopen's own ask draws the working state too.** The refused
   * conversation is re-asked by `showing`, and that ask is not a column ask -
   * without it being visible to the control, the standing refusal draws an
   * enabled Retry whose press is a silent no-op while the ask is in flight.
   */
  it('shows the retry control working while a reopened refused conversation re-asks', () => {
    const server = stub();
    const column = mount(SeatSwitch, {
      target: document.body,
      props: {
        connection: server.connection,
        first: ORCHESTRATOR,
        second: W1,
      },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();
    const why = 'forge holds no session for that seat';
    server.send({ kind: 'error', what: 'more', why });
    const retry = (): HTMLButtonElement | undefined =>
      [...document.querySelectorAll('button')].find(
        (button) => button.textContent?.trim() === 'Retry',
      );
    expect(drawn(), 'precondition: the refused empty seat drew its refusal').toContain(why);
    expect(retry()?.disabled, 'precondition: the retry control is offered').toBe(false);

    // Leave and return: the return re-asks the newest page.
    const before = server.asks.filter((ask) => ask.kind === 'more').length;
    column.flip();
    flushSync();
    column.flip();
    flushSync();

    expect(
      server.asks.filter((ask) => ask.kind === 'more').length,
      'the reopen did not ask the newest page again',
    ).toBe(before + 1);
    expect(drawn(), 'the reopened refusal drew no working state').toContain('Retrying…');
    expect(drawn(), 'the prior refusal sentence stood beside the working state').not.toContain(why);
    expect(
      retry()?.disabled,
      'the retry control stayed enabled while the return ask was in flight',
    ).toBe(true);

    // The answer lands: the working state and the refusal both go.
    server.answer([]);
    flushSync();
    expect(drawn(), 'the working state outlived the answer').not.toContain('Retrying…');
    expect(drawn(), 'the refusal outlived the answer').not.toContain(why);
    expect(drawn(), 'the loaded empty seat drew').toContain('Nothing said yet');
  });

  it('keeps the conversation drawn when a page is refused', () => {
    // **A refusal is about an ASK, not about the conversation.** A page asked
    // for before the seat's conversation is held is refused with words that
    // say asking again may find it - so a column that replaced the turns with
    // the refusal would take the reader's own history away, unmount the list
    // and leave nothing able to ask again.
    const say = (text: string): unknown => ({
      type: 'assistant',
      message: {
        id: `m-${text}`,
        role: 'assistant',
        model: 'claude-opus-5',
        content: [{ type: 'text', text }],
      },
    });
    const server = stub();
    draw({}, server);
    server.answer([{ key: 't1', messages: [say('the first answer')] }]);
    flushSync();

    server.send({ kind: 'error', what: 'more', why: 'the conversation is not held yet' });

    expect(drawn(), 'the turn the reader was reading is still drawn').toContain('the first answer');
    expect(drawn(), 'and the refusal is said beside it').toContain(
      'the conversation is not held yet',
    );
  });

  it('opens a turn at the live carrier of a background completion', async () => {
    // **One event, two carriers.** The CLI persists a completion as a user row
    // holding the notice XML, and the read fold opens its turn there. Live, the
    // wire sends `system/task_notification` and no user row at all, so the live
    // fold has to open at that frame or the two paths disagree about where the
    // turn begins - the disagreement #3054 is about.
    const server = stub();
    draw({}, server);
    server.answer([{ key: 't1', messages: [prose('armed the watch', 'a1')] }]);
    flushSync();

    const held = conversationsFor(server.connection).live.get(
      subjectKey({ session: ORCHESTRATOR }),
    );
    if (held === undefined) throw new Error('the column opened no conversation');
    const turns = (): number => {
      let count = 0;
      const stop = held.chat.value.subscribe((value) => (count = value.turns.length));
      stop();
      return count;
    };
    expect(turns(), 'the page is one turn').toBe(1);

    server.send({
      kind: 'update',
      update: { chat_appended: { key: ORCHESTRATOR, msg: completed('call_bg', 't-cmd') } },
    });
    await painted();

    expect(turns(), 'the completion opens a turn of its own, as the read fold does').toBe(2);
    expect(drawn(), 'and the frame draws the line the read carrier draws').toContain(
      'Background command "Watch CI" completed',
    );

    // The work the completion woke draws in the turn it opened.
    server.send({
      kind: 'update',
      update: { chat_appended: { key: ORCHESTRATOR, msg: prose('the watch ended', 'a-work') } },
    });
    await painted();
    expect(drawn(), "the turn's own work draws").toContain('the watch ended');
  });

  it('joins a completion exactly when the turn it lands in waits on a call', async () => {
    // **The read fold's pressed guard, not "the turn is writing".** A
    // completion stays in the turn above only while that turn has a call still
    // out; a turn being written with no call out takes the completion as a
    // head, which is what a re-read cuts. Guarding on "writing" joined the
    // second case live and cut it on the read - the divergence this removes.
    const server = stub();
    draw({}, server);
    server.answer([{ key: 't1', messages: [prose('armed the watch', 'a1')] }]);
    flushSync();

    const held = conversationsFor(server.connection).live.get(
      subjectKey({ session: ORCHESTRATOR }),
    );
    if (held === undefined) throw new Error('the column opened no conversation');
    const turns = (): number => {
      let count = 0;
      const stop = held.chat.value.subscribe((value) => (count = value.turns.length));
      stop();
      return count;
    };
    const send = async (msg: unknown): Promise<void> => {
      server.send({ kind: 'update', update: { chat_appended: { key: ORCHESTRATOR, msg } } });
      await painted();
    };

    // A prompt opens a turn and leaves it being written, with a call out.
    await send(typed('go'));
    await send({
      type: 'assistant',
      uuid: 'a-call',
      message: {
        id: 'm-call',
        role: 'assistant',
        model: 'claude-opus-5',
        content: [{ type: 'tool_use', id: 'toolu_open', name: 'Bash', input: { command: 'ls' } }],
      },
    });
    expect(turns(), 'the prompt opened a turn').toBe(2);

    await send(completed('call_bg', 't-cmd'));
    expect(turns(), 'a call still out keeps the completion in that turn').toBe(2);

    await send({
      type: 'user',
      uuid: 'u-result',
      message: {
        role: 'user',
        content: [
          { type: 'tool_result', tool_use_id: 'toolu_open', content: 'ok', is_error: false },
        ],
      },
    });
    await send(completed('call_bg2', 't-cmd2'));
    expect(turns(), 'with the call answered, the next completion opens a turn of its own').toBe(3);
  });

  it('cuts the same turn boundaries live as the read fold does', async () => {
    // **The parity this fix exists for.** One event list, two folds: this one
    // (the live `Chat`) and the read fold's twin in
    // `crates/forge-server/src/transcript.rs`,
    // `background_completion_opens_the_read_turn_at_the_same_boundary`. Both
    // consume the same fixture, and it names its own heads.
    const { events, heads } = paritySide('live');
    const server = stub();
    draw({}, server);
    server.answer([]);
    flushSync();

    const held = conversationsFor(server.connection).live.get(
      subjectKey({ session: ORCHESTRATOR }),
    );
    if (held === undefined) throw new Error('the column opened no conversation');
    const send = async (msg: unknown): Promise<void> => {
      server.send({ kind: 'update', update: { chat_appended: { key: ORCHESTRATOR, msg } } });
      await painted();
    };

    for (const frame of events) await send(frame);

    let turns: readonly { messages: readonly unknown[] }[] = [];
    const stop = held.chat.value.subscribe((value) => (turns = value.turns));
    stop();

    expect(
      turns.map((turn) => events.indexOf(turn.messages[0])),
      'the frames that head a turn, exactly as the fixture marks them: the prompt, the ' +
        "mid-stream completion (no call out), and the command's completion - never the agent's " +
        'ending, and never the completion that found a call out',
    ).toEqual(heads);
    expect(turns.length, 'and one turn per head').toBe(heads.length);

    // **No drawn turn is empty.** A completion the page suppresses can leave a
    // headless turn if the cut does not know it, and the list draws every turn
    // with a 24px floor - a blank band. Every turn here draws at least a row.
    const facts = pageFactsOf(turns);
    for (const [at, turn] of turns.entries()) {
      expect(
        fold(turn.messages, null, false, false, facts).length,
        `turn ${at} draws`,
      ).toBeGreaterThan(0);
    }
  });

  it('keeps a row the reader opened when a page prefixes the turn with their words', async () => {
    // The shape a dropped socket leaves: the turn ran while the client was
    // away, so its call arrived as frames and the reader's own words never did.
    // The page answering the reconnect carries the prompt as well, so the copy
    // of that turn BEGINS with a `mine` block - every position below it shifts,
    // and a list keyed by position remounts the call the reader had open.
    const frame = (uuid: string, content: unknown[]): unknown => ({
      type: 'assistant',
      uuid,
      message: { id: `m-${uuid}`, role: 'assistant', model: 'claude-opus-5', content },
    });
    const said = (text: string): unknown => ({
      type: 'user',
      uuid: `u-${text}`,
      message: { role: 'user', content: [{ type: 'text', text }] },
    });
    const call = frame('a1', [
      { type: 'tool_use', id: 'toolu_r1', name: 'Read', input: { file_path: 'src/lib.rs' } },
    ]);

    const server = stub();
    draw({}, server);
    server.answer([]);
    server.send({ kind: 'update', update: { chat_appended: { key: ORCHESTRATOR, msg: call } } });
    await painted();

    const row = document.querySelector<HTMLDetailsElement>('details.leaf');
    expect(row, 'the call drew as a row that opens').not.toBeNull();
    if (row !== null) row.open = true;

    server.answer([{ key: null, messages: [said('go'), call] }]);
    flushSync();

    expect(row?.isConnected, 'the row the reader opened is the row still on the page').toBe(true);
    expect(row?.open, 'and it is still open').toBe(true);
    expect(drawn(), 'and the reader own words drew above it').toContain('go');
  });

  it('leaves the wake to the band rather than drawing an orchestrator as one nothing runs', async () => {
    // An orchestrator's page dispatches the spawn on open, so this state is a
    // wait with a keeper. **The composer's band carries the waking line and
    // the spawning refusal**, so the column draws neither, for an orchestrator
    // or a thread seat.
    const cases: Array<{
      name: string;
      props: Record<string, unknown>;
      absences: Array<[string, string]>;
    }> = [
      {
        name: 'leaves the wake to the band rather than drawing an orchestrator as one nothing runs',
        props: { waking: true, reason: 'no model declared' },
        absences: [
          ['the column kept the wake', 'Waking up agent...'],
          ['the wake line read as a refusal', 'not running'],
        ],
      },
      {
        name: 'draws no refusal while the spawn is in flight',
        props: { spawning: true },
        absences: [
          ['the spawn in flight drew the thread refusal', 'not running'],
          ['the column kept the waking line', 'Waking up agent...'],
        ],
      },
      {
        name: 'draws no refusal for a thread seat the core is spawning',
        props: { spawning: true, slot: { ...ORCHESTRATOR, label: 'w1' } },
        absences: [['a spawning thread drew the refusal', 'not running']],
      },
      {
        name: 'leaves a seat with no session behind it to the band, like the wake',
        props: { waking: true, slot: { ...ORCHESTRATOR, label: 'w1' } },
        absences: [['the column kept a stop the band carries', 'not running']],
      },
    ];
    for (const { name, props, absences } of cases) {
      const server = stub();
      draw(props, server);
      for (const [message, text] of absences) {
        expect(drawn(), `${name}: ${message}`).not.toContain(text);
      }
      if (app !== null) await unmount(app);
      app = null;
      document.body.innerHTML = '';
      clear();
      setMeasured(0, 0);
    }
  });

  it('draws the history a coming-up seat already holds', () => {
    // **A seat's history does not wait on the spawn.** The server can answer
    // the transcript a sleeping seat left, so a page lands while the seat is
    // still coming up - and the column draws it at once rather than waiting
    // again for something already in hand (the maintainer, 2026-10-12: "as soon as it
    // has gone, I should fully be landed into the conversation").
    const server = stub();
    draw({ waking: true }, server);
    expect(drawn(), 'precondition: the column drew a state of its own').not.toContain(
      'Waking up agent...',
    );

    server.answer([
      {
        key: 't1',
        messages: [
          {
            type: 'assistant',
            message: {
              id: 'm-1',
              role: 'assistant',
              model: 'claude-opus-5',
              content: [{ type: 'text', text: 'the seat said this before it slept' }],
            },
          },
        ],
      },
    ]);

    expect(drawn(), 'the history the page answered with did not draw').toContain(
      'the seat said this before it slept',
    );
  });

  it('draws a turn of interleaved peer messages as rows of one turn, both asks included', () => {
    // **This one mounts rather than renders**, because the row is where a keyed
    // list lives: duplicate keys stop the whole turn drawing at mount, which an
    // SSR render shows none of.
    const envelope = (text: string): unknown => ({
      type: 'user',
      uuid: `u-${text.length}`,
      message: { role: 'user', content: [{ type: 'text', text }] },
    });
    const server = stub();
    draw({}, server);
    server.answer([
      {
        key: 't1',
        messages: [
          envelope("[Message id=m-1 from agent 'forge/steward' (org 'Busytools')]\n\nis it filed?"),
          envelope("[Message id=m-2 from agent 'gateway-backend' (org 'Gateway')]\n\nFYI"),
          envelope(
            "[Message id=m-3 from agent 'forge/steward' (org 'Busytools')]\n\nand the wake?",
          ),
        ],
      },
    ]);

    const html = document.body.innerHTML;
    expect(drawn(), 'every message is on the page, both asks included').toContain('is it filed?');
    expect(html, 'the rows say which way each went').toContain('>from</span>');
    expect(html, 'carrying the incoming mark').toContain('i-inbox');
    expect(html, 'with the org of a counterparty outside the reader own').toContain('Gateway');
  });

  it('draws a built-in call beside a server tool named after a family', () => {
    // `mcp__read__query` beside a `Read` was once two lanes both called
    // `read`, and a word-keyed handle is a duplicate-key crash at mount - so
    // this mount is what catches a regression to keying rows by anything
    // shared. The rows now carry their own kinds: the family's glyph and the
    // mcp one.
    const server = stub();
    draw({}, server);
    server.answer([
      {
        key: 't1',
        messages: [
          {
            type: 'assistant',
            message: {
              id: 'm1',
              role: 'assistant',
              model: 'claude-opus-5',
              content: [
                { type: 'tool_use', id: 'c1', name: 'Read', input: { file_path: 'a.rs' } },
                { type: 'tool_use', id: 'c2', name: 'mcp__read__query', input: {} },
              ],
            },
          },
        ],
      },
    ]);

    const html = document.body.innerHTML;
    expect(drawn(), 'both calls drew, so the turn drew').toContain('a.rs');
    expect(html, 'the read row carries its own glyph').toContain('i-read');
    expect(html, 'and the server tool the mcp glyph').toContain('i-mcp');
  });

  it('draws a message whose body repeats a paragraph, which a text key refuses', () => {
    // The same class as the rows' keys: a paragraph keyed by its own words
    // collides the moment a body says the same thing twice, and a keyed list
    // refuses the duplicate at mount.
    const server = stub();
    draw({}, server);
    server.answer([
      {
        key: 't1',
        messages: [
          {
            type: 'user',
            uuid: 'u-repeated',
            message: {
              role: 'user',
              content: [
                {
                  type: 'text',
                  text: "[Message id=t-rep from agent 'forge/steward' (org 'Busytools')]\n\nsame\n\nsame",
                },
              ],
            },
          },
        ],
      },
    ]);

    expect(drawn(), 'the message drew').toContain('forge/steward');

    // The body is drawn onto the open: the row is opened the way a reader
    // opens it, and then the paragraphs read.
    const card = document.querySelector('details.leaf');
    if (!(card instanceof HTMLDetailsElement)) throw new Error('the card row drew no details');
    card.open = true;
    card.dispatchEvent(new Event('toggle'));
    flushSync();
    expect((document.body.innerHTML.match(/<p>same<\/p>/g) ?? []).length, 'both are drawn').toBe(2);
  });

  it('keeps a call the reader opened open when the turn is sent again', async () => {
    // The page landing replaces the turn with the server's copy and the row is
    // updated IN PLACE - the DOM node survives - so a row that draws its open
    // state from a prop closes the moment anything lands. The state has to be
    // the element's own.
    const call = {
      type: 'assistant',
      uuid: 'a-1',
      message: {
        id: 'm1',
        role: 'assistant',
        model: 'claude-opus-5',
        content: [
          { type: 'text', text: 'reading it' },
          { type: 'tool_use', id: 'c1', name: 'Read', input: { file_path: 'a.rs' } },
        ],
      },
    };
    const answered = {
      type: 'user',
      uuid: 'u-r1',
      message: {
        role: 'user',
        content: [{ type: 'tool_result', tool_use_id: 'c1', content: 'the file' }],
      },
    };

    const server = stub();
    draw({}, server);
    server.answer([], null);
    server.send({ kind: 'update', update: { chat_appended: { key: ORCHESTRATOR, msg: call } } });
    await painted();

    const leaf = document.querySelector('details.leaf');
    if (!(leaf instanceof HTMLDetailsElement)) throw new Error('the call did not draw');
    leaf.open = true;
    leaf.dispatchEvent(new Event('toggle'));

    // The page read lands with the same turn, grown by its result.
    server.answer([{ key: null, messages: [call, answered] }], '1');

    const after = document.querySelector('details.leaf');
    expect(after, 'the row the reader opened').toBe(leaf);
    expect((after as HTMLDetailsElement).open, 'is still open after the turn is re-sent').toBe(
      true,
    );
  });

  it('keeps a call the reader closed closed when the turn is sent again', async () => {
    // The other direction, and it needs the mutation to see it: a mutation's
    // diff is drawn open, so a row the reader CLOSES used to be opened again by
    // the next update. A test that only opens things cannot tell the two
    // behaviours apart. (A run's `open` is a constant in the template, which is
    // written once at creation and never re-applied - measured, not assumed.)
    const edit = {
      type: 'assistant',
      uuid: 'a-1',
      message: {
        id: 'm1',
        role: 'assistant',
        model: 'claude-opus-5',
        content: [
          { type: 'text', text: 'fixing it' },
          {
            type: 'tool_use',
            id: 'c1',
            name: 'Edit',
            input: { file_path: 'a.rs', old_string: 'a', new_string: 'b' },
          },
        ],
      },
    };
    const answered = {
      type: 'user',
      uuid: 'u-r1',
      message: {
        role: 'user',
        content: [{ type: 'tool_result', tool_use_id: 'c1', content: 'edited' }],
      },
    };

    const server = stub();
    draw({}, server);
    server.answer([], null);
    server.send({ kind: 'update', update: { chat_appended: { key: ORCHESTRATOR, msg: edit } } });
    await painted();

    const leaf = document.querySelector('details.leaf');
    if (!(leaf instanceof HTMLDetailsElement)) throw new Error('the call did not draw');
    expect(leaf.open, 'a mutation draws open without being asked').toBe(true);
    leaf.open = false;
    leaf.dispatchEvent(new Event('toggle'));

    // The page lands with the turn grown, which is what re-renders the row.
    server.answer([{ key: null, messages: [edit, answered] }], '1');

    expect(
      (document.querySelector('details.leaf') as HTMLDetailsElement).open,
      'the call the reader closed',
    ).toBe(false);
  });

  it('asks its connection for a dispatch transcript when the row expands, and draws it', async () => {
    // An expanded agent row pays for its own transcript: the chat window
    // carries main frames only, so the row asks its connection for the
    // dispatch's newest page and draws the frames that answer carries.
    const dispatch = {
      type: 'assistant',
      uuid: 'a-dispatch',
      message: {
        id: 'm-dispatch',
        role: 'assistant',
        content: [
          {
            type: 'tool_use',
            id: 'toolu_task',
            name: 'Task',
            input: { description: 'review', subagent_type: 'code-reviewer', prompt: 'read' },
          },
        ],
      },
    };
    const ack = {
      type: 'user',
      uuid: 'u-ack',
      message: {
        role: 'user',
        content: [{ type: 'tool_result', tool_use_id: 'toolu_task', content: 'launched' }],
      },
    };
    /** One call the instance made. */
    const instanceCall = (id: string, command: string) => ({
      type: 'assistant',
      parent_tool_use_id: 'toolu_task',
      message: {
        role: 'assistant',
        content: [{ type: 'tool_use', id, name: 'Bash', input: { command } }],
      },
    });
    const firstCall = instanceCall('child-1', 'first-call-work');
    const laterCall = instanceCall('child-2', 'later-call-work');

    const between = {
      type: 'user',
      uuid: 'u-between',
      message: { role: 'user', content: [{ type: 'text', text: 'between' }] },
    };

    const server = stub();
    draw({}, server);
    server.answer([
      { key: 't1', messages: [dispatch, ack] },
      { key: 't2', messages: [between] },
    ]);
    subagents.sync([
      {
        name: 'review',
        dispatch_id: 'toolu_task',
        agent_type: 'code-reviewer',
        running: true,
        failed: false,
        backgrounded: true,
        ended_at: null,
        calls: 1,
        tail: [],
        usage: null,
      },
    ]);
    await painted();
    expect(server.dispatchAsks, 'a shut dispatch row asks for nothing').toEqual([]);

    const row = document.querySelector('details[data-sg="toolu_task"]');
    if (!(row instanceof HTMLDetailsElement)) throw new Error('the dispatch row drew');
    row.open = true;
    row.dispatchEvent(new Event('toggle'));
    flushSync();

    expect(
      server.dispatchAsks,
      'the expand registers the watch first and then asks for the newest page',
    ).toEqual([
      {
        kind: 'watch_dispatch',
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        watch: true,
      },
      {
        kind: 'dispatch',
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        before: null,
        turns: MORE_TURNS,
      },
    ]);
    expect(row.textContent ?? '', 'the row loads until the page answers').toContain(
      'Loading agent transcript...',
    );

    server.send({
      kind: 'dispatch_page',
      conversation: ORCHESTRATOR,
      dispatch: 'toolu_task',
      messages: [dispatch, firstCall, laterCall],
      cursor: null,
      state: 'frames',
    });
    await painted();

    const timeline = row.textContent ?? '';
    expect(timeline, 'the first call draws').toContain('first-call-work');
    expect(timeline, 'and the later call draws').toContain('later-call-work');
  });

  it('ends an open dispatch entry and its watch when the column switches seats', async () => {
    const server = stub();
    setMeasured(1_005, 1_005);
    const column = mount(SeatSwitch, {
      target: document.body,
      props: { connection: server.connection, first: ORCHESTRATOR, second: W1 },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();

    const dispatch = {
      type: 'assistant',
      uuid: 'a-dispatch',
      message: {
        id: 'm-dispatch',
        role: 'assistant',
        content: [
          {
            type: 'tool_use',
            id: 'toolu_task',
            name: 'Task',
            input: { description: 'review', subagent_type: 'code-reviewer', prompt: 'read' },
          },
        ],
      },
    };
    server.answer([{ key: 't1', messages: [dispatch] }]);
    subagents.sync([
      {
        name: 'review',
        dispatch_id: 'toolu_task',
        agent_type: 'code-reviewer',
        running: true,
        failed: false,
        backgrounded: false,
        ended_at: null,
        calls: 1,
        tail: [],
        usage: null,
      },
    ]);
    await painted();
    const row = document.querySelector('details[data-sg="toolu_task"]');
    if (!(row instanceof HTMLDetailsElement)) throw new Error('the dispatch row drew');
    row.open = true;
    row.dispatchEvent(new Event('toggle'));
    flushSync();
    expect(
      dispatches.view(ORCHESTRATOR, 'toolu_task'),
      'precondition: the row opened its entry',
    ).toBeDefined();

    column.flip();
    flushSync();
    await painted();

    const watches = server.dispatchAsks.filter((ask) => ask.kind === 'watch_dispatch');
    expect(watches.at(-1), 'the old seat watch ends').toEqual({
      kind: 'watch_dispatch',
      conversation: ORCHESTRATOR,
      dispatch: 'toolu_task',
      watch: false,
    });
    expect(
      dispatches.view(ORCHESTRATOR, 'toolu_task'),
      'no entry is left on the old seat',
    ).toBeUndefined();
    expect(
      dispatches.view(W1, 'toolu_task'),
      'and none was opened on the new seat',
    ).toBeUndefined();
    subagents.sync(null);
  });

  it('draws a peer message the socket sends live, through the frame the server forges', async () => {
    // #1376: the server forges the frame a delivery needs and sends it beside
    // the typed update, so a peer message draws live through the `chat_appended`
    // the client already handles. Its own turn, because a user frame is what a
    // turn opens on - what matters here is that the row draws at all.
    const server = stub();
    draw({}, server);
    server.answer([]);
    server.send({
      kind: 'update',
      update: {
        chat_appended: {
          key: ORCHESTRATOR,
          msg: {
            type: 'user',
            uuid: 'u-live',
            message: {
              role: 'user',
              content: [
                {
                  type: 'text',
                  text: "[Message id=t-live from agent 'forge/steward' (org 'Busytools')]\n\npicking it up",
                },
              ],
            },
          },
        },
      },
    });

    await painted();

    const html = document.body.innerHTML;
    expect(drawn(), 'the message is on the page').toContain('picking it up');
    expect(html, 'marked by the incoming direction').toContain('i-inbox');
    expect(html, 'and labelled by its sender').toContain('forge/steward');
  });

  it('pins the running row for the surface, and out of the turn it belongs to', async () => {
    // **The wiring, and both halves of it.** The row moves out of the newest
    // turn while it is being written, so a column that goes on drawing it in
    // the turn draws it twice, and a column that keeps it only in the turn
    // loses the pin. Either one alone reads as a working page. The pin
    // publishes to the store the composer's strip lane draws from.
    const server = stub();
    draw({}, server);
    server.answer([]);
    server.send(appended(frame('a-run', 100)));
    await painted();

    expect(pinnedRow.of(PIN), 'one pinned row').not.toBeNull();
    expect(pinnedRow.of(PIN)?.running, 'carrying the running mark').toBe(true);
    expect(
      document.querySelectorAll('details.turninfo'),
      'and the turn draws no second copy of it',
    ).toHaveLength(0);
  });

  it("stands the pin's row aside before a turn is taken apart", async () => {
    // **The band between the last chat row and the composer.** A turn taller
    // than the split is drawn as parts, and its report row is the last unit
    // the fold makes: while that row is in the pin, the turn's own copy stands
    // aside - and a part whose ONLY unit was that row draws nothing and still
    // seats `.turn`'s 24px floor. The list has to be handed no such item: the
    // band is exactly that floor, sitting at the foot for as long as a long
    // turn is being written.
    const server = stub();
    draw({}, server);
    server.answer([]);
    server.send(appended(typed('run the batch')));
    // A run of calls long enough to take the turn apart, and long enough that
    // its last slice ends before the report row: the row gets a part alone.
    for (let at = 0; at < 121; at += 1) server.send(appended(toolCall(`tu-${at}`, 'Bash')));
    await painted();

    expect(pinnedRow.of(PIN), 'precondition: the running row is pinned').not.toBeNull();
    const items = [...document.querySelectorAll<HTMLElement>('.conv > .turn')];
    expect(items.length, 'precondition: the turn is taken apart').toBeGreaterThan(1);
    const empty = items.filter((item) => {
      const turn = item.querySelector<HTMLElement>('[data-t]');
      return turn !== null && turn.childElementCount === 0;
    });
    expect(empty, 'no item is seated with nothing to draw').toHaveLength(0);
  });

  it('draws no item for a turn that folds to zero rows', async () => {
    // The 12:25 IST gap: the server's fold opened a turn at a background
    // sub-agent's own task_notification, and every frame in it was either
    // the agent's or a silent tick. The client folded it to zero units and
    // still handed the list an item, which `.turn { min-height: 24px }`
    // seated as the blank band between the completed turn and the next
    // prompt.
    const server = stub();
    draw({}, server);
    server.answer([
      { key: 't-ask', messages: [typed('check the report')] },
      { key: 't-child', messages: subAgentOnlyTurn() },
      { key: 't-done', messages: [saidWord('finished')] },
    ]);
    await painted();

    const keys = [...document.querySelectorAll('[data-t]')].map((row) =>
      row.getAttribute('data-t'),
    );
    expect(keys, 'the zero-row turn is no list item').toEqual(['t-ask', 't-done']);
    const items = [...document.querySelectorAll<HTMLElement>('.conv > .turn')];
    expect(items, 'and no wrapper was seated for it').toHaveLength(2);
  });

  it('says a zero-row conversation has nothing to show and marks it empty', async () => {
    // A conversation whose held turns all fold to zero rows (a page of
    // sub-agent frames, or the wire's no-turn fallback) has no list item at
    // all; it must not read as a blank pane or as a measured conversation.
    const server = stub();
    drawnMark.mockClear();
    draw({}, server);
    server.answer([{ key: 't-child', messages: subAgentOnlyTurn() }]);
    await painted();

    expect(document.querySelector('[data-t]'), 'no list item draws').toBeNull();
    expect(drawn(), 'the column says so rather than drawing a blank pane').toContain(
      'Nothing to show here',
    );
    expect(drawn(), 'and does not claim the seat has no history').toContain(
      "this conversation's turns draw no chat rows",
    );
    expect(drawn(), 'the empty-seat copy stays for an empty seat').not.toContain(
      'Nothing said yet',
    );
    expect(
      drawnMark,
      'the mark is the loaded-empty state, not a failed conversation',
    ).toHaveBeenCalledWith('empty', undefined);
  });

  it('keeps the refusal and a pending fill over a zero-row conversation marked', async () => {
    // A refusal over a held conversation whose turns draw no rows still draws
    // the server's words, above the hold line, and marks itself refused
    // rather than empty.
    const server = stub();
    drawnMark.mockClear();
    draw({}, server);
    server.answer([{ key: 't-child', messages: subAgentOnlyTurn() }], '2');
    expect(drawnMark, 'a fill owed above is not the settled empty state').not.toHaveBeenCalledWith(
      'empty',
      undefined,
    );

    server.send({ kind: 'error', what: 'more', why: 'the conversation is not held yet' });
    await painted();

    expect(drawn(), 'the refusal draws above the hold line').toContain(
      'This forge would not answer for this conversation',
    );
    expect(drawn(), 'the hold line stays under it').toContain('Nothing to show here');
    expect(drawnMark, 'the refusal is its own mark, never empty').toHaveBeenCalledWith(
      'refused',
      undefined,
    );
    expect(drawnMark, 'and the refused column never marks as empty').not.toHaveBeenCalledWith(
      'empty',
      undefined,
    );
  });

  it('hands focus from the refused zero-row Retry to the hold box when the refusal clears', async () => {
    const why = 'the conversation is not held yet; asking again may find it';
    const server = stub();
    draw({}, server);
    server.answer([{ key: 't-child', messages: subAgentOnlyTurn() }], '2');
    await painted();
    server.send({ kind: 'error', what: 'more', why });
    flushSync();
    expect(drawn(), 'precondition: the zero-row refusal drew').toContain(why);

    const retry = [...document.querySelectorAll('button')].find(
      (button) => button.textContent?.trim() === 'Retry',
    );
    if (retry === undefined) throw new Error('the refused zero-row conversation drew no Retry');
    retry.focus();
    flushSync();
    expect(document.activeElement, 'precondition: Retry holds focus').toBe(retry);

    const errors: string[] = [];
    const onError = (event: ErrorEvent): void => {
      errors.push(event.message);
      event.preventDefault();
    };
    window.addEventListener('error', onError);
    try {
      server.answer([], null);
      flushSync();
    } finally {
      window.removeEventListener('error', onError);
    }

    expect(errors, 'clearing the zero-row refusal raised an error').toEqual([]);
    expect(drawn(), 'precondition: the refusal cleared').not.toContain(why);
    const hold = document.querySelector<HTMLElement>('.conv');
    if (hold === null) throw new Error('the cleared zero-row state drew no hold box');
    expect(
      document.activeElement,
      'focus on the Retry control hands back to the hold box that replaces it',
    ).toBe(hold);
  });

  it('offers a retry control over a refused zero-row held conversation, re-asking its older cursor', async () => {
    // A refused page over held turns that fold to zero rows draws the refusal
    // and the hold line; the reader's way back is a Retry control that
    // re-asks the cursor the refused older read carried, not a newest page
    // that would serve the same empty tail again.
    const server = stub();
    draw({}, server);
    server.answer([{ key: 't-child', messages: subAgentOnlyTurn() }], '2');
    await painted();

    const held = conversationsFor(server.connection).live.get(
      subjectKey({ session: ORCHESTRATOR }),
    );
    if (held === undefined) throw new Error('the column opened no conversation');
    let value: Conversation | undefined;
    const stopReading = held.chat.value.subscribe((next) => {
      value = next;
    });
    stopReading();
    if (value === undefined) throw new Error('the conversation published no record');
    expect(value.turns.length, 'precondition: a zero-row turn is held').toBeGreaterThan(0);

    const refusedAsk = server.asks
      .filter((ask): ask is Extract<ClientMessage, { kind: 'more' }> => ask.kind === 'more')
      .at(-1);
    expect(refusedAsk, 'precondition: the fill asked the page above the zero-row page').toEqual(
      expect.objectContaining({ kind: 'more', conversation: ORCHESTRATOR, before: '2' }),
    );

    server.send({
      kind: 'error',
      what: 'more',
      why: 'the conversation is not held yet; asking again may find it',
      seat: ORCHESTRATOR,
    });
    await painted();

    expect(drawn(), 'the refusal draws above the hold line').toContain(
      'the conversation is not held yet',
    );
    expect(drawn(), 'the zero-row hold line stays').toContain('Nothing to show here');
    const retry = [...document.querySelectorAll('button')].find(
      (button) => button.textContent?.trim() === 'Retry',
    );
    expect(retry, 'the refused zero-row conversation offered no Retry control').toBeDefined();
    const before = server.asks.filter((ask) => ask.kind === 'more').length;
    retry?.click();
    flushSync();

    const more = server.asks.filter(
      (ask): ask is Extract<ClientMessage, { kind: 'more' }> => ask.kind === 'more',
    );
    expect(more, 'the retry sends one read').toHaveLength(before + 1);
    expect(more.at(-1), 'the retry walks the refused older cursor, not the newest page').toEqual(
      expect.objectContaining({ kind: 'more', conversation: ORCHESTRATOR, before: '2' }),
    );
  });

  it('shows a working state on the refused zero-row retry control until it settles', async () => {
    const why = 'the conversation is not held yet; asking again may find it';
    const server = stub();
    draw({}, server);
    server.answer([{ key: 't-child', messages: subAgentOnlyTurn() }], '2');
    await painted();
    server.send({ kind: 'error', what: 'more', why });
    await painted();

    const retry = (): HTMLButtonElement | undefined =>
      [...document.querySelectorAll('button')].find(
        (button) => button.textContent?.trim() === 'Retry',
      );
    expect(drawn(), 'precondition: the refusal sentence drew').toContain(why);
    const press = retry();
    expect(press, 'the refused zero-row conversation offered no Retry control').toBeDefined();
    expect(press?.disabled, 'precondition: the retry control is enabled').toBe(false);
    press?.click();
    flushSync();

    expect(retry()?.disabled, 'the retry control stayed enabled while its ask was in flight').toBe(
      true,
    );
    const status = [...document.querySelectorAll<HTMLElement>('.conv [role="status"]')].map(
      (node) => node.textContent?.trim() ?? '',
    );
    expect(status, 'the working state is one announced status line').toEqual(['Retrying…']);
    expect(drawn(), 'the prior refusal sentence stood beside the working state').not.toContain(why);

    // The same refusal comes back: the control returns and reads as a fresh
    // answer rather than the prior refusal standing through the ask.
    server.send({ kind: 'error', what: 'more', why });
    expect(retry()?.disabled, 'the retry control did not return after the refusal').toBe(false);
    expect(drawn(), 'the refusal sentence did not return').toContain(why);
    expect(drawn(), 'the working state outlived the answer').not.toContain('Retrying…');

    // A page answer settles the retried ask instead.
    retry()?.click();
    flushSync();
    expect(retry()?.disabled, 'the repeated retry ask drew no working state').toBe(true);
    server.answer([{ key: 't-page', messages: [saidWord('the refused page')] }], null);
    await painted();
    expect(drawn(), 'the working state outlived the answer').not.toContain('Retrying…');
    expect(drawn(), 'the refusal outlived the answer').not.toContain(why);
    expect(drawn(), 'the landing page draws').toContain('the refused page');
  });

  it('keeps a zero-row page open while a cursor remains before its fill asks', () => {
    // Two zero-row turns leave the conversation's own walk.fill out (it only
    // fills a page under two drawn rows), so the cursor-vs-askedFor guard is
    // the only thing holding the open unmarked until the column fill asks.
    const server = stub();
    drawnMark.mockClear();
    draw({}, server);
    server.answer(
      [
        { key: 't-zero-a', messages: subAgentOnlyTurn() },
        { key: 't-zero-b', messages: subAgentOnlyTurn() },
      ],
      '2',
    );
    expect(drawnMark, 'a cursor-owed fill is not the settled empty state').not.toHaveBeenCalledWith(
      'empty',
      undefined,
    );
  });

  it('stops the zero-row fill re-asking a page the trim dropped', async () => {
    // AC1, the page/trim storm. Three zero-row pages of 3 MiB cross the 8 MiB
    // window, so the third landing's trim drops the oldest run. The fill must
    // stop on the cursor whose page the trim just dropped rather than ask the
    // kept top page and the trimmed page again.
    const server = stub();
    // An empty seat record makes the mount ask its newest page, so the first
    // landing answers that ask and one fill follows each landing.
    server.seed(ORCHESTRATOR, { conversation: { turns: [], cursor: null } });
    draw({}, server);
    server.answer([bigZeroRowTurn('n0', 3 << 20)], 'c1');
    await painted();
    server.answer([bigZeroRowTurn('n1', 3 << 20)], 'c2');
    await painted();
    server.answer([bigZeroRowTurn('n2', 3 << 20)], 'c3');
    await painted();

    const held = conversationsFor(server.connection).live.get(
      subjectKey({ session: ORCHESTRATOR }),
    );
    if (held === undefined) throw new Error('the column opened no conversation');
    let value: Conversation | undefined;
    const stopReading = held.chat.value.subscribe((next) => {
      value = next;
    });
    stopReading();
    if (value === undefined) throw new Error('the conversation published no record');
    expect(
      value.bytes,
      'precondition: the trim brought the window back inside 8 MiB',
    ).toBeLessThanOrEqual(HISTORY_WINDOW_BYTES);
    expect(value.turns.length, 'precondition: the trim dropped the oldest page').toBe(2);

    const more = server.asks.filter(
      (ask): ask is Extract<ClientMessage, { kind: 'more' }> => ask.kind === 'more',
    );
    expect(more[0], 'precondition: the mount asked the newest page').toMatchObject({
      kind: 'more',
      before: null,
    });
    const asked = more
      .map((ask) => ask.before)
      .filter((before): before is string => before !== null);
    expect(asked, 'every cursor the fill asked for is distinct').toEqual([...new Set(asked)]);
    expect(
      more.length,
      'the asks are the newest page plus one fill per pre-trim landing',
    ).toBeLessThanOrEqual(3);
  });

  it('does not auto-ask a standing pageCut while the reader can still re-fetch it', () => {
    // AC3: a trim inside the newest page arms pageCut; the automatic fill
    // stops, while the reader's own pull still asks for the newest page.
    const server = stub();
    const chat = new HandedChat(server.connection, ORCHESTRATOR);
    const stop = chat.start();
    // A newest page whose floor (n0) is not its newest row (n1): the floor is
    // over the window, so the trim cuts it and arms pageCut.
    server.answer([bigZeroRowTurn('n0', 9 << 20), bigZeroRowTurn('n1', 1024)], 'c1');
    chat.trim();

    // Move the window on with an untracked landing whose cursor differs: the
    // trim guard retires, while the standing cut stays armed for the reader's
    // pull. A pageCut guard that was missing would let the fill ask here.
    server.answer([bigZeroRowTurn('older', 1024)], 'c2');

    const more = (): Array<Extract<ClientMessage, { kind: 'more' }>> =>
      server.asks.filter(
        (ask): ask is Extract<ClientMessage, { kind: 'more' }> => ask.kind === 'more',
      );
    const before = more().length;
    expect(chat.automaticOlder(), 'the automatic fill stops on a standing cut').toBe(false);
    expect(more().length, 'and asks nothing').toBe(before);
    expect(chat.older(), 'the reader can still re-fetch the cut page').toBe(true);
    expect(more().length, 'one ask went out').toBe(before + 1);
    expect(more().at(-1), 'for the newest page').toMatchObject({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: null,
    });
    stop();
  });

  it('keeps the automatic fill stopped when the cut page lands still over the window', () => {
    const server = stub();
    const chat = new HandedChat(server.connection, ORCHESTRATOR);
    const stop = chat.start();
    const page = (): unknown[] => [bigZeroRowTurn('n0', 9 << 20), bigZeroRowTurn('n1', 1024)];
    server.answer(page(), 'c1');
    chat.trim();
    const more = (): Array<Extract<ClientMessage, { kind: 'more' }>> =>
      server.asks.filter(
        (ask): ask is Extract<ClientMessage, { kind: 'more' }> => ask.kind === 'more',
      );
    expect(chat.automaticOlder(), 'the initial trim stops the fill').toBe(false);
    expect(more().length, 'and the fill asks nothing').toBe(0);
    for (let round = 0; round < 3; round += 1) {
      expect(chat.older(), `round ${round}: the reader pulls the cut page`).toBe(true);
      server.answer(page(), 'c1');
      chat.trim();
      expect(chat.automaticOlder(), `round ${round}: the fill stays stopped`).toBe(false);
      expect(more().length, `round ${round}: only the reader's asks went out`).toBe(round + 1);
    }
    stop();
  });

  it('stops the fitting-column fill on a trim guard after drawable rows trim', async () => {
    // A fitting column whose rows drew and trimmed its oldest page: the
    // fitting branch of fillFittingRoom must go through automaticOlder, not
    // the reader's pull, or the guard is bypassed and the page comes back.
    const turnOf = (key: string, chars: number): unknown => ({
      key,
      messages: [
        {
          type: 'assistant',
          uuid: `a-${key}`,
          timestamp: '2026-10-01T06:00:00Z',
          message: {
            id: `m-${key}`,
            role: 'assistant',
            model: 'claude-opus-5',
            content: [{ type: 'text', text: 'x'.repeat(chars) }],
          },
        },
      ],
    });
    const server = stub();
    server.seed(ORCHESTRATOR, { conversation: { turns: [], cursor: null } });
    setMeasured(1_000, 400);
    draw({}, server);
    server.answer([turnOf('n0', 9 << 20), turnOf('n1', 2048)], 'c1');
    await painted();
    expect(document.querySelector('[data-t="n0"]'), 'precondition: the trim dropped n0').toBeNull();
    expect(
      document.querySelector('[data-t="n1"]'),
      'precondition: the kept row drew',
    ).not.toBeNull();

    const more = (): Array<Extract<ClientMessage, { kind: 'more' }>> =>
      server.asks.filter(
        (ask): ask is Extract<ClientMessage, { kind: 'more' }> => ask.kind === 'more',
      );
    const before = more().length;
    setMeasured(300, 400);
    resized(120);
    await painted();
    expect(more().length, 'the fitting fill asks nothing while the trim guard stands').toBe(before);
    const asked = more()
      .map((ask) => ask.before)
      .filter((value): value is string => value !== null);
    expect(asked, 'the asks it made name distinct cursors').toEqual([...new Set(asked)]);
    expect(more().length, 'and the total asks stay bounded').toBeLessThanOrEqual(2);
  });

  it('keeps machine reach asks off a standing trim guard while the reader pull pays it', async () => {
    const server = stub();
    server.seed(ORCHESTRATOR, { conversation: { turns: [], cursor: null } });
    setMeasured(600, 300);
    scrollMark.mockClear();
    draw({}, server);
    server.answer([bigRowTurn('n0', 9 << 20), bigRowTurn('n1', 2048)], 'c1');
    await painted();

    expect(document.querySelector('[data-t="n0"]'), 'precondition: the trim dropped n0').toBeNull();
    expect(
      document.querySelector('[data-t="n1"]'),
      'precondition: the kept row drew',
    ).not.toBeNull();
    const moves = scrollMark.mock.calls.map(
      (call) => call[0] as { pin?: boolean; to?: number } | undefined,
    );
    expect(
      moves.some((move) => move?.pin === true && move.to === 300),
      'precondition: the landing pin echo ran inside the reach',
    ).toBe(true);

    const more = (): Array<Extract<ClientMessage, { kind: 'more' }>> =>
      server.asks.filter(
        (ask): ask is Extract<ClientMessage, { kind: 'more' }> => ask.kind === 'more',
      );
    expect(
      more().map((ask) => ask.before),
      'the landing echo did not re-ask the cut page',
    ).toEqual([null]);

    // A machine move - no hand behind it - leaves the column near the top; the
    // reach ask is automatic and the trim guard stops it.
    list()?.scrolledTo(50, 600, 300);
    flushSync();
    await painted();
    expect(more().length, 'the machine reach ask stops on the trim guard').toBe(1);

    // The reader's own up-wheel remains the pull that pays a standing cut.
    document.querySelector('.conv')?.dispatchEvent(new WheelEvent('wheel', { deltaY: -120 }));
    list()?.scrolledTo(40, 600, 300);
    flushSync();
    await painted();
    expect(more().length, 'the reader pull asks for the cut page').toBe(2);
    expect(more().at(-1), 'as the newest page').toMatchObject({ kind: 'more', before: null });
  });

  it('pays a hidden trim cut once on returning to a fitting column', async () => {
    const server = stub();
    server.seed(ORCHESTRATOR, { conversation: { turns: [], cursor: null } });
    setMeasured(300, 300);
    const column = mount(SeatSwitch, {
      target: document.body,
      props: { connection: server.connection, first: ORCHESTRATOR, second: W1 },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();
    server.answer([bigRowTurn('t0', 100)], null);
    await painted();
    // Measure the first row, so the return's fill has every kept row's size
    // and does not stop on an unmeasured turn.
    resized(120);
    await painted();

    const more = (): Array<Extract<ClientMessage, { kind: 'more' }>> =>
      server.asks.filter(
        (ask): ask is Extract<ClientMessage, { kind: 'more' }> =>
          ask.kind === 'more' && subjectKey({ session: ask.conversation }) === PIN,
      );
    expect(more().length, 'the first page came off the mount ask').toBe(1);

    // The seat is left; its trim runs while hidden against the huge catch-up
    // page and arms the newest-page cut.
    column.flip();
    flushSync();
    await painted();
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      push: 'session',
      data: {
        header: {},
        conversation: {
          turns: [bigRowTurn('n0', 9 << 20), bigRowTurn('n1', 1024)],
          cursor: 'c1',
          compaction_count: 0,
        },
      },
    });
    flushSync();
    expect(more().length, 'the hidden trim asked nothing').toBe(1);

    // The return into a fitting column pays the cut once through the reader's
    // own return reach ask; the fill that runs beside it does not ask again.
    const beforeReturn = more().length;
    column.flip();
    flushSync();
    await painted();
    expect(more().length, 'the return pays the cut once').toBe(beforeReturn + 1);
    expect(more().at(-1), 'by asking the newest page').toMatchObject({
      kind: 'more',
      before: null,
    });

    resized(120);
    await painted();
    expect(more().length, 'the fill beside the return does not pay it again').toBe(
      beforeReturn + 1,
    );
  });

  it('draws no item for a zero-row newest turn, and pins no row for it', async () => {
    // The newest turn here is a settled page turn (`live` false, `running`
    // unset), so `newestRow` finds no report unit and the pin holds nothing.
    // A running turn whose only frames are a sub-agent's is the next test.
    const server = stub();
    draw({}, server);
    server.answer([
      { key: 't-ask', messages: [typed('check the report')] },
      { key: 't-child', messages: subAgentOnlyTurn() },
    ]);
    await painted();

    const keys = [...document.querySelectorAll('[data-t]')].map((row) =>
      row.getAttribute('data-t'),
    );
    expect(keys, 'the newest turn with nothing to draw is no item').toEqual(['t-ask']);
    expect(pinnedRow.of(PIN), 'and the pin holds no report for it').toBeNull();
  });

  it("pins a running turn whose only frames are a sub-agent's, and draws no item for it", async () => {
    // A turn the core says is running folds a `live-report` unit, which the
    // pin draws and `carriedKey` removes from the list's copy; with nothing
    // else in the turn the list must hand over no item at all.
    const server = stub();
    drawnMark.mockClear();
    draw({}, server);
    // The seat's snapshot carries the page and the running answer together,
    // as a subscribe answer does: the turn opens running from its first read.
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 1,
      data: {
        header: { turn_in_flight: true },
        conversation: {
          turns: [{ key: 't-run', messages: subAgentOnlyTurn() }],
          cursor: null,
          compaction_count: 0,
        },
      },
    });
    await painted();

    expect(pinnedRow.of(PIN), 'the pin draws the running report').not.toBeNull();
    expect(document.querySelector('[data-t]'), 'and the list holds no item for it').toBeNull();
    expect(
      drawnMark,
      'a running turn held only in the pin is not the settled empty state',
    ).not.toHaveBeenCalledWith('empty', undefined);
  });

  it('draws a dispatch page for a row whose turn draws no list item', async () => {
    // A newest page whose only frames are a sub-agent's draws no list item;
    // the dispatch row still exists, and reaches that work through its own
    // dispatch read rather than through the turns the list does not draw.
    const dispatch = {
      type: 'assistant',
      uuid: 'a-dispatch',
      message: {
        id: 'm-dispatch',
        role: 'assistant',
        content: [
          {
            type: 'tool_use',
            id: 'toolu_task',
            name: 'Task',
            input: { description: 'review', subagent_type: 'code-reviewer', prompt: 'read' },
          },
        ],
      },
    };
    const ack = {
      type: 'user',
      uuid: 'u-ack',
      message: {
        role: 'user',
        content: [{ type: 'tool_result', tool_use_id: 'toolu_task', content: 'launched' }],
      },
    };
    const childOnly = [
      {
        type: 'system',
        subtype: 'task_notification',
        task_id: 't-in',
        status: 'completed',
        output_file: '',
        summary: 'done',
        uuid: 'n-in',
        session_id: 's',
        tool_use_id: 'call-inner',
        parent_tool_use_id: 'toolu_task',
      },
      {
        type: 'assistant',
        parent_tool_use_id: 'toolu_task',
        uuid: 'a-inner',
        message: {
          role: 'assistant',
          content: [
            { type: 'tool_use', id: 'child-1', name: 'Bash', input: { command: 'hidden-work' } },
          ],
        },
      },
    ];

    const server = stub();
    draw({}, server);
    server.answer([
      { key: 't1', messages: [dispatch, ack] },
      { key: 't-child', messages: childOnly },
    ]);
    subagents.sync([
      {
        name: 'review',
        dispatch_id: 'toolu_task',
        agent_type: 'code-reviewer',
        running: true,
        failed: false,
        backgrounded: true,
        ended_at: null,
        calls: 1,
        tail: [],
        usage: null,
      },
    ]);
    await painted();

    expect(
      document.querySelector('[data-t="t-child"]'),
      'the sub-agent-only turn draws no item',
    ).toBeNull();
    const row = document.querySelector('details[data-sg="toolu_task"]');
    if (!(row instanceof HTMLDetailsElement)) throw new Error('the dispatch row drew');
    row.open = true;
    row.dispatchEvent(new Event('toggle'));
    flushSync();
    server.send({
      kind: 'dispatch_page',
      conversation: ORCHESTRATOR,
      dispatch: 'toolu_task',
      // Server-shaped: the dispatch's own unparented frame first, then the
      // parented frames the instance wrote.
      messages: [dispatch, ...childOnly],
      cursor: null,
      state: 'frames',
    });
    await painted();
    expect(row.textContent ?? '', 'the expansion reaches the sub-agent work').toContain(
      'hidden-work',
    );
  });

  it('sends no dispatch jump to a turn that draws nothing', async () => {
    const server = stub();
    draw({}, server);
    server.answer([
      { key: 't-ask', messages: [typed('check the report')] },
      {
        key: 't-child',
        messages: [
          {
            type: 'assistant',
            uuid: 'a-in',
            parent_tool_use_id: 'call-dispatch',
            message: {
              role: 'assistant',
              content: [{ type: 'tool_use', id: 'tu-nested', name: 'Task', input: {} }],
            },
          },
        ],
      },
    ]);
    await painted();
    moves.length = 0;
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      scrollAsk.set({ what: 'dispatch', token: 1, call: 'tu-nested' });
      flushSync();
      vi.advanceTimersByTime(3_000);
      expect(moved(), 'no jump is asked for a turn with no item').toEqual([]);
    } finally {
      scrollAsk.set(null);
      vi.useRealTimers();
    }
  });

  it('gives up a saved place whose turn draws no item instead of scrolling to a negative index', async () => {
    const server = stub();
    const column = mount(SeatSwitch, {
      target: document.body,
      props: {
        connection: server.connection,
        first: ORCHESTRATOR,
        second: { ...ORCHESTRATOR, label: 'w1' },
      },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();
    server.answer([
      { key: 't-ask', messages: [typed('check the report')] },
      { key: 't-child', messages: subAgentOnlyTurn() },
    ]);
    await painted();
    moves.length = 0;
    const seat = subjectKey({ session: ORCHESTRATOR });
    places.keep(seat, null, { key: 't-child:u-in#0', into: 0 });

    column.flip();
    flushSync();
    await painted();
    column.flip();
    flushSync();
    await painted();
    await painted();
    await painted();

    expect(moved(), 'no scroll is asked for a turn with no item').toEqual([]);
    expect(places.of(seat), 'and the place with nothing to land on is forgotten').toBeUndefined();
    expect(drawn(), 'the real turn still draws').toContain('check the report');
    places.forget(seat);
  });

  it('pins the row for a turn the seat says is running, not only one the frames built', () => {
    // A turn the client reached mid-flight has its row from a page, so `live`
    // is false there and the core's own answer is the only carrier - the state
    // a pin reading one of the two draws nothing at all for.
    const server = stub();
    draw({}, server);
    server.answer([{ key: 'turn-mid', messages: [frame('a-mid', 100)] }]);
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 1,
      data: { header: { turn_in_flight: true } },
    });
    flushSync();

    expect(pinnedRow.of(PIN), 'the row is pinned').not.toBeNull();
    expect(pinnedRow.of(PIN)?.running, 'with the running mark').toBe(true);
    expect(document.querySelectorAll('details.turninfo'), 'and out of the turn').toHaveLength(0);
  });

  it('pins the turn the resume wrote, not the one the downtime left (#2503)', async () => {
    // A resume hands a page whose turn is four days ahead of the live turn the
    // frames built, and the page carries no result frame - the transcript holds
    // none - so the only thing settling the older turn is a newer turn
    // following it. Left in the live tail it became the newest row, and the pin
    // drew a clock counting the downtime.
    const server = stub();
    draw({}, server);
    for (const message of PRE_RESUME) server.send(appended(message));
    await painted();
    // The core's own answer for the resumed turn, which its row has no result
    // frame to say.
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 1,
      data: { header: { turn_in_flight: true } },
    });
    server.answer([{ key: RESUME_KEY, messages: RESUME }], 'c1');

    const row = pinnedRow.of(PIN);
    expect(row, 'the resumed turn is pinned').not.toBeNull();
    expect(row?.ended_at_utc, 'and it is the newest turn, not the Oct 18 one').toBe(RESUME_END);
    expect(
      row === null ? null : runningMs(row, Date.parse(RESUME_END) + 60_000),
      'the clock reads the resume span plus the minute since, never the downtime',
    ).toBe(592_349);
  });

  it('moves the finished row into the pin for its beat, and into the turn when the beat ends', async () => {
    // **The beat is a move, not a copy.** The turn's own row stands aside for
    // exactly as long as the pin holds it: without that the same figures draw
    // twice on one page for the 450ms the beat lasts, which is the one moment
    // it exists to serve.
    vi.useFakeTimers();
    try {
      const server = stub();
      draw({}, server);
      server.answer([]);
      server.send(appended(frame('a-run', 100)));
      await painted();
      expect(pinnedRow.of(PIN), 'the running row is pinned').not.toBeNull();

      server.send(ended());
      server.answer([{ key: 'turn-a-run', messages: [frame('a-run', 100), settledFrame()] }]);
      await painted();

      expect(pinnedRow.of(PIN)?.session_cost_usd, 'the pin holds the finished row').not.toBeNull();
      expect(
        document.querySelectorAll('details.turninfo'),
        'and the turn draws none of it while the pin has it',
      ).toHaveLength(0);

      vi.advanceTimersByTime(450);
      flushSync();

      expect(pinnedRow.of(PIN), 'the pin lets go').toBeNull();
      expect(
        document.querySelectorAll('details.turninfo'),
        'and the turn has its row',
      ).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it('takes the pin back for the next turn, and beats its own finish', async () => {
    // A beat left armed by the turn before shows up here: it fires mid-flight,
    // clears the turn the pin is carrying, and the next turn's own finish then
    // never beats.
    vi.useFakeTimers();
    try {
      const server = stub();
      draw({}, server);
      server.answer([]);
      server.send(appended(frame('a-one', 100)));
      await painted();
      server.send(ended());
      server.answer([{ key: 'turn-a-one', messages: [frame('a-one', 100), settledFrame()] }]);
      await painted();
      expect(pinnedRow.of(PIN)?.session_cost_usd, 'the first finish is beating').not.toBeNull();

      server.send(appended(prompting('next')));
      server.send(appended(frame('a-two', 700)));
      await painted();
      expect(pinnedRow.of(PIN)?.input_tokens, 'the next turn draws its own figures').toBe(700);

      vi.advanceTimersByTime(450);
      flushSync();

      expect(
        pinnedRow.of(PIN),
        'and stays pinned through the beat that belonged to the turn before',
      ).not.toBeNull();

      server.send(ended());
      server.answer([{ key: 'turn-a-two', messages: [frame('a-two', 700), settledFrame()] }]);
      await painted();

      expect(pinnedRow.of(PIN)?.session_cost_usd, 'and its own finish beats').not.toBeNull();

      // **And its beat lets go.** The assertion above is satisfied by a row
      // that is stuck exactly as well as by one that is beating, so this is the
      // half that says the second turn's beat was armed at all: a take-back
      // that clears the timer but leaves the flag set holds this row for good,
      // and the turn below never gets its row back.
      vi.advanceTimersByTime(450);
      flushSync();

      expect(pinnedRow.of(PIN), 'and its own beat lets go').toBeNull();
      expect(
        document.querySelectorAll('details.turninfo'),
        'and the turns take their rows back',
      ).toHaveLength(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it('pins nothing for a conversation whose newest turn has settled', () => {
    const server = stub();
    draw({}, server);
    server.answer([{ key: 'turn-done', messages: [frame('a-done', 100), settledFrame()] }]);
    flushSync();

    expect(pinnedRow.of(PIN), 'no row is pinned').toBeNull();
    expect(
      document.querySelectorAll('details.turninfo'),
      'and the turn draws its own',
    ).toHaveLength(1);
  });

  /**
   * **The strip is the newest turn's report row, so the record has to reach
   * it.** A turn can lose its Result - a gap, a drop, a hold that expired -
   * and then no frame of its own says it is over: until the seat's answer
   * takes the bar down, the pinned row draws a clock counting the downtime
   * under a live seat.
   */
  it('takes the strip down when the record ends a turn the frames built', async () => {
    const server = stub();
    draw({}, server);
    server.answer([]);
    server.send(appended(prompting('go')));
    // The CLI's own `init` head, which is what marks the turn running first.
    server.send(appended({ type: 'system', subtype: 'init', session_id: 's', uuid: 'init-1' }));
    server.send(appended(frame('a-one', 100)));
    await painted();
    expect(pinnedRow.of(PIN), 'precondition: the strip draws the running turn').not.toBeNull();

    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 1,
      data: { header: { turn_in_flight: false } },
    });
    await painted();

    expect(pinnedRow.of(PIN), 'the record ended the turn the strip was drawing').toBeNull();
  });

  it('takes the strip down for a turn the record never marked running', async () => {
    // The same take-back where nothing had marked the turn running first: a
    // turn the frames opened and the seat never had to say was running, so the
    // answer has to write the settlement rather than only clear a mark.
    const server = stub();
    draw({}, server);
    server.answer([]);
    server.send(appended(prompting('go')));
    server.send(appended(frame('a-one', 100)));
    await painted();
    expect(pinnedRow.of(PIN), 'precondition: the strip draws the running turn').not.toBeNull();

    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 1,
      data: { header: { turn_in_flight: false } },
    });
    await painted();

    expect(pinnedRow.of(PIN), 'the record ended the turn the strip was drawing').toBeNull();
  });

  it('keeps the bar down when a page lands over the settled turn', async () => {
    // The landing rebuilds the turn it matches, and a rebuild that forgets the
    // record's mark brings the bar back - a page read before the CLI wrote a
    // result for that turn is exactly that landing.
    const server = stub();
    draw({}, server);
    server.answer([]);
    server.send(appended(prompting('go')));
    server.send(appended(frame('a-one', 100)));
    await painted();
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 1,
      data: { header: { turn_in_flight: false } },
    });
    await painted();
    expect(pinnedRow.of(PIN), 'precondition: the record took the bar down').toBeNull();

    server.answer([{ key: null, messages: [prompting('go'), frame('a-one', 100)] }]);
    await painted();

    expect(pinnedRow.of(PIN), 'the landing did not bring the bar back').toBeNull();
  });

  it('switches a waiting vault call to running when the ask resolves on a live mount', async () => {
    const server = stub();
    const column = mount(VaultSwitch, {
      target: document.body,
      props: { connection: server.connection, slot: ORCHESTRATOR },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();
    server.answer([]);
    server.send(appended(prompting('go')));
    server.send(appended(toolCall('toolu_vault_batch', 'mcp__forge__vault__batch')));
    await painted();
    expect(drawn(), 'while the ask is pending the row waits').toContain(
      'waiting for your approval',
    );

    column.flip();
    await painted();
    expect(drawn(), 'once no vault ask is pending the held call is running').toContain('running');
    expect(drawn()).not.toContain('waiting for your approval');
  });

  it('stops drawing a call as running once the record ends the turn', async () => {
    // The call's own result never arrived, and the record says the turn is
    // over: the fold's rule is that an unanswered call in a settled turn is
    // over, so its row must not keep drawing as work in flight.
    const server = stub();
    draw({}, server);
    server.answer([]);
    server.send(appended(prompting('go')));
    server.send(appended(toolCall('c1', 'Bash')));
    await painted();
    /** The ring a call draws while it is out; a settled one draws a mark instead. */
    const ring = (): Element | null => document.querySelector('[data-k^="call-"] .st .ring');
    expect(ring(), 'precondition: the unanswered call draws as work in flight').not.toBeNull();

    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 1,
      data: { header: { turn_in_flight: false } },
    });
    await painted();

    expect(ring(), 'the record ended the turn, so the call is no longer in flight').toBeNull();
  });

  it('reserves no space for a held row that never measured', async () => {
    // **The black plane** (the maintainer, 2026-10-11): a queued send's row is kept
    // mounted and empty while the pile draws its words (#1890), and the
    // wrapper reserved the 386px estimator as a fallback for one it had never
    // measured - a big empty box standing for the whole queue wait. An
    // estimate is not a size the row ever had; a measured held row still
    // comes back at its own height, which is the shake the hold exists for.
    const server = stub();
    draw({}, server);
    server.answer([]);

    server.send({
      kind: 'update',
      update: {
        chat_appended: {
          key: ORCHESTRATOR,
          msg: {
            type: 'user',
            uuid: 'u-queued',
            message: { role: 'user', content: [{ type: 'text', text: 'let me in' }] },
          },
        },
      },
    });
    // The row has to be DRAWN before the claim pulls it back - the fold is
    // paint-gated, so the frame lands on the next painted one.
    await painted();
    server.send({
      kind: 'update',
      update: {
        prompt_queued: { key: ORCHESTRATOR, uuid: 'u-queued', source: 'you', text: 'let me in' },
      },
    });
    await painted();

    const held = document.querySelector<HTMLElement>('[data-t]');
    expect(held, 'the row is kept mounted while the hold waits').not.toBeNull();
    expect(held?.textContent, 'and draws nothing').not.toContain('let me in');
    expect(held?.style.minHeight, 'an estimate reserved as empty space was the plane').toBe('');
  });

  it('comes back at the height a held row measured, so the list cannot flash', async () => {
    // **The reserve's measured half, pinned end to end.** jsdom reports no
    // layout, so the observer mock hands the row a synthetic height while it
    // holds its words - and the hold that empties it has to come back at that
    // number, which is #1890's whole point. Without this, dropping the reserve
    // from the component entirely changes no test at all.
    const server = stub();
    draw({}, server);
    server.answer([]);

    server.send({
      kind: 'update',
      update: {
        chat_appended: {
          key: ORCHESTRATOR,
          msg: {
            type: 'user',
            uuid: 'u-measured',
            message: { role: 'user', content: [{ type: 'text', text: 'measure me' }] },
          },
        },
      },
    });
    await painted();

    // The measurement a browser would report for the row as it drew.
    resized(512);

    server.send({
      kind: 'update',
      update: {
        prompt_queued: { key: ORCHESTRATOR, uuid: 'u-measured', source: 'you', text: 'measure me' },
      },
    });
    await painted();

    const held = document.querySelector<HTMLElement>('[data-t]');
    expect(held?.textContent, 'held and drawing nothing').not.toContain('measure me');
    expect(held?.style.minHeight, 'the row holds the height it measured').toBe('512px');
  });

  it('draws the row a drained queue opens, rather than leaving its slot blank', async () => {
    // **The drain is the foot band's shape** (#2394): a prompt queued with no
    // chat copy yet is claimed by the pile, and when it starts the drain
    // opens a turn from the announcement's words alone. That turn's row is
    // genuinely new - the list has never measured it - so it is the row the
    // real list hides until it reports a size. A hidden row is the blank band
    // between the last drawn row and the queued strip; the visibility
    // override is what draws it.
    const server = stub();
    draw({}, server);
    server.answer([]);

    // Queued with no prior `chat_appended`: nothing drawn yet.
    server.send({
      kind: 'update',
      update: {
        prompt_queued: { key: ORCHESTRATOR, uuid: 'u-fresh', source: 'you', text: 'draw me fresh' },
      },
    });
    await painted();
    expect(document.querySelector('[data-t]'), 'nothing drawn while it waits').toBeNull();

    // The drain opens the turn.
    server.send({
      kind: 'update',
      update: {
        prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'u-fresh', state: 'sent', source: 'cli' },
      },
    });
    await painted();

    const opened = document.querySelector<HTMLElement>('[data-t]');
    expect(opened?.textContent, 'the drain drew its words').toContain('draw me fresh');
    // The item wrapper carries the list's own style first (hidden, for a row
    // it has not measured) and the column's after it; the merge is what a
    // browser paints.
    const item = document.querySelector<HTMLElement>('.conv > .turn');
    expect(item?.style.visibility, 'and the new row is painted, not hidden').toBe('visible');
  });

  it('lets the pin go when the column moves to another seat', async () => {
    // **The switch, not the teardown.** The pin is keyed on the seat it was
    // published under, and a cleanup clearing the CURRENT seat instead of the
    // captured one leaves the left seat's row standing for whatever seat
    // comes next - a running row drawn over another seat's conversation.
    const server = stub();
    const column = mount(SeatSwitch, {
      target: document.body,
      props: {
        connection: server.connection,
        first: ORCHESTRATOR,
        second: { ...ORCHESTRATOR, label: 'w1' },
      },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();

    server.answer([]);
    server.send(appended(frame('a-run', 100)));
    await painted();
    expect(pinnedRow.of(PIN), 'precondition: the running row is pinned').not.toBeNull();

    column.flip();
    flushSync();

    expect(pinnedRow.of(PIN), 'the pin outlived the seat it was published under').toBeNull();
  });

  it('holds one of two finished rows, and leaves the other in the turn', async () => {
    // **The pin holds one row, so the turn stands aside for one.** A turn can
    // carry two report rows - one per Result that landed in it, which is what a
    // refused ask leaves behind - and a column that withheld every report row
    // from the turn would lose the row the pin never took, for as long as the
    // pin holds the one it did.
    vi.useFakeTimers();
    try {
      const server = stub();
      draw({}, server);
      server.answer([]);
      server.send(appended(frame('a-run', 100)));
      await painted();

      server.send(ended());
      server.answer([
        {
          key: 'turn-a-run',
          messages: [frame('a-run', 100), settledFrame('r-1', 12.5), settledFrame('r-2', 9)],
        },
      ]);
      await painted();

      expect(pinnedRow.of(PIN)?.session_cost_usd, 'the pin holds the last row').toBe(9);
      expect(
        document.querySelectorAll('details.turninfo'),
        'and the turn keeps the row the pin never took',
      ).toHaveLength(1);
      expect(
        document.querySelector('details.turninfo')?.textContent,
        'which is the row of the first Result',
      ).toContain('$12.50 cumulative');

      vi.advanceTimersByTime(450);
      flushSync();

      expect(
        document.querySelectorAll('details.turninfo'),
        'and takes both once the pin lets go',
      ).toHaveLength(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it('records the result the pin is holding when the beat lets go', async () => {
    // **A second Result can land inside the beat.** The pin holds the row that
    // is newest at release, not the one it held when the beat began - both
    // draw in the turn when it lets go, so both have arrived.
    vi.useFakeTimers();
    try {
      const server = stub();
      draw({}, server);
      server.answer([]);
      server.send(appended(prompting('go')));
      server.send(appended(frame('a-run', 100)));
      await painted();
      expect(pinnedRow.of(PIN), 'precondition: the running row is pinned').not.toBeNull();

      server.send(ended());
      // The first Result starts the beat; the second lands inside it.
      server.send(appended(settledFrame('r-1', 12.5)));
      await painted();
      server.send(appended(settledFrame('r-2', 9)));
      await painted();

      const turnKey =
        [...document.querySelectorAll('.conv [data-t]')].at(-1)?.getAttribute('data-t') ?? '';
      expect(turnKey, 'the live turn is not drawn').not.toBe('');

      vi.advanceTimersByTime(450);
      flushSync();
      await painted();

      const row = [...document.querySelectorAll<HTMLElement>('.conv [data-k]')].find(
        (candidate) => candidate.getAttribute('data-k') === `${turnKey}:r-2`,
      );
      expect(row, 'the second result row did not draw').not.toBeUndefined();
      expect(row?.classList.contains('arrive'), 'the result the pin held at release entered').toBe(
        false,
      );
    } finally {
      vi.useRealTimers();
    }
  });

  it('pins the row of the newest turn, not of the first one the column holds', async () => {
    const server = stub();
    draw({}, server);
    server.answer([
      { key: 't1', messages: [frame('a-one', 100), settledFrame()] },
      { key: 't2', messages: [frame('a-two', 200), settledFrame()] },
    ]);
    server.send(appended(prompting('next')));
    server.send(appended(frame('a-three', 700)));
    await painted();

    expect(pinnedRow.of(PIN), 'one pinned row').not.toBeNull();
    expect(pinnedRow.of(PIN)?.input_tokens, 'carrying the newest turn').toBe(700);
    expect(
      document.querySelectorAll('details.turninfo'),
      'and the settled turns draw their own',
    ).toHaveLength(2);
  });

  it('keeps a row the reader opened mounted when a thinking row lands above it', async () => {
    // A thinking unit lands ABOVE the run it interrupted, so every unit below
    // it shifts position - and a list keyed by position remounts that whole
    // subtree, closing whatever the reader had open, again for every thought on
    // a turn that keeps running. The units carry an identity of their own so
    // the row is moved rather than rebuilt, and this pins the DOM element -
    // the element itself surviving is the observable, because a remount is a
    // new element where the reader had an open one.
    const frame = (uuid: string, content: unknown[]): unknown => ({
      type: 'assistant',
      uuid,
      message: { id: `m-${uuid}`, role: 'assistant', model: 'claude-opus-5', content },
    });
    const appended = (msg: unknown): ServerMessage => ({
      kind: 'update',
      update: { chat_appended: { key: ORCHESTRATOR, msg } },
    });
    const server = stub();
    draw({}, server);
    server.answer([]);
    server.send(
      appended({
        type: 'user',
        uuid: 'u-live',
        message: { role: 'user', content: [{ type: 'text', text: 'go' }] },
      }),
    );
    server.send(
      appended(
        frame('a1', [
          { type: 'tool_use', id: 'toolu_r1', name: 'Read', input: { file_path: 'src/lib.rs' } },
        ]),
      ),
    );
    await painted();

    // The call drew as a row that opens, and the reader opens it.
    const row = document.querySelector<HTMLDetailsElement>('details.leaf');
    expect(row, 'the call drew as a row that opens').not.toBeNull();
    if (row !== null) row.open = true;

    // Now a thought lands between that call and whatever comes next.
    server.send(
      appended(frame('a2', [{ type: 'thinking', thinking: 'about the file', signature: 's' }])),
    );
    await painted();

    expect(row?.isConnected, 'the row the reader opened is the row still on the page').toBe(true);
    expect(row?.open, 'and it is still open').toBe(true);
    expect(drawn(), 'the thought drew beside it').toContain('about the file');
  });

  it('draws a record it is handed frozen, because the column writes into nothing it is given', async () => {
    // Both halves are frozen here: the rows as they arrive off the wire, and -
    // by the module mock above - the conversation the class composes and hands
    // the column. A write into either throws in strict mode, so this failing
    // is what a write in place would look like.
    const frame = (uuid: string, text: string): unknown => ({
      type: 'assistant',
      uuid,
      message: {
        id: `m-${uuid}`,
        role: 'assistant',
        model: 'claude-opus-5',
        content: [{ type: 'text', text }],
      },
    });
    const server = stub();
    draw({}, server);

    server.answer(freeze([{ key: 't1', messages: [frame('a1', 'first words')] }]));
    server.send(appended(freeze(frame('a2', 'second words'))));
    await painted();

    expect(drawn(), 'the frozen page drew').toContain('first words');
    expect(drawn(), 'and the frozen frame drew with it').toContain('second words');
  });

  it('hands its readers a frozen record, which is what the guard above rests on', () => {
    // **The freeze is asserted rather than assumed.** What this pins is that
    // the `Chat` THIS FILE resolves publishes a frozen record - the import the
    // mounted column shares - so a mock that stopped matching would show up
    // here rather than silently leaving the guard above unarmed.
    const server = stub();
    const chat = new HandedChat(server.connection, ORCHESTRATOR);
    const seen: Conversation[] = [];
    chat.value.subscribe((value) => seen.push(value));
    chat.start();
    server.answer([
      {
        key: 't1',
        messages: [{ type: 'user', uuid: 'u-1', message: { role: 'user', content: [] } }],
      },
    ]);

    const handed = seen.at(-1);
    expect(handed, 'a conversation was published').toBeDefined();
    expect(() => handed?.turns.at(-1)?.messages.push({}), 'and it is frozen').toThrow(TypeError);
  });
});

describe('the arrival mark', () => {
  /** One page turn, whose text is all a row needs to draw. */
  const turn = (key: string): unknown => ({
    key,
    messages: [
      {
        type: 'assistant',
        message: {
          id: `m-${key}`,
          role: 'assistant',
          model: 'claude-opus-5',
          content: [{ type: 'text', text: `said ${key}` }],
        },
      },
    ],
  });

  /** Every row key the page currently draws. */
  const rowKeys = (): Set<string> =>
    new Set(
      [...document.querySelectorAll('.conv [data-k]')].map(
        (row) => row.getAttribute('data-k') ?? '',
      ),
    );

  /** Run a case under fake timers, restoring the real clock whatever it does. */
  async function withFakeTimers(run: () => Promise<void>): Promise<void> {
    vi.useFakeTimers();
    try {
      await run();
    } finally {
      vi.useRealTimers();
    }
  }

  /** A column on a page with one turn, opened into a live turn by a prompt frame. */
  async function openLiveTurn(server: ReturnType<typeof stub>): Promise<void> {
    draw({}, server);
    server.answer([turn('t0')]);
    server.send(appended(prompting('go')));
    await painted();
  }

  it('enters the row that arrives, and only that row', async () => {
    // **A row's key is the whole of what says it is new.** A settled page is
    // history rather than arrival, so nothing it draws enters; from the frame
    // that opens a live turn on, every row drawn for the first time enters,
    // and no row already on the page is marked. (A page that lands on a turn
    // still being written is the case tested further down.)
    await withFakeTimers(async () => {
      const server = stub();
      draw({}, server);
      server.answer([turn('t1'), turn('t2')]);
      await painted();
      expect(
        document.querySelectorAll('.conv [data-k].arrive'),
        'a row a page drew entered',
      ).toHaveLength(0);

      const before = rowKeys();
      server.send(appended(prompting('go')));
      await painted();

      const rows = [...document.querySelectorAll<HTMLElement>('.conv [data-k]')];
      const fresh = rows.filter((row) => !before.has(row.getAttribute('data-k') ?? ''));
      expect(fresh.length, 'the frame drew no new row').toBeGreaterThan(0);
      for (const row of fresh) {
        expect(row.classList.contains('arrive'), 'the arriving row lost its mark').toBe(true);
      }

      vi.advanceTimersByTime(450);
      flushSync();
      expect(
        document.querySelector('.conv [data-k].arrive'),
        'the mark outlived its window',
      ).toBeNull();
    });
  });

  it('enters the closing row of a live turn after the core says it is over', async () => {
    // **The closing rows are the ones the reader is waiting for.** The turn
    // stays live after the core's running answer clears, so the frames that
    // join it last enter like any other - and only the new keys are marked.
    await withFakeTimers(async () => {
      const server = stub();
      await openLiveTurn(server);
      server.send({
        kind: 'snapshot',
        subject: { session: ORCHESTRATOR },
        ask: 1,
        data: { header: { turn_in_flight: false } },
      });
      flushSync();
      vi.advanceTimersByTime(450);
      flushSync();
      expect(
        document.querySelector('.conv [data-k].arrive'),
        'the mark outlived its window',
      ).toBeNull();

      // The closing row joins the SAME live turn after the core said it was
      // over, and nothing it did not draw is marked.
      const liveTurn = [...document.querySelectorAll('.conv [data-t]')]
        .at(-1)
        ?.getAttribute('data-t');
      const before = rowKeys();
      server.send(appended(frame('a-closing', 120)));
      await painted();

      const after = [...document.querySelectorAll('.conv [data-t]')].at(-1)?.getAttribute('data-t');
      expect(after, 'the closing row opened a second turn').toBe(liveTurn);
      const rows = [...document.querySelectorAll<HTMLElement>('.conv [data-k]')];
      const fresh = rows.filter((row) => !before.has(row.getAttribute('data-k') ?? ''));
      expect(fresh.length, 'the closing frame drew no new row').toBeGreaterThan(0);
      for (const row of fresh) {
        expect(row.classList.contains('arrive'), 'a closing row did not enter').toBe(true);
      }
    });
  });

  it('does not enter the rows a settled page draws', async () => {
    // **A settled turn is history, not arrival.** The list is already mounted,
    // so the rows a page brings are observed like any other addition - and a
    // scroll up or a refresh of a turn nobody is writing must not make the
    // history enter. A page that lands on a turn still being written is the
    // different case, tested below: it carries rows the reader never saw.
    const server = stub();
    draw({}, server);
    server.answer([turn('t1')]);
    await painted();
    const before = rowKeys();

    server.answer([turn('t0')]);
    await painted();

    const fresh = [...document.querySelectorAll<HTMLElement>('.conv [data-k]')].filter(
      (row) => !before.has(row.getAttribute('data-k') ?? ''),
    );
    expect(fresh.length, 'the page drew no new row').toBeGreaterThan(0);
    for (const row of fresh) {
      expect(row.classList.contains('arrive'), 'a row a page drew entered').toBe(false);
    }
  });

  it('does not replay the entrance for a row the list draws again', async () => {
    // **The defect the wrapper mark could not see**: the list re-creates a
    // row's node as it leaves and re-enters its window, and a fold rebuild
    // re-creates it in place. A fresh node with a key already shown comes up
    // still, whatever put it there.
    await withFakeTimers(async () => {
      const server = stub();
      await openLiveTurn(server);

      const marked = [...document.querySelectorAll<HTMLElement>('.conv [data-k].arrive')];
      expect(marked.length, 'the live row did not enter').toBeGreaterThan(0);
      const key = marked[0]?.getAttribute('data-k') ?? '';
      vi.advanceTimersByTime(450);
      flushSync();

      const turnNode = [...document.querySelectorAll('.conv [data-t]')].at(-1);
      const again = document.createElement('div');
      again.setAttribute('data-k', key);
      turnNode?.appendChild(again);
      // The observer's callback is a microtask, and the entrance it may add
      // rides on it.
      await painted();

      expect(
        again.classList.contains('arrive'),
        'a row re-created with a key already shown replayed the entrance',
      ).toBe(false);
    });
  });

  it('enters the rows a page merges onto a turn being written', async () => {
    // **A page is not history when it lands on a live turn.** A reconnect or
    // a refresh reads the transcript while the turn is still written, and the
    // rows the frames never drew are ones the reader has not seen: they enter.
    await withFakeTimers(async () => {
      const server = stub();
      await openLiveTurn(server);
      const live = [...document.querySelectorAll('.conv [data-t]')].at(-1)?.getAttribute('data-t');
      expect(live, 'the frame opened no live turn').not.toBeNull();

      const before = rowKeys();
      // The same turn, with one row the frames did not draw.
      server.answer([{ key: live, messages: [prompting('go'), frame('a-from-page', 100)] }]);
      await painted();

      const fresh = [...document.querySelectorAll<HTMLElement>('.conv [data-k]')].filter(
        (row) => !before.has(row.getAttribute('data-k') ?? ''),
      );
      expect(fresh.length, 'the page merged no new row').toBeGreaterThan(0);
      for (const row of fresh) {
        expect(row.classList.contains('arrive'), 'a row a live page carried did not enter').toBe(
          true,
        );
      }
    });
  });

  it('enters the rows that join a page turn the seat opened mid-flight', async () => {
    // **`live` is "built by frames", not "still being written".** A seat
    // opened while a turn runs gets its newest row from a page (`live: false`,
    // `running: true`) and the frames join that row - so the gate is
    // `beingWritten`, which is what decides that frames still join it.
    await withFakeTimers(async () => {
      const server = stub();
      draw({}, server);
      server.answer([turn('t0')]);
      server.send({
        kind: 'snapshot',
        subject: { session: ORCHESTRATOR },
        ask: 1,
        data: { header: { turn_in_flight: true } },
      });
      await painted();

      const before = rowKeys();
      server.send(appended(frame('a-joining', 100)));
      await painted();

      const fresh = [...document.querySelectorAll<HTMLElement>('.conv [data-k]')].filter(
        (row) => !before.has(row.getAttribute('data-k') ?? ''),
      );
      expect(fresh.length, 'the frame drew no row into the page turn').toBeGreaterThan(0);
      for (const row of fresh) {
        expect(
          row.classList.contains('arrive'),
          'a row joining a mid-flight page turn did not enter',
        ).toBe(true);
      }
    });
  });

  it('does not enter the rows of a live turn drawn whole on a return', async () => {
    // **A return draws what the frames kept current, whole.** Its newest turn
    // is still `live`, so only a record seeded from the model before the draw
    // can tell that its rows have already arrived.
    await withFakeTimers(async () => {
      const server = stub();
      const column = mount(SeatSwitch, {
        target: document.body,
        props: {
          connection: server.connection,
          first: ORCHESTRATOR,
          second: { ...ORCHESTRATOR, label: 'w1' },
        },
      }) as unknown as { flip: () => void };
      app = column;
      flushSync();

      server.answer([turn('t0')]);
      server.send(appended(prompting('go')));
      await painted();
      expect(
        document.querySelectorAll('.conv [data-k]').length,
        'the live turn drew no row',
      ).toBeGreaterThan(0);

      column.flip();
      await painted();
      column.flip();
      await painted();

      expect(
        document.querySelectorAll('.conv [data-k].arrive'),
        'a live turn drawn whole on a return entered its rows',
      ).toHaveLength(0);

      // The return recorded what it drew from the model: a node re-created
      // with one of those keys comes up still. The stub draws synchronously
      // on the remount, so this is the half a DOM scan could not see.
      const turnNode = [...document.querySelectorAll('.conv [data-t]')].at(-1);
      const key = turnNode?.querySelector('[data-k]')?.getAttribute('data-k') ?? '';
      const again = document.createElement('div');
      again.setAttribute('data-k', key);
      turnNode?.appendChild(again);
      await painted();
      expect(again.classList.contains('arrive'), 'the return did not record the rows it drew').toBe(
        false,
      );
    });
  });

  it('does not enter a page drawn while the core says a turn is in flight', async () => {
    // **A load is not an arrival, even mid-flight.** The page lands after the
    // column attaches, so the model's keys are the only record that its rows
    // have already been drawn - and the core's running answer is what makes
    // the gate let them through otherwise.
    await withFakeTimers(async () => {
      const server = stub();
      draw({}, server);
      server.send({
        kind: 'snapshot',
        subject: { session: ORCHESTRATOR },
        ask: 1,
        data: { header: { turn_in_flight: true } },
      });
      await painted();

      server.answer([turn('t0')]);
      await painted();

      expect(
        document.querySelectorAll('.conv [data-k].arrive'),
        'a page drawn while a turn was in flight entered its rows',
      ).toHaveLength(0);

      // The load recorded what it drew: a node re-created with one of its
      // keys comes up still. The stub draws the page synchronously, so this
      // is the half a DOM scan could not see.
      const turnNode = document.querySelector('.conv [data-t]');
      const key = turnNode?.querySelector('[data-k]')?.getAttribute('data-k') ?? '';
      const again = document.createElement('div');
      again.setAttribute('data-k', key);
      turnNode?.appendChild(again);
      await painted();
      expect(again.classList.contains('arrive'), 'the load did not record the rows it drew').toBe(
        false,
      );
    });
  });

  it('records a nested call key but enters only the unit that brought it', async () => {
    // **A call bundled in a new unit enters with the unit, and its own key
    // still has to be known** - otherwise a later re-create of that leaf
    // replays. And entering both would run the entrance inside itself.
    await withFakeTimers(async () => {
      const server = stub();
      await openLiveTurn(server);
      const turnNode = [...document.querySelectorAll('.conv [data-t]')].at(-1);
      expect(turnNode, 'the live turn is not drawn').not.toBeNull();
      const turnKey = turnNode?.getAttribute('data-t') ?? '';

      // The node the list inserts is the row's container, not the row: the
      // outermost row is what enters, and the call inside it is recorded but
      // not entered.
      const wrapper = document.createElement('div');
      const unit = document.createElement('div');
      unit.setAttribute('data-k', `${turnKey}:u-new`);
      const call = document.createElement('div');
      call.setAttribute('data-k', 'call-c-new');
      unit.appendChild(call);
      wrapper.appendChild(unit);
      turnNode?.appendChild(wrapper);
      await painted();

      expect(unit.classList.contains('arrive'), 'the unit did not enter').toBe(true);
      expect(call.classList.contains('arrive'), 'a nested call entered inside its unit').toBe(
        false,
      );

      vi.advanceTimersByTime(450);
      flushSync();
      const again = document.createElement('div');
      again.setAttribute('data-k', 'call-c-new');
      turnNode?.appendChild(again);
      await painted();
      expect(
        again.classList.contains('arrive'),
        'a nested call re-created on its own replayed',
      ).toBe(false);
    });
  });

  it('does not enter a rebuilt run whose every row already arrived', async () => {
    // **A run is keyed by its head, which a fold rebuild can move.** A rebuilt
    // run carrying a call the reader has seen is a move, not an arrival; one
    // carrying a key they have not seen is a real arrival.
    await withFakeTimers(async () => {
      const server = stub();
      await openLiveTurn(server);
      const turnNode = [...document.querySelectorAll('.conv [data-t]')].at(-1);
      expect(turnNode, 'the live turn is not drawn').not.toBeNull();
      const turnKey = turnNode?.getAttribute('data-t') ?? '';

      const bring = (unitKey: string, callKey: string): HTMLElement => {
        const unit = document.createElement('div');
        unit.setAttribute('data-k', `${turnKey}:${unitKey}`);
        const call = document.createElement('div');
        call.setAttribute('data-k', `call-${callKey}`);
        unit.appendChild(call);
        turnNode?.appendChild(unit);
        return unit;
      };

      // The first run brings its call, which arrives with it.
      const first = bring('u-one', 'c-known');
      await painted();
      expect(first.classList.contains('arrive'), 'the first run did not enter').toBe(true);

      // A rebuilt run whose inner row has already been seen is the same run in
      // a new shell: it moves, it does not enter.
      const rebuilt = bring('u-two', 'c-known');
      await painted();
      expect(
        rebuilt.classList.contains('arrive'),
        'a rebuilt run whose row already arrived entered',
      ).toBe(false);

      // A run carrying a key the reader has not seen is an arrival.
      const fresh = bring('u-three', 'c-new');
      await painted();
      expect(fresh.classList.contains('arrive'), 'a run with a new row did not enter').toBe(true);
    });
  });

  it('keeps the mark until the last animation ends', async () => {
    // **A fade longer than the rise must not be cut short.** The mark goes
    // when both animations have ended, not when the shorter one does.
    await withFakeTimers(async () => {
      const server = stub();
      await openLiveTurn(server);

      const row = document.querySelector('.conv [data-k].arrive');
      if (!(row instanceof HTMLElement)) throw new Error('no row is marked');
      const end = (animationName: string): void => {
        const event = new Event('animationend');
        Object.defineProperty(event, 'animationName', { value: animationName });
        row.dispatchEvent(event);
      };

      end('arrive-rise');
      expect(row.classList.contains('arrive'), 'the rise ended the mark before the fade').toBe(
        true,
      );
      end('arrive-fade');
      expect(row.classList.contains('arrive'), 'the last animation did not end the mark').toBe(
        false,
      );
    });
  });

  it('does not enter a row the queue pulls back before it paints', async () => {
    // **The queue's own transient is not an arrival.** A prompt sent during a
    // turn draws its row and the queue retracts it a frame or two later; the
    // rise in between reads as a gap over a row that is already leaving.
    await withFakeTimers(async () => {
      const server = stub();
      await openLiveTurn(server);
      const turnNode = [...document.querySelectorAll('.conv [data-t]')].at(-1);
      expect(turnNode, 'the live turn is not drawn').not.toBeNull();

      const row = document.createElement('div');
      row.setAttribute('data-k', 'queued-row');
      turnNode?.appendChild(row);
      // The observer sees the row while it is still there - it queues the
      // entrance for the next paint - and the queue takes it back before that
      // paint.
      await Promise.resolve();
      row.remove();
      await painted();

      expect(row.classList.contains('arrive'), 'a row pulled back before its paint entered').toBe(
        false,
      );
    });
  });

  it('enters nothing into a turn that is not the one being written', async () => {
    // **The turn's own `data-t` decides whose rows these are.** A row added to
    // an older turn is history, however it got there.
    await withFakeTimers(async () => {
      const server = stub();
      await openLiveTurn(server);
      const turns = [...document.querySelectorAll('.conv [data-t]')];
      const older = turns[0];
      const live = turns.at(-1);
      expect(older?.getAttribute('data-t')).not.toBe(live?.getAttribute('data-t'));

      const row = document.createElement('div');
      row.setAttribute('data-k', 't0:late');
      older?.appendChild(row);
      await painted();

      expect(row.classList.contains('arrive'), 'a row added to an older turn entered').toBe(false);
    });
  });
});

/**
 * **The drawn mark lands where the seat's answer lands (#2374).** The probe
 * writes the record; what this pins is the column's half - the mark is
 * called when the column's terminal state for the seat draws (its rows, the
 * empty state, or the seat's own waking line), never while it is still
 * reading, and another seat's arrival marks again.
 */
describe('the drawn mark', () => {
  const turn = (key: string): unknown => ({
    key,
    messages: [
      {
        type: 'assistant',
        message: {
          id: `m-${key}`,
          role: 'assistant',
          model: 'claude-opus-5',
          content: [{ type: 'text', text: `said ${key}` }],
        },
      },
    ],
  });

  it('marks when a seat first draws rows, and again when another seat lands', async () => {
    const server = stub();
    drawnMark.mockClear();
    openedMark.mockClear();
    const column = mount(SeatSwitch, {
      target: document.body,
      props: {
        connection: server.connection,
        first: ORCHESTRATOR,
        second: { ...ORCHESTRATOR, label: 'w1' },
      },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();

    expect(
      openedMark,
      'taking a seat on is the conversation opening, marked where it happens',
    ).toHaveBeenCalledWith(ORCHESTRATOR);
    expect(drawnMark, 'nothing is drawn before a page lands').not.toHaveBeenCalled();

    server.answer([turn('t1')]);
    await painted();
    expect(drawnMark, 'the rows a seat draws are the mark').toHaveBeenCalledWith(
      'conversation',
      expect.any(Function),
    );
    expect(columnMeasure(drawnMark), 'the rows mark carries the column measure').toEqual(
      NOTHING_LAID_OUT,
    );
    // This seat's first row gets a box, which is its painted mark.
    resized(120);
    expect(paintedMark, 'the first seat reports its own first row').toHaveBeenCalled();

    // The switch: the new seat's own conversation opens, and its own page is
    // what puts the drawn mark down for it.
    drawnMark.mockClear();
    paintedMark.mockClear();
    openedMark.mockClear();
    column.flip();
    flushSync();
    expect(openedMark, 'the switched-to seat opens its own conversation').toHaveBeenCalledWith({
      org: 'Busytools',
      project: 'forge',
      label: 'w1',
    });
    expect(
      drawnMark,
      'the seat just switched to has not drawn its answer yet',
    ).not.toHaveBeenCalled();

    server.send({
      kind: 'page',
      conversation: { ...ORCHESTRATOR, label: 'w1' },
      turns: [turn('t2')],
      cursor: null,
    });
    await painted();
    expect(drawnMark, "the switched-to seat's own drawing is the second mark").toHaveBeenCalledWith(
      'conversation',
      expect.any(Function),
    );
    expect(columnMeasure(drawnMark), "and it carries that seat's own measure").toEqual(
      NOTHING_LAID_OUT,
    );

    // **The painted mark is per open, not per column**: the seat that came
    // next paints its own first row, and a column that kept the flag from the
    // seat it left would stop reporting them.
    resized(120);
    expect(paintedMark, 'the switched-to seat reports its own first row').toHaveBeenCalled();
  });

  /**
   * **The drawn mark is the model, so the column reports the pixels too**
   * (#2733, #2752). `drawn` lands on the flush that first holds the seat's
   * turns, before that flush's own DOM exists - so it cannot say when a reader
   * first had a row to look at. The first row the browser gives a box is the
   * other half, and a row that reports no height is no paint.
   */
  it('marks the first row the browser gave a box', async () => {
    const server = stub();
    paintedMark.mockClear();
    app = mount(Chat, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection },
    });
    flushSync();
    server.answer([turn('t1')]);
    await painted();
    expect(paintedMark, 'no row has a box until the browser gives one').not.toHaveBeenCalled();

    resized(120);
    const afterBox = paintedMark.mock.calls.length;
    expect(afterBox, 'the rows the browser laid out are the painted mark').toBeGreaterThan(0);

    // A held row draws nothing and reports nothing, so it must not read as
    // a reader's first row.
    resized(0);
    expect(paintedMark.mock.calls.length, 'a zero-height report is no paint').toBe(afterBox);
  });

  /**
   * **A held row is a box with nothing in it** (#2754 review). The hold keeps
   * the wrapper mounted and reserves its last measured height while it draws
   * nothing, so a height-only guard reads the queued send's empty row as the
   * reader's first row. The drain's own row is what paints.
   */
  it('does not mark a held row as the first painted row', async () => {
    const server = stub();
    paintedMark.mockClear();
    draw({}, server);
    server.answer([]);
    server.send({
      kind: 'update',
      update: {
        chat_appended: {
          key: ORCHESTRATOR,
          msg: {
            type: 'user',
            uuid: 'u-held',
            message: { role: 'user', content: [{ type: 'text', text: 'held words' }] },
          },
        },
      },
    });
    await painted();
    server.send({
      kind: 'update',
      update: {
        prompt_queued: { key: ORCHESTRATOR, uuid: 'u-held', source: 'you', text: 'held words' },
      },
    });
    await painted();

    expect(document.querySelectorAll('[data-t]'), 'one row, the held one').toHaveLength(1);
    resized(120);
    expect(paintedMark, 'the held wrapper has a box and no row in it').not.toHaveBeenCalled();
  });

  /**
   * **The measure reads the list it was handed, not only zeroes.** jsdom lays
   * nothing out, so every field would pass at 0 / false: a measure that
   * reported a constant zero would survive, and the geometry the PR body
   * names as this occurrence's evidence would be the one field never given a
   * positive case. The container's commitment and the row's drawn height are
   * the test's to give, exactly as the pin's own tests give them.
   */
  it('reports the room it had, the rows with a box, and a pin that refused itself', async () => {
    const server = stub();
    drawnMark.mockClear();
    // The container committed room past the newest row, and the row drew
    // short of it: the refused pin the mark exists to name.
    listMeasured(400, [{ top: 100, height: 100 }]);
    setMeasured(1_000, 300);
    draw({}, server);
    server.answer([turn('t1')]);
    await painted();

    const row = document.querySelector('[data-t]');
    if (row instanceof HTMLElement) {
      Object.defineProperty(row, 'offsetHeight', { configurable: true, get: () => 40 });
    }

    expect(columnMeasure(drawnMark), 'the measure reads the list it was handed').toMatchObject({
      scroll_height: 1_000,
      client_height: 300,
      rows: 1,
      rows_visible: 1,
      pin_refused: true,
    });
  });

  it('marks a seat whose conversation is empty, once its own state has drawn', async () => {
    const server = stub();
    drawnMark.mockClear();
    draw({}, server);

    expect(drawnMark, 'the column is reading, and a wait is not the answer').not.toHaveBeenCalled();

    server.answer([]);
    await painted();
    expect(drawnMark, 'the empty state is the column answering').toHaveBeenCalledWith(
      'empty',
      undefined,
    );
  });

  it('marks a seat that is only waking, and says that is what drew', () => {
    const server = stub();
    drawnMark.mockClear();
    draw({ waking: true }, server);

    expect(
      drawnMark,
      'a waking seat draws its own line, and the mark says so',
    ).toHaveBeenCalledWith('waking', undefined);
  });

  it('marks a refusal with no rows as refused, not as content', async () => {
    const server = stub();
    drawnMark.mockClear();
    draw({}, server);

    server.send({ kind: 'error', what: 'more', why: 'forge holds no session for that seat' });
    await painted();
    expect(
      drawnMark,
      'a refusal is the column answering, but it is no content',
    ).toHaveBeenCalledWith('refused', undefined);
    expect(
      drawnMark.mock.calls[0]?.[0],
      'the refusal is the FIRST mark: nothing drew before it',
    ).toBe('refused');
  });

  it('marks a spawn in flight as waking - the waking line is one state', () => {
    const server = stub();
    drawnMark.mockClear();
    draw({ spawning: true }, server);

    expect(
      drawnMark,
      'the not-running and waking lines share the state the mark carries',
    ).toHaveBeenCalledWith('waking', undefined);
  });

  it('marks waking before refused when a seat is both', async () => {
    const server = stub();
    drawnMark.mockClear();
    draw({ waking: true }, server);
    server.send({ kind: 'error', what: 'more', why: 'forge holds no session for that seat' });
    await painted();

    const states = drawnMark.mock.calls.map((call): unknown => call[0]);
    expect(states[0], 'the waking line draws first').toBe('waking');
    expect(
      states,
      'and the waking arm stays ahead of the refusal, which is never the word here',
    ).not.toContain('refused');
  });

  /**
   * **The handoff from a placeholder to the content is the column's own
   * job** (#2374): the waking line does not stop the drawing, so the page
   * that lands after it must mark `conversation` on the same open - a
   * once-per-open guard here would silence exactly the rising seat, and the
   * content and its quiet would never be recorded.
   */
  it('hands off from the waking placeholder to the content when it lands', async () => {
    const server = stub();
    drawnMark.mockClear();
    draw({ waking: true }, server);
    expect(drawnMark.mock.calls[0]?.[0], 'the placeholder comes first').toBe('waking');

    server.answer([turn('t1')]);
    await painted();
    const states = drawnMark.mock.calls.map((call): unknown => call[0]);
    expect(
      states.indexOf('conversation'),
      'the content drawing follows the placeholder on the same open',
    ).toBeGreaterThan(0);
  });
});

/**
 * **A mounted list that draws no row** (#2825). `virtua` renders no item until
 * its ResizeObserver reports the viewport, and a mount whose delivery is missed
 * leaves the seat holding a conversation and the pane black until something
 * resizes it or the reader leaves and comes back. The column can tell that
 * state apart from a list that has measured and is drawing next frame, and a
 * fresh mount is the measurement a seat switch was doing by hand.
 */
describe('a list that mounted and drew no rows', () => {
  const turn = (key: string): unknown => ({
    key,
    messages: [
      {
        type: 'assistant',
        message: {
          id: `m-${key}`,
          role: 'assistant',
          model: 'claude-opus-5',
          content: [{ type: 'text', text: `said ${key}` }],
        },
      },
    ],
  });

  it('forces a re-measure and draws the rows the seat holds', async () => {
    const server = stub();
    paintedMark.mockClear();
    stuckOnce();
    // The pane has its room; the list is the half that never measured it.
    setMeasured(1_005, 1_005);
    draw({}, server);
    server.answer([turn('t1')]);
    await painted();

    expect(gate.mounts, 'the stuck mount was replaced by a freshly measured one').toBe(2);
    expect(document.querySelectorAll('[data-t]'), 'the rows the seat held now draw').toHaveLength(
      1,
    );

    // The perf record stays honest: the fixed open reports the row it painted.
    resized(120);
    expect(paintedMark, 'the fixed open writes its painted mark').toHaveBeenCalled();
  });

  /**
   * **A measured viewport is not a drawn row** (#2830, 2026-11-04). `virtua`
   * freezes its range while a scroll correction is parked, and one it cannot
   * scroll to is never cleared - so the mount reports a healthy viewport and
   * computes `[0, -1]` for the life of the list. That is the black first open
   * of 2026-11-04, and the one forced re-measure exists for it, so it must ask
   * whether a row drew rather than whether the list measured.
   */
  it('forces a re-measure when the list measured its viewport and drew no rows', async () => {
    const server = stub();
    stuckRangeOnce();
    setMeasured(1_005, 1_005);
    draw({}, server);
    server.answer([turn('t1')]);
    await painted();

    expect(gate.mounts, 'a mount that reported a viewport and drew nothing was replaced').toBe(2);
    expect(
      document.querySelector('[data-t]')?.getAttribute('data-t'),
      'the row it holds drew',
    ).toBe('t1');
  });

  /**
   * **No room is no answer** (#2830): a hidden or collapsed pane must not
   * spend the open's one re-measure - the list is not broken, it has nowhere
   * to draw. The size that gives it room is the retry, and the re-measure is
   * still owed then.
   */
  it('leaves a list in a pane with no room alone, then re-measures once it has room', async () => {
    const server = stub();
    stuckRangeOnce();
    setMeasured(0, 0);
    draw({}, server);
    server.answer([turn('t1')]);
    await painted();
    expect(gate.mounts, 'a pane with no room spends no re-measure').toBe(1);
    expect(document.querySelectorAll('[data-t]'), 'nothing draws with no room').toHaveLength(0);

    // The pane gains its room: the watcher re-arms the question, and the one
    // re-measure this open is owed fires now.
    setMeasured(1_005, 1_005);
    resized();
    await painted();

    expect(gate.mounts, 'the pane with room got its re-measure').toBe(2);
    expect(document.querySelector('[data-t]')?.getAttribute('data-t'), 'the rows draw').toBe('t1');
  });

  /**
   * **Every seat mounts its own list, and a kept seat is checked again when
   * the column returns to it** (#2830). The key carries the seat, so a switch
   * mounts a fresh list; a mount that reports nothing gets the open's one
   * forced re-measure.
   */
  it('re-checks the list when a seat the column kept comes back', async () => {
    const server = stub();
    setMeasured(1_005, 1_005);
    const column = mount(SeatSwitch, {
      target: document.body,
      props: { connection: server.connection, first: ORCHESTRATOR, second: W1 },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();

    server.answer([turn('a1')]);
    await painted();
    expect(document.querySelector('[data-t]')?.getAttribute('data-t'), 'the first seat drew').toBe(
      'a1',
    );
    expect(gate.mounts, "the first seat's list mounted").toBe(1);

    // Each seat gets its own mount: the switch carries the seat in the key.
    column.flip();
    flushSync();
    server.send({ kind: 'page', conversation: W1, turns: [turn('b1')], cursor: null });
    await painted();
    expect(document.querySelector('[data-t]')?.getAttribute('data-t'), 'the other seat drew').toBe(
      'b1',
    );
    expect(gate.mounts, "the second seat's list mounted its own").toBe(2);

    // Back to the first seat: its fresh mount misses its viewport measurement,
    // and the switch's own check is what forces its one re-measure.
    stuckOnce();
    column.flip();
    flushSync();
    await painted();
    await painted();

    expect(gate.mounts, 'the fresh mount missed once and its one re-measure drew').toBe(2);
    expect(
      document.querySelector('[data-t]')?.getAttribute('data-t'),
      'the returning seat drew its kept row',
    ).toBe('a1');
  });

  /**
   * **The bound is one re-measure, not a retry loop.** Every mount misses the
   * measure here, so a column that kept forcing would re-mount on every check -
   * the timer this fix is not. Two extra frames give a loop room to show.
   */
  it('forces one re-measure and stops, even when the replacement misses too', async () => {
    const server = stub();
    stuckEveryMount();
    // The pane has its room; the list is the half that never measures.
    setMeasured(1_005, 1_005);
    draw({}, server);
    server.answer([turn('t1')]);
    await painted();
    await painted();

    expect(gate.mounts, 'one forced mount, and no third when it too measured nothing').toBe(2);
  });

  it('leaves a list that measured its own viewport alone', async () => {
    const server = stub();
    setMeasured(1_005, 1_005);
    draw({}, server);
    server.answer([turn('t1')]);
    await painted();

    expect(gate.mounts, 'a list that measured drew its rows and was not re-mounted').toBe(1);
  });

  it('does not loop on a seat with nothing to draw', async () => {
    const server = stub();
    stuckOnce();
    draw({}, server);
    server.answer([]);
    await painted();

    expect(
      document.querySelector('.hold'),
      'the empty state is the column answering',
    ).not.toBeNull();
    expect(gate.mounts, 'no list mounts for an empty conversation, so nothing is re-measured').toBe(
      0,
    );
  });
});

/**
 * **The store and the seat's read are two answers to one question.**
 *
 * A column mounting on a seat the client already holds seeds from the store,
 * and the seat's own read answers separately. An empty page against a record
 * that holds rows is a read that failed or was cut - not a conversation that
 * ended - so it may not replace the rows the store backed.
 *
 * The first two pin an ordering that already held before this cut; the rest
 * are this fix's own, for the seed's empty and stale answers.
 */
describe('the store seed and the seat read', () => {
  const turn = (key: string): unknown => ({
    key,
    messages: [
      {
        type: 'assistant',
        message: {
          id: `m-${key}`,
          role: 'assistant',
          model: 'claude-opus-5',
          content: [{ type: 'text', text: `said ${key}` }],
        },
      },
    ],
  });

  /** One conversation frame as the store holds it, which is what a replay reads. */
  const held = (text: string): SessionUpdate => ({
    chat_appended: {
      key: ORCHESTRATOR,
      msg: {
        type: 'assistant',
        uuid: `held-${text}`,
        message: { role: 'assistant', content: [{ type: 'text', text }] },
      },
    },
  });

  it('draws the store-seeded rows, and an empty page does not wipe them', async () => {
    const server = stub();
    setMeasured(1_005, 1_005);
    // Two rows, so the landing's own fill is satisfied: what `server.asks`
    // holds is then what the seed itself asked, which is nothing.
    server.seed(ORCHESTRATOR, { conversation: { turns: [turn('t1'), turn('t2')], cursor: 'c1' } });
    draw({}, server);

    expect(document.querySelector('[data-t]')?.getAttribute('data-t'), 'the store seed draws').toBe(
      't1',
    );
    expect(document.querySelectorAll('[data-t]'), 'both seeded rows draw').toHaveLength(2);
    expect(server.asks, 'the record held the page, so the mount asks nothing').toHaveLength(0);

    // The seat's read answers with no rows and no cursor. Against a record
    // that holds rows that is a read that failed or was cut short, so it may
    // not empty the conversation the store backed.
    server.answer([], null);
    await painted();

    expect(
      document.querySelector('[data-t]')?.getAttribute('data-t'),
      'an empty read leaves the store-backed rows drawn',
    ).toBe('t1');
    expect(document.querySelectorAll('[data-t]'), 'both rows survive the empty read').toHaveLength(
      2,
    );
  });

  it('draws a snapshot that arrives after the column mounted', async () => {
    const server = stub();
    setMeasured(1_005, 1_005);
    draw({}, server);
    expect(document.querySelectorAll('[data-t]'), 'nothing is held at mount').toHaveLength(0);

    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 1,
      data: { conversation: { turns: [turn('t1')], cursor: 'c1' } },
    });
    await painted();

    expect(
      document.querySelector('[data-t]')?.getAttribute('data-t'),
      'the snapshot that landed after the mount reaches the column',
    ).toBe('t1');
  });

  /**
   * **A record whose page holds nothing is answered by asking for the page.**
   * A visited seat keeps its subscription, so a return gets no snapshot; a
   * seed that gave up on an empty record left the column on the band's read
   * wait for good even when the transcript still had history to name.
   */
  it('asks for the page when the store record holds no turns', async () => {
    const server = stub();
    setMeasured(1_005, 1_005);
    server.seed(ORCHESTRATOR, { conversation: { turns: [], cursor: null } });
    draw({}, server);

    expect(
      server.asks.filter((ask) => ask.kind === 'more'),
      'the empty record asks for its page',
    ).toHaveLength(1);
    expect(server.asks[0], 'and the ask is the newest page of this seat').toMatchObject({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: null,
    });

    server.answer([turn('t1')]);
    await painted();

    expect(
      document.querySelector('[data-t]')?.getAttribute('data-t'),
      'the page the ask fetched draws',
    ).toBe('t1');
  });

  /**
   * **A refused store asks for the page.** The refusal is an answer - no
   * snapshot is coming - and a column mounted on it has never heard it, so
   * the seed is the one place that can say so.
   */
  it('asks for the page when the store was refused', () => {
    const server = stub();
    setMeasured(1_005, 1_005);
    server.seedRefused(ORCHESTRATOR, 'this forge would not answer');
    draw({}, server);

    expect(
      server.asks.filter((ask) => ask.kind === 'more'),
      'the refused record asks for its page',
    ).toHaveLength(1);
    expect(server.asks[0], 'and the ask is the newest page of this seat').toMatchObject({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: null,
    });
  });

  /**
   * **A store still waiting on its read is not asked twice** (#2420): the
   * subscribe's own answer is the page, and a seed ask beside it would fetch
   * the same window a second time.
   */
  it('asks nothing for a store whose read has not answered', () => {
    const server = stub();
    setMeasured(1_005, 1_005);
    server.openStore(ORCHESTRATOR);
    draw({}, server);

    expect(server.asks, 'the read in flight is the answer').toHaveLength(0);
  });

  /**
   * **The frames after the record's page are replayed on top of it.** They
   * landed while this column did not exist, so no listener folded them, and a
   * seed that takes only the record draws a page the seat has moved past.
   */
  it('replays the frames the store held after its page', async () => {
    const server = stub();
    setMeasured(1_005, 1_005);
    server.seed(ORCHESTRATOR, { conversation: { turns: [turn('t1')], cursor: 'c1' } });
    server.hold(ORCHESTRATOR, held('said after the record'));
    draw({}, server);
    await painted();

    expect(drawn(), 'the frame the record was older than draws').toContain('said after the record');
  });

  /**
   * **A tail whose head the ceiling dropped is not the whole story**, so it is
   * not replayed: only a page answers a gap. The record draws; the frames the
   * store still holds say nothing.
   */
  it('does not replay a tail the store dropped the head of', async () => {
    const server = stub();
    setMeasured(1_005, 1_005);
    server.seedStore(
      ORCHESTRATOR,
      { conversation: { turns: [turn('t1'), turn('t2')], cursor: 'c1' } },
      [held('the dropped stretch')],
      1,
    );
    draw({}, server);
    await painted();

    expect(document.querySelector('[data-t]')?.getAttribute('data-t'), 'the record draws').toBe(
      't1',
    );
    expect(drawn(), 'a tail whose head is gone is not folded').not.toContain('the dropped stretch');
  });
});

describe('the scroll record a pin writes', () => {
  /** One turn as a page carries it: enough for the list to draw a row. */
  const pageTurn = (key: string): unknown => ({
    key,
    messages: [
      {
        type: 'assistant',
        uuid: `a-${key}`,
        message: { role: 'assistant', content: [{ type: 'text', text: key }] },
      },
    ],
  });

  it('says the foot on a pin at the foot, and short of it on a model hold', async () => {
    // **Coverage for the record the diagnosis reads, not a behaviour this
    // change writes**: a pin at the foot reads as one that reached it, and a
    // model hold says it stopped short instead of claiming a foot it never
    // reached.
    const server = stub();
    scrollMark.mockClear();
    setMeasured(1000.31, 300);
    draw({}, server);
    server.answer([pageTurn('t1')]);
    await painted();

    const opened: unknown = scrollMark.mock.calls.at(-1)?.[0];
    expect(opened, 'the landing pin is a pin, and it reached the foot').toMatchObject({
      pin: true,
      foot: true,
      reader: false,
      aimed: false,
    });

    scrollMark.mockClear();
    // The browser counts a row the list has not measured, so the pin holds at
    // the list's own end: still a pin, and short of the browser's foot.
    setElement(1400.31, 300);
    resized();
    await painted();

    const held: unknown = scrollMark.mock.calls.at(-1)?.[0];
    expect(held, 'a model hold is a pin that stopped short of the foot').toMatchObject({
      pin: true,
      foot: false,
    });
  });

  it('stops pulling pages when the column leaves the route, and asks on the return', async () => {
    const server = stub();
    draw({}, server);
    // An authoritative record loads the conversation without a read; the
    // reread cue below is the read this test defers.
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: {
        header: { session_id: 's-1' },
        conversation: {
          turns: [
            { key: 't-1a', messages: [saidWord('seed-1a')] },
            { key: 't-1b', messages: [saidWord('seed-1b')] },
          ],
          cursor: 'c0',
        },
      },
    });
    await painted();
    const before = server.asks.filter((ask) => ask.kind === 'more').length;
    expect(before, 'the authoritative record asked no page').toBe(0);

    // Leaving the session route unmounts the column: the seat is no longer
    // drawn, so a reread cue that would ask its newest page while shown is
    // deferred instead, and nothing is asked off screen.
    if (app !== null) await unmount(app);
    app = null;
    server.send({
      kind: 'settled_turns',
      slot: ORCHESTRATOR,
      turns: [],
      seq: 1,
      reread: true,
    });
    expect(
      server.asks.filter((ask) => ask.kind === 'more').length,
      'a hidden reread cue asked nothing while the seat was off screen',
    ).toBe(before);

    // The return spends the deferred ask: one read.
    draw({}, server);
    await painted();
    const more = server.asks.filter((ask) => ask.kind === 'more');
    expect(more.length, 'the return asked once').toBe(before + 1);
    expect(more.at(-1), 'for the newest page').toMatchObject({ before: null });
  });
});

describe('the held conversation working set', () => {
  const nineSeats = (): [SessionSlot, ...SessionSlot[]] =>
    Array.from({ length: 9 }, (_, i) => ({
      ...ORCHESTRATOR,
      label: `held-${i}`,
    })) as [SessionSlot, ...SessionSlot[]];

  const heldKey = (i: number): string =>
    subjectKey({ session: { ...ORCHESTRATOR, label: `held-${i}` } });

  /**
   * Seed the nine held seats' records: the first seat's own page when given,
   * and one seeded turn on each of the rest.
   */
  const seedSeats = (
    server: ReturnType<typeof stub>,
    seats: [SessionSlot, ...SessionSlot[]],
    options: {
      first?: { turns: unknown[]; cursor: string | null };
      from?: number;
    } = {},
  ): unknown[] => {
    const records: unknown[] = [];
    for (const [i, slot] of seats.entries()) {
      if (i < (options.from ?? 0)) continue;
      const record = {
        slot,
        header: { session_id: `s-${i}` },
        conversation:
          i === 0 && options.first !== undefined
            ? options.first
            : {
                turns: [{ key: `t-${i}`, messages: [saidWord(`seed-${i}`)] }],
                cursor: null,
              },
      };
      records.push(record);
      server.seed(slot, record);
    }
    return records;
  };

  /** Mount the seat-rotation walker over the nine seats, at a measured column. */
  const mountWalk = (
    server: ReturnType<typeof stub>,
    seats: [SessionSlot, ...SessionSlot[]],
  ): { show: (i: number) => void } => {
    clear();
    setMeasured(600, 300);
    const walk = mount(SeatRotation, {
      target: document.body,
      props: { connection: server.connection, seats },
    }) as unknown as { show: (i: number) => void };
    app = walk;
    flushSync();
    return walk;
  };

  it('holds the eight most recently shown conversations, keeps a seat record, and catches up an evicted return', async () => {
    const server = stub();
    const seats = nineSeats();
    const key0 = heldKey(0);
    const key1 = heldKey(1);
    const records = seedSeats(server, seats);

    const walk = mountWalk(server, seats);

    for (let i = 1; i < seats.length; i += 1) {
      walk.show(i);
      flushSync();
      await painted();
    }

    expect(drawn()).toContain('seed-8');
    const held = conversationsFor(server.connection);
    expect(held.live.size).toBe(8);
    expect(held.kept.size).toBe(8);
    expect(held.live.has(key0)).toBe(false);
    expect(held.kept.has(key0)).toBe(false);
    expect(held.live.has(key1)).toBe(true);
    // SeatRotation mounts only the column; no session/live seat owner runs in
    // this harness, so the stub's store map is where a subscription or record
    // release would land. The evicted seat's store and subscription hold must
    // both survive the walk.
    expect(server.unsubscribed, 'eviction unsubscribes nothing').toHaveLength(0);
    expect(server.released, 'eviction releases no seat subscription').toHaveLength(0);
    expect(server.subjects(), 'every visited seat record stays held').toHaveLength(9);
    for (const slot of seats) {
      expect(server.holds(slot), 'the visited seat keeps its subscription').toBe(1);
    }
    expect(
      server.connection.store({ session: seats[0] })?.snapshot(),
      'the evicted seat record stays',
    ).toBe(records[0]);

    const beforeCap = server.asks.filter((ask) => ask.kind === 'more').length;
    walk.show(7);
    flushSync();
    await painted();
    expect(drawn()).toContain('seed-7');
    expect(
      server.asks.filter((ask) => ask.kind === 'more'),
      'an in-cap return asks nothing',
    ).toHaveLength(beforeCap);
    expect(held.live.has(key1)).toBe(true);

    walk.show(0);
    flushSync();
    const more = server.asks.filter((ask) => ask.kind === 'more');
    expect(more).toHaveLength(beforeCap + 1);
    expect(more.at(-1), 'the evicted return asks one newest page').toMatchObject({
      kind: 'more',
      conversation: seats[0],
      before: null,
    });
    server.send({
      kind: 'page',
      conversation: seats[0],
      turns: [{ key: 't-back', messages: [saidWord('back again')] }],
      cursor: null,
    });
    await painted();
    expect(drawn()).toContain('back again');
    expect(held.live.has(key0)).toBe(true);
    expect(held.kept.has(key0)).toBe(true);
    expect(held.live.has(key1)).toBe(false);
    expect(held.live.size).toBe(8);
  });

  it('keeps a saved place on a seat returned after eviction', async () => {
    const server = stub();
    const seats = nineSeats();
    const key0 = heldKey(0);
    seedSeats(server, seats, {
      first: {
        turns: [
          { key: 't-0a', messages: [saidWord('seed-0a')] },
          { key: 't-0b', messages: [saidWord('seed-0b')] },
        ],
        cursor: 'c0',
      },
    });

    const walk = mountWalk(server, seats);
    expect(drawn(), 'seat 0 draws before the walk').toContain('seed-0a');
    places.keep(key0, null, { key: 't-old:u-old-row#0', into: 10 });
    for (let i = 1; i < seats.length; i += 1) {
      walk.show(i);
      flushSync();
      await painted();
    }

    expect(places.of(key0), 'eviction keeps the saved place').toBeDefined();
    walk.show(0);
    flushSync();
    await painted();

    expect(places.of(key0), 'the seeded return does not forget the place').toBeDefined();
    const more = server.asks.filter((ask) => ask.kind === 'more');
    expect(more, 'the newest-page read is the first ask').toHaveLength(1);
    expect(more.at(-1)).toMatchObject({
      kind: 'more',
      conversation: seats[0],
      before: null,
    });

    server.send({
      kind: 'page',
      conversation: seats[0],
      turns: [
        { key: 't-0a', messages: [saidWord('seed-0a')] },
        { key: 't-0b', messages: [saidWord('seed-0b')] },
        { key: 't-new', messages: [saidWord('new one')] },
      ],
      cursor: 'c0',
    });
    await painted();
    await painted();

    expect(
      server.asks.filter((ask) => ask.kind === 'more').at(-1),
      'the restore walks older after the newest-page read lands',
    ).toMatchObject({ kind: 'more', conversation: seats[0], before: 'c0' });

    server.send({
      kind: 'page',
      conversation: seats[0],
      turns: [
        {
          key: 't-old',
          messages: [
            {
              type: 'user',
              uuid: 'u-old-row',
              message: { role: 'user', content: [{ type: 'text', text: 'the old row' }] },
            },
          ],
        },
      ],
      cursor: null,
    });
    await painted();
    await painted();

    expect(drawn()).toContain('the old row');
    expect(places.of(key0)).toBeDefined();
  });

  it('waits for an evicted return newest-page read before judging a null-cursor place stale', async () => {
    // **A null cursor on the seeded page does not mean the row is gone.** The
    // seed is the newest page the store held before the seat was evicted, and
    // the newest-page read may bring rows that arrived while it was not
    // folding. The restore must wait for that read before deciding, rather
    // than forgetting a place the answer carries.
    const server = stub();
    const seats = nineSeats();
    const key0 = heldKey(0);
    for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
    seedSeats(server, seats);

    const walk = mountWalk(server, seats);
    expect(drawn(), 'seat 0 draws before the walk').toContain('seed-0');
    places.keep(key0, null, { key: 't-new:u-new-row#0', into: 10 });
    for (let i = 1; i < seats.length; i += 1) {
      walk.show(i);
      flushSync();
      await painted();
    }
    expect(places.of(key0), 'eviction keeps the saved place').toBeDefined();

    const pinsBefore = pinned().length;
    walk.show(0);
    flushSync();
    await painted();

    const more = server.asks.filter((ask) => ask.kind === 'more');
    expect(more, 'the evicted return asks its one newest-page read').toHaveLength(1);
    expect(more.at(-1), 'the newest-page read is in flight').toMatchObject({
      kind: 'more',
      conversation: seats[0],
      before: null,
    });
    expect(
      conversationsFor(server.connection).live.get(key0)?.chat.readOwed(),
      'the newest-page read is still in flight',
    ).toBe(true);
    expect(
      places.of(key0),
      'the seeded return keeps the place while the newest-page read is in flight',
    ).toBeDefined();
    expect(
      pinned().slice(pinsBefore),
      'the reader is not carried to the foot while the read is in flight',
    ).toHaveLength(0);

    server.send({
      kind: 'page',
      conversation: seats[0],
      turns: [
        { key: 't-0', messages: [saidWord('seed-0')] },
        {
          key: 't-new',
          messages: [
            {
              type: 'user',
              uuid: 'u-new-row',
              message: { role: 'user', content: [{ type: 'text', text: 'the new row' }] },
            },
          ],
        },
      ],
      cursor: null,
    });
    await painted();
    await painted();

    expect(drawn(), 'the saved row draws from the newest-page answer').toContain('the new row');
    expect(moved(), 'the restore moves the list to the saved row').toContainEqual({
      at: 1,
      align: 'start',
    });
    expect(places.of(key0), 'the restored place remains recorded').toBeDefined();
  });

  it('forgets a null-cursor place once the newest-page answer lands without its row', async () => {
    // **A complete landed window with no read in flight that lacks the row is
    // the conversation having outlived it.** The seed's null cursor says
    // nothing older can be loaded, and once the newest-page read lands without
    // the row there is nothing left that could carry it: the place is
    // forgotten and the reader goes to the latest.
    const server = stub();
    const seats = nineSeats();
    const key0 = heldKey(0);
    for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
    seedSeats(server, seats);

    const walk = mountWalk(server, seats);
    expect(drawn(), 'seat 0 draws before the walk').toContain('seed-0');
    places.keep(key0, null, { key: 't-new:u-new-row#0', into: 10 });
    for (let i = 1; i < seats.length; i += 1) {
      walk.show(i);
      flushSync();
      await painted();
    }
    expect(places.of(key0), 'eviction keeps the saved place').toBeDefined();

    walk.show(0);
    flushSync();
    await painted();
    expect(
      conversationsFor(server.connection).live.get(key0)?.chat.readOwed(),
      'precondition: the newest-page read is in flight',
    ).toBe(true);
    expect(
      places.of(key0),
      'the seeded return keeps the place while that read is in flight',
    ).toBeDefined();

    const pinsBefore = pinned().length;
    server.send({
      kind: 'page',
      conversation: seats[0],
      turns: [
        { key: 't-0', messages: [saidWord('seed-0')] },
        { key: 't-2', messages: [saidWord('still not it')] },
      ],
      cursor: null,
    });
    await painted();
    await painted();

    expect(
      places.of(key0),
      'a complete landed window with no read in flight and no row forgets the place',
    ).toBeUndefined();
    const landed = pinned().slice(pinsBefore);
    expect(landed.length, 'the reader is carried to the latest').toBeGreaterThan(0);
    expect(landed.at(-1)?.landed, 'and lands at the foot').toBe(300);
  });

  it('does not spend the restore budget on an evicted return newest-page ask still in flight', async () => {
    // **A restore behind another ask is not a failed restore.** The evicted
    // return's newest page can outlive RESTORE_MS, and the older ask the
    // saved place needs cannot go out until that slot frees; charging the
    // budget while it is busy gave up a row the pages still held.
    vi.useFakeTimers();
    try {
      const server = stub();
      const seats = nineSeats();
      const key0 = heldKey(0);
      for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
      seedSeats(server, seats, {
        first: {
          turns: [
            { key: 't-0a', messages: [saidWord('seed-0a')] },
            { key: 't-0b', messages: [saidWord('seed-0b')] },
          ],
          cursor: 'c0',
        },
      });

      const walk = mountWalk(server, seats);
      for (let i = 1; i < seats.length; i += 1) {
        walk.show(i);
        flushSync();
        await painted();
      }

      places.keep(key0, null, { key: 't-old:u-old-row#0', into: 10 });
      walk.show(0);
      flushSync();
      await painted();

      expect(places.of(key0), 'the seeded return keeps the place').toBeDefined();
      const more = server.asks.filter((ask) => ask.kind === 'more');
      expect(more).toHaveLength(1);
      expect(more.at(-1), 'the newest-page read is the first ask').toMatchObject({
        kind: 'more',
        conversation: seats[0],
        before: null,
      });

      // The evicted return's newest page outlives the whole restore budget
      // before its answer arrives.
      vi.setSystemTime(Date.now() + 1500);
      const pinsBefore = pinned().length;

      server.send({
        kind: 'page',
        conversation: seats[0],
        turns: [
          { key: 't-0a', messages: [saidWord('seed-0a')] },
          { key: 't-0b', messages: [saidWord('seed-0b')] },
          { key: 't-new', messages: [saidWord('new one')] },
        ],
        cursor: 'c0',
      });

      expect(
        server.asks.filter((ask) => ask.kind === 'more').at(-1),
        'the restore walks older once the newest-page read slot frees',
      ).toMatchObject({ kind: 'more', conversation: seats[0], before: 'c0' });
      expect(
        pinned().slice(pinsBefore),
        'the restore waits for the older page rather than landing at the foot',
      ).toHaveLength(0);

      server.send({
        kind: 'page',
        conversation: seats[0],
        turns: [
          {
            key: 't-old',
            messages: [
              {
                type: 'user',
                uuid: 'u-old-row',
                message: { role: 'user', content: [{ type: 'text', text: 'the old row' }] },
              },
            ],
          },
        ],
        cursor: null,
      });
      await painted();
      await painted();

      expect(drawn()).toContain('the old row');
      expect(places.of(key0)).toBeDefined();
    } finally {
      vi.useRealTimers();
    }
  });

  it('keeps the restore budget when a seed fill holds the ask slot past it', async () => {
    // **The seed's own fresh fill is the same busy slot as the evicted
    // return's read**: it goes out before the newest-page ask, and its
    // landing is what frees the slot for the restore's older page.
    vi.useFakeTimers();
    try {
      const server = stub();
      const seats = nineSeats();
      const key0 = heldKey(0);
      for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
      seedSeats(server, seats, {
        first: {
          turns: [{ key: 't-0a', messages: [saidWord('seed-0a')] }],
          cursor: 'c0',
        },
      });

      const walk = mountWalk(server, seats);
      await painted();
      expect(server.asks.filter((ask) => ask.kind === 'more').at(-1)).toMatchObject({
        kind: 'more',
        conversation: seats[0],
        before: 'c0',
      });
      server.send({
        kind: 'page',
        conversation: seats[0],
        turns: [{ key: 't-0p', messages: [saidWord('earlier')] }],
        cursor: null,
      });
      await painted();

      for (let i = 1; i < seats.length; i += 1) {
        walk.show(i);
        flushSync();
        await painted();
      }

      places.keep(key0, null, { key: 't-old:u-old-row#0', into: 10 });
      walk.show(0);
      flushSync();
      await painted();

      const asks = server.asks.filter((ask) => ask.kind === 'more');
      expect(asks.at(-1), 'the seed fill holds the ask slot').toMatchObject({
        kind: 'more',
        conversation: seats[0],
        before: 'c0',
      });
      const beforeSeedFill = asks.length;

      vi.setSystemTime(Date.now() + 1500);
      const pinsBefore = pinned().length;

      server.send({
        kind: 'page',
        conversation: seats[0],
        turns: [{ key: 't-0q', messages: [saidWord('still not it')] }],
        cursor: 'c1',
      });

      expect(
        pinned().slice(pinsBefore),
        'the restore waits for the older page rather than landing at the foot',
      ).toHaveLength(0);

      const afterFill = server.asks.filter((ask) => ask.kind === 'more');
      expect(afterFill, 'the return newest-page ask follows the fill landing').toHaveLength(
        beforeSeedFill + 1,
      );
      expect(afterFill.at(-1)).toMatchObject({
        kind: 'more',
        conversation: seats[0],
        before: null,
      });

      server.send({
        kind: 'page',
        conversation: seats[0],
        turns: [{ key: 't-0a', messages: [saidWord('seed-0a')] }],
        cursor: 'c0',
      });

      expect(
        server.asks.filter((ask) => ask.kind === 'more').at(-1),
        'the restore walks older once the newest-page read slot frees',
      ).toMatchObject({ kind: 'more', conversation: seats[0], before: 'c0' });

      server.send({
        kind: 'page',
        conversation: seats[0],
        turns: [
          {
            key: 't-old',
            messages: [
              {
                type: 'user',
                uuid: 'u-old-row',
                message: { role: 'user', content: [{ type: 'text', text: 'the old row' }] },
              },
            ],
          },
        ],
        cursor: null,
      });
      await painted();
      await painted();

      expect(drawn()).toContain('the old row');
      expect(places.of(key0)).toBeDefined();
    } finally {
      vi.useRealTimers();
    }
  });

  it('catches up an evicted return when the predecessor answer landed while it was evicted', async () => {
    const server = stub();
    const seats = nineSeats();
    const key0 = heldKey(0);
    for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
    seedSeats(server, seats, {
      first: {
        turns: [{ key: 't-0a', messages: [saidWord('seed-0a')] }],
        cursor: 'c0',
      },
    });

    const walk = mountWalk(server, seats);
    await painted();

    expect(
      server.asks.filter((ask) => ask.kind === 'more').at(-1),
      'precondition: the seat 0 fill ask is in flight',
    ).toMatchObject({ kind: 'more', conversation: seats[0], before: 'c0' });
    expect(pendingAsksFor(server.connection, key0), 'the ledger holds the fill ask').toBe(1);

    for (let i = 1; i < seats.length; i += 1) {
      walk.show(i);
      flushSync();
      await painted();
    }
    expect(
      conversationsFor(server.connection).live.has(key0),
      'precondition: seat 0 was evicted with its ask on the wire',
    ).toBe(false);

    server.send({
      kind: 'page',
      conversation: seats[0],
      turns: [{ key: 't-0-old', messages: [saidWord('predecessor answer')] }],
      cursor: null,
    });
    await painted();
    expect(pendingAsksFor(server.connection, key0), 'the evicted answer retired the ask').toBe(0);
    expect(drawn(), 'the evicted answer was not drawn').not.toContain('predecessor answer');

    walk.show(0);
    flushSync();
    await painted();
    expect(
      server.asks.filter((ask) => ask.kind === 'more').at(-1),
      'the fresh conversation asks from the seed cursor',
    ).toMatchObject({ kind: 'more', conversation: seats[0], before: 'c0' });
    expect(pendingAsksFor(server.connection, key0), 'only the fresh ask is pending').toBe(1);

    server.send({
      kind: 'page',
      conversation: seats[0],
      turns: [{ key: 't-0-fresh', messages: [saidWord('fresh fill')] }],
      cursor: null,
    });
    await painted();
    expect(drawn(), 'the fresh answer landed').toContain('fresh fill');
    expect(drawn(), 'the old answer stayed out').not.toContain('predecessor answer');

    expect(
      server.asks.filter((ask) => ask.kind === 'more').at(-1),
      'the evicted return newest-page read followed the fill landing',
    ).toMatchObject({ kind: 'more', conversation: seats[0], before: null });

    server.send({
      kind: 'page',
      conversation: seats[0],
      turns: [{ key: 't-0-newest', messages: [saidWord('fresh newest')] }],
      cursor: null,
    });
    await painted();
    expect(drawn(), 'the newest-page read folded').toContain('fresh newest');
    const fresh = conversationsFor(server.connection).live.get(key0)?.chat;
    expect(fresh, 'the seat is held again').toBeDefined();
    expect(fresh?.readOwed(), 'the return reads cleared the ask slot').toBe(false);
    expect(pendingAsksFor(server.connection, key0), 'no ask is left pending').toBe(0);
  });

  it('drops a predecessor answer that arrives after the return and keeps the fresh ask in flight', async () => {
    const server = stub();
    const seats = nineSeats();
    const key0 = heldKey(0);
    for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
    seedSeats(server, seats, {
      first: {
        turns: [{ key: 't-0a', messages: [saidWord('seed-0a')] }],
        cursor: 'c0',
      },
    });

    const walk = mountWalk(server, seats);
    await painted();
    for (let i = 1; i < seats.length; i += 1) {
      walk.show(i);
      flushSync();
      await painted();
    }

    walk.show(0);
    flushSync();
    await painted();
    expect(
      server.asks.filter((ask) => ask.kind === 'more').at(-1),
      'the fresh conversation asks from the seed cursor',
    ).toMatchObject({ kind: 'more', conversation: seats[0], before: 'c0' });
    expect(
      pendingAsksFor(server.connection, key0),
      'the predecessor and fresh asks are pending',
    ).toBe(2);
    const fresh = conversationsFor(server.connection).live.get(key0)?.chat;
    expect(fresh?.readOwed(), 'precondition: the fresh ask is in flight').toBe(true);

    server.send({
      kind: 'page',
      conversation: seats[0],
      turns: [{ key: 't-0-old', messages: [saidWord('predecessor answer')] }],
      cursor: null,
    });
    await painted();
    expect(drawn(), 'the predecessor answer was dropped').not.toContain('predecessor answer');
    expect(fresh?.readOwed(), 'the crossing answer left the fresh ask in flight').toBe(true);
    expect(pendingAsksFor(server.connection, key0), 'only the fresh ask remains pending').toBe(1);

    server.send({
      kind: 'page',
      conversation: seats[0],
      turns: [{ key: 't-0-fresh', messages: [saidWord('fresh answer')] }],
      cursor: null,
    });
    await painted();
    expect(drawn(), 'the fresh answer landed').toContain('fresh answer');
    expect(
      server.asks.filter((ask) => ask.kind === 'more').at(-1),
      'the evicted return newest-page read followed the fresh answer',
    ).toMatchObject({ kind: 'more', conversation: seats[0], before: null });
    expect(pendingAsksFor(server.connection, key0), 'the fresh ask was retired').toBe(1);

    server.send({
      kind: 'page',
      conversation: seats[0],
      turns: [{ key: 't-0-newest', messages: [saidWord('fresh newest')] }],
      cursor: null,
    });
    await painted();
    expect(
      pendingAsksFor(server.connection, key0),
      'the evicted return newest-page ask was retired',
    ).toBe(0);
    expect(fresh?.readOwed(), 'the return reads cleared the ask slot').toBe(false);
  });

  it('keeps a saved place when returning to a held seat before the restore pages', async () => {
    // **A partial seed that lacks the place row is not a stale place.** Its
    // cursor still names older pages to ask, so a switch away and back before
    // those pages land must re-arm the restore rather than forget a row the
    // conversation can still load.
    const server = stub();
    const seats = nineSeats();
    const key0 = heldKey(0);
    for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
    seedSeats(server, seats, {
      first: {
        turns: [
          { key: 't-0a', messages: [saidWord('seed-0a')] },
          { key: 't-0b', messages: [saidWord('seed-0b')] },
        ],
        cursor: 'c0',
      },
    });

    const walk = mountWalk(server, seats);
    for (let i = 1; i < seats.length; i += 1) {
      walk.show(i);
      flushSync();
      await painted();
    }

    places.keep(key0, null, { key: 't-old:u-old-row#0', into: 10 });
    walk.show(0);
    flushSync();
    await painted();
    expect(
      server.asks.filter((ask) => ask.kind === 'more').at(-1),
      'precondition: the evicted-return newest-page read is in flight',
    ).toMatchObject({ kind: 'more', conversation: seats[0], before: null });

    // Leave before the restore's older page can land, then come back while
    // seat 0 is still one of the held seats.
    walk.show(1);
    flushSync();
    await painted();
    walk.show(0);
    flushSync();
    await painted();

    expect(places.of(key0), 'the held return keeps the still-loadable place').toBeDefined();

    server.send({
      kind: 'page',
      conversation: seats[0],
      turns: [
        { key: 't-0a', messages: [saidWord('seed-0a')] },
        { key: 't-0b', messages: [saidWord('seed-0b')] },
        { key: 't-new', messages: [saidWord('new one')] },
      ],
      cursor: 'c0',
    });
    await painted();
    await painted();

    expect(
      server.asks.filter((ask) => ask.kind === 'more').at(-1),
      'the held return re-arms the restore and walks older',
    ).toMatchObject({ kind: 'more', conversation: seats[0], before: 'c0' });

    server.send({
      kind: 'page',
      conversation: seats[0],
      turns: [
        {
          key: 't-old',
          messages: [
            {
              type: 'user',
              uuid: 'u-old-row',
              message: { role: 'user', content: [{ type: 'text', text: 'the old row' }] },
            },
          ],
        },
      ],
      cursor: null,
    });
    await painted();
    await painted();

    expect(drawn()).toContain('the old row');
    expect(places.of(key0), 'the restored place remains recorded').toBeDefined();
  });

  it('does not re-arm a futile restore for a place whose row no page carries', async () => {
    // A place anchored on a client-only notice row has no transcript page to
    // return it. A restore page that lands with the cursor it asked from made
    // no progress toward the row: the place is marked given up and kept, and
    // a later entry asks its newest page but walks no older history again.
    vi.useFakeTimers();
    const seats = nineSeats();
    const key0 = heldKey(0);
    try {
      const server = stub();
      for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
      seedSeats(server, seats, {
        first: {
          turns: [
            { key: 't-0a', messages: [saidWord('seed-0a')] },
            { key: 't-0b', messages: [saidWord('seed-0b')] },
          ],
          cursor: 'c0',
        },
      });

      const walk = mountWalk(server, seats);
      expect(drawn(), 'seat 0 draws before the walk').toContain('seed-0a');
      // A row key only a live-only notice line carries; no page returns it.
      places.keep(key0, null, { key: 'live:0:f0#notice', into: 10 });
      for (let i = 1; i < seats.length; i += 1) {
        walk.show(i);
        flushSync();
        await painted();
      }
      expect(places.of(key0), 'eviction keeps the saved place').toBeDefined();

      const beforeFirst = server.asks.filter((ask) => ask.kind === 'more').length;
      walk.show(0);
      flushSync();
      await painted();
      expect(
        server.asks.filter((ask) => ask.kind === 'more').at(-1),
        'the evicted return asks its newest page first',
      ).toMatchObject({ kind: 'more', conversation: seats[0], before: null });
      server.send({
        kind: 'page',
        conversation: seats[0],
        turns: [
          { key: 't-0a', messages: [saidWord('seed-0a')] },
          { key: 't-0b', messages: [saidWord('seed-0b')] },
        ],
        cursor: 'c0',
      });
      await painted();
      await painted();
      expect(
        server.asks
          .filter((ask) => ask.kind === 'more')
          .slice(beforeFirst)
          .at(-1),
        'the restore walks older for the missing row',
      ).toMatchObject({ kind: 'more', conversation: seats[0], before: 'c0' });

      // The page above answers with the very cursor it was asked from: the
      // history repeated itself and can never carry the row.
      const asksBeforeNoProgress = server.asks.filter((ask) => ask.kind === 'more').length;
      server.send({
        kind: 'page',
        conversation: seats[0],
        turns: [{ key: 't-other', messages: [saidWord('still not it')] }],
        cursor: 'c0',
      });
      await painted();
      await painted();
      expect(places.of(key0), 'the given-up place is kept for a held row').toBeDefined();
      expect(
        server.asks.filter((ask) => ask.kind === 'more').slice(asksBeforeNoProgress),
        'the repeated cursor is not asked again as a futile walk',
      ).toEqual([]);

      for (let i = 1; i < seats.length; i += 1) {
        walk.show(i);
        flushSync();
        await painted();
      }
      const beforeSecond = server.asks.filter((ask) => ask.kind === 'more').length;
      walk.show(0);
      flushSync();
      await painted();
      server.send({
        kind: 'page',
        conversation: seats[0],
        turns: [
          { key: 't-0a', messages: [saidWord('seed-0a')] },
          { key: 't-0b', messages: [saidWord('seed-0b')] },
        ],
        cursor: 'c0',
      });
      await painted();
      await painted();

      const second = server.asks.filter((ask) => ask.kind === 'more').slice(beforeSecond);
      expect(
        second.some((ask) => (ask as { before?: string | null }).before === null),
        'precondition: the second return still asks its newest page',
      ).toBe(true);
      expect(places.of(key0), 'the given-up place stays recorded').toBeDefined();
      expect(
        second.filter((ask) => (ask as { before?: string | null }).before !== null),
        'no older page is walked for a place already given up',
      ).toEqual([]);
    } finally {
      vi.useRealTimers();
      for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
    }
  });

  it('forgets a place once the restore exhausts history without its row', async () => {
    // The other exhaustion shape: older pages run out with the cursor reaching
    // null and still no row. The window is complete and nothing older is
    // loadable, so the place is forgotten and the reader lands at the latest.
    const server = stub();
    const seats = nineSeats();
    const key0 = heldKey(0);
    for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
    seedSeats(server, seats, {
      first: {
        turns: [
          { key: 't-0a', messages: [saidWord('seed-0a')] },
          { key: 't-0b', messages: [saidWord('seed-0b')] },
        ],
        cursor: 'c0',
      },
    });

    const walk = mountWalk(server, seats);
    places.keep(key0, null, { key: 'live:0:f0#notice', into: 10 });
    for (let i = 1; i < seats.length; i += 1) {
      walk.show(i);
      flushSync();
      await painted();
    }

    walk.show(0);
    flushSync();
    await painted();
    server.send({
      kind: 'page',
      conversation: seats[0],
      turns: [
        { key: 't-0a', messages: [saidWord('seed-0a')] },
        { key: 't-0b', messages: [saidWord('seed-0b')] },
      ],
      cursor: 'c0',
    });
    await painted();
    await painted();
    expect(
      server.asks.filter((ask) => ask.kind === 'more').at(-1),
      'precondition: the restore asks the page above',
    ).toMatchObject({ kind: 'more', conversation: seats[0], before: 'c0' });

    server.send({
      kind: 'page',
      conversation: seats[0],
      turns: [{ key: 't-old', messages: [saidWord('the last page')] }],
      cursor: null,
    });
    await painted();
    await painted();

    expect(
      places.of(key0),
      'a complete landed window with no row and nothing older forgets the place',
    ).toBeUndefined();
  });

  it('keeps a slow restore place unmarked when the budget expires and restores a held row on return', async () => {
    // A restore that spends its budget above a carriable row is not a
    // permanent loss: the place stays unmarked and the reader lands at the
    // latest. When the page carrying the row later lands in the same visit,
    // leaving and returning finds the row held and restores the place.
    vi.useFakeTimers();
    const seats = nineSeats();
    const key0 = heldKey(0);
    try {
      const server = stub();
      for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
      seedSeats(server, seats, {
        first: {
          turns: [
            { key: 't-0a', messages: [saidWord('seed-0a')] },
            { key: 't-0b', messages: [saidWord('seed-0b')] },
          ],
          cursor: 'c0',
        },
      });

      const walk = mountWalk(server, seats);
      places.keep(key0, null, { key: 't-old:u-old-row#0', into: 10 });
      for (let i = 1; i < seats.length; i += 1) {
        walk.show(i);
        flushSync();
        await painted();
      }

      walk.show(0);
      flushSync();
      await painted();
      server.send({
        kind: 'page',
        conversation: seats[0],
        turns: [
          { key: 't-0a', messages: [saidWord('seed-0a')] },
          { key: 't-0b', messages: [saidWord('seed-0b')] },
        ],
        cursor: 'c0',
      });
      await painted();
      await painted();
      expect(
        server.asks.filter((ask) => ask.kind === 'more').at(-1),
        'precondition: the restore asks the page above',
      ).toMatchObject({ kind: 'more', conversation: seats[0], before: 'c0' });

      const pinsBefore = pinned().length;
      vi.setSystemTime(Date.now() + 1500);
      server.send({
        kind: 'page',
        conversation: seats[0],
        turns: [{ key: 't-other', messages: [saidWord('not it')] }],
        cursor: 'c1',
      });
      await painted();
      await painted();
      expect(places.of(key0), 'the budget-kept place survives the give-up').toBeDefined();
      expect(pinned().slice(pinsBefore).at(-1)?.landed, 'and lands the reader at the foot').toBe(
        300,
      );

      // A budget give-up leaves the place unmarked: a later visit reopens the
      // restore and walks older again from the cursor the conversation holds.
      const asksBeforeReturn = server.asks.filter((ask) => ask.kind === 'more').length;
      const movesBeforeReturn = moved().length;
      walk.show(1);
      flushSync();
      await painted();
      walk.show(0);
      flushSync();
      await painted();
      expect(
        server.asks
          .filter((ask) => ask.kind === 'more')
          .slice(asksBeforeReturn)
          .at(-1),
        'the next visit asks older again for the budget-kept place',
      ).toMatchObject({ kind: 'more', conversation: seats[0], before: 'c1' });
      expect(places.of(key0), 'the budget-kept place is still recorded').toBeDefined();

      // The page carrying the row answers that ask and the restore places it.
      server.send({
        kind: 'page',
        conversation: seats[0],
        turns: [
          {
            key: 't-old',
            messages: [
              {
                type: 'user',
                uuid: 'u-old-row',
                message: { role: 'user', content: [{ type: 'text', text: 'the old row' }] },
              },
            ],
          },
        ],
        cursor: null,
      });
      await painted();
      await painted();
      expect(drawn(), 'the page carrying the row draws it').toContain('the old row');
      expect(
        moved()
          .slice(movesBeforeReturn)
          .some((move) => move.align === 'start'),
        'the next visit reopens the restore and moves to the row once it lands',
      ).toBe(true);

      walk.show(1);
      flushSync();
      await painted();
      const movesBefore = moved().length;
      walk.show(0);
      flushSync();
      await painted();
      await painted();
      expect(places.of(key0), 'the held row keeps the place').toBeDefined();
      expect(
        moved()
          .slice(movesBefore)
          .some((move) => move.align === 'start'),
        'the return moves the list to the held row',
      ).toBe(true);
    } finally {
      vi.useRealTimers();
      for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
    }
  });

  it('keeps a saved place while an unsent evicted-return read is owed and restores the row on reconnect', async () => {
    const server = stub();
    const seats = nineSeats();
    const key0 = heldKey(0);
    for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
    seedSeats(server, seats);

    const walk = mountWalk(server, seats);
    expect(drawn(), 'seat 0 draws before the walk').toContain('seed-0');
    places.keep(key0, null, { key: 't-new:u-new-row#0', into: 10 });
    for (let i = 1; i < seats.length; i += 1) {
      walk.show(i);
      flushSync();
      await painted();
    }
    expect(places.of(key0), 'eviction keeps the saved place').toBeDefined();

    server.drop();
    walk.show(0);
    flushSync();
    await painted();
    expect(
      server.asks.filter((ask) => ask.kind === 'more' && ask.conversation.label === seats[0].label),
      'the closed socket swallows the newest-page ask',
    ).toHaveLength(0);
    expect(
      places.of(key0),
      'the place is not forgotten while the newest-page read is unsent',
    ).toBeDefined();

    server.reconnect();
    expect(
      server.asks
        .filter((ask) => ask.kind === 'more' && ask.conversation.label === seats[0].label)
        .at(-1),
      'the reconnect sends the newest-page read',
    ).toMatchObject({ kind: 'more', conversation: seats[0], before: null });

    server.send({
      kind: 'page',
      conversation: seats[0],
      turns: [
        { key: 't-0', messages: [saidWord('seed-0')] },
        {
          key: 't-new',
          messages: [
            {
              type: 'user',
              uuid: 'u-new-row',
              message: { role: 'user', content: [{ type: 'text', text: 'the new row' }] },
            },
          ],
        },
      ],
      cursor: null,
    });
    await painted();
    await painted();
    expect(drawn(), 'the saved row draws from the reconnect page').toContain('the new row');
    expect(moved(), 'the restore moves the list to the saved row').toContainEqual({
      at: 1,
      align: 'start',
    });
    expect(places.of(key0), 'the restored place remains recorded').toBeDefined();
  });

  it('keeps a saved place while a refused newest-page read is retried and restores the row when the retry lands', async () => {
    vi.useFakeTimers();
    const seats = nineSeats();
    const key0 = heldKey(0);
    try {
      const server = stub();
      for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
      seedSeats(server, seats);

      const walk = mountWalk(server, seats);
      places.keep(key0, null, { key: 't-new:u-new-row#0', into: 10 });
      for (let i = 1; i < seats.length; i += 1) {
        walk.show(i);
        flushSync();
        await painted();
      }

      walk.show(0);
      flushSync();
      await painted();
      expect(
        server.asks.filter((ask) => ask.kind === 'more').at(-1),
        'precondition: the evicted return newest-page read is in flight',
      ).toMatchObject({ kind: 'more', conversation: seats[0], before: null });

      server.send({
        kind: 'error',
        what: 'more',
        why: 'the conversation is not held yet',
        seat: seats[0],
      });
      flushSync();
      expect(
        places.of(key0),
        'the place is not forgotten while the refused read is owed a retry',
      ).toBeDefined();
      expect(
        conversationsFor(server.connection).live.get(key0)?.chat.readOwed(),
        'the refused read is still owed a retry',
      ).toBe(true);

      // A refused read makes no timed re-ask: the reader's return to the seat
      // is the door back, and it asks the newest page again.
      const seatAsks = (): number =>
        server.asks.filter(
          (ask): ask is Extract<ClientMessage, { kind: 'more' }> =>
            ask.kind === 'more' && subjectKey({ session: ask.conversation }) === key0,
        ).length;
      const asked = seatAsks();
      await vi.advanceTimersByTimeAsync(2000);
      flushSync();
      expect(seatAsks(), 'a refused read makes no timed re-ask').toBe(asked);
      walk.show(1);
      flushSync();
      await painted();
      walk.show(0);
      flushSync();
      await painted();
      expect(seatAsks(), 'the return to the seat asked again').toBe(asked + 1);
      expect(
        server.asks.filter((ask) => ask.kind === 'more').at(-1),
        'and the retry asks the newest page again',
      ).toMatchObject({ kind: 'more', conversation: seats[0], before: null });

      server.send({
        kind: 'page',
        conversation: seats[0],
        turns: [
          { key: 't-0', messages: [saidWord('seed-0')] },
          {
            key: 't-new',
            messages: [
              {
                type: 'user',
                uuid: 'u-new-row',
                message: { role: 'user', content: [{ type: 'text', text: 'the new row' }] },
              },
            ],
          },
        ],
        cursor: null,
      });
      await painted();
      await painted();
      expect(drawn(), 'the saved row draws from the retry page').toContain('the new row');
      expect(moved(), 'the restore moves the list to the saved row').toContainEqual({
        at: 1,
        align: 'start',
      });
      expect(places.of(key0), 'the restored place remains recorded').toBeDefined();
    } finally {
      vi.useRealTimers();
      for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
    }
  });

  it('restores a given-up place and clears the mark when a later entry holds its row', async () => {
    const server = stub();
    const other: SessionSlot = { ...ORCHESTRATOR, label: 'w1' };
    const key = subjectKey({ session: ORCHESTRATOR });
    places.forget(key);
    places.forget(subjectKey({ session: other }));
    server.seed(ORCHESTRATOR, {
      slot: ORCHESTRATOR,
      header: { session_id: 's-1' },
      conversation: {
        turns: [
          { key: 't-1a', messages: [saidWord('seed-1a')] },
          { key: 't-1b', messages: [saidWord('seed-1b')] },
        ],
        cursor: 'c0',
      },
    });
    server.seed(other, {
      slot: other,
      header: { session_id: 's-2' },
      conversation: {
        turns: [{ key: 't-2', messages: [saidWord('other seat')] }],
        cursor: null,
      },
    });

    clear();
    setMeasured(1000, 300);
    const column = mount(SeatSwitch, {
      target: document.body,
      props: { connection: server.connection, first: ORCHESTRATOR, second: other },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();
    await painted();
    expect(drawn(), 'the first seat draws its seed').toContain('seed-1a');
    places.keep(key, 's-1', { key: 't-old:u-old-row#0', into: 10 });

    // A held return walks older for the missing row; the repeated cursor
    // marks the place given up.
    column.flip();
    flushSync();
    await painted();
    column.flip();
    flushSync();
    await painted();
    expect(
      server.asks.filter((ask) => ask.kind === 'more').at(-1),
      'the held return walks older for the missing row',
    ).toMatchObject({ kind: 'more', conversation: ORCHESTRATOR, before: 'c0' });
    server.send({
      kind: 'page',
      conversation: ORCHESTRATOR,
      turns: [{ key: 't-other', messages: [saidWord('not the row')] }],
      cursor: 'c0',
    });
    await painted();
    await painted();
    expect(places.of(key), 'the given-up place is kept').toBeDefined();
    expect(places.of(key)?.givenUp, 'the repeated landing marks the place given up').toBe(true);

    // The conversation later holds the row.
    server.send({
      kind: 'page',
      conversation: ORCHESTRATOR,
      turns: [
        {
          key: 't-old',
          messages: [
            {
              type: 'user',
              uuid: 'u-old-row',
              message: { role: 'user', content: [{ type: 'text', text: 'the old row' }] },
            },
          ],
        },
      ],
      cursor: null,
    });
    await painted();
    expect(drawn(), 'the row is held in the conversation').toContain('the old row');

    // A later entry whose window carries the row restores the place and
    // clears the mark at entry, before the restore's own frame runs.
    column.flip();
    flushSync();
    await painted();
    const movesBefore = moved().length;
    column.flip();
    flushSync();
    expect(places.of(key)?.givenUp ?? false, 'a held row clears the give-up mark at entry').toBe(
      false,
    );
    await painted();
    await painted();
    expect(places.of(key), 'the restored place stays recorded').toBeDefined();
    expect(
      moved()
        .slice(movesBefore)
        .some((move) => move.align === 'start'),
      'the return moves the list to the held row',
    ).toBe(true);
  });

  it('forgets a given-up place when an entry lands on a complete window without its row', () => {
    const server = stub();
    const key = subjectKey({ session: ORCHESTRATOR });
    places.forget(key);
    places.keep(key, 's-1', { key: 't-old:u-old-row#0', into: 10 });
    places.markGivenUp(key);
    server.seed(ORCHESTRATOR, {
      slot: ORCHESTRATOR,
      header: { session_id: 's-1' },
      conversation: {
        turns: [{ key: 't-1', messages: [saidWord('seed only')] }],
        cursor: null,
      },
    });

    clear();
    setMeasured(600, 300);
    draw({}, server);
    flushSync();

    expect(
      places.of(key),
      'a complete landed window with no row and nothing owed forgets a given-up place',
    ).toBeUndefined();
  });

  it('keeps a held place at entry while its newest-page read is owed', async () => {
    const server = stub();
    const other: SessionSlot = { ...ORCHESTRATOR, label: 'w1' };
    const key = subjectKey({ session: ORCHESTRATOR });
    places.forget(key);
    places.forget(subjectKey({ session: other }));
    server.seed(ORCHESTRATOR, {
      slot: ORCHESTRATOR,
      header: { session_id: 's-1' },
      conversation: {
        turns: [{ key: 't-1', messages: [saidWord('seed one')] }],
        cursor: null,
      },
    });
    server.seed(other, {
      slot: other,
      header: { session_id: 's-2' },
      conversation: {
        turns: [{ key: 't-2', messages: [saidWord('other seat')] }],
        cursor: null,
      },
    });

    clear();
    setMeasured(1000, 300);
    const column = mount(SeatSwitch, {
      target: document.body,
      props: { connection: server.connection, first: ORCHESTRATOR, second: other },
    }) as unknown as { flip: () => void };
    app = column;
    flushSync();
    await painted();
    places.keep(key, 's-1', { key: 't-old:u-old-row#0', into: 10 });

    // Away from the seat, the socket drops and reconnects: the held
    // conversation asks its newest page again and the read is in flight when
    // the reader returns.
    column.flip();
    flushSync();
    await painted();
    server.drop();
    server.reconnect();
    column.flip();
    flushSync();
    await painted();

    expect(
      places.of(key),
      'the held place is kept at entry while the newest-page read is owed',
    ).toBeDefined();

    const movesBefore = moved().length;
    server.send({
      kind: 'page',
      conversation: ORCHESTRATOR,
      turns: [
        { key: 't-1', messages: [saidWord('seed one')] },
        {
          key: 't-old',
          messages: [
            {
              type: 'user',
              uuid: 'u-old-row',
              message: { role: 'user', content: [{ type: 'text', text: 'the old row' }] },
            },
          ],
        },
      ],
      cursor: null,
    });
    await painted();
    await painted();
    expect(drawn(), 'the saved row draws from the reconnect page').toContain('the old row');
    expect(
      moved()
        .slice(movesBefore)
        .some((move) => move.align === 'start'),
      'the restore places the row once the owed read lands',
    ).toBe(true);
    expect(places.of(key), 'the restored place remains recorded').toBeDefined();
  });

  it('keeps a place at entry while an evicted return newest-page read is owed but not sent', async () => {
    const server = stub();
    const seats = nineSeats();
    const key0 = heldKey(0);
    for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
    // The first seat's store is still loading, so the return has no snapshot
    // to seed from and its newest-page read stays owed and unasked.
    server.openStore(seats[0]);
    seedSeats(server, seats, { from: 1 });

    const walk = mountWalk(server, seats);
    for (let i = 1; i < seats.length; i += 1) {
      walk.show(i);
      flushSync();
      await painted();
    }
    places.keep(key0, null, { key: 't-old:u-old-row#0', into: 10 });
    walk.show(0);
    flushSync();
    await painted();

    const chat = conversationsFor(server.connection).live.get(key0)?.chat;
    expect(chat, 'precondition: the evicted return built its conversation').toBeDefined();
    expect(
      chat?.readOwed(),
      'the evicted return newest-page read is owed before it is in flight',
    ).toBe(true);
    expect(
      places.of(key0),
      'the place is kept at entry while the newest-page read is owed',
    ).toBeDefined();
    expect(
      server.asks.filter((ask) => ask.kind === 'more'),
      'no page ask was sent for the loading seat',
    ).toHaveLength(0);
    for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
  });

  it('does not give up a restore when a reconnect newest page leaves the cursor unchanged', async () => {
    vi.useFakeTimers();
    const seats = nineSeats();
    const key0 = heldKey(0);
    try {
      const server = stub();
      for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
      seedSeats(server, seats, {
        first: {
          turns: [
            { key: 't-0a', messages: [saidWord('seed-0a')] },
            { key: 't-0b', messages: [saidWord('seed-0b')] },
          ],
          cursor: 'c0',
        },
      });

      const walk = mountWalk(server, seats);
      places.keep(key0, null, { key: 't-old:u-old-row#0', into: 10 });
      for (let i = 1; i < seats.length; i += 1) {
        walk.show(i);
        flushSync();
        await painted();
      }

      walk.show(0);
      flushSync();
      await painted();
      server.send({
        kind: 'page',
        conversation: seats[0],
        turns: [
          { key: 't-0a', messages: [saidWord('seed-0a')] },
          { key: 't-0b', messages: [saidWord('seed-0b')] },
        ],
        cursor: 'c0',
      });
      await painted();
      await painted();
      expect(
        server.asks.filter((ask) => ask.kind === 'more').at(-1),
        'precondition: the restore asks the page above from c0',
      ).toMatchObject({ kind: 'more', conversation: seats[0], before: 'c0' });

      // The socket drops with the restore's older ask in flight, and the
      // reconnect answers with a newest page spelling the same cursor.
      server.drop();
      server.reconnect();
      server.send({
        kind: 'snapshot',
        subject: { session: seats[0] },
        data: {
          header: { session_id: 's-0' },
          conversation: {
            turns: [
              { key: 't-0a', messages: [saidWord('seed-0a')] },
              { key: 't-0b', messages: [saidWord('seed-0b')] },
            ],
            cursor: 'c0',
          },
          state: { queue: [] },
        },
      });
      server.send({
        kind: 'page',
        conversation: seats[0],
        turns: [
          { key: 't-0a', messages: [saidWord('seed-0a')] },
          { key: 't-0b', messages: [saidWord('seed-0b')] },
        ],
        cursor: 'c0',
      });
      await painted();
      await painted();

      expect(places.of(key0), 'the place is not forgotten').toBeDefined();
      expect(
        server.asks.filter((ask) => ask.kind === 'more').at(-1),
        'the restore re-asks older from the same cursor after the reconnect page',
      ).toMatchObject({ kind: 'more', conversation: seats[0], before: 'c0' });

      // The row's page then lands and the restore places it.
      const movesBefore = moved().length;
      server.send({
        kind: 'page',
        conversation: seats[0],
        turns: [
          {
            key: 't-old',
            messages: [
              {
                type: 'user',
                uuid: 'u-old-row',
                message: { role: 'user', content: [{ type: 'text', text: 'the old row' }] },
              },
            ],
          },
        ],
        cursor: null,
      });
      await painted();
      await painted();
      expect(
        moved()
          .slice(movesBefore)
          .some((move) => move.align === 'start'),
        'the restore still places the held row',
      ).toBe(true);
    } finally {
      vi.useRealTimers();
      for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
    }
  });

  it('does not give up a restore on a stale older outcome when a page cut sends a newest ask', async () => {
    vi.useFakeTimers();
    const server = stub();
    const other: SessionSlot = { ...ORCHESTRATOR, label: 'w1' };
    const otherKey = subjectKey({ session: other });
    const key = subjectKey({ session: ORCHESTRATOR });
    places.forget(key);
    places.forget(otherKey);
    try {
      server.seed(ORCHESTRATOR, {
        slot: ORCHESTRATOR,
        header: { session_id: 's-1' },
        conversation: {
          turns: [
            { key: 't-1a', messages: [saidWord('seed-1a')] },
            { key: 't-1b', messages: [saidWord('seed-1b')] },
          ],
          cursor: 'c0',
        },
      });
      server.seed(other, {
        slot: other,
        header: { session_id: 's-2' },
        conversation: {
          turns: [{ key: 't-2', messages: [saidWord('other seat')] }],
          cursor: null,
        },
      });

      clear();
      setMeasured(1000, 300);
      const column = mount(SeatSwitch, {
        target: document.body,
        props: { connection: server.connection, first: ORCHESTRATOR, second: other },
      }) as unknown as { flip: () => void };
      app = column;
      flushSync();
      await painted();
      const chat = conversationsFor(server.connection).live.get(key)?.chat;
      expect(chat, 'precondition: the first seat built its chat').toBeDefined();
      // Keep the column from auto-trimming so the stale outcome is laid down
      // before the cut is armed.
      chat?.following(false);
      expect(chat?.older(), 'precondition: an older ask goes out').toBe(true);
      server.send({
        kind: 'page',
        conversation: ORCHESTRATOR,
        turns: [{ key: 't-other', messages: [saidWord('still not it')] }],
        cursor: 'c0',
      });
      await painted();
      // Grow the window over budget and trim to arm the cut re-fetch. The
      // size rides an unread field so the frame is large without drawing it.
      const heavy = {
        ...(prompting('big live') as Record<string, unknown>),
        padding: 'x'.repeat(HISTORY_WINDOW_BYTES + 1024),
      };
      server.send(appended(heavy));
      await painted();
      chat?.trim();
      // The restore's row is missing; the page cut's re-fetch is a newest ask.
      places.keep(key, 's-1', { key: 't-old:u-old-row#0', into: 10 });
      column.flip();
      flushSync();
      await painted();
      column.flip();
      flushSync();
      await painted();
      expect(
        server.asks.filter((ask) => ask.kind === 'more').at(-1),
        'precondition: the restore re-fetches the cut newest page',
      ).toMatchObject({ kind: 'more', conversation: ORCHESTRATOR, before: null });

      const asksBeforeEmpty = server.asks.filter((ask) => ask.kind === 'more').length;
      server.send({ kind: 'page', conversation: ORCHESTRATOR, turns: [], cursor: null });
      await painted();
      await painted();
      expect(places.of(key)?.givenUp ?? false, 'the stale outcome did not give the place up').toBe(
        false,
      );
      expect(places.of(key), 'the kept place waits on the retry beat').toBeDefined();
      expect(
        server.asks.filter((ask) => ask.kind === 'more').slice(asksBeforeEmpty),
        'the retry beat holds the place without asking again',
      ).toHaveLength(0);
    } finally {
      vi.useRealTimers();
      places.forget(key);
      places.forget(otherKey);
    }
  });

  it('does not give up a restore on a failed empty older page and retries after the beat', async () => {
    vi.useFakeTimers();
    const seats = nineSeats();
    const key0 = heldKey(0);
    try {
      const server = stub();
      for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
      seedSeats(server, seats, {
        first: {
          turns: [
            { key: 't-0a', messages: [saidWord('seed-0a')] },
            { key: 't-0b', messages: [saidWord('seed-0b')] },
          ],
          cursor: 'c0',
        },
      });

      const walk = mountWalk(server, seats);
      places.keep(key0, null, { key: 't-old:u-old-row#0', into: 10 });
      for (let i = 1; i < seats.length; i += 1) {
        walk.show(i);
        flushSync();
        await painted();
      }

      walk.show(0);
      flushSync();
      await painted();
      server.send({
        kind: 'page',
        conversation: seats[0],
        turns: [
          { key: 't-0a', messages: [saidWord('seed-0a')] },
          { key: 't-0b', messages: [saidWord('seed-0b')] },
        ],
        cursor: 'c0',
      });
      await painted();
      await painted();
      expect(
        server.asks.filter((ask) => ask.kind === 'more').at(-1),
        'precondition: the restore asks the page above from c0',
      ).toMatchObject({ kind: 'more', conversation: seats[0], before: 'c0' });

      // A zero-row, null-cursor answer is a failed read: the restore must not
      // mark the place given up, and it waits for the empty-page beat.
      const pinsBefore = pinned().length;
      const asksBeforeEmpty = server.asks.filter((ask) => ask.kind === 'more').length;
      server.send({
        kind: 'page',
        conversation: seats[0],
        turns: [],
        cursor: null,
      });
      await painted();
      await painted();
      expect(places.of(key0), 'the failed read keeps the place recorded').toBeDefined();
      expect(
        pinned()
          .slice(pinsBefore)
          .some((pin) => pin.landed === 300),
        'the failed read does not give up and land the reader at the foot',
      ).toBe(false);
      expect(
        server.asks.filter((ask) => ask.kind === 'more').slice(asksBeforeEmpty),
        'the retry waits for the empty-page beat',
      ).toHaveLength(0);

      // The restore budget expires before the beat: the give-up stays
      // unmarked, so a later entry walks older again once the beat passes.
      await vi.advanceTimersByTimeAsync(1_300);
      flushSync();
      expect(
        pinned()
          .slice(pinsBefore)
          .some((pin) => pin.landed === 300),
        'the budget give-up lands the reader at the foot',
      ).toBe(true);
      expect(places.of(key0), 'the budget give-up keeps the place').toBeDefined();

      const asksBeforeReturn = server.asks.filter((ask) => ask.kind === 'more').length;
      walk.show(1);
      flushSync();
      await painted();
      walk.show(0);
      flushSync();
      await painted();
      await vi.advanceTimersByTimeAsync(800);
      flushSync();
      expect(
        server.asks
          .filter((ask) => ask.kind === 'more')
          .slice(asksBeforeReturn)
          .at(-1),
        'the later entry retries the older page once the beat passes',
      ).toMatchObject({ kind: 'more', conversation: seats[0], before: 'c0' });
    } finally {
      vi.useRealTimers();
      for (let i = 0; i < seats.length; i += 1) places.forget(heldKey(i));
    }
  });

  it('does not reopen a given-up place on a same-id reload', async () => {
    const server = stub();
    const key = subjectKey({ session: ORCHESTRATOR });
    places.forget(key);
    server.seed(ORCHESTRATOR, {
      slot: ORCHESTRATOR,
      header: { session_id: 's-1' },
      conversation: {
        turns: [
          { key: 't-1a', messages: [saidWord('seed-1a')] },
          { key: 't-1b', messages: [saidWord('seed-1b')] },
        ],
        cursor: null,
      },
    });

    clear();
    setMeasured(600, 300);
    draw({}, server);
    flushSync();
    await painted();
    expect(drawn(), 'precondition: the seeded conversation drew').toContain('seed-1a');
    places.keep(key, 's-1', { key: 't-old:u-old-row#0', into: 10 });
    places.markGivenUp(key);
    const asksBefore = server.asks.filter((ask) => ask.kind === 'more').length;

    // A replacement naming the same session id reloads the conversation; the
    // server pushes the replacement record, and that push seeds the page.
    server.send({
      kind: 'update',
      update: { session_replaced: { key: ORCHESTRATOR, session_id: 's-1' } },
    });
    flushSync();
    await painted();
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      push: 'replacement',
      data: {
        header: { session_id: 's-1' },
        conversation: {
          turns: [
            { key: 't-1a', messages: [saidWord('seed-1a')] },
            { key: 't-1b', messages: [saidWord('seed-1b')] },
          ],
          cursor: 'c0',
        },
      },
    });
    await painted();
    await painted();
    expect(drawn(), 'the pushed record seeded the reload').toContain('seed-1a');
    const asks = server.asks.filter((ask) => ask.kind === 'more').slice(asksBefore);
    expect(asks, 'the pushed record seeds the conversation and asks no page').toEqual([]);
    expect(places.of(key)?.givenUp, 'the given-up place is kept across the reload').toBe(true);
    places.forget(key);
  });

  it('cancels the failed-empty wake timer when a frame publishes during the wait', async () => {
    vi.useFakeTimers();
    const server = stub();
    const key = subjectKey({ session: ORCHESTRATOR });
    places.forget(key);
    try {
      server.seed(ORCHESTRATOR, {
        slot: ORCHESTRATOR,
        header: { session_id: 's-1' },
        conversation: {
          turns: [
            { key: 't-1a', messages: [saidWord('seed-1a')] },
            { key: 't-1b', messages: [saidWord('seed-1b')] },
          ],
          cursor: 'c0',
        },
      });

      clear();
      setMeasured(600, 300);
      places.keep(key, 's-1', { key: 't-old:u-old-row#0', into: 10 });
      draw({}, server);
      flushSync();
      await painted();
      await painted();
      expect(
        server.asks.filter((ask) => ask.kind === 'more').at(-1),
        'precondition: the restore asks older from the seed cursor',
      ).toMatchObject({ kind: 'more', conversation: ORCHESTRATOR, before: 'c0' });

      server.send({ kind: 'page', conversation: ORCHESTRATOR, turns: [], cursor: null });
      await painted();
      await painted();
      expect(places.of(key), 'the failed read keeps the place').toBeDefined();
      const timersBeforeFrame = vi.getTimerCount();

      // A frame publishes during the wait and re-runs the restore.
      server.send({
        kind: 'update',
        update: { service_status: { severity: 'warning', message: 'during wait' } },
      });
      await painted();
      expect(vi.getTimerCount(), 'the old wake timer was cancelled, not duplicated').toBe(
        timersBeforeFrame,
      );

      const asksBeforeWake = server.asks.filter((ask) => ask.kind === 'more').length;
      await vi.advanceTimersByTimeAsync(1_300);
      flushSync();
      expect(
        server.asks.filter((ask) => ask.kind === 'more'),
        'the budget give-up asks no retry',
      ).toHaveLength(asksBeforeWake);
      expect(places.of(key), 'the budget give-up keeps the place').toBeDefined();
    } finally {
      vi.useRealTimers();
      places.forget(key);
    }
  });
});
