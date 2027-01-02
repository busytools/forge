// @vitest-environment jsdom
// jsdom for the painted frame the fold's draws land on (requestAnimationFrame),
// which a stream frame's publish and its tests both wait for (#1670).
import { get } from 'svelte/store';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { MORE_TURNS, RELEASED_BEFORE_ANSWER, subjectKey } from '../protocol';
import { dropAsks, forgetAsk, forgetAsks, noteAsk } from '../ask-ledger';
import { pendingAsksFor } from '../ask-ledger.testing';
import { startPerfProbe, type PerfRecord } from '../perf';
import type { ClientMessage, SeatFrame, ServerMessage, SessionUpdate, Subject } from '../protocol';
import type { Connection, ConnectionStatus } from '../socket';
import type { SessionSlot } from '../wire/types';
import {
  Chat,
  Frames,
  HISTORY_WINDOW_BYTES,
  WALK_PAGES,
  beingWritten,
  floorWaiting,
  headMoved,
  inFlight,
  inPlayRow,
  type PageTurn,
  type Turn,
} from './conversation';
import { PRE_RESUME, PRE_RESUME_OPEN, RESUME, RESUME_KEY } from './testing/resume-2503';
import type { ToolLeaf } from './leaves';
import { echoes } from './echoes.svelte';
import { outputs } from './outputs.svelte';
import { refused, NOT_SENT } from '../refusals';
import { Stores } from '../stores';
import {
  JOURNAL_CAP,
  journalRefusal,
  journalUpdate,
  openJournal,
  takeJournal,
} from '../eviction-journal';
import { journalOverflows } from '../eviction-journal.testing';
import { conversationsFor, releaseConversation, trackShown } from './conversations';

// Every record the class publishes is frozen, so an in-place edit where a
// record should have been replaced throws here as well as in a mounted column.
vi.mock('./conversation', async (importOriginal) => {
  const { frozenConversation } = await import('./testing/frozen');
  return frozenConversation(await importOriginal<typeof import('./conversation')>());
});
import { fold } from './units';

const ORCHESTRATOR: SessionSlot = { org: 'Busytools', project: 'forge', label: 'orchestrator' };

/** A perf probe a case started, stopped after it so no sink leaks onward. */
let probe: ReturnType<typeof startPerfProbe> = null;

/**
 * The perf probe with a sink this case reads.
 *
 * **The chat records are the only witness of a walk's step and stop**, so a
 * case that asserts them starts the module's one probe with a sink of its
 * own; the afterEach below stops it, whether the case passed or threw.
 */
function capturePerf(): PerfRecord[] {
  const records: PerfRecord[] = [];
  probe = startPerfProbe({ sink: (batch) => records.push(...batch) });
  if (probe === null) throw new Error('the perf probe refused to start');
  return records;
}

/**
 * A conversation at the first step of a history walk: a held tail, and a
 * newest page that does not reach it. The walk's first ask is outstanding
 * when this returns, so a caller can end the walk before an answer lands.
 */
function walkStarted(): {
  server: ReturnType<typeof fakeConnection>;
  chat: Chat;
  stop: () => void;
} {
  const { server, chat, stop } = startedChat();
  server.send(page([turn('tail', 'the tail')], null));
  expect(chat.refresh(), 'the newest page is asked again').toBe(true);
  server.send(page([turn('n1', 'a new turn'), turn('n2', 'and another')], 'c0'));
  return { server, chat, stop };
}

// A test that fails part-way through a fake-timer case would otherwise leave
// every later case in this file on fake time, and a probe left running would
// hand its sink every later case's records.
afterEach(() => {
  vi.useRealTimers();
  probe?.stop();
  probe = null;
});

/**
 * One turn as a page carries it.
 *
 * Each message carries a `uuid`, which is what the wire sends and what this
 * client names a turn the fold could not name by.
 */
const turn = (key: string | null, ...texts: string[]): PageTurn => ({
  key,
  messages: texts.map((text) => ({
    type: 'user',
    uuid: `u-${text}`,
    message: { role: 'user', content: [{ type: 'text', text }] },
  })),
});

/** Turns `from` through `to`, oldest first, each keyed by its number. */
const turnRange = (from: number, to: number): PageTurn[] =>
  Array.from({ length: to - from + 1 }, (_, at) => turn(`t${from + at}`, `words ${from + at}`));

/** One page row whose frames carry stamps, which is what the age guard reads. */
const rowAt = (key: string, text: string, when: string): PageTurn => ({
  key,
  messages: turn(key, text).messages.map((message) => stamped(message, when)),
});

/** Turns `from` through `to`, oldest first, stamped one second apart. */
const stampedRange = (from: number, to: number): PageTurn[] =>
  Array.from({ length: to - from + 1 }, (_, at) => {
    const nth = from + at;
    return rowAt(`t${nth}`, `words ${nth}`, `2026-01-01T00:00:${String(nth).padStart(2, '0')}Z`);
  });

/** One assistant message carrying prose. */
const said = (text: string): unknown => ({
  type: 'assistant',
  uuid: `a-${text}`,
  message: {
    id: `m-${text}`,
    role: 'assistant',
    model: 'claude-opus-5',
    content: [{ type: 'text', text }],
  },
});

/**
 * A frame carrying the CLI's own clock.
 *
 * Which of two turns is newer is read off these stamps, so a test about a turn
 * a page has or has not run past has to carry them.
 */
const stamped = (message: unknown, at: string): unknown => ({
  ...(message as object),
  timestamp: at,
});

/** The frame a turn ends on, which is what tells a page's copy of it settled. */
const ended = (): unknown => endedAs('r-1');

/** `ended` under an id of its own, for two turns in one conversation. */
const endedAs = (uuid: string): unknown => ({
  type: 'result',
  uuid,
  subtype: 'success',
  is_error: false,
});

/**
 * One turn carrying a fired prompt, with the block on the row itself - the
 * shape the read serves: the dispatch's pairing was attached to the row the
 * transcript replayed.
 */
const cronTurn = (uuid: string, text: string): PageTurn => ({
  key: 't1',
  messages: [
    {
      type: 'user',
      uuid,
      cron: { cron_id: 'c1', description: 'Morning summary' },
      message: { role: 'user', content: [{ type: 'text', text }] },
    },
  ],
});

/** A page of whole turns, as the server answers `more`. */
const page = (turns: PageTurn[], cursor: string | null): ServerMessage => ({
  kind: 'page',
  conversation: ORCHESTRATOR,
  turns,
  cursor,
});

/** A turn-end delta, as the server pushes it after a turn-end update. */
const settledTurns = (
  turns: PageTurn[],
  slot: SessionSlot = ORCHESTRATOR,
  reread = false,
): ServerMessage => ({
  kind: 'settled_turns',
  slot,
  turns,
  seq: 1,
  reread,
});

/** A turn-end delta whose rows the server could not build. */
const rereadFrame = (slot: SessionSlot = ORCHESTRATOR): ServerMessage => ({
  kind: 'settled_turns',
  slot,
  turns: [],
  seq: 1,
  reread: true,
});

/**
 * The session record a subscribe is answered with, carrying `turns`.
 *
 * That snapshot IS the newest page a switch needs (#2420), so a test that
 * opens a conversation the way a switch does sends this rather than a page.
 */
const record = (
  turns: PageTurn[],
  cursor: string | null = null,
  handoff: unknown = null,
): ServerMessage => ({
  kind: 'snapshot',
  subject: { session: ORCHESTRATOR },
  ask: 0,
  data: {
    header: {},
    conversation: { turns, cursor, compaction_count: 0, handoff },
  },
});

/**
 * The pushed record: the server's current full record, carrying no ask.
 */
const pushedOf = (record: ServerMessage): ServerMessage => {
  if (record.kind !== 'snapshot') throw new Error('a record is a snapshot');
  return {
    kind: 'snapshot',
    subject: record.subject,
    ...(record.version === undefined ? {} : { version: record.version }),
    push: 'replacement',
    data: record.data,
  };
};

/** A pushed record carrying the seat's own page. */
const catchUp = (turns: PageTurn[], cursor: string | null = null): ServerMessage =>
  pushedOf(record(turns, cursor));

/** A pushed record naming the occupant its header carries. */
const catchUpOf = (
  session: string,
  turns: PageTurn[],
  cursor: string | null = null,
  running = false,
): ServerMessage => pushedOf(recordOf(session, turns, cursor, running));

/** The same answer, for the occupant its header names. */
const recordOf = (
  session: string,
  turns: PageTurn[],
  cursor: string | null = null,
  running = false,
  seq?: number,
): ServerMessage => ({
  kind: 'snapshot',
  subject: { session: ORCHESTRATOR },
  ask: 0,
  data: {
    header: {
      session_id: session,
      turn_in_flight: running,
      ...(seq === undefined ? {} : { seq }),
    },
    conversation: { turns, cursor, compaction_count: 0, handoff: null },
  },
});

/** One handoff record, as the wire carries it: the swap signal, drawn nowhere. */
const handoffRecord = (from: string, to: string): unknown => ({
  slot: ORCHESTRATOR,
  from,
  to,
  reason: 'fill',
  fill_percent: 85,
  total_tokens: 850_000,
  max_tokens: 1_000_000,
  compaction_count: 0,
  at_percent: 85,
  brief: {
    ground_truth: [{ label: 'seat', lines: ['Busytools/forge/orchestrator'] }],
    judgment: [{ label: 'Next', lines: ['the client row'] }],
  },
  transcript_path: '/tmp/old.jsonl',
  at: '2026-10-24T08:00:00Z',
});

/** One live hook frame, as the stream sends a run's lifecycle. */
const hook = (id: string, subtype: string): unknown => ({
  type: 'system',
  subtype,
  hook_id: id,
  hook_name: 'SessionStart:startup',
  hook_event: 'SessionStart',
  uuid: `${id}-${subtype}`,
  ...(subtype === 'hook_response'
    ? { output: `out ${id}`, stdout: `out ${id}`, stderr: '', exit_code: 0, outcome: 'success' }
    : {}),
});

/**
 * The read's copy of one run: a `hook_response` under ids of its own.
 *
 * **The ids are the point.** The CLI stamps the attachment row a uuid, the run
 * a live `hook_id` and the live frame another uuid - three for one run - so a
 * copy that reused the live ids would pair where the real read never does.
 * `transcript` marks it as the read's.
 */
const hookCopy = (row: string, name = 'SessionStart:startup'): unknown => ({
  type: 'system',
  subtype: 'hook_response',
  hook_id: row,
  uuid: row,
  hook_name: name,
  hook_event: 'SessionStart',
  output: `out ${row}`,
  stdout: `out ${row}`,
  stderr: '',
  exit_code: 0,
  outcome: 'success',
  transcript: true,
});

/** Each frame the held turns carry, named by its id (a hook by its run). */
const names = (chat: Chat): string[] =>
  get(chat.value).turns.flatMap((held) =>
    held.messages.map((message) => {
      const frame = message as { uuid?: string; subtype?: string; hook_id?: string };
      return frame.hook_id !== undefined
        ? `${frame.hook_id}:${frame.subtype ?? ''}`
        : (frame.uuid ?? '?');
    }),
  );

/** The reader's prompt, as either carrier sends it. */
const promptRow = (text: string): unknown => ({
  type: 'user',
  uuid: `u-${text}`,
  message: { role: 'user', content: [{ type: 'text', text }] },
});

/** One `system` frame: the thinking-token counter, which draws nothing. */
const counted = (tokens: number): unknown => ({
  type: 'system',
  subtype: 'thinking_tokens',
  estimated_tokens: tokens,
  estimated_tokens_delta: tokens,
  uuid: `thinking-${tokens}`,
});

/** A wire stamp, at `at` microseconds past the same second. */
const stampOf = (at: number): string => `2026-10-24T09:00:00.${String(at).padStart(6, '0')}Z`;

/**
 * A counter under its own clock.
 *
 * A folded run's stamp range is what keeps older held counters out (or in,
 * when the page opened on a suffix) and lets newer ones through, so a test
 * about the merge needs the clocks.
 */
const clocked = (at: number, tokens: number): unknown => ({
  type: 'system',
  subtype: 'thinking_tokens',
  estimated_tokens: tokens,
  estimated_tokens_delta: tokens,
  uuid: `thinking-${at}`,
  timestamp: stampOf(at),
});

/**
 * One page's folded run: the counters it covers, from `from` through
 * `through`, and their summed growth.
 */
const folded = (from: number, through: number, tokens: number): unknown => ({
  type: 'system',
  subtype: 'thinking_tokens',
  estimated_tokens: tokens,
  estimated_tokens_delta: tokens,
  uuid: `thinking-${through}`,
  timestamp: stampOf(through),
  folded_from: stampOf(from),
  folded_frames: through - from + 1,
});

/** The running figure the first held turn folds to. */
const figure = (chat: Chat): number | null => {
  const held = get(chat.value).turns[0];
  if (held === undefined) return null;
  const report = fold(held.messages, null, true, false).find((unit) => unit.kind === 'report');
  return report?.info.thinking_tokens ?? null;
};

/**
 * Every held turn's running figure, in drawing order.
 *
 * A landing that fails to pair a row draws the same exchange twice, and the
 * first turn's figure alone cannot see it.
 */
const totals = (chat: Chat): Array<number | null> =>
  get(chat.value).turns.map((held) => {
    const report = fold(held.messages, null, true, false).find((unit) => unit.kind === 'report');
    return report?.info.thinking_tokens ?? null;
  });

/** Another `system` subtype, which the fold draws nothing for either. */
const progressed = (): unknown => ({
  type: 'system',
  subtype: 'task_progress',
  task_id: 'task-1',
  uuid: 'progress-1',
});

/** A `system` frame that draws nothing, under an id of its own. */
const blank = (id: string): unknown => ({ type: 'system', subtype: 'init', uuid: id });

/** A `user` frame carrying only a tool result, which the fold draws nothing for. */
const result = (id: string): unknown => ({
  type: 'user',
  message: { role: 'user', content: [{ type: 'tool_result', tool_use_id: id, content: 'ok' }] },
});

/** An `assistant` frame whose only call is a monitor, the call the fold draws. */
const monitoring = (): unknown => ({
  type: 'assistant',
  message: {
    role: 'assistant',
    model: 'claude-opus-5',
    content: [{ type: 'tool_use', id: 'mon-1', name: 'Monitor', input: {} }],
  },
});

/** A forge call frame: the despawn whose result is the record below. */
const despawn = (id: string): unknown => ({
  type: 'assistant',
  uuid: 'a-despawn',
  message: {
    role: 'assistant',
    model: 'claude-opus-5',
    content: [
      {
        type: 'tool_use',
        id,
        name: 'agents__despawn',
        input: { label: 'residue-cut' },
      },
    ],
  },
});

/** The success its call came back with, warning and all. */
const answered = (id: string): unknown => ({
  type: 'user',
  uuid: 'u-answered',
  message: {
    role: 'user',
    content: [
      {
        type: 'tool_result',
        tool_use_id: id,
        content: [
          {
            type: 'text',
            text: '{\n  "status": "despawned",\n  "branch_cleanup_warning": "branch \'worktree-residue-cut\' kept: 10 commits reachable from no other ref."\n}',
          },
        ],
      },
    ],
  },
});

/** A frame that draws: a peer message delivered while a call is out. */
const delivered = (text: string): unknown => ({
  type: 'user',
  uuid: `c-${text}`,
  message: { role: 'user', content: [{ type: 'text', text }] },
});

/** The assistant frame that asks a question: it draws nothing until answered. */
const asking = (id: string): unknown => ({
  type: 'assistant',
  uuid: `a-${id}`,
  message: {
    role: 'assistant',
    model: 'claude-opus-5',
    content: [
      {
        type: 'tool_use',
        id,
        name: 'AskUserQuestion',
        input: { questions: [{ question: 'Which one?', options: [{ label: 'a' }] }] },
      },
    ],
  },
});

/** The answer to `asking`, as the CLI hands it back with the record the card reads. */
const chose = (id: string): unknown => ({
  type: 'user',
  uuid: `u-${id}-answer`,
  message: {
    role: 'user',
    content: [{ type: 'tool_result', tool_use_id: id, content: 'answered' }],
  },
  tool_use_result: { answers: { 'Which one?': 'a' } },
});

/** Every answered card the conversation holds, and the turn it drew in. */
const answeredCards = (chat: Chat): Array<{ at: number; asked: unknown }> =>
  get(chat.value).turns.flatMap((held, at) =>
    fold(held.messages).flatMap((unit) =>
      unit.kind === 'question' ? [{ at, asked: unit.asked }] : [],
    ),
  );

/** A dispatched agent's frame, whose words belong to the SUBAGENTS surface. */
const dispatched = (): unknown => ({
  type: 'assistant',
  parent_tool_use_id: 'call-9',
  message: {
    role: 'assistant',
    model: 'claude-opus-5',
    content: [{ type: 'text', text: 'from a sub-agent' }],
  },
});

/**
 * A turn whose frames all belong to a sub-agent, plus a silent lifecycle
 * tick: the fold draws no rows for it, but a page still carries the turn.
 */
const zeroRowTurn = (): unknown[] => [
  dispatched(),
  {
    type: 'system',
    subtype: 'thinking_tokens',
    uuid: 'th-zero',
    estimated_tokens_delta: 12,
    session_id: 's',
  },
];

/** A compaction boundary, which the CLI persists to the transcript too. */
const boundary = (): unknown => ({
  type: 'system',
  subtype: 'compact_boundary',
  uuid: 'compact-1',
  compact_metadata: { trigger: 'auto', pre_tokens: 10, post_tokens: 2 },
});

/** One hook run, which no page copy of a turn carries. */
const hookRun = (): unknown => ({
  type: 'system',
  subtype: 'hook_started',
  hook_id: 'hook-1',
  hook_name: 'PreToolUse',
  uuid: 'hook-1-uuid',
});

/**
 * A forged row with NO id: the arm a frame without one still reconciles
 * through.
 *
 * The live forge now stamps every forged prompt row with the prompt's uuid,
 * so a turn opened by one reconciles by id - but the prose arm is what a
 * frame carrying neither id nor match must still fall back to, and this
 * helper is that frame.
 */
const forged = (text: string): unknown => ({
  type: 'user',
  message: { role: 'user', content: [{ type: 'text', text }] },
});

/** The same words as the CLI persisted them, carrying the id the CLI minted. */
const minted = (text: string): unknown => ({
  type: 'user',
  uuid: `c-${text}`,
  message: { role: 'user', content: [{ type: 'text', text }] },
});

/**
 * A `user` frame carrying the reader's own words.
 *
 * Its id is derived from the text the way the `turn` helper's is, so a frame
 * and the page row carrying the same words are the same frame.
 */
const typed = (text: string): unknown => ({
  type: 'user',
  uuid: `u-${text}`,
  message: { role: 'user', content: [{ type: 'text', text }] },
});

/**
 * A connection a test drives by hand.
 *
 * The real one is `socket.ts`, whose own tests cover the wire. What the chat
 * needs from it is three things - what it asked for, the frames it was sent,
 * and the store it subscribed to - so that is what this answers with.
 */
function fakeConnection(
  store?: () =>
    { snapshot: () => unknown; dropped: () => number; updates: () => unknown[] } | undefined,
) {
  const asks: ClientMessage[] = [];
  const failedAsks: ClientMessage[] = [];
  const listeners = new Set<(message: ServerMessage) => void>();
  const statuses = new Set<(status: ConnectionStatus) => void>();
  const updates: SessionUpdate[] = [];
  const held = new Set<string>();
  let refuse = false;

  const ask = (conversation: SessionSlot, before: string | null, turns: number): boolean => {
    if (refuse) return false;
    asks.push({ kind: 'more', conversation, before, turns });
    return true;
  };

  const connection = {
    subscribe: (what: Subject) => {
      held.add(subjectKey(what));
      return { state: () => ({ kind: 'loading' }) };
    },
    unsubscribe: (what: Subject) => {
      held.delete(subjectKey(what));
    },
    holds: (what: Subject) => held.has(subjectKey(what)),
    release: (what: Subject) => {
      held.delete(subjectKey(what));
    },
    refresh: () => undefined,
    dispatch: () => null,
    more: ask,
    onMessage: (fn: (message: ServerMessage) => void) => {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
    onStatus: (fn: (status: ConnectionStatus) => void) => {
      statuses.add(fn);
      return () => statuses.delete(fn);
    },
    store: store ?? (() => undefined),
    settings: () => null,
    status: () => 'open' as const,
    close: () => undefined,
  } as unknown as Connection;

  return {
    connection,
    asks,
    /** The `more` asks alone, which is what every test here reads. */
    more: () => asks.filter((ask) => ask.kind === 'more'),
    /** The `more` asks the socket refused, which `more()` does not record. */
    failed: () => failedAsks.filter((ask) => ask.kind === 'more'),
    send(message: ServerMessage): void {
      for (const fn of listeners) fn(message);
    },
    /** One session update for this seat, as the socket delivers it. */
    update(update: SessionUpdate): void {
      updates.push(update);
      this.send({ kind: 'update', update });
    },
    /** The connection's own life, which the column watches for a reconnect. */
    reach(status: ConnectionStatus): void {
      for (const fn of statuses) fn(status);
    },
    /** Every further ask fails at the socket, as one on a closing link does. */
    refuseAsks(): void {
      refuse = true;
    },
    /** The socket answers asks again. */
    allowAsks(): void {
      refuse = false;
    },
    /** One ask fails at the socket, then asks succeed again. */
    failNextAsk(): void {
      const previous = (connection as unknown as { more: typeof ask }).more;
      (connection as unknown as { more: typeof ask }).more = (
        conversation: SessionSlot,
        before: string | null,
        turns: number,
      ) => {
        failedAsks.push({ kind: 'more', conversation, before, turns });
        (connection as unknown as { more: typeof ask }).more = previous;
        return false;
      };
    },
    /** A refusal, which is the answer a page is not. */
    refuse(what: string, why: string, seat?: SessionSlot | null, subject?: Subject): void {
      this.send({
        kind: 'error',
        what,
        why,
        ...(seat === undefined ? {} : { seat }),
        ...(subject === undefined ? {} : { subject }),
      });
    },
  };
}

/**
 * A conversation a test drives by hand, started: its connection, the Chat,
 * and the stop that tears the two apart.
 */
function startedChat(
  server: ReturnType<typeof fakeConnection> = fakeConnection(),
  evicted = false,
): { server: ReturnType<typeof fakeConnection>; chat: Chat; stop: () => void } {
  const chat = new Chat(server.connection, ORCHESTRATOR, evicted);
  const stop = chat.start();
  return { server, chat, stop };
}

/** The start of a cut case: two empty answers, then a newest-page ask. */
function primeCut(
  server: ReturnType<typeof fakeConnection>,
  chat: Chat,
  what = 'the newest page is asked again',
): void {
  server.send(page([], 'c0'));
  server.send(page([], 'c0'));
  expect(chat.refresh(), what).toBe(true);
}

/** A turn's text padded to `mb` megabytes, for window tests. */
const big = (name: string, mb = 3): string => `${name} ${'x'.repeat(Math.floor(mb * (1 << 20)))}`;

/** A notice turn for a walk, named by its number. */
const noticeTurn = (key: string, at: number): PageTurn => ({
  key,
  messages: [{ type: 'system', subtype: 'forge_notice', severity: 'info', text: `notice ${at}` }],
});

/** A notice turn carrying `text`. */
const noticeOf = (key: string, text: string): PageTurn => ({
  key,
  messages: [{ type: 'system', subtype: 'forge_notice', severity: 'info', text }],
});

/** A page row of `size` characters, stamped at `when`. */
const stampedRow = (key: string, size: number, when: string): PageTurn => ({
  key,
  messages: [
    {
      type: 'user',
      uuid: `u-${key}`,
      timestamp: when,
      message: { role: 'user', content: [{ type: 'text', text: `${key} ${'x'.repeat(size)}` }] },
    },
  ],
});

/** A seeded store callback whose answer a case can read as refused or still loading. */
function seededStore(data: unknown, state: 'ready' | 'refused' | 'loading' = 'ready') {
  return () => ({
    snapshot: () => (state === 'ready' ? data : null),
    dropped: () => 0,
    compacted: () => false,
    updates: () => [],
    state: () => ({ kind: state }),
  });
}

/** The successor brief frame a swap hands the new chat, stamped at the swap. */
const handoffBrief = (): unknown => ({
  type: 'user',
  uuid: 'forge_nudge_510_05f79150',
  timestamp: '2026-12-23T05:54:10.079Z',
  message: {
    role: 'user',
    content: [{ type: 'text', text: 'HANDOFF - old -> new\n\nPART 1: GROUND TRUTH' }],
  },
});

/** The successor brief frame the 25 Dec transcript recorded, stamped at the swap. */
const handoffBriefFrame = (): unknown => ({
  type: 'user',
  uuid: 'forge_nudge_handoff_701_90169579',
  timestamp: '2026-12-25T07:26:19.503Z',
  message: {
    role: 'user',
    content: [{ type: 'text', text: 'HANDOFF - eab88816 -> fab4799b\n\nPART 1: GROUND TRUTH' }],
  },
});

/** The successor brief as the one turn an evicted-return seed carries. */
const handoffBriefTurn = (): PageTurn => ({ key: null, messages: [handoffBrief()] });

/**
 * An evicted return seeded with `turns` and any `tail` frames replayed over
 * the seed's store, started and shown (the caller hides it if it asks its
 * pages itself). The store reports production's compacted state by default
 * (`compacted: true`), so a `tail` replays only when a case passes
 * `compacted: false`; a dropped tail never replays.
 */
function evictedReturn(
  turns: PageTurn[],
  options: { tail?: SessionUpdate[]; inFlight?: boolean; compacted?: boolean } = {},
): { server: ReturnType<typeof fakeConnection>; chat: Chat; stop: () => void } {
  const pushedData = {
    header: { session_id: 'new-id', seq: 1, turn_in_flight: options.inFlight ?? true },
    conversation: {
      turns,
      cursor: null,
      compaction_count: 0,
    },
  };
  const store = () => ({
    snapshot: () => pushedData,
    dropped: () => 0,
    compacted: () => options.compacted ?? true,
    updates: () => options.tail ?? [],
    state: () => ({ kind: 'ready' as const }),
  });
  const server = fakeConnection(store);
  const { chat, stop } = startedChat(server, true);
  return { server, chat, stop };
}

/** The two tail variants an evicted-return seed is driven under. */
const EVICTED_RETURN_VARIANTS: ReadonlyArray<readonly [string, SessionUpdate[], boolean]> = [
  [
    'with the result edge replayed',
    [
      {
        chat_appended: {
          key: ORCHESTRATOR,
          msg: stamped(endedAs('r-t11'), '2026-12-23T06:15:49.508Z'),
        },
      },
    ],
    false,
  ],
  ['with the brief left running', [], true],
];

/** The seeded brief after its tail replays: running, or settled by the result. */
function expectEvictedSeed(chat: Chat, name: string, running: boolean): void {
  const seeded = get(chat.value).turns[0];
  if (running) {
    expect(seeded?.running, `${name}: the seed is still running`).toBe(true);
    expect(
      seeded?.messages.some((message) => (message as { type?: string }).type === 'result'),
      `${name}: the running seed carries no result frame`,
    ).toBe(false);
  } else {
    expect(seeded?.messages, `${name}: the seed carries the replayed result`).toHaveLength(2);
    expect(
      seeded?.messages.filter((message) => (message as { type?: string }).type === 'result'),
      `${name}: one result frame`,
    ).toHaveLength(1);
    expect(seeded?.running, `${name}: the settled seed is not running`).not.toBe(true);
  }
}

/** The core's own turn for words nobody typed, carrying the prompt's id. */
const forgedUnder = (text: string, id: string): unknown => ({
  type: 'user',
  uuid: id,
  message: { role: 'user', content: [{ type: 'text', text }] },
});

const words = (chat: Chat): string => JSON.stringify(get(chat.value).turns);

/** How many newest-page reads (`before: null`) the connection has been asked for. */
const newestReads = (server: ReturnType<typeof fakeConnection>): number =>
  server.more().filter((ask) => (ask as { before?: string | null }).before === null).length;

/** A conversation's rows as key and messages alone, for delta/page parity. */
const rowShape = (held: {
  turns: Array<{ key: string; messages: unknown[] }>;
}): Array<{ key: string; messages: unknown[] }> =>
  held.turns.map((turn) => ({ key: turn.key, messages: turn.messages }));

/**
 * A crossing base: the seat hidden (so catch-ups arm no walk of their own),
 * a held snapshot, and the catch-up that supersedes the ask in flight.
 */
function crossingBase(
  held: PageTurn[],
  heldCursor: string,
  ask: 'older' | 'newest',
  catchUpTurns: PageTurn[],
  catchUpCursor: string,
  beforeCatchUp?: (chat: Chat) => void,
): { server: ReturnType<typeof fakeConnection>; chat: Chat; stop: () => void } {
  const { server, chat, stop } = startedChat();
  chat.leaving();
  server.send(record(held, heldCursor));
  expect(
    ask === 'newest' ? chat.refresh() : chat.older(),
    ask === 'newest'
      ? 'precondition: a newest ask goes out'
      : `precondition: an older ask goes out for ${heldCursor}`,
  ).toBe(true);
  beforeCatchUp?.(chat);
  server.send(catchUp(catchUpTurns, catchUpCursor));
  return { server, chat, stop };
}

describe('the conversation the chat draws', () => {
  /**
   * A seat the reader has left still FOLDS while its conversation is held.
   *
   * **The state is lossless for every held seat; whether one is shown gates
   * only the draw** (the maintainer, 2026-10-09). The frames arrive for every
   * visited seat through the home feed anyway - dropping them here made the
   * state the place a conversation was lost, because the return's reads
   * cannot restore what the bounded window has itself already dropped. The
   * column keeps a left seat's value without drawing it. An evicted seat
   * folds nothing and is restored by its newest-page read.
   */
  it('folds while unshown - the draw is what waits, never the state', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'kept')], null));

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('while shown') } });

    chat.leaving();
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('while away') } });
    expect(
      JSON.stringify(get(chat.value).turns),
      'a frame for an unshown seat folds into the state',
    ).toContain('while away');

    chat.showing();
    expect(words(chat), 'and the return draws it').toContain('while away');
    stop();
  });

  /**
   * **A reloaded cron row carries its block, and the chat holds it as the
   * read served it.** The record and every page bring the row with its
   * schedule attached - the client keeps no pairing of its own - so a column
   * that mounts later draws the row the live delivery drew (#3001).
   */
  it('holds a reloaded cron row with the block its read carried', () => {
    const server = fakeConnection(() => ({
      snapshot: () => ({
        conversation: {
          turns: [cronTurn('p-held', 'overnight CI')],
          cursor: null,
          handoff: null,
        },
      }),
      dropped: () => 0,
      compacted: () => false,
      updates: () => [],
    }));
    const { chat, stop } = startedChat(server);
    const held = words(chat);
    expect(held, 'the held record carries the block on its row').toContain('"cron"');
    expect(held, 'with the schedule the dispatch recorded').toContain('Morning summary');
    stop();
  });

  /**
   * **A store-seeded newest page over the window is cut and re-fetched.** The
   * seed is the record's own page, so it is the newest page here and its floor
   * bounds what a trim may cut; the cut's re-fetch is the page itself, asked
   * with no cursor.
   */
  it('cuts a store-seeded newest page that is over the window', () => {
    const server = fakeConnection(() => ({
      snapshot: () => ({
        conversation: {
          turns: [turn('t1', big('t1')), turn('t2', big('t2')), turn('t3', big('t3'))],
          cursor: 'c-seed',
          handoff: null,
        },
      }),
      dropped: () => 0,
      compacted: () => false,
      updates: () => [],
    }));
    const { chat, stop } = startedChat(server);
    chat.trim();
    expect(chat.older(), 'the cut is re-fetched whole').toBe(true);
    expect(server.more().at(-1)?.before, 'by the newest page itself').toBe(null);
    stop();
  });

  /**
   * **A seat nobody is drawing asks for no pages** (row 193d9eac). Its
   * landing cannot show what a page brings, and on a trimmed seat the walk
   * pays the cut with the whole newest page - ~1 MB re-encoded and parsed,
   * three times in 35 s on the measured seat. The gate is the seat's own:
   * once shown, the walk arms and asks as it always did.
   */
  it('walks no page on a seat nobody is drawing, and walks again when shown', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('tail', 'the tail')], null));
    expect(chat.refresh(), 'the newest page is asked again').toBe(true);
    // The reader leaves with that ask in flight; its answer is the landing
    // that used to arm the walk. The refresh's own ask is already on the
    // list, so the landing's page ask is what the count must not grow by.
    const asked = server.more().length;
    chat.leaving();
    server.send(page([turn('n1', 'a new turn'), turn('n2', 'and another')], 'c0'));
    expect(server.more().length, 'an unshown seat walked a page').toBe(asked);

    // Shown, the same landing arms the walk and asks from its own cursor.
    chat.showing();
    expect(chat.refresh(), 'the shown seat is read again').toBe(true);
    server.send(page([turn('n3', 'another')], 'c1'));
    expect(server.more().at(-1)?.before, 'the shown seat walks from its page cursor').toBe('c1');
    expect(server.more().length, 'and asks exactly one page').toBe(asked + 2);

    // **A walk armed when the page goes closes with it** (row 193d9eac): its
    // answer lands on a hidden seat and asks nothing further.
    const walked = server.more().length;
    chat.leaving();
    server.send(page([turn('n4', 'still coming')], 'c2'));
    expect(server.more().length, 'a walk armed when the seat went stepped on hidden').toBe(walked);
    stop();
  });

  /**
   * **An unshown seat's first landing pulls nothing either** (row 193d9eac):
   * the fresh fill is the reader's, and its page is the domino that arms the
   * walk on a seat nobody draws. The shown fill stays pinned by the fresh-open
   * test; this pins the gate.
   */
  it('does not fill a fresh landing on a seat nobody is drawing', () => {
    const server = fakeConnection(() => ({
      snapshot: () => ({
        conversation: { turns: [turn('tail', 'the tail')], cursor: 'c-seed', handoff: null },
      }),
      dropped: () => 0,
      compacted: () => false,
      updates: () => [],
    }));
    const chat = new Chat(server.connection, ORCHESTRATOR);
    chat.leaving();
    const stop = chat.start();
    expect(server.more(), 'an unshown fresh open pulled a page').toEqual([]);
    stop();
  });

  /**
   * **A hidden trim's cut asks nothing, and is not stranded** (row 193d9eac):
   * paying it is the whole newest page, ~1 MB re-encoded and parsed for rows
   * nobody draws, so it waits - and survives - until the column's retry can
   * pay it on return. (A newest-page answer landing after a standing cut is
   * the pay itself, by `paysCut`, so this drives the hidden spell instead.)
   */
  it("holds a hidden trim's cut for the return, and pays it then", () => {
    const server = fakeConnection(() => ({
      snapshot: () => ({
        conversation: {
          turns: [turn('t1', big('t1')), turn('t2', big('t2')), turn('t3', big('t3'))],
          cursor: 'c-seed',
          handoff: null,
        },
      }),
      dropped: () => 0,
      compacted: () => false,
      updates: () => [],
    }));
    const { chat, stop } = startedChat(server);
    const asked = server.more().length;
    // Leaving trims an over-window page: the cut stands armed, and asks
    // nothing while nobody draws.
    chat.leaving();
    expect(server.more().length, 'a hidden trim asked for a page').toBe(asked);

    chat.showing();
    expect(chat.retryCut(), 'the cut is still payable on return').toBe(true);
    expect(server.more().at(-1)?.before, 'by the newest page itself').toBe(null);
    stop();
  });

  /**
   * **Only the conversation's own frames replay from the store's tail.** A
   * held queue or roster frame is not conversation; folding one would arm the
   * follow off words nobody just sent.
   */
  it('replays only conversation frames from the store tail', () => {
    const late = 'said after the record';
    const server = fakeConnection(() => ({
      snapshot: () => ({
        conversation: {
          turns: [turn('t1', 'one'), turn('t2', 'two')],
          cursor: null,
          handoff: null,
        },
      }),
      dropped: () => 0,
      compacted: () => false,
      updates: () => [
        { chat_appended: { key: ORCHESTRATOR, msg: said(late) } },
        {
          prompt_queued: {
            key: ORCHESTRATOR,
            uuid: 'queued-1',
            text: 'a queued prompt',
            source: 'you',
          },
        },
        { connected: { key: ORCHESTRATOR } },
      ],
    }));
    const { chat, stop } = startedChat(server);
    const held = get(chat.value);

    expect(JSON.stringify(held.turns), 'the conversation frame replays').toContain(late);
    expect(held.send_armed, 'the queue frame did not arm the follow').toBe(false);
    stop();
  });

  /**
   * **A held send is not the reader's own any more.** The frame was written
   * before this column existed, so drawing it must not carry a reader back to
   * the foot - the same frame delivered live is the control that arms it.
   */
  it('does not arm the follow from a held send, and does from a live one', () => {
    const heldSend = {
      chat_appended: {
        key: ORCHESTRATOR,
        source: 'you',
        msg: {
          type: 'user',
          uuid: 'held-send',
          message: { role: 'user', content: [{ type: 'text', text: 'my own held words' }] },
        },
      },
    };
    const server = fakeConnection(() => ({
      snapshot: () => ({
        conversation: {
          turns: [turn('t1', 'one'), turn('t2', 'two')],
          cursor: null,
          handoff: null,
        },
      }),
      dropped: () => 0,
      compacted: () => false,
      updates: () => [heldSend],
    }));
    const { chat, stop } = startedChat(server);

    expect(get(chat.value).send_armed, 'a held send does not arm the follow').toBe(false);

    // The control: the same kind of frame arriving live, under the prompt id
    // this client minted (and remembered, as every send does), is the
    // reader's own send. (The id is what says so; `source: 'you'` alone is
    // every client.)
    echoes.remember(subjectKey({ session: ORCHESTRATOR }), 'live-send');
    echoes.post(
      subjectKey({ session: ORCHESTRATOR }),
      'live-send',
      'said now',
      false,
      echoes.mint(),
    );
    server.update({
      chat_appended: {
        key: ORCHESTRATOR,
        source: 'you',
        msg: {
          type: 'user',
          uuid: 'live-send',
          message: { role: 'user', content: [{ type: 'text', text: 'said now' }] },
        },
      },
    });
    expect(get(chat.value).send_armed, 'a live send arms the follow').toBe(true);
    stop();
  });

  /**
   * **A page's folded run is the copy of every counter it covers.** The page
   * serves a turn's storm as one frame carrying the summed growth, so the raw
   * counters a held row still has are frames that page already accounts for -
   * and a merge that kept them beside the page's total would draw the sum
   * twice. The page's copy replaces them, exactly as it replaces a raw
   * counter it names.
   */
  it('a page whose counters are folded replaces the raw run it covers', () => {
    const { server, chat, stop } = startedChat();
    server.send(
      page(
        [
          {
            key: 't1',
            messages: [
              promptRow('work'),
              clocked(0, 10),
              clocked(1, 10),
              clocked(2, 10),
              clocked(3, 10),
              clocked(4, 10),
            ],
          },
        ],
        'above',
      ),
    );
    expect(figure(chat), 'the raw page sums its counters').toBe(50);

    // The reconnect's page, cut two counters later than what the client saw:
    // the run arrives as one frame whose range covers the raw copy held.
    server.send(page([{ key: 't1', messages: [promptRow('work'), folded(0, 7, 80)] }], 'above'));

    expect(names(chat), 'the page copy replaced the raw run it covers').toEqual([
      'u-work',
      'thinking-7',
    ]);
    expect(figure(chat), 'and the total is counted once, not once per copy').toBe(80);
    stop();
  });

  /**
   * **The stamp is the boundary.** A page read while the turn was still
   * moving carries a folded run that stops short of the counters the client
   * has since seen: those are newer than the cut, so the page does not cover
   * them and they still move the figure. The covered ones are dropped, the
   * newer ones stay, and the total is the page's plus the newer growth -
   * never the page's total plus a run it already counts.
   */
  it('a counter newer than the page cut still moves the figure', () => {
    const { server, chat, stop } = startedChat();
    // The first read saw the run through counter 4; 5-7 were missed while the
    // socket was down, and 8-9 arrived after the reconnect.
    server.send(page([{ key: 't1', messages: [promptRow('work'), folded(0, 4, 40)] }], 'above'));
    for (const at of [8, 9]) {
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: clocked(at, 10) } });
    }
    expect(figure(chat), 'the first page plus the two frames after it').toBe(60);

    // The reconnect's page was cut through counter 7; 8 and 9 are newer.
    server.send(page([{ key: 't1', messages: [promptRow('work'), folded(0, 7, 80)] }], 'above'));

    expect(figure(chat), 'the page total plus the two counters past its cut').toBe(100);
    expect(names(chat), 'the covered counters are gone and the newer two stay').toEqual([
      'u-work',
      'thinking-8',
      'thinking-9',
      'thinking-7',
    ]);
    stop();
  });

  /**
   * **A page that opens on a turn's suffix covers only its own run.** The
   * held window's front can cut inside a running turn, so the page's first
   * counter is not the turn's first one - and the counters a client holds
   * above it are ones the page never carried. Their growth stays, so the
   * figure cannot step backwards on the landing.
   */
  it('a page opening on a suffix does not drop the counters above it', () => {
    const { server, chat, stop } = startedChat();
    server.send(
      page(
        [
          {
            key: 't1',
            messages: [
              promptRow('work'),
              clocked(0, 10),
              clocked(1, 10),
              clocked(2, 10),
              clocked(3, 10),
              clocked(4, 10),
            ],
          },
        ],
        'above',
      ),
    );
    expect(figure(chat), 'the raw page sums its counters').toBe(50);

    // The reconnect's page was cut at the window's front: it carries the run
    // from counter 5 through 9 and nothing below it.
    server.send(page([{ key: 't1', messages: [promptRow('work'), folded(5, 9, 50)] }], 'above'));

    expect(figure(chat), 'the held counters below the page plus the page suffix').toBe(100);
    expect(names(chat), 'the held counters stay and the folded suffix joins them').toEqual([
      'u-work',
      'thinking-0',
      'thinking-1',
      'thinking-2',
      'thinking-3',
      'thinking-4',
      'thinking-9',
    ]);
    stop();
  });

  /**
   * **Two landings of one long run must still equal its unfolded sum.** The
   * phone re-subscribes on every snapshot, and the record's window front can
   * move inside a running turn between two landings: the first page folds
   * counters 0-9, the next carries 4-12 raw because it opened on the run's
   * suffix. The held fold cannot split its sum, so it is kept whole and only
   * the page's growth above its end is added - never the page's copy of the
   * counters the held fold already counts, and never a lost head.
   */
  it('a front-cut page pairs with the held run and keeps its head', () => {
    const { server, chat, stop } = startedChat();
    // The first landing is the running turn as the record serves it: no
    // result yet, so no key, and the run folded from the turn's own prompt.
    server.send(page([{ key: null, messages: [promptRow('work'), folded(0, 9, 100)] }], 'above'));
    expect(totals(chat), 'the first landing carries one running turn').toEqual([100]);

    // The reconnect's page opened on the turn's suffix: the window's front cut
    // inside it, so there is no prompt, no result, and the run's first
    // counters are raw. Its name is the first counter's, which matches nothing
    // held - the ranges are the only identity the two copies share.
    const suffix: unknown[] = [];
    for (let at = 4; at <= 12; at += 1) suffix.push(clocked(at, 10));
    server.reach('closed');
    server.reach('open');
    server.send(page([{ key: null, messages: suffix }], 'above'));

    expect(totals(chat), 'one row: the held run plus the page growth above it').toEqual([130]);
    // The figures alone cannot tell 10-12 from 4-6: the frames say which
    // counters the merged row kept.
    expect(names(chat), 'the held run and only the page counters above it').toEqual([
      'u-work',
      'thinking-9',
      'thinking-10',
      'thinking-11',
      'thinking-12',
    ]);
    stop();
  });

  /**
   * **A page cut after the held run is a gap, not the same exchange.** Its
   * leading counter is outside the held run's range, so pairing it would hide
   * the counters between the two - and would suppress the walk that fetches
   * them. It draws as its own turn and the landing asks for the gap.
   */
  it('a page cut after the held run does not pair and walks the gap', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([{ key: null, messages: [promptRow('work'), folded(0, 9, 100)] }], 'above'));
    expect(totals(chat), 'the held turn is the folded run').toEqual([100]);

    const stale: unknown[] = [];
    for (let at = 30; at <= 38; at += 1) stale.push(clocked(at, 10));
    server.reach('closed');
    server.reach('open');
    const asked = server.more().length;
    server.send(page([{ key: null, messages: stale }], 'above'));

    expect(totals(chat), 'the page after the gap is its own turn').toEqual([100, 90]);
    expect(
      server
        .more()
        .slice(asked)
        .map((ask) => ask.before),
      'and the stretch between the held tail and the page is asked for',
    ).toEqual(['above']);
    stop();
  });

  /**
   * **A repeated page is the same page, not another grow.** The subscribe loop
   * and the reconnect both re-ask, so the identical page can land twice; its
   * folded run's delta is the copy of the counters already held and must not
   * be added a second time.
   */
  it('a page sent twice does not add its folded run twice', () => {
    const { server, chat, stop } = startedChat();
    const landed = page([{ key: 't1', messages: [promptRow('work'), folded(0, 7, 80)] }], 'above');

    server.send(landed);
    expect(figure(chat), 'the first landing carries the run').toBe(80);

    server.send(landed);
    expect(figure(chat), 'the repeat is the same page, not another run').toBe(80);
    expect(names(chat), 'and the run is still one copy').toEqual(['u-work', 'thinking-7']);
    stop();
  });

  /**
   * A swap that lands while the seat is away is structural, so it folds
   * anyway: the held conversation empties and the return's page - the NEW
   * occupant's - merges onto nothing. Gated, the swap never ran and the
   * return merged the new occupant's page onto the old one's turns, which
   * the keep-above arm then kept: both drew, persistently, and no later
   * read heals it because the swap frame is never re-sent.
   */
  it('empties the conversation on a swap that lands while the seat is away', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'the old occupant'), turn('t1b', 'and then')], null));

    chat.leaving();
    const asked = server.more().length;
    server.update({ session_replaced: { key: ORCHESTRATOR } });
    expect(server.more().length, 'the swap runs while away and asks nothing').toBe(asked);
    chat.showing();
    expect(server.more().length, 'the return waits for the swap snapshot').toBe(asked);
    server.send(record([turn('t2', 'the new occupant')], null));
    expect(server.more().length, 'the snapshot page paid the return').toBe(asked);

    const drawn = words(chat);
    expect(drawn, 'the old occupant is gone').not.toContain('the old occupant');
    expect(drawn, 'and the new one draws').toContain('the new occupant');
    stop();
  });

  /**
   * **A pushed record is not an answer.** After a park, an ask that died with
   * the connection leaves the count of abandoned asks standing - and the
   * pushed record's newest window would be swallowed by it, the reader
   * meeting an old conversation with no way to tell. The push supersedes the
   * abandoned ask; without it this record's page disappears, which is the
   * case beside this one.
   */
  it('lands a pushed record even when an ask died with the park', () => {
    const { server, chat, stop } = startedChat();
    // A page with a cursor, so an older ask can go out and never answer.
    server.send(page([turn('t1', 'the kept turn')], 'cursor-1'));
    chat.older();
    server.update({ session_replaced: { key: ORCHESTRATOR } });

    server.send(catchUp([turn('t9', 'the catch-up')], null));

    const drawn = words(chat);
    expect(drawn, 'the catch-up lands as the newest window').toContain('the catch-up');
    stop();
  });

  /**
   * **The catch-up's record is ONE parse.** The shell hands the record over
   * as the snapshot, and the chat folds the page that record already
   * carries - it must keep the snapshot's own message objects, not a second
   * copy. Measured (rig, 2026-12-04): a left seat retains 27.1 MB per 10 MB
   * record when the page is a separate parse, 14.2 MB when the chat folds the
   * record's own page. A copy here is that retention coming back.
   */
  it('folds a catch-up handoff without copying its messages', () => {
    const { server, chat, stop } = startedChat();
    const caught = catchUp([turn('t1', 'one')], 'c1');
    const messages = (caught as { data: { conversation: { turns: { messages: unknown[] }[] } } })
      .data.conversation.turns[0]?.messages;
    server.send(caught);
    const held = get(chat.value);
    expect(held.turns, 'the record page did not land').toHaveLength(1);
    expect(
      held.turns[0]?.messages[0],
      'the chat copied the record instead of folding the parse it already has',
    ).toBe(messages?.[0]);
    stop();
  });

  /** The same state, unmarked: the abandoned count swallows it (the pair
   *  with the test above is what makes the mark load-bearing). */
  it('swallows an unmarked page while an ask is abandoned', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'the kept turn')], 'cursor-1'));
    chat.older();
    server.update({ session_replaced: { key: ORCHESTRATOR } });

    server.send(page([turn('t9', 'not an answer')], null));

    expect(words(chat), 'an answer to an ask nobody wants is dropped').not.toContain(
      'not an answer',
    );
    stop();
  });

  /**
   * **A landing must neither move the live rows nor draw their runs again.**
   *
   * This is the LIVE-FIRST shape, which is the one a reader meets: the
   * SessionStart runs stream in ahead of the prompt, then the subscribe's page
   * arrives carrying the transcript's copies of the same runs under ids of
   * their own (the CLI mints three for one run, and the read's copy shares
   * none of them). The page's turn is also keyed by the server's own name, not
   * the `live:` key the frames gave the turn - so the landing goes through the
   * frame match, and the merge there must put the page's frames where the live
   * turn had them and keep one row per run.
   */
  it('keeps the live order and one row per run when the first page lands', () => {
    const { server, chat, stop } = startedChat();
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: hook('h1', 'hook_started') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: hook('h2', 'hook_started') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: hook('h1', 'hook_response') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: promptRow('one') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('two') } });
    expect(names(chat), 'the live order leads with the hook runs').toEqual([
      'h1:hook_started',
      'h2:hook_started',
      'h1:hook_response',
      'u-one',
      'a-two',
    ]);

    // The page: the newest window under the server's own turn key, carrying
    // the prompt, the answer, and the read's copies of the two runs.
    const newest = page(
      [
        {
          key: 'page-turn',
          messages: [hookCopy('t1'), hookCopy('t2'), promptRow('one'), said('two')],
        },
      ],
      null,
    );
    server.send(newest);

    expect(names(chat), 'the page neither moves the live rows nor doubles the runs').toEqual([
      'h1:hook_started',
      'h2:hook_started',
      'h1:hook_response',
      'u-one',
      'a-two',
    ]);

    // **The SECOND landing is the repeated-row path** (`refresh()` after the
    // turn settles, a reconnect, a return), and it carries the same copies: a
    // landing that skipped the pairing would draw every run twice there.
    server.send(newest);
    expect(names(chat), 'a repeated page pairs the same way').toEqual([
      'h1:hook_started',
      'h2:hook_started',
      'h1:hook_response',
      'u-one',
      'a-two',
    ]);
    stop();
  });

  /**
   * **A page row that carries two exchanges must not move the older one.**
   *
   * A prompt no row opens used to let the merge hoist the older turn above the page.
   */
  it('keeps an earlier turn in place when a page row carries a later prompt', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one'), turn('t2', 'two')], null));

    // Two other clients' prompts, each announced and started, their rows drawn
    // from the announcement because no row of their own arrives. A fold with
    // no row opening either exchange joins both to the turn above it.
    for (const [uuid, text] of [
      ['p-remote', 'remote'],
      ['p-later', 'later'],
    ] as const) {
      server.update({ prompt_queued: { key: ORCHESTRATOR, uuid, source: 'forge', text } });
      server.update({
        prompt_lifecycle: { key: ORCHESTRATOR, uuid, state: 'sent', source: 'cli' },
      });
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: said(`${text} answer`) } });
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: endedAs(`r-${text}`) } });
    }

    // The server's own fold has no row opening either remote turn - the
    // announcement is the only carrier of those words - so its newest page
    // carries the previous exchange and both remote ones as a single row. The
    // counter above them belongs to no exchange: nothing this copy carries may
    // be dropped, whichever piece the cut lands it in.
    server.send(
      page(
        [
          turn('t1', 'one'),
          {
            key: 'folded',
            messages: [
              counted(9),
              typed('two'),
              said('answer two'),
              endedAs('r-two'),
              said('remote answer'),
              endedAs('r-remote'),
              said('later answer'),
              endedAs('r-later'),
            ],
          },
        ],
        null,
      ),
    );

    expect(
      get(chat.value).turns.map((held) => held.key),
      'the settled turn did not move to the head',
    ).toEqual(['t1', 't2', 'live:p-remote', 'live:p-later']);
    expect(names(chat), 'every frame once, in its own exchange').toEqual([
      'u-one',
      'thinking-9',
      'u-two',
      'a-answer two',
      'r-two',
      'p-remote',
      'a-remote answer',
      'r-remote',
      'p-later',
      'a-later answer',
      'r-later',
    ]);
    stop();
  });

  /**
   * **A live run that arrives after its copy takes the copy's place.** The
   * transport flushes the updates it holds before it asks for a seat's record,
   * so a hook completing between the ask and the read lands after the page
   * that already carries its copy; the ids do not meet, so the live frame is
   * what the copy becomes, in the copy's own place.
   */
  it('replaces a page copy when the live run arrives after it', () => {
    const { server, chat, stop } = startedChat();
    server.send(
      page(
        [
          {
            key: 'page-turn',
            messages: [hookCopy('t1'), hookCopy('t2'), promptRow('one'), said('two')],
          },
        ],
        null,
      ),
    );
    expect(names(chat), 'the page draws its copies').toEqual([
      't1:hook_response',
      't2:hook_response',
      'u-one',
      'a-two',
    ]);

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: hook('h1', 'hook_started') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: hook('h1', 'hook_response') } });

    const after = names(chat);
    expect(after, 'the live run takes the copy it pairs with').not.toContain('t1:hook_response');
    expect(
      after.filter((name) => name.startsWith('h1:')),
      `and its own frames are the run the reader sees: ${after.join(' | ')}`,
    ).toEqual(['h1:hook_started', 'h1:hook_response']);
    expect(after, 'the other copy is a run the live path never sent').toContain('t2:hook_response');
    stop();
  });

  /**
   * **One live run pairs one copy, not every copy of its name.** Every
   * SessionStart hook of one launch is named alike, so a reconnect mid-burst
   * can leave fewer live runs than the page's copies - and those extras are
   * runs the reader has never seen. The live ids count the runs; only that
   * many copies are dropped.
   */
  it('keeps the copies a mid-burst reconnect leaves without a live run', () => {
    const { server, chat, stop } = startedChat();
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: hook('h1', 'hook_started') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: hook('h1', 'hook_response') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: promptRow('one') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('two') } });
    server.send(
      page(
        [
          {
            key: 'page-turn',
            messages: [
              hookCopy('t1'),
              hookCopy('t2'),
              hookCopy('t3'),
              promptRow('one'),
              said('two'),
            ],
          },
        ],
        null,
      ),
    );

    const after = names(chat);
    expect(after.filter((name) => name.startsWith('h1:'))).toEqual([
      'h1:hook_started',
      'h1:hook_response',
    ]);
    expect(after, 'two runs the live path never sent still draw').toEqual(
      expect.arrayContaining(['t2:hook_response', 't3:hook_response']),
    );
    expect(after.length, 'three runs in all: one live, two read').toBe(6);
    stop();
  });

  /**
   * **A live run never borrows an older turn's copy.** Every SessionStart run
   * of a launch is named alike, so two turns can hold copies of the same name
   * - and the system frame joins the LAST turn, where its own copy waits. A
   * run that adopted an older turn's copy would leave its response in the
   * newest turn: one run split across two rows, and the older run's copy gone.
   */
  it("adopts the copy in the turn the run joins, never an older turn's", () => {
    const { server, chat, stop } = startedChat();
    server.send(
      page(
        [
          { key: 'old-turn', messages: [hookCopy('t-old'), promptRow('old')] },
          {
            key: 'new-turn',
            messages: [hookCopy('t-new'), promptRow('new'), said('reply')],
          },
        ],
        null,
      ),
    );
    expect(names(chat), 'both turns hold a copy before the live run').toEqual([
      't-old:hook_response',
      'u-old',
      't-new:hook_response',
      'u-new',
      'a-reply',
    ]);

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: hook('h1', 'hook_started') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: hook('h1', 'hook_response') } });

    const after = names(chat);
    expect(after, 'the older turn keeps the run it already drew').toContain('t-old:hook_response');
    expect(after, 'the newest turn takes the live run').toContain('h1:hook_started');
    expect(after, 'and its response joins it').toContain('h1:hook_response');
    expect(after, "the newest turn's copy is the one adopted").not.toContain('t-new:hook_response');
    // One run in one row: the started and the response sit in the same turn,
    // and the older turn's copy is untouched.
    const rows = after.join('|');
    expect(rows, 'the live run is not split across turns').toBe(
      't-old:hook_response|u-old|h1:hook_started|u-new|a-reply|h1:hook_response',
    );
    stop();
  });

  /**
   * **A pushed record is what keeps a newest window from splicing as older.**
   * An unmarked page takes its direction from the ask in flight, so a newest
   * window that lands while an older ask is out is prepended above the held
   * turns; this pins the shape a landing without a push produces.
   */
  it('splices an unmarked newest window as older while an older ask is out', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'held')], 'c1'));
    chat.older();

    server.send(page([turn('t9', 'newest')], null));

    expect(names(chat), 'the unmarked newest window lands above the held turn').toEqual([
      'u-newest',
      'u-held',
    ]);
    stop();
  });

  /**
   * **An older answer that lands after a pushed record keeps its direction.**
   * The push clears the ask in flight, but the token stays queued as a
   * superseded tombstone carrying the ask's direction and cursor, so the late
   * answer still folds older - prepended above the held turns - instead of
   * being taken as a newest page.
   */
  it('folds an older answer that lands after a pushed record in its true direction', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one')], 'c1'));
    chat.older();

    server.send(catchUp([turn('t1', 'one'), turn('t2', 'two')], 'c2'));
    server.send(page([turn('t0', 'zero')], 'c0'));

    expect(names(chat), 'the late older answer folds above the held turns').toEqual([
      'u-zero',
      'u-one',
      'u-two',
    ]);
    stop();
  });

  it('folds a crossing older answer into position when the held cursor moved on', () => {
    // A catch-up sharing no frame moves the held cursor to c20 and supersedes it.
    const { server, chat, stop } = crossingBase(
      [
        rowAt('h1', 'held one', '2026-12-06T12:00:00.000Z'),
        rowAt('h2', 'held two', '2026-12-06T13:00:00.000Z'),
      ],
      'c0',
      'older',
      [rowAt('n1', 'first catchup', '2026-12-06T14:00:00.000Z')],
      'c20',
      (seat) => seat.markColumnAsk(),
    );
    expect(get(chat.value).cursor, 'the catch-up moved the held cursor').toBe('c20');
    expect(chat.older(), 'precondition: a second older ask goes out for c20').toBe(true);
    chat.markColumnAsk();
    // A second catch-up moves the cursor back to c0 and supersedes that ask too.
    server.send(catchUp([rowAt('m1', 'second catchup', '2026-12-06T15:00:00.000Z')], 'c0'));
    expect(get(chat.value).cursor, 'the second catch-up moved the held cursor').toBe('c0');

    // The first superseded answer's cursor still names the place above held.
    server.send(page([rowAt('t1', 'late one', '2026-12-06T10:00:00.000Z')], 'c1'));
    expect(
      get(chat.value).turns.map((row) => row.key),
      'the first late older answer prepended',
    ).toEqual(['t1', 'h1', 'h2', 'n1', 'm1']);
    expect(get(chat.value).cursor, 'the first late older answer took its handle').toBe('c1');
    expect(get(chat.value).prepends, 'the first late older answer counted a prepend').toBe(1);
    expect(get(chat.value).settledAsks, 'the first late answer settled one ask').toBe(1);

    // The second superseded answer's cursor no longer names the place above
    // held; it folds into position by stamp instead of prepending above t1.
    server.send(page([rowAt('t2', 'late two', '2026-12-06T11:00:00.000Z')], 'c2'));
    expect(
      get(chat.value).turns.map((row) => row.key),
      'the second late older answer folded into position, not above the first',
    ).toEqual(['t1', 't2', 'h1', 'h2', 'n1', 'm1']);
    expect(get(chat.value).cursor, 'an off-cursor crossing kept the held cursor').toBe('c1');
    expect(get(chat.value).prepends, 'an off-cursor crossing counted no prepend').toBe(1);
    expect(get(chat.value).settledAsks, 'the mismatched crossing still settled its ask').toBe(2);
    stop();
  });

  it('folds a newest crossing answer older than the held snapshot into position', () => {
    // The catch-up shares a frame and supersedes the newest ask.
    const { server, chat, stop } = crossingBase(
      [
        rowAt('n1', 'newer one', '2026-12-06T10:00:00.000Z'),
        rowAt('n2', 'newer two', '2026-12-06T11:00:00.000Z'),
      ],
      'c20',
      'newest',
      [
        rowAt('n2', 'newer two', '2026-12-06T11:00:00.000Z'),
        rowAt('n3', 'catchup three', '2026-12-06T12:00:00.000Z'),
      ],
      'c30',
    );
    expect(get(chat.value).cursor, 'precondition: the catch-up kept the held cursor').toBe('c20');
    expect(get(chat.value).turns.map((row) => row.key)).toEqual(['n1', 'n2', 'n3']);

    // The superseded newest answer carries an older page than what is held.
    server.send(page([rowAt('t-old', 'older page', '2026-12-06T09:00:00.000Z')], 'c0'));

    expect(
      get(chat.value).turns.map((row) => row.key),
      'the older newest crossing answer folded above the newer held rows',
    ).toEqual(['t-old', 'n1', 'n2', 'n3']);
    expect(get(chat.value).cursor, 'an older newest crossing kept the held cursor').toBe('c20');
    expect(get(chat.value).prepends, 'an older newest crossing counted no prepend').toBe(0);
    expect(
      get(chat.value).settledAsks,
      'an internal newest crossing settles no column-issued ask',
    ).toBe(0);
    stop();
  });

  it('places an unstamped crossing page by held order and key without trusting the far side', () => {
    const { server, chat, stop } = crossingBase(
      [
        rowAt('h1', 'held one', '2026-12-06T10:00:00.000Z'),
        rowAt('h2', 'held two', '2026-12-06T11:00:00.000Z'),
      ],
      'c1',
      'newest',
      [
        rowAt('h1', 'held one', '2026-12-06T10:00:00.000Z'),
        rowAt('h2', 'held two', '2026-12-06T11:00:00.000Z'),
      ],
      'c2',
    );
    expect(get(chat.value).cursor, 'precondition: the catch-up kept the held cursor').toBe('c1');

    // Unstamped rows z then a: no stamp can be checked against the held
    // window, so the page folds into position instead of assuming the far
    // side, and the two unstamped rows keep the page's own order.
    server.send(page([turn('z', 'z words'), turn('a', 'a words')], 'cx'));

    expect(
      get(chat.value).turns.map((row) => row.key),
      'the unstamped crossing folded into position, its page rows kept in page order',
    ).toEqual(['h1', 'h2', 'z', 'a']);
    expect(get(chat.value).cursor, 'the unvalidated newest crossing kept the held cursor').toBe(
      'c1',
    );
    stop();
  });

  it('keeps a standing row before a drawn row that carries the same stamp', () => {
    const { server, chat, stop } = crossingBase(
      [
        rowAt('h1', 'held one', '2026-12-06T10:00:00.000Z'),
        rowAt('h2', 'held two', '2026-12-06T11:00:00.000Z'),
      ],
      'c1',
      'newest',
      [
        rowAt('h1', 'held one', '2026-12-06T10:00:00.000Z'),
        rowAt('h2', 'held two', '2026-12-06T11:00:00.000Z'),
      ],
      'c2',
    );
    // The crossing page is older than the held window, so it folds into
    // position; its drawn row shares h1's timestamp and lands after it.
    server.send(page([rowAt('p1', 'shared stamp', '2026-12-06T10:00:00.000Z')], 'cx'));

    expect(
      get(chat.value).turns.map((row) => row.key),
      'the equal-stamp held row stays before the drawn row',
    ).toEqual(['h1', 'p1', 'h2']);
    stop();
  });

  it('keeps drawn crossing rows in page order when their stamps disagree', () => {
    const { server, chat, stop } = crossingBase(
      [
        rowAt('h1', 'held one', '2026-12-06T10:00:00.000Z'),
        rowAt('h2', 'held two', '2026-12-06T11:00:00.000Z'),
      ],
      'c1',
      'newest',
      [
        rowAt('h1', 'held one', '2026-12-06T10:00:00.000Z'),
        rowAt('h2', 'held two', '2026-12-06T11:00:00.000Z'),
      ],
      'c2',
    );
    // The crossing page is older than the held window; its two drawn rows
    // carry stamps in the reverse of their page order and keep the page order.
    server.send(
      page(
        [
          rowAt('z', 'z words', '2026-12-06T09:00:00.000Z'),
          rowAt('a', 'a words', '2026-12-06T08:00:00.000Z'),
        ],
        'cx',
      ),
    );

    expect(
      get(chat.value).turns.map((row) => row.key),
      'the drawn crossing rows kept the server page order',
    ).toEqual(['z', 'a', 'h1', 'h2']);
    stop();
  });

  it('keeps drawn crossing rows in page order when their stamps straddle held rows', () => {
    // A catch-up sharing no frame moves the held cursor to c2 and supersedes
    // the older ask.
    const { server, chat, stop } = crossingBase(
      [
        rowAt('h1', 'held one', '2026-12-06T10:00:00.000Z'),
        rowAt('h2', 'held two', '2026-12-06T11:00:00.000Z'),
      ],
      'c1',
      'older',
      [rowAt('n1', 'newer', '2026-12-06T14:00:00.000Z')],
      'c2',
    );
    expect(get(chat.value).cursor, 'precondition: the catch-up moved the held cursor').toBe('c2');

    // The late older page's rows straddle the held stamps in reverse page
    // order: a sits between h2 and n1; b is older than h1.
    server.send(
      page(
        [
          rowAt('a', 'a words', '2026-12-06T12:00:00.000Z'),
          rowAt('b', 'b words', '2026-12-06T09:00:00.000Z'),
        ],
        'cx',
      ),
    );

    expect(
      get(chat.value).turns.map((row) => row.key),
      'the drawn crossing rows kept the server page order across the held rows',
    ).toEqual(['h1', 'h2', 'a', 'b', 'n1']);
    stop();
  });

  it('keeps the held cursor when a stamped crossing cannot be checked against unstamped held turns', () => {
    const { server, chat, stop } = crossingBase(
      [turn('h1', 'one'), turn('h2', 'two')],
      'c1',
      'newest',
      [turn('h1', 'one'), turn('h2', 'two')],
      'c2',
    );
    expect(get(chat.value).cursor, 'precondition: the catch-up kept the held cursor').toBe('c1');

    // The held turns carry no stamp, so a stamped page cannot be validated as
    // newer; it folds into position and leaves the held cursor alone.
    server.send(page([rowAt('t', 'late', '2026-12-06T10:00:00.000Z')], 'cx'));

    expect(get(chat.value).turns.map((row) => row.key)).toEqual(['h1', 'h2', 't']);
    expect(get(chat.value).cursor, 'the unvalidated newest crossing kept the held cursor').toBe(
      'c1',
    );
    stop();
  });

  it('keeps a frame-matched held turn in its origin place on a crossing page', () => {
    const { server, chat, stop } = crossingBase(
      [turn('h1', 'held one'), rowAt('h2', 'held two', '2026-12-06T10:00:00.000Z')],
      'c1',
      'newest',
      [turn('h1', 'held one'), rowAt('h2', 'held two', '2026-12-06T10:00:00.000Z')],
      'c2',
    );

    // The page repeats h1 under a different row key sharing its frame, and
    // brings one stamped new row older than the held window. The matched row
    // keeps h1's place, before h2, rather than being placed by its missing
    // stamp after the newer held row.
    server.send(
      page([turn('p1', 'held one'), rowAt('f1', 'fresh row', '2026-12-06T09:00:00.000Z')], 'cx'),
    );

    expect(
      get(chat.value).turns.map((row) => row.key),
      'the frame-matched row kept its origin place and the fresh row placed by stamp',
    ).toEqual(['h1', 'f1', 'h2']);
    stop();
  });

  /**
   * A return whose page does not reach the held tail KEEPS the tail and
   * walks back to it. Dropping it (the old contract) made the stretch
   * between the page and the tail unreachable except by a scroll, and the
   * tail itself was held state no read owed anyone (the maintainer, 2026-10-09). The
   * page's own cursor is the walk, so the pages between load on their own.
   */
  it('keeps the unreached tail and walks back to it', () => {
    const { server, chat, stop } = startedChat();
    // Two turns, so the fresh open's fill has nothing to ask for - the return's
    // own newest page is the landing that has to reach back.
    server.send(page([turn('t1', 'kept tail'), turn('t1b', 'kept too')], 'tail-cursor'));

    chat.leaving();
    chat.showing();
    // **The return's page rides its catch-up record** (#3199): the desktop
    // hands the record, not a second page event, so the landing that has to
    // reach back is this one. The record is the seat's own answer and steers
    // the walk.
    server.send(catchUp([turn('t2', 'a new turn')], 'newest-cursor'));

    expect(words(chat), 'the unreached tail is kept').toContain('kept tail');
    expect(words(chat), 'and the newest page draws').toContain('a new turn');
    expect(
      server.more().at(-1),
      'and the walk asks the next page down from the one that could not reach',
    ).toEqual({ kind: 'more', conversation: ORCHESTRATOR, before: 'newest-cursor', turns: 20 });
    stop();
  });

  /**
   * The occlusion repro: a SHOWN seat whose socket dies (the app's window
   * was behind something and its page was suspended) and reconnects. The
   * frames that crossed while the socket was down are the ones no live fold
   * ever sees - the reconnect's newest page is the only carrier - so every
   * one of them must land in the merge, whatever the page's cut did to the
   * live turn's row (#1893's machinery) and whatever the held row already
   * carried.
   */
  it('a shown seat that reconnects keeps every frame that crossed while the socket was down', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'before the drop')], 'c1'));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('held before the drop') } });

    // The window was occluded: the socket died and came back.
    server.reach('connecting');
    const asked = server.more().length;
    server.reach('open');
    // **The reconnect reseeds through a page ask** (#2420), the shape it had
    // before the subscribe answered with the page: the answer's own cursor
    // carries the walk.
    expect(server.more().length, 'the reconnect asks the newest page').toBe(asked + 1);

    // The page as the transcript has it - the held frames and the ones that
    // crossed while the socket was down, one turn.
    server.send(
      page(
        [
          {
            key: 't1',
            messages: [
              {
                type: 'user',
                uuid: 'u-before',
                message: { role: 'user', content: [{ type: 'text', text: 'before the drop' }] },
              },
              {
                type: 'assistant',
                uuid: 'a-held',
                message: {
                  role: 'assistant',
                  content: [{ type: 'text', text: 'held before the drop' }],
                },
              },
              {
                type: 'assistant',
                uuid: 'a-gap',
                message: {
                  role: 'assistant',
                  content: [{ type: 'text', text: 'crossed while down' }],
                },
              },
            ],
          },
        ],
        null,
      ),
    );

    const drawn = words(chat);
    expect(drawn, 'the frame that crossed while down must draw').toContain('crossed while down');
    expect(drawn, 'and the held frame stays').toContain('held before the drop');
    stop();
  });

  /**
   * The reconnect whose newest page stops at the window's floor: the page
   * does not reach the held state, so the stretch in between - the frames
   * that crossed while the socket was down - is in no page the client has.
   * The held tail must not be dropped and the read must not stop at the
   * floor: the conversation walks back until a page reaches what it holds,
   * and every frame lands.
   */
  it('walks below the floor when the newest page does not reach the held state', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'oldest words')], 'c1'));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('held before the drop') } });

    // The socket died while the page was suspended; frames crossed unheld.
    server.reach('connecting');
    server.reach('open');

    // The newest page, cut at the window's floor: it carries only the newest
    // stretch - the held turn is below it, and the gap is between them.
    server.send(
      page(
        [
          {
            key: 't2',
            messages: [
              {
                type: 'assistant',
                uuid: 'a-newest',
                message: { role: 'assistant', content: [{ type: 'text', text: 'newest stretch' }] },
              },
            ],
          },
        ],
        'floor-cursor',
      ),
    );

    // The walk: the conversation asks the next page down, on its own.
    const walked = server.more().filter((ask) => ask.kind === 'more' && ask.before !== null);
    expect(
      walked.length,
      'a page that does not reach the held state walks back on its own',
    ).toBeGreaterThan(0);
    expect(walked.at(-1)?.before, 'from the page it could not reach from').toBe('floor-cursor');

    // The walked page: the middle - held and gap - as the transcript has it.
    server.send(
      page(
        [
          {
            key: 't1',
            messages: [
              {
                type: 'user',
                uuid: 'u-oldest',
                message: { role: 'user', content: [{ type: 'text', text: 'oldest words' }] },
              },
              {
                type: 'assistant',
                uuid: 'a-held',
                message: {
                  role: 'assistant',
                  content: [{ type: 'text', text: 'held before the drop' }],
                },
              },
              {
                type: 'assistant',
                uuid: 'a-gap',
                message: {
                  role: 'assistant',
                  content: [{ type: 'text', text: 'crossed while down' }],
                },
              },
            ],
          },
        ],
        'c1',
      ),
    );

    const drawn = words(chat);
    expect(drawn, 'the oldest held row stays').toContain('oldest words');
    expect(drawn, 'the frame from the gap draws').toContain('crossed while down');
    expect(drawn, 'and the newest page stays').toContain('newest stretch');
    stop();
  });

  /**
   * **Reading back through a seat may hold more than the window.** The bound
   * is not a refusal: `older()` answers for as long as the server has pages,
   * and the trim runs where the reader returns to the latest (#2532).
   */
  it('keeps pulling older history past the window', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t0', big('t0', 1))], 'cursor-0'));
    // The fresh open's own fill asks once; answer it, then walk by hand.
    server.send(page([turn('t1', big('t1', 1))], 'cursor-1'));
    chat.following(false);
    let i = 2;
    let pulled = 0;
    while (pulled < 24 && chat.older()) {
      server.send(page([turn(`t${i}`, big(`t${i}`, 1))], `cursor-${i}`));
      i += 1;
      pulled += 1;
    }

    const held = get(chat.value);
    expect(held.bytes, 'an exploration is allowed past the window').toBeGreaterThan(
      HISTORY_WINDOW_BYTES,
    );
    expect(
      held.turns.map((row) => row.key),
      'and every pulled page is held',
    ).toContain('t0');
    expect(chat.older(), 'the walk itself is never refused for the budget').toBe(true);
    stop();
  });

  /**
   * **Returning to the latest settles on the newest window**: the oldest pages
   * go, the newest stays, and the oldest kept turn names the page above it.
   * The column is what calls `trim()` there, with the row at its top edge.
   */
  it('trims the oldest turns when the reader returns to the latest', () => {
    const { server, chat, stop } = startedChat();
    // Pages of 3 MiB each, so whole-page arithmetic lands at a boundary the
    // test can name: two pages fit the window and a third would not. The
    // weight rides the content alone, never the uuid, so a turn is one page's
    // size rather than two.
    const heavy = (key: string): PageTurn => ({
      key,
      messages: [
        {
          type: 'user',
          uuid: `u-${key}`,
          message: {
            role: 'user',
            content: [{ type: 'text', text: `${key} ${'x'.repeat(3 << 20)}` }],
          },
        },
      ],
    });
    server.send(page([heavy('t0')], 'cursor-0'));
    server.send(page([heavy('t1')], 'cursor-1'));
    chat.following(false);
    let i = 2;
    while (i < 6 && chat.older()) {
      server.send(page([heavy(`t${i}`)], `cursor-${i}`));
      i += 1;
    }
    const before = get(chat.value).turns.map((row) => row.key);
    expect(get(chat.value).bytes, 'the reader is over the window while up').toBeGreaterThan(
      HISTORY_WINDOW_BYTES,
    );

    chat.trim();

    const held = get(chat.value);
    expect(held.bytes, 'the held set is back inside the window').toBeLessThanOrEqual(
      HISTORY_WINDOW_BYTES,
    );
    expect(held.turns.at(-1)?.key, 'the latest turn is never dropped').toBe(before.at(-1));
    // **The exact kept set, not a suffix of whatever length the trim chose.**
    // Two 3 MiB pages fit 8 MiB and a third does not, so a trim that stopped
    // early or dropped one page too many is a different list - which is what
    // pins the boundary against an over-trim.
    const keptKeys = held.turns.map((row) => row.key);
    expect(keptKeys, 'the window is maximal: no whole page dropped past the budget').toEqual([
      't1',
      't0',
    ]);
    expect(held.cursor, 'the oldest kept turn names the page above it').toBe('cursor-1');
    // **A trim moves the head, and the list has to be told.** The row list
    // keys its measured heights by position, so rows dropped from the front
    // would otherwise leave every kept row on its dropped neighbour's size.
    expect(headMoved(held.turns), 'the trim moved the list head').toBe(true);

    // The next page out would not fit, which is what stops the trim - not a
    // loop that happens to end, and not a trim down to one row.
    const next = heavy('t2').messages[0];
    expect(
      held.bytes + (JSON.stringify(next)?.length ?? 0),
      'the first dropped page would not fit the window',
    ).toBeGreaterThan(HISTORY_WINDOW_BYTES);
    stop();
  });

  /**
   * **A seat the reader leaves keeps only its newest window** (the maintainer,
   * 2026-10-23): the conversation goes on folding every frame for the seat,
   * but the history read on the way up is not held for a page nobody draws.
   */
  it('trims a visited seat when the reader leaves it', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t0', big('t0', 1))], 'cursor-0'));
    server.send(page([turn('t1', big('t1', 1))], 'cursor-1'));
    chat.following(false);
    let i = 2;
    while (i < 26 && chat.older()) {
      server.send(page([turn(`t${i}`, big(`t${i}`, 1))], `cursor-${i}`));
      i += 1;
    }
    const before = get(chat.value).turns.map((row) => row.key);

    chat.leaving();

    const held = get(chat.value);
    expect(held.bytes, 'the visited seat holds its newest window').toBeLessThanOrEqual(
      HISTORY_WINDOW_BYTES,
    );
    expect(held.turns.length, 'the older stretch went with the page').toBeLessThan(before.length);
    expect(held.turns.at(-1)?.key, 'the latest turn is still held').toBe(before.at(-1));
    stop();
  });

  /**
   * **A trimmed stretch is still reachable.** The oldest kept turn carries its
   * landing page's own response cursor - the ask for the page above it - so the
   * next `more` asks for the trimmed page and the trimmed rows come back.
   */
  it('re-fetches the trimmed rows from the kept cursor', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t0', big('t0', 1))], 'cursor-0'));
    server.send(page([turn('t1', big('t1', 1))], 'cursor-1'));
    chat.following(false);
    let i = 2;
    while (i < 26 && chat.older()) {
      server.send(page([turn(`t${i}`, big(`t${i}`, 1))], `cursor-${i}`));
      i += 1;
    }
    chat.trim();
    // The reader turns back to the history they came from: the follow is
    // disarmed by their own scroll, and the ask is theirs.
    chat.following(false);
    const kept = get(chat.value);
    const cursor = kept.cursor;
    // The kept top turn's own response cursor names the page above it: the
    // first trimmed page, not the ask that fetched the kept top page itself.
    const top = Number((kept.turns[0]?.key ?? 't0').slice(1));
    expect(cursor, 'the cursor points at the page above the kept top turn').toBe(`cursor-${top}`);

    const asked = server.more().length;
    expect(chat.older(), 'the trimmed stretch is askable').toBe(true);
    expect(server.more().length - asked, 'the pull sends one ask').toBe(1);
    expect(server.more().at(-1), 'from the cursor the oldest kept turn carries').toEqual({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: `cursor-${top}`,
      turns: 20,
    });
    expect(
      server.more().at(-1)?.before,
      'the ask names the trimmed page, not the kept top page that fetched it',
    ).not.toBe(`cursor-${top - 1}`);
    // The page that cursor names carries the first trimmed row; the kept top
    // page is not repeated.
    server.send(page([turn(`t${top + 1}`, big(`trimmed-${top + 1}`, 1))], `cursor-${top + 1}`));

    const restored = get(chat.value).turns.map((row) => row.key);
    expect(restored, 'the trimmed rows land back above the kept ones').toContain(`t${top + 1}`);
    expect(restored, 'and the held window stays').toContain(kept.turns[0]?.key);
    stop();
  });

  /** A chat whose only trim guard is the trimmed cursor (no page cut). */
  function trimmedCursorArmed(): ReturnType<typeof startedChat> {
    const started = startedChat();
    const { server, chat } = started;
    server.send(page([turn('seed', big('seed', 2))], 'c1'));
    server.send(page([turn('older', big('older', 5))], 'c2'));
    expect(chat.refresh(), 'precondition: the newest page is asked again').toBe(true);
    server.send(page([turn('n1', big('n1', 0.5)), turn('n2', big('n2', 0.5))], 'c0'));
    // The held tail sits above the new page, so the landing may arm a walk
    // step; answering it with the same cursor ends the walk and leaves no ask
    // in flight for the seam to resolve.
    server.send(page([turn('t0', big('t0', 0.1))], 'c0'));
    chat.trim();
    expect(chat.automaticOlder(), 'precondition: the trim guard stops the fill').toBe(false);
    return started;
  }

  it('clears the trimmed cursor when the seat is shown again', () => {
    const { chat, stop } = trimmedCursorArmed();
    try {
      chat.leaving();
      chat.showing();
      expect(chat.automaticOlder(), 'showing the seat re-enables the automatic fill').toBe(true);
    } finally {
      stop();
    }
  });

  it('clears the trimmed cursor on a reconnect', () => {
    const { server, chat, stop } = trimmedCursorArmed();
    try {
      server.reach('closed');
      server.reach('open');
      server.send(page([turn('n1', big('n1', 0.5)), turn('n2', big('n2', 0.5))], 'c0'));
      expect(chat.automaticOlder(), 'the reconnect re-enables the automatic fill').toBe(true);
    } finally {
      stop();
    }
  });

  it('clears the trimmed cursor on a refresh', () => {
    const { server, chat, stop } = trimmedCursorArmed();
    try {
      expect(chat.refresh(), 'the refresh asks the newest page').toBe(true);
      server.send(page([turn('n1', big('n1', 0.5)), turn('n2', big('n2', 0.5))], 'c0'));
      expect(chat.automaticOlder(), 'the refresh re-enables the automatic fill').toBe(true);
    } finally {
      stop();
    }
  });

  it('clears the trimmed cursor when the occupant is replaced', () => {
    const { server, chat, stop } = trimmedCursorArmed();
    try {
      server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } });
      // The new occupant's page names the same cursor the trimmed window did,
      // so only the replacement's own clear retires the guard.
      server.send(recordOf('next', [turn('x', 'fresh'), turn('y', 'fresh-two')], 'c1'));
      expect(chat.automaticOlder(), 'the replacement re-enables the automatic fill').toBe(true);
    } finally {
      stop();
    }
  });

  it('clears the trimmed cursor on an older landing with a different cursor', () => {
    const { server, chat, stop } = trimmedCursorArmed();
    try {
      expect(chat.older(), 'the reader pulls the older page').toBe(true);
      server.send(page([turn('old', big('old', 0.1))], 'c9'));
      expect(chat.automaticOlder(), 'the older landing re-enables the automatic fill').toBe(true);
      server.send(page([turn('back', big('back', 0.1))], 'c1'));
      expect(chat.automaticOlder(), 'and a later landing on the old cursor keeps it enabled').toBe(
        true,
      );
    } finally {
      stop();
    }
  });

  it('keeps the trim guard when a landing answers with the trimmed cursor', () => {
    const { server, chat, stop } = trimmedCursorArmed();
    try {
      const guard = get(chat.value).cursor;
      expect(guard, 'precondition: the trimmed cursor is held').not.toBeNull();
      const asked = server.more().length;
      expect(chat.older(), 'the reader pulls the trimmed page').toBe(true);
      expect(server.more().length, 'the pull asks from the guard cursor').toBe(asked + 1);
      server.send(page([turn('same', big('same', 0.1))], guard ?? null));
      expect(chat.automaticOlder(), 'a landing on the trimmed cursor keeps the fill stopped').toBe(
        false,
      );
      expect(server.more().length, 'and asks nothing').toBe(asked + 1);
    } finally {
      stop();
    }
  });

  /**
   * **A null cursor is not a trim guard match.** With no trim cursor and no
   * history above, the fill still consults `older` rather than short-circuiting
   * on a null comparison.
   */
  it('consults the older ask when both trim cursors are null', () => {
    const { chat, stop } = startedChat();
    const older = vi.spyOn(chat, 'older').mockReturnValue(true);
    try {
      expect(chat.automaticOlder(), 'the fill asks when both cursors are null').toBe(true);
      expect(older, 'through older rather than the null guard').toHaveBeenCalledTimes(1);
    } finally {
      older.mockRestore();
      stop();
    }
  });

  /**
   * **The newest turn is the floor**, even when it alone is over the window:
   * the bound gives way to the live end, and a turn trim is cross-turn only.
   * **The live turn is the floor even when it alone is over the window.** The
   * cut stops at the newest row, so the turn the frames built is never
   * dropped - it has no page behind it to re-fetch it.
   */
  it('keeps the newest or live turn whole when it alone is over the window', () => {
    const cases: Array<{
      name: string;
      seed: (
        server: ReturnType<typeof fakeConnection>,
        chat: Chat,
        huge: string,
        name: string,
      ) => void;
      check: (chat: Chat, name: string) => void;
    }> = [
      {
        name: 'keeps the newest turn whole when it alone is over the window',
        seed: (server, _chat, huge) => {
          server.send(page([turn('huge', huge)], 'cursor-0'));
        },
        check: (chat, name) => {
          expect(words(chat), `${name}: the live end is still drawn`).toContain('yyyy');
          expect(
            get(chat.value).bytes,
            `${name}: and its weight is allowed past the window`,
          ).toBeGreaterThan(HISTORY_WINDOW_BYTES);
        },
      },
      {
        name: 'keeps the live turn when it alone is over the window',
        seed: (server, chat, huge, name) => {
          primeCut(server, chat, `${name}: the newest page is asked again`);
          server.send(page([turn('n1', huge)], 'c1'));
        },
        check: (chat, name) => {
          expect(
            get(chat.value).turns.map((row) => row.key),
            `${name}: the live turn is never dropped`,
          ).toEqual(['n1']);
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      const huge = `huge ${'y'.repeat(HISTORY_WINDOW_BYTES + 1)}`;
      held.seed(server, chat, huge, held.name);
      chat.trim();
      held.check(chat, held.name);
      stop();
    }
  });

  /**
   * **The seed floor stops the older-run path, and the newest page below it
   * is cut.** The seed is the one page `more` can never name again by a
   * cursor, so a landing's run is never dropped across it; the newest page
   * below the seed is cuttable by its own ask instead.
   */
  it('keeps the seed while the newest page below it is cut', () => {
    const { server, chat, stop } = startedChat();
    // The seat opens with one seeded turn; the fill's own ask is answered
    // empty so the refresh is the next ask.
    server.send(page([turn('s1', big('s1', 1))], 'top'));
    server.send(page([], 'top'));
    // A newest page lands below it, over the window with the seed.
    expect(chat.refresh(), 'the newest page is asked again').toBe(true);
    server.send(page([turn('n1', big('n1', 4)), turn('n2', big('n2', 4))], 'c1'));
    expect(get(chat.value).bytes, 'the held set is over the window').toBeGreaterThan(
      HISTORY_WINDOW_BYTES,
    );

    chat.trim();

    const held = get(chat.value);
    const kept = held.turns.map((row) => row.key);
    expect(kept, 'the seed is still held').toContain('s1');
    expect(kept, 'and the newest page below it is cut').not.toContain('n1');
    expect(kept.at(-1), 'the live turn stays').toBe('n2');
    // The refresh's landing walked above the seed; the seed's own page is
    // that answer, and the walk stops on reaching it. The cut's re-fetch is
    // then the next ask.
    server.send(page([turn('s1', big('s1', 1))], 'top'));
    expect(chat.older(), 'the cut page is askable').toBe(true);
    expect(server.more().at(-1)?.before, 'by the page itself').toBe(null);
    server.send(page([turn('n1', big('n1', 4)), turn('n2', big('n2', 4))], 'c1'));
    expect(
      get(chat.value).turns.map((row) => row.key),
      'the dropped turn comes back above the kept one',
    ).toEqual(['s1', 'n1', 'n2']);
    stop();
  });

  /**
   * **A newest page is not an untrimmable floor.** When the seat opened with
   * no history the newest page is the only thing held, and a page over the
   * window used to be kept whole for the life of the seat. It may now be cut
   * down to the live turn, because `more` with no cursor returns the page
   * itself - the dropped turns come back in their place, and the cursor walk
   * (which names the place above the page) is never asked to skip them.
   *
   * **A cut page whose cursor is null is still re-fetchable.** The cut's ask
   * comes before the cursor check: the page is asked for by its own handle
   * (none), not by the walk's.
   */
  it('cuts inside the newest page and re-fetches it whole from the page ask', () => {
    const cases: Array<{
      name: string;
      cursor: string | null;
      check: (
        server: ReturnType<typeof fakeConnection>,
        chat: Chat,
        big: (name: string, mb: number) => string,
        name: string,
      ) => void;
    }> = [
      {
        name: 'cuts inside the newest page and re-fetches it whole from the page ask',
        cursor: 'c1',
        check: (server, chat, big, name) => {
          const held = get(chat.value);
          const kept = held.turns.map((row) => row.key);
          expect(kept[0], `${name}: the page is cut, not kept whole`).not.toBe('n1');
          expect(kept, `${name}: and what is kept is its newest suffix`).toEqual(
            ['n1', 'n2', 'n3'].slice(3 - kept.length),
          );
          expect(held.bytes, `${name}: the held set is back inside the window`).toBeLessThanOrEqual(
            HISTORY_WINDOW_BYTES,
          );
          expect(held.turns.at(-1)?.key, `${name}: the live turn is never dropped`).toBe('n3');

          expect(chat.older(), `${name}: the cut page is askable`).toBe(true);
          expect(
            server.more().at(-1)?.before,
            `${name}: the ask is the page itself, with no cursor`,
          ).toBe(null);

          // The page comes back whole: the dropped turn returns above the kept ones.
          server.send(
            page(
              [turn('n1', big('n1', 3)), turn('n2', big('n2', 3)), turn('n3', big('n3', 3))],
              'c1',
            ),
          );
          expect(
            get(chat.value).turns.map((row) => row.key),
            `${name}: the dropped turn comes back in its place`,
          ).toEqual(['n1', 'n2', 'n3']);

          expect(chat.older(), `${name}: the walk above the page is still askable`).toBe(true);
          expect(
            server.more().at(-1)?.before,
            `${name}: and from the page cursor, not the page again`,
          ).toBe('c1');
        },
      },
      {
        name: 're-fetches a cut page whose cursor is null',
        cursor: null,
        check: (server, chat, _big, name) => {
          expect(chat.older(), `${name}: the cut page is askable even with no cursor`).toBe(true);
          expect(server.more().at(-1)?.before, `${name}: the ask is the page itself`).toBe(null);
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      // The seat opened empty: its first page carried no turn, so there is no
      // seed floor and the newest page is the whole held window. The fill's
      // own ask is answered empty to free the one ask in flight.
      primeCut(server, chat, `${held.name}: the newest page is asked again`);
      server.send(
        page(
          [turn('n1', big('n1', 3)), turn('n2', big('n2', 3)), turn('n3', big('n3', 3))],
          held.cursor,
        ),
      );
      expect(
        get(chat.value).bytes,
        `${held.name}: the newest page is over the window`,
      ).toBeGreaterThan(HISTORY_WINDOW_BYTES);

      chat.trim();

      held.check(server, chat, big, held.name);
      stop();
    }
  });

  /**
   * **A frame that rebuilds the newest row does not lose the page.** The cut
   * used to be keyed on the last row's block, and a frame (or a running mark)
   * rebuilds a row as a new object with no block - every page row then read
   * as not cuttable and the whole-run path dropped the page with no cut
   * armed, so the cursor walk skipped it. The cut is keyed on the page
   * floor's position instead.
   */
  /**
   * **A settled delta does not move the newest page's handles.** The floor
   * and the page cursor stay those of the page that landed; a delta only
   * settles its turn's rows, so a trim still cuts the page from its own floor
   * and re-fetches it whole rather than walking a stale cursor.
   */
  it('keeps the newest page floor and cursor when a settled delta lands before a trim', () => {
    const { server, chat, stop } = startedChat();
    primeCut(server, chat);
    const rows = [turn('n1', big('n1')), turn('n2', big('n2')), turn('n3', big('n3'))];
    server.send(page(rows, 'c1'));
    const n3 = rows[2] as PageTurn;
    server.send(
      settledTurns([{ key: null, messages: [...n3.messages, said('settled n3'), ended()] }]),
    );
    expect(get(chat.value).bytes, 'precondition: over the window').toBeGreaterThan(
      HISTORY_WINDOW_BYTES,
    );

    chat.trim();

    const held = get(chat.value);
    expect(held.turns.at(-1)?.key, 'the newest turn stays').toBe('n3');
    expect(held.turns[0]?.key, 'the page is cut, not kept whole').not.toBe('n1');
    expect(held.cursor, 'the cursor still names the original newest page above').toBe('c1');
    expect(chat.older(), 'the cut page is askable').toBe(true);
    expect(server.more().at(-1)?.before, 'by the newest page itself').toBe(null);
    server.send(page(rows, 'c1'));
    expect(
      get(chat.value).turns.map((row) => row.key),
      'the dropped rows come back',
    ).toEqual(['n1', 'n2', 'n3']);
    expect(chat.older(), 'the walk above the page is still askable').toBe(true);
    expect(server.more().at(-1)?.before, 'from the page cursor, not the page again').toBe('c1');
    stop();
  });

  /**
   * **A trim may not drop settled rows with no page handle.** A conversation
   * opened on an empty newest page and fed only by settled deltas has no page
   * floor and no cursor; dropping its oldest rows arms the newest-page cut so
   * the dropped rows remain reachable through one whole-page read.
   */
  it('arms a newest-page cut when a trim drops settled turns with no page handle', () => {
    vi.useFakeTimers();
    try {
      const { server, chat, stop } = startedChat();
      server.send(page([], null));
      expect(get(chat.value).loaded, 'precondition: loaded on an empty newest page').toBe(true);
      vi.advanceTimersByTime(2_000);
      const rows = ['d1', 'd2', 'd3'].map((name) => ({
        key: name,
        messages: [promptRow(big(name)), endedAs(`r-${name}`)],
      }));
      for (const row of rows) server.send(settledTurns([row]));
      expect(
        get(chat.value).bytes,
        'precondition: the settled turns are over the window',
      ).toBeGreaterThan(HISTORY_WINDOW_BYTES);
      expect(
        get(chat.value).turns.every((row) => row.before === undefined),
        'a row settled by delta carries no before handle',
      ).toBe(true);
      expect(get(chat.value).cursor, 'precondition: no page cursor was recorded').toBeNull();

      chat.trim();

      const held = get(chat.value);
      expect(held.bytes, 'the kept window is back inside the window').toBeLessThanOrEqual(
        HISTORY_WINDOW_BYTES,
      );
      expect(
        held.turns.map((row) => row.key),
        'the oldest rows are dropped',
      ).toEqual(['d3']);
      expect(held.turns.at(-1)?.key, 'the newest turn stays').toBe('d3');
      expect(chat.older(), 'the dropped turns stay askable').toBe(true);
      expect(server.more().at(-1), 'through the newest page, not a missing cursor').toEqual({
        kind: 'more',
        conversation: ORCHESTRATOR,
        before: null,
        turns: MORE_TURNS,
      });
      server.send(page(rows, null));
      expect(
        get(chat.value).turns.map((row) => row.key),
        'the page restores the window',
      ).toEqual(['d1', 'd2', 'd3']);
      stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it('cuts the newest page even after a frame rebuilds its last row', () => {
    const { server, chat, stop } = startedChat();
    primeCut(server, chat);
    server.send(
      page([turn('n1', big('n1', 3)), turn('n2', big('n2', 3)), turn('n3', big('n3', 3))], 'c1'),
    );
    // A live frame joins the newest turn, rebuilding its row as a new object.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('live') } });
    expect(get(chat.value).bytes, 'the held set is over the window').toBeGreaterThan(
      HISTORY_WINDOW_BYTES,
    );

    chat.trim();

    const held = get(chat.value);
    const kept = held.turns.map((row) => row.key);
    expect(kept[0], 'the page is cut, not dropped whole').not.toBe('n1');
    expect(kept, 'and what is kept is its newest suffix').toEqual(
      ['n1', 'n2', 'n3'].slice(3 - kept.length),
    );
    expect(chat.older(), 'the cut page is askable').toBe(true);
    expect(
      server.more().at(-1)?.before,
      'the ask is the page itself, with no cursor - not the page cursor above it',
    ).toBe(null);
    stop();
  });

  /**
   * **The cut's ask is the full page, and its landing is a prepend.** The cut
   * lies inside the newest page, so the column's measured one-and-a-half
   * viewports would answer with the kept suffix alone; the ask is the
   * protocol's full page. The landing restores rows above the kept top, so
   * the column's outstanding count drains on it like any older page's.
   */
  it('asks the full page for a cut and counts its landing as a prepend', () => {
    const { server, chat, stop } = startedChat();
    primeCut(server, chat);
    server.send(
      page([turn('n1', big('n1', 3)), turn('n2', big('n2', 3)), turn('n3', big('n3', 3))], 'c1'),
    );
    chat.trim();
    const prepends = get(chat.value).prepends;

    expect(chat.older(2), 'the cut page is askable').toBe(true);
    expect(server.more().at(-1)?.turns, 'the ask is the full page').toBe(MORE_TURNS);
    server.send(
      page([turn('n1', big('n1', 3)), turn('n2', big('n2', 3)), turn('n3', big('n3', 3))], 'c1'),
    );
    expect(get(chat.value).prepends, 'the cut landing is a prepend').toBe(prepends + 1);
    stop();
  });

  /**
   * **A pushed empty record with a cursor is authoritative and asks no
   * page.** The record's named cursor is the whole newest window, even empty.
   */
  it('walks the floor cursor when a fresh catch-up record is an empty tail window', () => {
    const { server, chat, stop } = startedChat();
    server.send(catchUp([], 'c1'));
    expect(newestReads(server), 'the pushed page is authoritative').toBe(0);
    expect(get(chat.value).loaded, 'the empty record loaded the conversation').toBe(true);
    expect(server.more(), 'the empty tail window sends the below-floor read').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: 'c1', turns: MORE_TURNS },
    ]);
    stop();
  });

  /**
   * **A pushed record naming another occupant is the swap the page missed.**
   * The `session_replaced` frame can be lost with a ring overflow; the pushed
   * record names occupant B and its own conversation page seeds the chat,
   * asking no page of its own.
   */
  it('a swap asks no page and the pushed record conversation seeds it', () => {
    for (const shown of [true, false]) {
      const { server, chat, stop } = startedChat();
      // The conversation is running occupant A. Its fill ask is answered empty
      // so no ask is in flight when the push lands.
      server.send(recordOf('occupant-A', [turn('t1', 'old words')], 'c0'));
      server.send(page([], 'c0'));
      expect(words(chat), 'the old occupant draws').toContain('old words');
      if (!shown) chat.leaving();
      const newest = newestReads(server);

      server.send(catchUpOf('occupant-B', [turn('t2', 'new words')], 'c1'));

      expect(newestReads(server), 'the swap asked a newest page').toBe(newest);
      const drawn = words(chat);
      expect(drawn, 'the new occupant draws').toContain('new words');
      expect(drawn, 'and the old one is gone').not.toContain('old words');
      expect(get(chat.value).sessionId, 'the pushed occupant is noted').toBe('occupant-B');
      if (!shown) chat.showing();
      expect(newestReads(server), 'showing after the swap asked a page').toBe(newest);
      stop();
    }
  });

  /**
   * **The pushed swap page is the newest page.** Its rows are what the
   * successor holds, so it bounds a trim like any newest page: a window over
   * the budget is cut from this page's floor and re-fetched whole.
   */
  it('arms the cut from the pushed swap record page', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('occupant-A', [turn('t1', 'old words')], 'c0'));
    server.send(page([], 'c0'));
    server.send(
      catchUpOf(
        'occupant-B',
        [turn('b1', big('b1')), turn('b2', big('b2')), turn('b3', big('b3'))],
        'c1',
      ),
    );
    chat.trim();
    expect(chat.older(), 'the pushed page is cut and re-fetched whole').toBe(true);
    expect(server.more().at(-1)?.before, 'by the newest page itself').toBe(null);
    stop();
  });

  /**
   * **An ask-bearing answer naming a new occupant is the swap a reconnect
   * missed.** A reconnect after an offline `/new`, `/resume` or respawn is
   * answered by the re-subscribe with the new occupant's record; the chat
   * must reset to it rather than folding its page onto the occupant it left.
   */
  it('swaps to a new occupant named by an ask-bearing answer', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('occupant-A', [turn('t1', 'old words')], 'c0'));
    server.send(page([], 'c0'));
    expect(words(chat), 'precondition: the old occupant draws').toContain('old words');
    const newest = newestReads(server);

    server.send(recordOf('occupant-B', [turn('t2', 'new words')], 'c1', true));

    expect(get(chat.value).sessionId, 'the new occupant is noted').toBe('occupant-B');
    expect(words(chat), 'the new occupant draws').toContain('new words');
    expect(words(chat), 'the old occupant is gone').not.toContain('old words');
    expect(get(chat.value).turns.at(-1)?.running, 'the running state is taken').toBe(true);
    expect(newestReads(server), 'the answer asked a newest page').toBe(newest);
    stop();
  });

  /**
   * **An answer naming an occupant the chat already left is still dropped.**
   * A push owns the swap reset, and an ask-bearing answer naming the occupant
   * that push replaced ran before the push - adopting it would wipe the live
   * conversation.
   */
  it('drops an answer naming the occupant a push already replaced', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('occupant-A', [turn('t1', 'old words')], 'c0'));
    server.send(page([], 'c0'));
    server.send(catchUpOf('occupant-B', [turn('t2', 'current words')], 'c1'));
    expect(words(chat), 'precondition: the pushed occupant draws').toContain('current words');
    const newest = newestReads(server);

    server.send(recordOf('occupant-A', [turn('t3', 'stale words')], 'c2'));

    expect(get(chat.value).sessionId, 'the left occupant was adopted again').toBe('occupant-B');
    expect(words(chat), 'the live conversation was wiped').toContain('current words');
    expect(words(chat), 'the stale answer was folded').not.toContain('stale words');
    expect(newestReads(server), 'the stale answer asked a page').toBe(newest);
    stop();
  });

  /**
   * **A reconnect answer naming an occupant this chat left is a return, not
   * a stale answer.** The socket dropped after another client moved the seat
   * back to a session this chat held before; the re-subscribe answer is newer
   * than the leave and its page replaces the occupant the chat was left on.
   */
  it('swaps to a previously-left occupant named by a reconnect answer', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('occupant-A', [turn('t1', 'old words')], 'c0'));
    server.send(page([], 'c0'));
    server.send(catchUpOf('occupant-B', [turn('t2', 'current words')], 'c1'));
    expect(words(chat), 'precondition: the pushed occupant draws').toContain('current words');

    server.reach('closed');
    server.reach('open');
    server.send(recordOf('occupant-A', [turn('t3', 'returned words')], 'c2'));

    expect(get(chat.value).sessionId, 'the returned occupant is adopted').toBe('occupant-A');
    expect(words(chat), 'the returned page is drawn').toContain('returned words');
    expect(words(chat), 'the crossed occupant is gone').not.toContain('current words');
    stop();
  });

  /**
   * **The left-occupant ring is bounded at eight.** Once more than eight
   * occupants have been left, the oldest is forgotten and a stale answer
   * naming it is treated like one naming a new occupant (the swap runs); the
   * recent left occupants still block a stale swap back.
   */
  it('forgets the oldest left occupant once the ring is full', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('occupant-0', [turn('t0', 'start')], null));
    // Leave eight occupants (0..7) across the swaps: the ring holds exactly
    // its cap, so occupant-0 still blocks.
    for (let i = 1; i <= 8; i += 1) {
      server.update({ session_replaced: { key: ORCHESTRATOR, session_id: `occupant-${i}` } });
    }
    const beforeFull = server.more().length;
    server.send(recordOf('occupant-0', [turn('t0', 'still kept')], null, true));
    expect(get(chat.value).sessionId, 'the oldest of eight left occupants still blocks').toBe(
      'occupant-8',
    );
    expect(server.more().length, 'and the stale answer asks nothing').toBe(beforeFull);

    // Leave occupant-8 too: the ring holds nine, evicting occupant-0.
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'occupant-9' } });
    const asked = server.more().length;

    // The most recent left occupant (8) still blocks a stale swap back.
    server.send(recordOf('occupant-8', [turn('t8', 'stale words')], null, true));
    expect(get(chat.value).sessionId, 'the most recent left occupant still blocks').toBe(
      'occupant-9',
    );
    expect(server.more().length, 'and the stale answer asks nothing').toBe(asked);
    expect(words(chat), 'and the stale page is not folded').not.toContain('stale words');

    // The oldest left occupant (0) was evicted, so it reads as the successor.
    server.send(recordOf('occupant-0', [turn('t0', 'old words')], null, true));
    expect(get(chat.value).sessionId, 'the evicted id is taken as the successor').toBe(
      'occupant-0',
    );
    expect(server.more().length, 'and the swap page asks nothing').toBe(asked);
    expect(words(chat), 'and the successor page folds').toContain('old words');
    stop();
  });

  /**
   * **Adopting a left occupant frees its slot in the ring.** A returning
   * occupant adopted among eight left ids must remove that id before
   * recording the one the swap just left, so the oldest genuinely-left id
   * keeps its place and still blocks a stale swap back.
   */
  it('keeps the oldest left occupant when a returning occupant is adopted', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('occupant-0', [turn('t0', 'start')], null));
    for (let i = 1; i <= 8; i += 1) {
      server.update({ session_replaced: { key: ORCHESTRATOR, session_id: `occupant-${i}` } });
    }
    // Held is occupant-8; the left ring holds all eight earlier ids (0..7).
    server.send(catchUpOf('occupant-4', [turn('t4', 'returned words')], null));
    expect(get(chat.value).sessionId, 'the handoff returns to the left occupant').toBe(
      'occupant-4',
    );
    expect(words(chat), 'and draws its page').toContain('returned words');

    const asked = server.more().length;
    server.send(recordOf('occupant-0', [turn('t0', 'stale words')], null, true));
    expect(get(chat.value).sessionId, 'the oldest left occupant still blocks').toBe('occupant-4');
    expect(server.more().length, 'and no read is asked').toBe(asked);
    expect(words(chat), 'and the stale page is not folded').not.toContain('stale words');
    stop();
  });

  /**
   * **A faulted pushed record after a swap asks the page instead.** The
   * `session_replaced` swap emptied the chat and left its page to the pushed
   * record; when that push faults, the pending expectation is cleared and the
   * newest-page read goes out rather than leaving the seat unloaded.
   */
  it('asks the page again when a pushed record faults after a swap', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('old', [turn('t1', 'old words')], null));
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } });
    expect(get(chat.value).loaded, 'precondition: the swap emptied the chat').toBe(false);
    const before = newestReads(server);

    server.refuse('snapshot_push', 'the pushed record could not be built in time', ORCHESTRATOR);

    expect(newestReads(server), 'the faulted push asked a newest page').toBe(before + 1);
    server.send(page([turn('n1', 'next words')], 'c1'));
    expect(words(chat), 'the page the fault asked for draws').toContain('next words');
    expect(get(chat.value).loaded, 'the conversation loaded again').toBe(true);
    stop();
  });

  it('asks on return when a hidden swap push faults', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('old', [turn('t1', 'old words')], null));
    chat.leaving();
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } });
    const before = newestReads(server);

    server.refuse('snapshot_push', 'the pushed record could not be built in time', ORCHESTRATOR);

    expect(newestReads(server), 'a hidden seat asks nothing on the fault').toBe(before);
    chat.showing();
    expect(newestReads(server), 'the return asks the page instead of waiting on the push').toBe(
      before + 1,
    );
    stop();
  });

  /**
   * **A swap restarts the empty-page beat.** The retry backoff belonged to the
   * walk over the occupant that left; the successor's first empty page arms
   * the first beat rather than a doubled one carried across the swap.
   */
  it('restarts the empty-page beat after an occupant swap', () => {
    vi.useFakeTimers();
    try {
      const { server, chat, stop } = startedChat();
      // Old occupant: an empty newest page arms its first beat.
      server.send(page([], null));
      expect(get(chat.value).reaskAt, 'precondition: the old occupant armed a beat').not.toBeNull();
      server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } });
      // The pushed record faults, so the chat asks its newest page.
      server.refuse('snapshot_push', 'the pushed record could not be built in time', ORCHESTRATOR);
      const before = Date.now();
      server.send(page([], null));
      expect(get(chat.value).reaskAt, 'the new occupant arms the first beat again').toBe(
        before + 2_000,
      );
      stop();
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **A held seat subscription owns the recovery read.** The seat watcher's
   * fresh read answers the fault, and its snapshot carries the conversation
   * page the chat takes - so the chat issues no newest-page read of its own.
   */
  it('leaves the recovery read to a held seat subscription', () => {
    const server = fakeConnection();
    // A held seat subscription, as a live seat watcher keeps on the connection.
    server.connection.subscribe({ session: ORCHESTRATOR });
    const { chat, stop } = startedChat(server);
    server.send(recordOf('old', [turn('t1', 'old words')], null));
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } });
    expect(get(chat.value).loaded, 'precondition: the swap emptied the chat').toBe(false);
    const before = newestReads(server);

    server.refuse('snapshot_push', 'the pushed record could not be built in time', ORCHESTRATOR);

    expect(newestReads(server), 'the held seat subscription owns the recovery read').toBe(before);
    server.send(recordOf('next', [turn('n1', 'next words')], 'c1'));
    expect(words(chat), 'the fresh seat snapshot loads the chat').toContain('next words');
    expect(get(chat.value).loaded, 'the conversation loaded from the fresh snapshot').toBe(true);
    stop();
  });

  /**
   * **A refused seat recovery folds into the chat.** When the pushed record
   * faults and the held seat watcher owns the recovery read, a refused
   * subscribe for that seat is the recovery's answer: the chat must reflect
   * it so the refused no-row state draws Retry and the retry asks the newest
   * page.
   */
  it('folds a refused seat recovery into the conversation', () => {
    const server = fakeConnection();
    server.connection.subscribe({ session: ORCHESTRATOR });
    const { chat, stop } = startedChat(server);
    server.send(recordOf('old', [turn('t1', 'old words')], null));
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } });
    expect(get(chat.value).loaded, 'precondition: the swap emptied the chat').toBe(false);
    const before = newestReads(server);
    server.refuse('snapshot_push', 'the pushed record could not be built in time', ORCHESTRATOR);
    expect(newestReads(server), 'precondition: the watcher owns the recovery read').toBe(before);

    const why = 'forge holds no session for TestOrg/proj/orchestrator';
    server.refuse('subscribe', why, ORCHESTRATOR, { session: ORCHESTRATOR });

    const held = get(chat.value);
    expect(held.refused, 'the refused recovery draws on the conversation').toBe(why);
    expect(held.loaded, 'the refusal loaded the conversation').toBe(true);
    expect(held.turns, 'the refused state draws no rows, so its Retry control is offered').toEqual(
      [],
    );
    expect(chat.retryRefused(), 'the Retry control asks again').toBe(true);
    expect(server.more().at(-1), 'the retry asks the newest page').toEqual(
      expect.objectContaining({ kind: 'more', conversation: ORCHESTRATOR, before: null }),
    );
    stop();
  });

  /**
   * **A fresh seat snapshot clears the owed recovery.** A later subscribe
   * refusal is unrelated and must not fold a stale refusal over the loaded
   * conversation.
   */
  it('clears the owed seat recovery when a fresh seat snapshot answers', () => {
    const server = fakeConnection();
    server.connection.subscribe({ session: ORCHESTRATOR });
    const { chat, stop } = startedChat(server);
    server.send(recordOf('old', [turn('t1', 'old words')], null));
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } });
    server.refuse('snapshot_push', 'the pushed record could not be built in time', ORCHESTRATOR);

    server.send(recordOf('next', [turn('n1', 'next words')], 'c1'));
    expect(get(chat.value).loaded, 'the fresh seat snapshot loaded the conversation').toBe(true);
    expect(words(chat), 'the fresh seat snapshot page landed').toContain('next words');

    server.refuse('subscribe', 'a later subscribe was refused', ORCHESTRATOR, {
      session: ORCHESTRATOR,
    });
    expect(
      get(chat.value).refused,
      'a later subscribe refusal does not fold a stale recovery refusal',
    ).toBeNull();
    expect(words(chat), 'the loaded conversation stays').toContain('next words');
    stop();
  });

  /**
   * **A released-before-answer sentence is bookkeeping, not a refusal.** The
   * socket sends it, seat-named and with no subject, when a refresh or
   * unsubscribe cancelled the superseded ask; it must not fold a refused
   * recovery into the conversation, and the owed seat recovery stays owed so
   * a later genuine refusal still folds.
   */
  it('does not fold a released-before-answer frame as a refused seat recovery', () => {
    const server = fakeConnection();
    server.connection.subscribe({ session: ORCHESTRATOR });
    const { chat, stop } = startedChat(server);
    server.send(recordOf('old', [turn('t1', 'old words')], null));
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } });
    server.refuse('snapshot_push', 'the pushed record could not be built in time', ORCHESTRATOR);

    server.refuse('subscribe', RELEASED_BEFORE_ANSWER, ORCHESTRATOR);

    expect(
      get(chat.value).refused,
      'a released-before-answer sentence folded as a conversation refusal',
    ).toBeNull();
    expect(get(chat.value).loaded, 'the released frame loaded the conversation').toBe(false);

    const why = 'a later subscribe was refused';
    server.refuse('subscribe', why, ORCHESTRATOR, { session: ORCHESTRATOR });
    expect(get(chat.value).refused, 'the released frame cleared the owed seat recovery').toBe(why);
    stop();
  });

  /**
   * **An occupant swap clears the owed seat recovery.** After the swap the
   * owed flag belongs to the retired occupant; a later subscribe refusal must
   * not fold a stale refusal over the new chat.
   */
  it('clears the owed seat recovery on an occupant swap', () => {
    const server = fakeConnection();
    server.connection.subscribe({ session: ORCHESTRATOR });
    const { chat, stop } = startedChat(server);
    server.send(recordOf('old', [turn('t1', 'old words')], null));
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } });
    server.refuse('snapshot_push', 'the pushed record could not be built in time', ORCHESTRATOR);

    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'third' } });
    server.refuse('subscribe', 'a later subscribe was refused', ORCHESTRATOR, {
      session: ORCHESTRATOR,
    });

    expect(get(chat.value).refused, 'the swap did not clear the owed seat recovery').toBeNull();
    stop();
  });

  /**
   * **A newest-page ask the conversation makes on its own is visible on the
   * record.** The Retry control of a refused conversation that draws no rows
   * (zero turns, or held turns that fold to no rows) reads it, so an automatic
   * ask (here the `snapshot_push` fault's read) must show while it is out and
   * clear when the page answers.
   */
  it('reports a newest-page ask in flight from an automatic ask', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('old', [turn('t1', 'old words')], null));
    expect(get(chat.value).newestAskInFlight, 'precondition: no ask is out').toBe(false);

    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } });
    server.refuse('snapshot_push', 'the pushed record could not be built in time', ORCHESTRATOR);
    expect(get(chat.value).newestAskInFlight, 'the faulted push asks a newest page').toBe(true);

    server.send(page([turn('n1', 'next words')], 'c1'));
    expect(get(chat.value).newestAskInFlight, 'the answer left the ask in flight').toBe(false);
    stop();
  });

  /**
   * **A snapshot with no conversation cursor is a malformed record.** It is
   * reported and asks no page; no read repairs a missing handle.
   */
  it('reports a snapshot with no conversation cursor and asks no page', () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    for (const data of [
      { header: {}, conversation: { turns: [turn('t1', 'words')] } },
      { header: {} },
      // **The field is ABSENT, not null**: the record is malformed and
      // reported, and no read is asked to repair it.
      { header: {}, conversation: { turns: [turn('t1', 'first')], compaction_count: 0 } },
    ]) {
      const { server, chat, stop } = startedChat();
      server.send({
        kind: 'snapshot',
        subject: { session: ORCHESTRATOR },
        ask: 0,
        data,
      });
      expect(server.more(), 'a malformed snapshot asked a page').toEqual([]);
      expect(get(chat.value).loaded, 'the malformed record loaded nothing').toBe(false);
      stop();
    }
    expect(warn, 'the malformed record was not reported').toHaveBeenCalled();
    warn.mockRestore();
  });

  /**
   * **A malformed snapshot naming another occupant is reported and changes
   * nothing.** A swap record without a conversation cursor cannot be taken;
   * resetting the chat on it would wipe the held conversation for nothing.
   */
  it('reports a malformed swap snapshot and keeps the held conversation', () => {
    for (const push of [undefined, 'replacement'] as const) {
      const label = push ?? 'ask';
      const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
      const { server, chat, stop } = startedChat();
      server.send(recordOf('occupant-A', [turn('t1', 'old words')], 'c0'));
      server.send(page([], 'c0'));
      expect(words(chat), 'precondition: the old occupant draws').toContain('old words');
      const newest = newestReads(server);
      const asked = server.more().length;

      server.send({
        kind: 'snapshot',
        subject: { session: ORCHESTRATOR },
        ...(push === undefined ? { ask: 0 } : { push }),
        data: {
          header: { session_id: 'occupant-B' },
          conversation: { turns: [turn('t2', 'new words')] },
        },
      });

      expect(warn, `${label} swap: the malformed record was not reported`).toHaveBeenCalled();
      expect(get(chat.value).sessionId, `${label} swap: the occupant stays`).toBe('occupant-A');
      expect(get(chat.value).loaded, `${label} swap: the held window stays loaded`).toBe(true);
      expect(words(chat), `${label} swap: the held conversation stays`).toContain('old words');
      expect(words(chat), `${label} swap: the malformed page is not folded`).not.toContain(
        'new words',
      );
      expect(server.more().length, `${label} swap: no read is asked`).toBe(asked);
      expect(newestReads(server), `${label} swap: no newest read is asked`).toBe(newest);
      warn.mockRestore();
      stop();
    }
  });

  /**
   * **A valid swapped empty page replaces and seeds with no re-ask.** An empty
   * conversation carrying a cursor is authoritative and asks no newest page.
   */
  it('replaces on a valid swapped empty page and seeds it without a re-ask', () => {
    for (const push of [undefined, 'replacement'] as const) {
      const label = push ?? 'ask';
      const { server, chat, stop } = startedChat();
      server.send(recordOf('occupant-A', [turn('t1', 'old words')], 'c0'));
      server.send(page([], 'c0'));
      const asked = server.more().length;

      server.send({
        kind: 'snapshot',
        subject: { session: ORCHESTRATOR },
        ...(push === undefined ? { ask: 0 } : { push }),
        data: {
          header: { session_id: 'occupant-B' },
          conversation: { turns: [], cursor: null, compaction_count: 0, handoff: null },
        },
      });

      expect(get(chat.value).sessionId, `${label} swap: the successor is adopted`).toBe(
        'occupant-B',
      );
      expect(get(chat.value).loaded, `${label} swap: the empty page loaded the successor`).toBe(
        true,
      );
      expect(words(chat), `${label} swap: the old conversation is gone`).not.toContain('old words');
      expect(server.more().length, `${label} swap: the empty page asks nothing`).toBe(asked);
      stop();
    }
  });

  /**
   * **A pushed record naming another occupant is the swap**, with its running
   * state noted and its own page folded with no read.
   *
   * **The recovered swap notes the occupant and its running state.** The
   * view's swap effect keys on the session id, so a recovery that reset the
   * conversation without noting it leaves the effect unfired - no latest
   * open, a stale anchor, no running mark.
   *
   * **A recovered swap folds the pushed record's page.** The record is the
   * server's current full record, so its own conversation seeds the successor
   * with no read of its own.
   */
  it('takes a pushed record naming another occupant as the swap', () => {
    const cases: Array<{
      name: string;
      seed: (server: ReturnType<typeof fakeConnection>) => void;
      cursor: string | null;
      running: boolean;
      check: (
        server: ReturnType<typeof fakeConnection>,
        chat: Chat,
        newest: number,
        name: string,
      ) => void;
    }> = [
      {
        name: 'notes the occupant and its running state on a recovered swap',
        seed: (server) => {
          server.send(recordOf('occupant-A', [turn('t1', 'old words')], 'c0'));
          server.send(page([], 'c0'));
        },
        cursor: 'c1',
        running: true,
        check: (_server, chat, _newest, name) => {
          expect(get(chat.value).sessionId, `${name}: the occupant is noted`).toBe('occupant-B');
          expect(get(chat.value).turns.at(-1)?.running, `${name}: the running state is kept`).toBe(
            true,
          );
        },
      },
      {
        name: 'folds the pushed record page on a recovered swap',
        seed: (server) => {
          server.send(recordOf('occupant-A', [turn('t1', 'old words')], 'c0'));
          server.send(page([], 'c0'));
        },
        cursor: 'c1',
        running: false,
        check: (_server, chat, _newest, name) => {
          const drawn = words(chat);
          expect(drawn, `${name}: the successor is not blank`).toContain('new words');
          expect(drawn, `${name}: and the old one is gone`).not.toContain('old words');
        },
      },
      {
        name: 'takes a pushed record naming another occupant as the swap',
        seed: (server) => {
          server.send(recordOf('occupant-A', [turn('t1', 'old words')], null));
        },
        cursor: null,
        running: true,
        check: (server, chat, newest, name) => {
          expect(get(chat.value).sessionId, `${name}: the occupant is noted`).toBe('occupant-B');
          expect(newestReads(server), `${name}: the swap asked a newest page`).toBe(newest);
          const drawn = words(chat);
          expect(drawn, `${name}: the new occupant draws`).toContain('new words');
          expect(drawn, `${name}: and the old one is gone`).not.toContain('old words');
          expect(get(chat.value).turns.at(-1)?.running, `${name}: the running state is kept`).toBe(
            true,
          );
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      held.seed(server);
      const newest = newestReads(server);

      server.send(catchUpOf('occupant-B', [turn('t2', 'new words')], held.cursor, held.running));

      held.check(server, chat, newest, held.name);
      stop();
    }
  });

  /**
   * **A pushed record naming a previously-left occupant is a return.** The
   * server's current record names the successor even when this conversation
   * held it before and left it.
   */
  it('swaps to a previously-left occupant named by a pushed record', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('occupant-A', [turn('t1', 'old words')], null));
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'occupant-B' } });
    server.send(recordOf('occupant-B', [turn('t2', 'current words')], null));
    server.send(page([turn('t2', 'current words')], null));
    const newest = newestReads(server);

    server.send(catchUpOf('occupant-A', [turn('t3', 'returned words')], null, true));

    expect(get(chat.value).sessionId, 'the returned occupant is noted').toBe('occupant-A');
    expect(newestReads(server), 'the swap asked a newest page').toBe(newest);
    expect(words(chat), 'the crossed occupant is gone').not.toContain('current words');
    expect(words(chat), 'the returned occupant draws its own page').toContain('returned words');
    expect(get(chat.value).turns.at(-1)?.running, 'the running state is kept').toBe(true);
    stop();
  });

  /**
   * **A one-row page with a cursor asks the page above it.** The fill is the
   * first landing's own read, and the direction the landing carries is what
   * says it is a newest page rather than a crossing.
   */
  it('asks the page above a one-row first landing', () => {
    const { server, stop } = startedChat();
    server.send(record([turn('t1', 'one turn')], 'c1'));
    expect(server.more().at(-1)?.before, 'the fill asks from the record cursor').toBe('c1');
    stop();
  });

  /**
   * **A newer stamped snapshot pays a standing cut.** The snapshot is the
   * seat's own answer, asked with no cursor, so the page as it stands now is
   * the whole newest window and the cut is over - the next pull goes by the
   * held cursor, not back for the page again.
   *
   * **A newer stamped snapshot that does not repeat the held row starts a
   * walk.** The plain subscribe answer is taken when its page is newer than
   * everything held, and the turns it does not carry are the gap the walk
   * closes - from the snapshot's own cursor.
   */
  it('starts a walk and pays a standing cut from a newer stamped snapshot', () => {
    const cases: Array<{
      name: string;
      seed: () => PageTurn[];
      cursor: string | null;
      trim: boolean;
      snap: () => PageTurn;
      check: (server: ReturnType<typeof fakeConnection>, name: string, asked: number) => void;
    }> = [
      {
        name: 'starts a walk from a newer stamped snapshot',
        // Two rows, so the first landing's fill does not ask; no ask is in
        // flight when the snapshot lands.
        seed: () => [
          rowAt('t1', 'the held turn', '2026-12-06T10:00:00.000Z'),
          rowAt('t1b', 'and another', '2026-12-06T10:05:00.000Z'),
        ],
        cursor: 'c-held',
        trim: false,
        snap: () => rowAt('t2', 'a newer turn', '2026-12-06T11:00:00.000Z'),
        check: (server, name, asked) => {
          expect(server.more().length, `${name}: the snapshot landing starts the walk`).toBe(
            asked + 1,
          );
          expect(server.more().at(-1)?.before, `${name}: from the snapshot cursor`).toBe('c-snap');
        },
      },
      {
        name: 'pays a standing cut from a newer stamped snapshot',
        seed: () => {
          return [
            rowAt('t1', big('t1'), '2026-12-06T10:00:00.000Z'),
            rowAt('t1b', big('t1b'), '2026-12-06T10:05:00.000Z'),
          ];
        },
        cursor: null,
        trim: true,
        snap: () => rowAt('t2', `t2 ${'x'.repeat(3 << 20)}`, '2026-12-06T11:00:00.000Z'),
        check: (server, name) => {
          // The cut is cleared by the snapshot, so the walk the landing starts
          // asks by the page cursor rather than for the cut's page again.
          expect(
            server.more().at(-1)?.before,
            `${name}: the cut is paid and the walk asks by cursor`,
          ).toBe('c-snap');
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      server.send(page(held.seed(), held.cursor));
      if (held.trim) chat.trim();
      const asked = server.more().length;
      server.send(record([held.snap()], 'c-snap'));
      held.check(server, held.name, asked);
      stop();
    }
  });

  /**
   * **A swap clears a standing cut.** The cut named a row of the conversation
   * that is going; carried over, its re-fetch would ask for the successor's
   * page with no cursor instead of walking from the successor's own handle.
   *
   * **A standing cut does not outlive its occupant.** The new conversation
   * walks its own cursor rather than asking for the old page.
   */
  it('clears a standing cut when the occupant changes', () => {
    vi.useFakeTimers();
    const cases: Array<{
      name: string;
      afterSwap: (server: ReturnType<typeof fakeConnection>, chat: Chat, name: string) => void;
    }> = [
      {
        name: 'clears a standing cut when the occupant changes',
        afterSwap: (server, _chat, name) => {
          server.send(page([turn('m1', 'one')], 'd1'));

          // The new page's own fill pulls the history above it by its cursor;
          // a standing cut would have made that pull the old page's null ask.
          expect(
            server.more().at(-1)?.before,
            `${name}: the new conversation walks its own cursor, not the old cut page`,
          ).toBe('d1');
        },
      },
      {
        name: 'clears a standing cut when the occupant swaps',
        afterSwap: (server, chat, name) => {
          // The successor's page is empty and names no handle. A cut carried
          // over survives an empty landing (that is what paces a failed
          // re-fetch), so only the swap's own clear can end it - and an ended
          // cut asks nothing once the empty beat has passed.
          server.send(page([], null));
          const before = server.more().length;
          vi.advanceTimersByTime(2_000);
          expect(chat.older(), `${name}: the successor has no cut to re-fetch`).toBe(false);
          expect(server.more().length, `${name}: and nothing is asked`).toBe(before);
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      primeCut(server, chat, `${held.name}: the newest page is asked again`);
      server.send(
        page([turn('n1', big('n1', 3)), turn('n2', big('n2', 3)), turn('n3', big('n3', 3))], 'c1'),
      );
      chat.trim();
      server.update({ session_replaced: { key: ORCHESTRATOR } });
      held.afterSwap(server, chat, held.name);
      stop();
    }
  });

  /**
   * **A seeded newest page is cuttable.** A seat opened with history lands
   * the subscribe's page as the newest page; the seed floor bounds the
   * older-run path only, so the cut reaches the page and the no-cursor ask
   * brings the dropped turns back.
   */
  it('cuts a seeded newest page, which the seed floor no longer keeps whole', () => {
    const { server, chat, stop } = startedChat();
    const seeded = (): ServerMessage =>
      page([turn('n1', big('n1', 3)), turn('n2', big('n2', 3)), turn('n3', big('n3', 3))], 'c1');
    server.send(seeded());
    expect(get(chat.value).bytes, 'the seeded page is over the window').toBeGreaterThan(
      HISTORY_WINDOW_BYTES,
    );

    chat.trim();

    const kept = get(chat.value).turns.map((row) => row.key);
    expect(kept[0], 'the seeded page is cut').not.toBe('n1');
    expect(kept.at(-1), 'the live turn stays').toBe('n3');
    expect(chat.older(), 'the cut page is askable').toBe(true);
    expect(server.more().at(-1)?.before, 'by the page itself').toBe(null);
    server.send(seeded());
    expect(
      get(chat.value).turns.map((row) => row.key),
      'the dropped turns come back',
    ).toEqual(['n1', 'n2', 'n3']);
    stop();
  });

  /**
   * **A failed cut re-fetch keeps its pacing.** The empty-page beat sits in
   * front of the cut's ask, so a page that answers empty is not re-asked on
   * every scroll event. The cut is kept and retried after the beat: an empty
   * answer restored nothing; if it cleared the cut, the cursor walk would ask
   * the page above and the dropped turns would be skipped for the seat's
   * life.
   *
   * **A cut's failed re-fetch retries itself.** The column's fill refuses to
   * act on an overflowing column - exactly the column a cut leaves - so its
   * reaskAt timer cannot be the cut's retry; `retryCut` asks the page again
   * once the empty-page beat has passed.
   */
  it('retries a cut page after the empty-page beat or paces the older walk', () => {
    vi.useFakeTimers();
    const cases: Array<{
      name: string;
      beforeTrim?: (chat: Chat, name: string) => void;
      afterTrim: (server: ReturnType<typeof fakeConnection>, chat: Chat, name: string) => void;
    }> = [
      {
        name: 'paces a failed cut re-fetch',
        afterTrim: (server, chat, name) => {
          expect(chat.older(), `${name}: the cut page is asked`).toBe(true);
          server.send(page([], null));
          expect(chat.older(), `${name}: the retry is paced, not one ask per scroll`).toBe(false);
        },
      },
      {
        name: 'keeps the cut when its re-fetch comes back empty and retries after the beat',
        afterTrim: (server, chat, name) => {
          expect(chat.older(), `${name}: the cut page is askable`).toBe(true);
          expect(server.more().at(-1)?.before, `${name}: the ask is the page itself`).toBe(null);

          // The re-fetch fails: an empty page with no handle.
          server.send(page([], null));
          expect(chat.older(), `${name}: the failed re-fetch is paced, not repeated at once`).toBe(
            false,
          );

          vi.advanceTimersByTime(2_000);
          expect(chat.older(), `${name}: the beat asks for the page again`).toBe(true);
          expect(
            server.more().at(-1)?.before,
            `${name}: and the ask is still the page itself`,
          ).toBe(null);
        },
      },
      {
        name: 'retryCut asks the cut page again once the beat has passed',
        beforeTrim: (chat, name) => {
          expect(chat.retryCut(), `${name}: no cut, no retry`).toBe(false);
        },
        afterTrim: (server, chat, name) => {
          expect(chat.older(), `${name}: the cut page is askable`).toBe(true);
          server.send(page([], null));
          expect(chat.retryCut(), `${name}: the beat still paces it`).toBe(false);
          vi.advanceTimersByTime(2_000);
          expect(chat.retryCut(), `${name}: the cut is asked again`).toBe(true);
          expect(server.more().at(-1)?.before, `${name}: by the page itself`).toBe(null);
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      held.beforeTrim?.(chat, held.name);
      primeCut(server, chat, `${held.name}: the newest page is asked again`);
      server.send(
        page([turn('n1', big('n1', 3)), turn('n2', big('n2', 3)), turn('n3', big('n3', 3))], 'c1'),
      );
      chat.trim();
      held.afterTrim(server, chat, held.name);
      stop();
    }
  });

  /**
   * **The cut does not take an in-play row.** A turn the frames built has no
   * page behind it: `more` with no cursor cannot restore it, so the cut stops
   * above the first one after the page's floor even when the window is still
   * over budget.
   */
  it('the cut guard reads live, running and held rows as in play', () => {
    expect(inPlayRow({ live: true }), 'a frame-built turn').toBe(true);
    expect(inPlayRow({ running: true }), 'a running mark').toBe(true);
    expect(inPlayRow({ held: true }), 'the pile held send').toBe(true);
    expect(inPlayRow({}), 'a settled page row').toBe(false);
    expect(inPlayRow(undefined), 'no row').toBe(false);
  });

  it('does not cut an in-play row', () => {
    const { server, chat, stop } = startedChat();
    const live = (id: string, mb: number): SessionUpdate => ({
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'user',
          uuid: id,
          message: { role: 'user', content: [{ type: 'text', text: big(id, mb) }] },
        },
      },
    });
    primeCut(server, chat);
    server.send(page([turn('n1', big('n1', 1)), turn('n2', big('n2', 1))], 'c1'));
    // Two frames open turns of their own: the first is in play, the second is
    // the live turn the floor already keeps. The first settles so the second
    // opens a row of its own rather than joining it.
    server.update(live('u-live1', 5));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: endedAs('r-live1') } });
    server.update(live('u-live2', 5));
    const before = get(chat.value).turns.map((row) => row.key);
    expect(before, 'the page and both live turns are held').toHaveLength(4);

    chat.trim();

    const kept = get(chat.value).turns.map((row) => row.key);
    expect(kept[0], 'the page rows are cut').not.toBe('n1');
    expect(kept, 'and the in-play row is not').toContain(before[2]);
    stop();
  });

  /**
   * **A cut's landing takes the page's own handle.** The newest page can move
   * on between the cut and its re-fetch (new turns push its window forward);
   * the held cursor names the place above the OLD page, so taking it would
   * start the walk above the cut's oldest rows and skip them.
   */
  it('takes the page handle on a cut landing, not the old page cursor', () => {
    const { server, chat, stop } = startedChat();
    primeCut(server, chat);
    server.send(
      page([turn('n1', big('n1', 3)), turn('n2', big('n2', 3)), turn('n3', big('n3', 3))], 'c1'),
    );
    chat.trim();
    expect(chat.older(), 'the cut page is askable').toBe(true);
    // The page moved on: its window now starts at the kept turns and carries
    // a new one, under a handle of its own.
    server.send(
      page([turn('n2', big('n2', 3)), turn('n3', big('n3', 3)), turn('n4', big('n4', 3))], 'c2'),
    );
    expect(get(chat.value).cursor, "the walk above starts from the landing's own handle").toBe(
      'c2',
    );
    expect(chat.older(), 'and it is askable').toBe(true);
    expect(server.more().at(-1)?.before, 'from that handle').toBe('c2');
    stop();
  });

  /**
   * **The kept floor takes the newest page's own cursor.** A repeated row is
   * handed back as the object already held, so its `before` still names the
   * page that first fetched it - and after a refresh that page is stale. The
   * trim keeps the newest page whole, so when the kept top IS its first row
   * the ask above the window is the refresh's cursor, not the row's old stamp.
   */
  it('asks from the page cursor once a cut page is re-fetched', () => {
    const { server, chat, stop } = startedChat();
    const refreshed = (): ServerMessage =>
      page(
        [turn('s1', big('s1', 4)), turn('s2', big('s2', 1)), turn('x1', big('x1', 4))],
        'above-C',
      );
    // The seed is the newest page, so its first row is the newest-page floor.
    server.send(page([turn('s1', big('s1', 4)), turn('s2', big('s2', 1))], 'top'));
    // A refresh repeats both rows from the page - reusing the held objects -
    // and brings one turn that is over the window on its own. The page's own
    // handle names the place above its first row.
    expect(chat.refresh(), 'the newest page is asked again').toBe(true);
    server.send(refreshed());
    // An older page lands above the floor, and the trim goes back to it.
    chat.following(false);
    expect(chat.older(), 'the reader pulls the page above').toBe(true);
    server.send(page([turn('o1', big('o1', 1))], 'above-o1'));

    chat.trim();

    // The refreshed page is cut at its floor, and its own ask pays the cut
    // back; the walk above then starts from the page's handle, not a row's
    // stale stamp.
    expect(chat.older(), 'the cut page is askable').toBe(true);
    expect(server.more().at(-1)?.before, 'by the page itself').toBe(null);
    server.send(refreshed());
    expect(
      get(chat.value).turns.map((row) => row.key),
      'the cut page comes back whole',
    ).toEqual(['s1', 's2', 'x1']);
    expect(chat.older(), 'the stretch above the page is askable').toBe(true);
    expect(server.more().at(-1)?.before, 'from the refreshed page cursor').toBe('above-C');
    stop();
  });

  /**
   * **A newest page counts toward the window.** A reconnect's newest page
   * carries turns this client missed; a count that only took the walk's pages
   * left the window blind to them, so repeated reconnects grew past it.
   */
  it('counts a newest page that lands over a loaded conversation', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('seed', 'seed words')], 'above-seed'));
    // The fresh open's fill ask is in flight; answer it so the refresh is the
    // next ask and its page lands as a newest one.
    server.send(page([turn('seed', 'seed words')], 'above-seed'));
    const before = get(chat.value).bytes;
    expect(chat.refresh(), 'the newest page is asked for').toBe(true);
    const fresh = `fresh ${'x'.repeat(1 << 20)}`;
    server.send(page([turn('seed', 'seed words'), turn('fresh', fresh)], 'above-seed'));

    expect(get(chat.value).bytes - before, 'the newest page is counted').toBeGreaterThan(500_000);
    stop();
  });

  /**
   * **The seed page is a floor too.** The subscribe's page is the one page no
   * `more` can return: its rows name the place above it. A later newest page
   * that carries only the running turn must not leave the seed above it
   * droppable, or the walk heads older and skips it (#2532 review A).
   */
  it('keeps the seed page when a newest landing carries only the live turn', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('p0', big('p0', 1)), turn('p1', big('p1', 1))], 'top'));
    const live = {
      type: 'assistant',
      uuid: 'live-1',
      message: {
        role: 'assistant',
        model: 'claude-opus-5',
        content: [{ type: 'text', text: big('live', 9) }],
      },
    };
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: live } });
    // The turn settles and a newest page carrying only the live turn re-bases
    // the newest-page floor onto it.
    expect(chat.refresh(), 'the newest page is asked for').toBe(true);
    server.send(page([{ key: null, messages: [live] }], 'top'));

    chat.trim();

    const held = get(chat.value);
    expect(
      held.turns.map((row) => row.key),
      'the seed page is still held',
    ).toEqual(expect.arrayContaining(['p0', 'p1']));
    expect(held.cursor, 'and its cursor names the page above the seed').toBe('top');
    expect(chat.older(), 'the page above the seed is askable').toBe(true);
    expect(server.more().at(-1)?.before, 'from the seed cursor').toBe('top');
    stop();
  });

  /**
   * **A seat nobody is drawing settles on its landings.** A seat the reader has
   * left keeps receiving pages; one that lands while it is away must not grow
   * it past the window (#2532 review B).
   */
  it('settles a seat nobody is drawing when a page lands', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t0', big('t0', 1))], 'cursor-0'));
    server.send(page([turn('t1', big('t1', 1))], 'cursor-1'));
    chat.leaving();
    expect(chat.older(), 'the left seat still walks').toBe(true);
    server.send(page([turn('t2', big('t2', 10))], 'cursor-2'));

    const held = get(chat.value);
    expect(held.bytes, 'the left seat holds its window').toBeLessThanOrEqual(HISTORY_WINDOW_BYTES);
    expect(
      held.turns.map((row) => row.key),
      'the oversized page is dropped',
    ).not.toContain('t2');
    stop();
  });

  /**
   * **A page is dropped whole or not at all.** A page with one huge row and a
   * couple of small ones must not lose just the big row to the budget: its
   * rows share one cursor, so a partial drop is a partial skip (#2532 review E).
   */
  it('never splits a page at the window boundary', () => {
    const { server, chat, stop } = startedChat();
    // Two seed turns, so the fresh open's fill has nothing to ask for and the
    // next ask is the test's own.
    server.send(page([turn('s0', big('s0', 0.1)), turn('s1', big('s1', 0.1))], 'cursor-0'));
    chat.following(false);
    expect(chat.older(), 'the reader pulls a page of three rows').toBe(true);
    server.send(
      page(
        [turn('h0', big('h0', 7)), turn('h1', big('h1', 0.5)), turn('h2', big('h2', 0.5))],
        'cursor-1',
      ),
    );

    chat.trim();

    const keys = get(chat.value).turns.map((row) => row.key);
    // A turn-wise trim would keep h1/h2 under the budget; the page's rows go
    // together.
    expect(keys, 'the page goes whole, never in part').not.toContain('h0');
    expect(keys, 'and its small rows go with it').not.toContain('h1');
    expect(keys, 'and the seed stays').toContain('s0');
    stop();
  });

  /**
   * **A live frame is counted against the window when it lands.** The frame's
   * own weight is what the trim sees; a count that ignores it lets a running
   * seat pass the budget (#2532 review F). Exactly its own JSON, so a count
   * that adds nothing - or adds the frame twice - is a different number.
   */
  it('counts a live frame by its own bytes, exactly', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t0', 'the seed')], 'cursor-0'));
    const before = get(chat.value).bytes;
    const frame = said('x'.repeat(1 << 20));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: frame } });

    expect(get(chat.value).bytes - before, 'the frame adds its own weight').toBe(
      (JSON.stringify(frame) ?? '').length,
    );
    stop();
  });

  /**
   * **A frame the pile pulls back leaves the count.** A retraction removes a
   * row's messages; the window is recomputed from what is left, so it does not
   * keep paying for a prompt that moved (#2532 review F) - back to the byte
   * the conversation held before the frame arrived.
   */
  it('takes a retracted frame out of the window count', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t0', 'the seed')], 'cursor-0'));
    const before = get(chat.value).bytes;
    const text = `retracted ${'x'.repeat(1 << 20)}`;
    const uuid = 'retract-1';
    server.update({
      chat_appended: {
        key: ORCHESTRATOR,
        msg: { type: 'user', uuid, message: { role: 'user', content: [{ type: 'text', text }] } },
      },
    });
    expect(get(chat.value).bytes, 'the frame was counted first').toBeGreaterThan(before);
    server.update({ prompt_queued: { key: ORCHESTRATOR, uuid, text, source: 'you' } });

    expect(get(chat.value).bytes, 'the pulled row leaves the count whole').toBe(before);
    stop();
  });

  /**
   * **A frame held back for the turn it will open is counted once.** The
   * conversation keeps it (rule 25) and counts it while it waits; the turn
   * that opens with it rides it without adding its weight a second time
   * (#2532 review F).
   */
  it('counts a held frame once, when it is held and when it rides a turn', () => {
    const { server, chat, stop } = startedChat();
    const held = {
      type: 'system',
      subtype: 'init',
      uuid: 'held-1',
      note: 'held-back '.padEnd(1 << 20, 'x'),
    };
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: held } });
    expect(get(chat.value).bytes, 'the held frame counts its own weight').toBe(
      (JSON.stringify(held) ?? '').length,
    );

    const opener = {
      type: 'user',
      uuid: 'open-1',
      message: { role: 'user', content: [{ type: 'text', text: 'opens the turn' }] },
    };
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: opener } });
    expect(get(chat.value).bytes, 'and the riding frame is not counted twice').toBe(
      (JSON.stringify(held) ?? '').length + (JSON.stringify(opener) ?? '').length,
    );
    expect(get(chat.value).turns, 'the two frames are one turn').toHaveLength(1);
    stop();
  });

  /**
   * **A waiting frame survives an empty newest page.** A seat with no turn yet
   * can answer a refresh with an empty page - the real server sends a null
   * cursor for it - and the frame waiting for the turn that will carry it is
   * still held, so the landing's count must include it (`heldBytes`, not the
   * turns alone).
   */
  it('counts a waiting frame across an empty newest page', () => {
    const { server, chat, stop } = startedChat();
    const waiting = { type: 'system', subtype: 'init', uuid: 'waiting-1', note: 'quiet line' };
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: waiting } });
    server.send(page([], null));

    expect(get(chat.value).bytes, 'the empty page does not lose the waiting frame').toBe(
      (JSON.stringify(waiting) ?? '').length,
    );
    stop();
  });

  /**
   * A return page heals a held live turn whose counter frames it missed.
   *
   * The strip draws its clock from the held row and its thinking count from
   * the counter frames the row carries - so a held turn that grew without
   * them (the frames crossed while the seat was away) shows a ticking clock
   * and no count until a page puts them back. The maintainer saw exactly that on
   * 2026-10-09: "the duration just appeared... thinking tokens does not
   * appear."
   */
  it('heals a held live turn with the counters a return page carries', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one')], 'c1'));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('working') } });

    chat.leaving();
    chat.showing();
    server.send(
      page([{ key: 't1', messages: [typed('one'), said('working'), counted(40)] }], 'c1'),
    );

    const turns = get(chat.value).turns;
    const units = fold(turns[turns.length - 1]?.messages ?? [], null, true, false);
    const report = units.at(-1) as
      { kind?: string; info?: { thinking_tokens?: number | null } } | undefined;
    expect(
      report?.info?.thinking_tokens,
      'the counters the page carries reach the running row',
    ).toBe(40);
    stop();
  });

  /**
   * A completion keeps the live row while the record still says a turn is in
   * flight: the CLI ends a turn per delivered prompt, so a mid-turn message
   * fires `turn_complete` while the seat is still running - and taking that
   * frame as the end killed the clock and the thinking count until a
   * remount (the maintainer, 2026-10-09: "the thinking tokens... is also very finicky").
   */
  it('keeps the live row through a completion the record says is not the end', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one')], null));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('working') } });
    // The core's own record says the seat has a turn in flight.
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: { turn_in_flight: true } },
    });

    server.update({ turn_complete: { key: ORCHESTRATOR } });

    expect(
      get(chat.value).turns.at(-1)?.running,
      'the completion is one queued prompt ending, not the seat',
    ).toBe(true);
    stop();
  });

  /**
   * A fresh open keeps asking until history joins the newest turn.
   *
   * A page is twenty TURNS - and a seat whose running turn is giant fills
   * that whole page alone, so a first open drew the newest turn and nothing
   * above it (the maintainer, 2026-10-09: "it is only showing me the latest one... not
   * able to pull down the older messages"). The fill asks for what is above
   * once, from the page's own cursor, and stops as soon as a landing brings
   * settled turns with it.
   */
  it('a fresh open keeps asking until history joins the newest turn', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t9', 'the newest turn')], 'above-cursor'));
    expect(
      server.more().at(-1),
      'a page that brought nothing but the newest turn asks for the history above it',
    ).toEqual({ kind: 'more', conversation: ORCHESTRATOR, before: 'above-cursor', turns: 20 });

    const asked = server.more().length;
    server.send(page([turn('t7', 'seven'), turn('t8', 'eight')], 'older-cursor'));
    const keys = get(chat.value).turns.map((row) => row.key);
    expect(keys, 'the history above draws with the newest turn').toEqual(['t7', 't8', 't9']);
    expect(server.more().length, 'and the fill stops once a landing brings history with it').toBe(
      asked,
    );
    stop();
  });

  /**
   * A tail no page can carry walks nothing: a `forge_notice` row is written
   * on this page and nowhere else, and a forge-minted tail is written to the
   * transcript as an attachment row - not a user row under its id - so no
   * page can answer for a turn keyed by it. A row with no id at all is no
   * forge id either (`uuidOf` answers null and the carriable rule must read
   * that as "not minted"); a turn is no target only when EVERY message is
   * forge's own, so one minted row beside an ordinary one still leaves the
   * turn carriable.
   */
  const carriableCases: Array<{
    name: string;
    tail: PageTurn;
    landing: ServerMessage;
    walked: number;
    moveWhat: string;
    extra?: (server: ReturnType<typeof fakeConnection>, chat: Chat, name: string) => void;
  }> = [
    {
      name: 'walks nothing for a tail that is only notices',
      // The seat's own page carries the notice tail. A refresh then answers
      // with a newest page the held state does not reach, so the walk's
      // target is computed - and only the notice filter keeps it from asking.
      tail: {
        key: 'n1',
        messages: [
          { type: 'system', subtype: 'forge_notice', severity: 'warning', text: 'a notice' },
        ],
      },
      landing: page([turn('t2', 'a new turn'), turn('t2b', 'and another')], 'c1'),
      walked: 0,
      moveWhat: 'a notice-only tail has nothing in the transcript to walk for',
      extra: (_server, chat, name) => {
        expect(words(chat), `${name}: and the notice still draws`).toContain('a notice');
      },
    },
    {
      name: 'walks nothing for a tail forge minted',
      // **The incident's carrier**: a queued dispatch keeps the id in a
      // `queued_command` block's `source_uuid` and the row under the CLI's
      // own uuid - the file writes an attachment row, not a user row under
      // the prompt's id. The follow test covers the same id on the frame's
      // own `uuid`.
      tail: {
        key: 'n1',
        messages: [
          {
            type: 'user',
            uuid: 'c9351772-2ce7-4c28-88e1-6fcad33c0905',
            message: {
              role: 'user',
              content: [
                {
                  type: 'queued_command',
                  commandMode: 'prompt',
                  prompt: 'task board: thread w-1 holds no row',
                  source_uuid: 'forge_nudge_12_ab12cd34',
                },
              ],
            },
          },
        ],
      },
      // Two turns, and none of them the held nudge: the landing is a newest
      // page the held state does not reach, which is what starts a walk.
      landing: page([turn('n2', 'a new turn'), turn('n3', 'and another')], 'c1'),
      walked: 0,
      moveWhat: 'a forge-minted tail has nothing in the transcript to walk for',
      extra: (_server, chat, name) => {
        expect(words(chat), `${name}: and the nudge still draws`).toContain('holds no row');
      },
    },
    {
      name: 'walks nothing for a tail a forge minted prompt keyed',
      tail: {
        key: 'n1',
        messages: [
          {
            type: 'user',
            uuid: '0f57d1c0-5a1e-4b6e-9f71-3f0c2a8d9b41',
            message: {
              role: 'user',
              content: [
                {
                  type: 'queued_command',
                  commandMode: 'prompt',
                  prompt: 'queued words from the reader',
                  source_uuid: 'forge_prompt_9c2e',
                },
              ],
            },
          },
        ],
      },
      landing: page([turn('n2', 'a new turn'), turn('n3', 'and another')], 'c1'),
      walked: 0,
      moveWhat: 'a forge-minted prompt tail has nothing in the transcript to walk for',
    },
    {
      name: 'walks toward a target row that carries no id',
      // The first page's cursor is null, so no fill follows it; the row has no
      // uuid, which is the shape `uuidOf` answers null for.
      tail: {
        key: null,
        messages: [
          {
            type: 'user',
            message: { role: 'user', content: [{ type: 'text', text: 'words with no id' }] },
          },
        ],
      },
      landing: page([turn('n1', 'a new turn')], 'c1'),
      walked: 1,
      moveWhat: 'the id-less turn is a carriable target, and the walk asks for it',
      extra: (server, _chat, name) => {
        expect(server.more().at(-1)?.before, `${name}: from the landing above it`).toBe('c1');
      },
    },
    {
      name: 'walks toward a turn carrying a minted row beside ordinary ones',
      tail: {
        key: 'n1',
        messages: [
          {
            type: 'user',
            uuid: 'u-the queued dispatch',
            message: {
              role: 'user',
              content: [
                {
                  type: 'queued_command',
                  commandMode: 'prompt',
                  prompt: 'a queued dispatch',
                  source_uuid: 'forge_prompt_mixed',
                },
              ],
            },
          },
          {
            type: 'user',
            uuid: 'u-a reader word',
            message: { role: 'user', content: [{ type: 'text', text: 'a reader word' }] },
          },
        ],
      },
      landing: page([turn('n2', 'a new turn')], 'c0'),
      walked: 1,
      moveWhat: 'the mixed turn is a target, so the walk asks for it',
    },
  ];

  it.each(carriableCases)('$name', (held) => {
    const { server, chat, stop } = startedChat();
    server.send(page([held.tail], null));
    expect(chat.refresh(), `${held.name}: the newest page is asked again`).toBe(true);
    const asked = server.more().length;

    server.send(held.landing);
    expect(server.more().length, `${held.name}: ${held.moveWhat}`).toBe(asked + held.walked);
    held.extra?.(server, chat, held.name);
    stop();
  });

  /**
   * **A spent budget belongs to its target.** The walk stopped at its budget
   * on `tail`; every later newest landing recomputes a target, and without
   * the spent mark the same one would buy a fresh WALK_PAGES and the history
   * would come over again in whole budgets.
   */
  it('does not refund a walk target that spent its budget', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('tail', 'the tail')], null));
    expect(chat.refresh(), 'the newest page is asked again').toBe(true);
    // No other carriable turn ever lands, so the tail stays the walk's target
    // on every recomputation and the spent mark is the one under test.
    server.send(page([noticeTurn('n1', 1), noticeTurn('n2', 2)], 'c0'));
    for (let step = 0; step < WALK_PAGES; step += 1) {
      server.send(page([noticeTurn(`p${step}`, step)], `c${step + 1}`));
    }
    expect(
      server.more().filter((ask) => ask.kind === 'more' && ask.before !== null).length,
      'the walk spent its budget',
    ).toBe(WALK_PAGES);

    expect(chat.refresh(), 'a later newest page is asked again').toBe(true);
    const asked = server.more().length;
    server.send(page([noticeTurn('n3', 100), noticeTurn('n4', 101)], 'c-later'));
    expect(server.more().length, 'the spent target is not walked again').toBe(asked);
    stop();
  });

  /**
   * **A swap clears the spent marks with the conversation they bounded.** The
   * targets went with the old occupant, so a successor's gap toward a turn
   * under the same key is a fresh walk - the mark must not outlive what it
   * was spent on.
   */
  it('walks a target again after a swap cleared its spent mark', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('tail', 'the tail')], null));
    expect(chat.refresh(), 'the newest page is asked again').toBe(true);
    server.send(page([turn('n1', 'a new turn'), turn('n2', 'and another')], 'c0'));
    for (let step = 0; step < WALK_PAGES; step += 1) {
      server.send(
        page([turn(`p${step}a`, `x ${step}`), turn(`p${step}b`, `y ${step}`)], `c${step + 1}`),
      );
    }
    expect(
      server.more().filter((ask) => ask.kind === 'more' && ask.before !== null).length,
      'the walk spent its budget and marked the tail',
    ).toBe(WALK_PAGES);

    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } });
    // The successor holds the same turn key last, so a later gap targets it.
    server.send(page([turn('n3', 'the successor opens'), turn('tail', 'tail again')], null));
    expect(chat.refresh(), 'the successor page is asked again').toBe(true);
    const asked = server.more().length;
    server.send(page([turn('n4', 'a later turn')], 'c-later'));
    expect(server.more().length, 'the spent mark died with the swap').toBe(asked + 1);
    stop();
  });

  /**
   * **A walk that reached its target spends nothing.** Only a give-up marks
   * a target; a later disjoint newest page must be able to walk toward it
   * again when the gap re-opens.
   */
  it('does not spend a walk target it reached', () => {
    const records = capturePerf();
    const { server, chat, stop } = startedChat();
    server.send(page([turn('tail', 'the tail')], null));
    expect(chat.refresh(), 'the newest page is asked again').toBe(true);
    // No other carriable turn lands, so the tail stays the target throughout.
    server.send(page([noticeTurn('n1', 1), noticeTurn('n2', 2)], 'c0'));
    // The first step's answer carries the target, so the walk closes reached.
    server.send(
      page(
        [
          {
            key: 'tail',
            messages: [
              {
                type: 'user',
                uuid: 'u-the tail again',
                message: { role: 'user', content: [{ type: 'text', text: 'the tail again' }] },
              },
            ],
          },
        ],
        'c1',
      ),
    );
    const closing = records
      .filter((held) => held.kind === 'chat' && held.what === 'walk')
      .find((held) => held.stopped !== undefined);
    expect(closing?.stopped, 'the walk reached its target').toBe('reached');

    expect(chat.refresh(), 'a later newest page is asked again').toBe(true);
    const asked = server.more().length;
    server.send(page([noticeTurn('n3', 100), noticeTurn('n4', 101)], 'c-later'));
    expect(
      server.more().length,
      'the re-opened gap walks: a reached target is not spent',
    ).toBeGreaterThan(asked);
    stop();
  });

  /**
   * **A spent mark is the newest target's alone.** The give-up bounds the
   * turn it could not reach, not the seat: a landing that carries that turn
   * leaves the newer gap above it walkable, because the block is keyed on
   * the newest target rather than on the conversation. The mark itself stays
   * until its turn leaves the held set - the trimmed-away case below pins
   * that deletion.
   */
  it('walks a new gap once a landing carries the spent turn', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('tail', 'the tail')], null));
    expect(chat.refresh(), 'the newest page is asked again').toBe(true);
    server.send(page([turn('n1', 'a new turn'), turn('n2', 'and another')], 'c0'));
    for (let step = 0; step < WALK_PAGES; step += 1) {
      server.send(
        page([turn(`p${step}a`, `x ${step}`), turn(`p${step}b`, `y ${step}`)], `c${step + 1}`),
      );
    }
    expect(
      server.more().filter((ask) => ask.kind === 'more' && ask.before !== null).length,
      'the walk spent its budget on the tail',
    ).toBe(WALK_PAGES);

    // The landing carries the spent turn as its first row, so the walked
    // turns above it are now the newest gap.
    expect(chat.refresh(), 'a later newest page is asked again').toBe(true);
    const asked = server.more().length;
    server.send(
      page(
        [
          {
            key: 'tail',
            messages: [
              {
                type: 'user',
                uuid: 'u-the tail carried',
                message: { role: 'user', content: [{ type: 'text', text: 'the tail carried' }] },
              },
            ],
          },
          turn('n5', 'a later turn'),
        ],
        'c-carry',
      ),
    );
    expect(server.more().length, 'the newer gap above the spent turn walks').toBeGreaterThan(asked);
    stop();
  });

  /**
   * **A newer gap above a spent target still walks.** The give-up bounds the
   * turn it could not reach, not the seat: a landing whose newest carriable
   * turn has changed starts a walk of its own.
   */
  it('walks a newer gap above a walk target that spent its budget', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('tail', 'the tail')], null));
    expect(chat.refresh(), 'the newest page is asked again').toBe(true);
    server.send(page([turn('n1', 'a new turn'), turn('n2', 'and another')], 'c0'));
    for (let step = 0; step < WALK_PAGES; step += 1) {
      server.send(
        page([turn(`p${step}a`, `x ${step}`), turn(`p${step}b`, `y ${step}`)], `c${step + 1}`),
      );
    }
    expect(
      server.more().filter((ask) => ask.kind === 'more' && ask.before !== null).length,
      'the walk spent its budget on the tail',
    ).toBe(WALK_PAGES);

    expect(chat.refresh(), 'a later newest page is asked again').toBe(true);
    const asked = server.more().length;
    server.send(page([turn('n3', 'a later turn'), turn('n4', 'a later other')], 'c-later'));
    expect(
      server.more().length,
      'the newer held turn is a gap of its own, so a walk asks for it',
    ).toBeGreaterThan(asked);
    expect(server.more().at(-1)?.before, 'from the landing above it').not.toBeNull();
    stop();
  });

  /**
   * **A spent mark lifts when its turn leaves the held set.** A first landing
   * that folds no rows but carries a cursor leaves `seedFloor` null, and the
   * trim's run path maps a null seed floor to the whole list - so a walk
   * target CAN be trimmed away, contrary to the shape the earlier tests use.
   * The mark that outlived its turn must go with it, or a later gap bounded
   * by the same turn stays unwalkable for the seat's life.
   */
  it('walks a trimmed-away spent target again once it leaves the held set', () => {
    const records = capturePerf();
    const { server, chat, stop } = startedChat();
    // Shown, so the landings below do not trim on their own: the trim under
    // test is the explicit one, at the moment the walk has spent its budget.
    chat.showing();
    const big = 't'.repeat(5 << 20);
    // The empty first landing keeps `seedFloor` null; the fill it triggers
    // brings the big tail.
    server.send(page([], 'c0'));
    server.send(page([turn('tail', big)], 'c1'));
    expect(chat.refresh(), 'the newest page is asked again').toBe(true);
    server.send(page([turn('n1', 'a new turn'), turn('n2', 'and another')], 'c-split'));
    for (let step = 0; step < WALK_PAGES; step += 1) {
      server.send(page([turn(`w${step}`, `a walked page ${step}`)], `c${step + 1}`));
    }
    const limit = records
      .filter((held) => held.kind === 'chat' && held.what === 'walk')
      .find((held) => held.stopped === 'limit');
    expect(limit?.target, 'the walk spent its budget on the tail').toBe('tail');

    // The run path drops the tail (a null seed floor bounds nothing), and the
    // re-landing's compare deletes the mark its turn left behind.
    chat.trim();
    expect(words(chat), 'the run path dropped the trimmed tail').not.toContain(big);
    expect(chat.refresh(), 'the newest page is asked again').toBe(true);
    server.send(page([turn('tail', 'the tail again')], 'c5'));
    // The re-landing arms a walk on n2, the newest held carriable turn; close
    // it so its ask does not stand at the final count.
    server.send(page([turn('n2', 'and another')], 'c-reach'));
    expect(
      records.some(
        (held) => held.kind === 'chat' && held.what === 'walk' && held.stopped === 'reached',
      ),
      'the n2 walk closed reached',
    ).toBe(true);

    // A fresh disjoint landing walks toward the tail again - only if the
    // spent mark was deleted when its turn left the held set. Without the
    // deletion the mark blocks this walk, so no ask goes out.
    expect(chat.refresh(), 'the newest page is asked again').toBe(true);
    const asked = server.more().length;
    server.send(page([turn('n9', 'a later turn')], 'c-final'));
    expect(server.more().length, 'the trimmed-away spent mark no longer blocks a walk').toBe(
      asked + 1,
    );
    expect(server.more().at(-1)?.before, 'and the walk asks from the final landing').toBe(
      'c-final',
    );
    stop();
  });

  /**
   * **A retarget is a new walk, with a full budget.** The desktop's catch-up
   * lands a newest page the held state does not reach while the tail's walk
   * is mid-gap: the target moves to the newest held carriable turn, the old
   * walk closes `retarget`, and the new target gets WALK_PAGES steps of its
   * own rather than the spent walk's remainder.
   *
   * **A landing that finds a different target closes the armed walk.** Its
   * step lines would otherwise stand with no closing line while the new
   * target starts a budget of its own.
   */
  it('gives a retargeted walk a full budget and closes the armed walk', () => {
    const cases: Array<{
      name: string;
      run: (records: PerfRecord[], server: ReturnType<typeof fakeConnection>, name: string) => void;
    }> = [
      {
        name: 'gives a retargeted walk a full budget',
        run: (records, server, name) => {
          // Spend three steps of the tail's budget; the fourth ask is
          // outstanding when the catch-up lands.
          for (let step = 0; step < 3; step += 1) {
            server.send(
              page(
                [turn(`p${step}a`, `x ${step}`), turn(`p${step}b`, `y ${step}`)],
                `c${step + 1}`,
              ),
            );
          }
          const walked = (): number =>
            server.more().filter((ask) => ask.kind === 'more' && ask.before !== null).length;
          expect(walked(), `${name}: four steps were asked`).toBe(4);

          // The catch-up abandons the outstanding step and lands a newest page
          // disjoint from the held window: the target becomes the newest held
          // carriable turn, n2.
          server.send(catchUp([noticeOf('g0', 'a newest notice')], 'c-catch'));
          const retarget = records
            .filter((held) => held.kind === 'chat' && held.what === 'walk')
            .find((held) => held.stopped === 'retarget');
          expect(retarget?.target, `${name}: the tail walk closed retarget`).toBe('tail');
          expect(retarget?.step, `${name}: after four steps`).toBe(4);
          const asked = walked();
          expect(asked, `${name}: and the new walk asks from the catch-up`).toBe(5);

          // **A second disjoint newest landing recomputes the same target.** Its
          // page carries a notice too, so the newest held carriable turn is
          // still n2: the walk must neither close as another retarget nor
          // restart its budget from zero.
          server.send(catchUp([noticeOf('g1', 'another notice')], 'c-catch-2'));
          expect(
            records.filter(
              (held) => held.kind === 'chat' && held.what === 'walk' && held.stopped === 'retarget',
            ).length,
            `${name}: the same target is not closed as a new walk`,
          ).toBe(1);
          expect(walked(), `${name}: and the budget carries on from where it was`).toBe(asked + 1);

          // The two catch-ups superseded outstanding walk asks; their late
          // answers retire their own tombstones as unasked crossing landings.
          server.send(page([turn('late-0', 'superseded walk answer')], 'late-0'));
          server.send(page([turn('late-1', 'superseded walk answer')], 'late-1'));

          // The retargeted walk gets WALK_PAGES steps in all, then gives up.
          for (let step = 0; step < WALK_PAGES - 1; step += 1) {
            server.send(page([turn(`s${step}`, `a walked page ${step}`)], `d${step + 1}`));
          }
          expect(
            walked(),
            `${name}: the retargeted walk spent WALK_PAGES steps, not two budgets`,
          ).toBe(asked + WALK_PAGES - 1);
          const limit = records
            .filter((held) => held.kind === 'chat' && held.what === 'walk')
            .find((held) => held.stopped === 'limit');
          expect(limit?.target, `${name}: the new target spent its own budget`).toBe('n2');
          expect(limit?.step, `${name}: at its own WALK_PAGES`).toBe(WALK_PAGES);
        },
      },
      {
        name: 'closes the armed walk when a landing retargets it',
        run: (records, server, name) => {
          // The first step's answer lands a page; the walk asks its next step.
          server.send(page([turn('w1', 'a walked page')], 'c1'));
          // The return's catch-up page shares no frame, so the target is
          // computed again - and the held stretch now names a newer turn than
          // the tail.
          server.send(catchUp([turn('w2', 'another page')], 'c2'));

          const walks = records.filter((held) => held.kind === 'chat' && held.what === 'walk');
          const closing = walks.find((held) => held.stopped !== undefined);
          expect(closing?.stopped, `${name}: the armed target closes as retargeted`).toBe(
            'retarget',
          );
          expect(closing?.target, `${name}: naming the turn it was walking toward`).toBe('tail');
          const steps = walks.filter((held) => held.stopped === undefined);
          expect(
            steps.length,
            `${name}: and the new target steps under its own key`,
          ).toBeGreaterThan(1);
          expect(steps.at(-1)?.target, `${name}: which the walked turn now bounds`).not.toBe(
            'tail',
          );
        },
      },
    ];

    for (const held of cases) {
      probe?.stop();
      probe = null;
      const records = capturePerf();
      const { server, stop } = walkStarted();
      held.run(records, server, held.name);
      stop();
    }
  });

  /**
   * **A walk that never reaches its target stops at its budget.** This target
   * is a turn any page COULD carry but no page served does - the shape a cut
   * page and a synthetic answer leave - and the walk asks one page per
   * landing until the budget takes it. Without the bound this is the
   * 2026-12-06 storm: every landing asked the next page down and the history
   * came over page by page.
   */
  it('stops a walk that never reaches its target', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('tail', 'the tail')], null));
    expect(chat.refresh(), 'the newest page is asked again').toBe(true);
    server.send(page([turn('n1', 'a new turn'), turn('n2', 'and another')], 'c0'));

    const walked = (): number =>
      server.more().filter((ask) => ask.kind === 'more' && ask.before !== null).length;
    for (let step = 0; step < WALK_PAGES; step += 1) {
      expect(walked(), `step ${step + 1} was asked`).toBe(step + 1);
      server.send(
        page([turn(`p${step}a`, `x ${step}`), turn(`p${step}b`, `y ${step}`)], `c${step + 1}`),
      );
    }
    expect(walked(), 'the walk stops at its budget').toBe(WALK_PAGES);

    // A page that lands after the stop does not steer the walk: no ask is
    // waiting for it, so it folds without re-arming one - and folding one as
    // a newest page is what used to re-arm a walk.
    const before = server.more().length;
    server.send(page([turn('late', 'z')], 'c-late'));
    expect(server.more().length, 'and nothing asks after the stop').toBe(before);
    expect(
      get(chat.value).turns.map((held) => held.key),
      'a page with no ask still draws its turns (rule 25)',
    ).toContain('late');
    stop();
  });

  it('folds a null-token page through the untracked newest-landing path', () => {
    const { server, chat, stop } = startedChat();
    chat.leaving();

    // No ask in flight and no ledger token: the page is untracked, folded on
    // the newest-landing path with crossing false and asked false. It draws,
    // takes its handle and counts a landing; it steers no walk or cut.
    server.send(page([turn('t1', 'untracked one')], 'c1'));
    expect(get(chat.value).loaded, 'the untracked page loaded the conversation').toBe(true);
    expect(get(chat.value).turns.map((row) => row.key)).toEqual(['t1']);
    expect(get(chat.value).cursor, 'the untracked page took its handle').toBe('c1');
    expect(get(chat.value).pages, 'the untracked page counted as a landing').toBe(1);
    expect(get(chat.value).settledAsks, 'the untracked page settled no ask').toBe(0);

    // An internal ask whose ledger token is gone is still answered by the
    // null-token page so the slot cannot stay stuck, and the internal ask's
    // answer settles no column ask.
    expect(chat.refresh(), 'precondition: an internal newest ask goes out').toBe(true);
    dropAsks(server.connection);
    server.send(page([turn('t2', 'internal untracked answer')], 'c2'));
    expect(get(chat.value).turns.map((row) => row.key)).toEqual(['t1', 't2']);
    expect(chat.readOwed(), 'the untracked answer cleared the internal ask slot').toBe(false);
    expect(get(chat.value).cursor, 'the untracked answer took its handle').toBe('c2');
    expect(get(chat.value).settledAsks, 'the internal untracked answer settled no column ask').toBe(
      0,
    );

    // With a column-issued ask in flight whose ledger token is gone, the
    // null-token page is still taken as that ask's answer, and its settlement
    // counts once.
    expect(chat.older(), 'precondition: a column older ask goes out').toBe(true);
    chat.markColumnAsk();
    dropAsks(server.connection);
    server.send(page([turn('t3', 'column untracked answer')], 'c3'));
    expect(get(chat.value).turns.map((row) => row.key)).toEqual(['t3', 't1', 't2']);
    expect(chat.readOwed(), 'the untracked answer cleared the column ask slot').toBe(false);
    expect(get(chat.value).cursor, 'the untracked answer took its handle').toBe('c3');
    expect(get(chat.value).settledAsks, 'the untracked answer settled the column ask').toBe(1);
    stop();
  });

  /**
   * **A walk meets a standing cut once and still spends its budget on the
   * gap.** The newest page does not reach the held tail; the trim cuts inside
   * that page and arms the cut; the walk's next landing pays it once, without
   * a step; the walk then steps through WALK_PAGES pages and gives up at its
   * budget. A later refresh does not restart it.
   */
  it('pays the standing cut once and walks on to its budget', () => {
    const records = capturePerf();
    const { server, chat, stop } = startedChat();
    server.send(page([turn('tail', big('tail'))], null));
    expect(chat.refresh(), 'the newest page is asked again').toBe(true);
    server.send(page([turn('n1', big('n1')), turn('n2', big('n2'))], 'c0'));
    // The walk's first ask is outstanding; the trim cuts inside the newest
    // page and arms the cut, so the landing that answers the ask meets it.
    chat.trim();

    const answer = (before: string | null): void => {
      if (before === null) {
        // The cut's re-fetch is the newest page whole, restoring the row the
        // trim cut from it. It shares `n2` with the held set, so the walk is
        // not recomputed from it.
        server.send(page([turn('n1', big('n1')), turn('n2', big('n2'))], 'c0'));
        return;
      }
      const step = server.more().filter((ask) => ask.kind === 'more' && ask.before !== null).length;
      server.send(
        page(
          [turn(`p${step}a`, big(`p${step}a`)), turn(`p${step}b`, big(`p${step}b`))],
          `c${step + 1}`,
        ),
      );
    };
    // Answer the outstanding ask each round: the refresh's was answered above,
    // so the loop starts one past it and follows the walk wherever it asks.
    let answered = server.more().length - 1;
    let rounds = 0;
    while (answered < server.more().length && rounds < 60) {
      const ask = server.more()[answered];
      answered += 1;
      if (ask === undefined) break;
      answer(ask.before);
      rounds += 1;
    }

    // **The cut-under-walk branch was entered**: two no-cursor asks, the
    // refresh's and the cut's re-fetch. Without the pay the walk would have
    // stepped past the standing cut and never asked for the newest page again.
    expect(
      server.more().filter((ask) => ask.kind === 'more' && ask.before === null).length,
      'the cut was paid with the newest page once',
    ).toBe(2);
    const walks = records.filter((held) => held.kind === 'chat' && held.what === 'walk');
    const steps = walks.filter((held) => held.stopped === undefined);
    expect(
      steps.map((held) => held.step),
      'the cut pay spent no step, and the walk spent its budget on the gap',
    ).toEqual(Array.from({ length: WALK_PAGES }, (_, at) => at + 1));
    // **The cursor asks are the assertion that can fail on the pay.** Without
    // the pageCut branch the pay's landing would take a step, and the walk
    // would reach its budget after one fewer cursor ask.
    expect(
      server.more().filter((ask) => ask.kind === 'more' && ask.before !== null).length,
      'one cursor page per step, the pay on top',
    ).toBe(WALK_PAGES);
    const closing = walks.find((held) => held.stopped !== undefined);
    expect(closing?.stopped, 'the target was never carried, so the walk gave up').toBe('limit');
    expect(closing?.step, 'at its budget').toBe(WALK_PAGES);
    const trim = records.find((held) => held.kind === 'chat' && held.what === 'trim');
    expect(trim?.page_cut, 'and the trim cut inside the newest page').toBe(true);

    // A refresh after the give-up asks its own newest page and lands it; the
    // walked turns now bound a newer gap, so the walk starts over that gap
    // from the landing's cursor - never toward the spent turn.
    expect(chat.refresh(), 'a later newest page is asked again').toBe(true);
    server.send(page([turn('n3', big('n3')), turn('n4', big('n4'))], 'c-later'));
    expect(server.more().at(-1)?.before, 'the newer gap walks from its landing').toBe('c-later');
    stop();
  });

  /**
   * **A trim that only drops older runs takes no cut.** The record's
   * `page_cut` is the field that says the newest page was cut inside and the
   * cut armed; a run drop must not be drawn as one.
   */
  it('writes a run-dropping trim with no page cut', () => {
    const records = capturePerf();
    const { server, chat, stop } = startedChat();
    // The first landing's fill pulls an older page, which prepends above the
    // seed - the shape where the run path has something to drop. The helper's
    // uuid carries the text too, so a turn weighs about twice its content;
    // the sizes here leave the run drop alone under the window.
    server.send(page([turn('seed', big('seed', 2))], 'c1'));
    server.send(page([turn('older', big('older', 5))], 'c2'));
    expect(chat.refresh(), 'the newest page is asked again').toBe(true);
    server.send(page([turn('n1', big('n1', 0.5)), turn('n2', big('n2', 0.5))], 'c0'));
    chat.trim();

    const trim = records.find((held) => held.kind === 'chat' && held.what === 'trim');
    expect(trim, 'the trim is written').toBeDefined();
    expect(trim?.dropped, 'the older run was dropped').toBeGreaterThan(0);
    expect(trim?.page_cut, 'and no page was cut inside').toBe(false);
    stop();
  });

  /**
   * **The trim and the walk write from the conversation itself.** The `chat`
   * record is the only client-side witness of the storm; deleting either call
   * site would otherwise leave the suite green and the next occurrence
   * unreadable from the log.
   */
  it('writes the trim and the walk through the conversation', () => {
    const records = capturePerf();
    const { server, chat, stop } = startedChat();
    server.send(page([turn('tail', big('tail'))], null));
    expect(chat.refresh(), 'the newest page is asked again').toBe(true);
    server.send(page([turn('n1', big('n1')), turn('n2', big('n2'))], 'c0'));
    chat.trim();

    const chats = records.filter((held) => held.kind === 'chat');
    const trim = chats.find((held) => held.what === 'trim');
    expect(trim, 'the trim is written').toBeDefined();
    expect(trim?.session, 'under the seat it happened on').toBe('Busytools/forge/orchestrator');
    expect(trim?.bytes, 'the window before the cut').toBeGreaterThan(HISTORY_WINDOW_BYTES);
    expect(trim?.dropped, 'and the rows it dropped').toBeGreaterThan(0);
    expect(trim?.page_cut, 'the cut inside the newest page armed pageCut').toBe(true);
    const walk = chats.find((held) => held.what === 'walk');
    expect(walk?.target, 'the walk names its target').toBe('tail');
    expect(walk?.step, 'and the step it asked').toBe(1);
    stop();
  });

  /**
   * **A cut pay whose ask cannot go out closes the walk.** The pay branch
   * ignored `older()`'s answer, so a refused ask left the walk armed with no
   * closing line while the pay it thought it made never left.
   */
  it('closes the walk when its cut pay cannot go out', () => {
    const records = capturePerf();
    const { server, chat, stop } = startedChat();
    server.send(page([turn('tail', big('tail'))], null));
    expect(chat.refresh(), 'the newest page is asked again').toBe(true);
    server.send(page([turn('n1', big('n1')), turn('n2', big('n2'))], 'c0'));
    chat.trim();
    server.refuseAsks();

    // The first step's answer lands, meets the standing cut, and the pay it
    // asks for cannot go out.
    server.send(page([turn('w1', big('w1'))], 'c1'));
    const walks = records.filter((held) => held.kind === 'chat' && held.what === 'walk');
    expect(walks.at(-1)?.stopped, 'the unasked pay closes the walk as lost').toBe('lost');
    stop();
  });

  /**
   * **A standing cut is paid once, not stepped over.** The walk's next ask
   * would answer the cut with the newest page whole; that landing restores
   * the trimmed rows and can arm the cut again, so a walk stepping through it
   * would spend its budget moving the head - and the foot - one round at a
   * time. One pay per target, then the walk gives up.
   */
  it('pays a standing page cut once and stops the walk on the next', () => {
    const records = capturePerf();
    const { server, chat, stop } = startedChat();
    server.send(page([turn('tail', big('tail'))], null));
    expect(chat.refresh(), 'the newest page is asked again').toBe(true);
    server.send(page([turn('n1', big('n1')), turn('n2', big('n2'))], 'c0'));
    // The walk's first ask is outstanding; the trim cuts the newest page and
    // arms the cut, so that ask's landing meets it.
    chat.trim();
    server.send(page([turn('w1', big('w1'))], 'c1'));
    const pay = server.more().at(-1);
    expect(pay?.before, 'the cut is paid with the newest page').toBe(null);
    server.send(page([turn('n1', big('n1')), turn('n2', big('n2'))], 'c0'));
    expect(server.more().at(-1)?.before, 'the walk steps on after the pay').not.toBeNull();
    // The column trims again; this target's one cut was already paid.
    chat.trim();
    server.send(page([turn('w2', big('w2'))], 'c2'));

    const walks = records.filter((held) => held.kind === 'chat' && held.what === 'walk');
    expect(
      walks.filter((held) => held.stopped === undefined).map((held) => held.step),
      'the pay spent no step',
    ).toEqual([1, 2]);
    const closing = walks.find((held) => held.stopped !== undefined);
    expect(closing?.stopped, 'the second standing cut ends the walk').toBe('cut');
    expect(closing?.step, 'at the step it reached').toBe(2);
    stop();
  });

  /**
   * **An untracked page does not pay a cut.** Only the page the cut asked
   * for may clear it; a page that lands with no ask is not that answer, and
   * clearing it there leaves the cut's rows to the cursor walk, which cannot
   * reach them.
   */
  it('keeps a standing page cut when an unasked page lands under it', () => {
    const { server, chat, stop } = startedChat();
    // Two mebibytes of text per row: the window is over the budget, and the
    // cut leaves the newest page's last row held, so a later crossing can
    // reach it.
    // A held tail no page can carry (a forge notice), so no walk starts and
    // no ask is left in flight after the newest page lands.
    server.send(
      page(
        [
          {
            key: 'n0',
            messages: [
              {
                type: 'system',
                subtype: 'forge_notice',
                severity: 'info',
                text: big('notice', 2),
              },
            ],
          },
        ],
        null,
      ),
    );
    expect(chat.refresh(), 'the newest page is asked again').toBe(true);
    server.send(page([turn('n1', big('n1', 2)), turn('n2', big('n2', 2))], 'c0'));
    chat.trim();

    // The window is over and the cut is armed; this page has no ask to be
    // the answer to.
    const before = get(chat.value);
    server.send(page([turn('n3', big('n3', 2)), turn('n4', big('n4', 2))], 'c1'));
    expect(get(chat.value).prepends, 'the untracked page prepends nothing').toBe(before.prepends);
    // **An untracked page that REACHES the held rows keeps the held cursor.**
    // Only the page the cut asked for may take the page's own handle; an
    // unasked landing that shares a frame with what is held must leave the
    // cursor where the held window put it.
    const reaching = get(chat.value).cursor;
    server.send(page([turn('n2', big('n2', 2))], 'c2'));
    expect(get(chat.value).cursor, 'a reaching untracked page keeps the held cursor').toBe(
      reaching,
    );
    expect(get(chat.value).prepends, 'and still prepends nothing').toBe(before.prepends);
    expect(chat.older(), 'the cut is still owed its page').toBe(true);
    expect(server.more().at(-1)?.before, 'asked for by the newest page').toBe(null);
    stop();
  });

  it('leaves newest-landing lifecycle state alone on a crossing newest page', () => {
    const { server, chat, stop } = startedChat();
    server.send(
      record(
        [
          rowAt('r1', 'one', '2026-12-06T10:00:00.000Z'),
          rowAt('r2', 'two', '2026-12-06T11:00:00.000Z'),
        ],
        'c0',
      ),
    );

    // A newest ask superseded by a catch-up leaves a tombstone to answer late.
    expect(chat.refresh(), 'precondition: a newest ask goes out').toBe(true);
    server.send(
      catchUp(
        [
          rowAt('r2', 'two', '2026-12-06T11:00:00.000Z'),
          rowAt('r3', 'three', '2026-12-06T12:00:00.000Z'),
        ],
        'c2',
      ),
    );
    expect(get(chat.value).pages, 'precondition: two landings so far').toBe(2);

    // A crossing newest page with rows and a cursor must not bump the page
    // count; the trim tests below cover the page floor and handle it keeps.
    server.send(page([turn('x1', 'crossing row')], 'cx'));
    expect(get(chat.value).pages, 'the crossing newest page bumped no page count').toBe(2);
    expect(
      get(chat.value).turns.map((row) => row.key),
      'the crossing newest page still draws its rows',
    ).toContain('x1');

    // Leave a live ask refused so the record carries a refusal and an
    // untouched empty-page beat.
    expect(chat.refresh(), 'precondition: a live newest ask goes out').toBe(true);
    server.refuse('more', 'the conversation is gone', ORCHESTRATOR);
    const refusedBefore = get(chat.value);
    expect(refusedBefore.refused, 'precondition: the refusal is set').toBe(
      'the conversation is gone',
    );
    expect(refusedBefore.reaskAt, 'precondition: no retry beat is set').toBeNull();
    expect(refusedBefore.pages, 'precondition: page count before the crossing').toBe(2);

    // Queue a superseded newest tombstone for the crossing answer to retire.
    const key = subjectKey({ session: ORCHESTRATOR });
    const superseded = noteAsk(server.connection, key);
    forgetAsk(server.connection, key, superseded, { direction: 'newest', before: null });

    // The superseded newest answer is an empty page with no cursor: it must
    // not clear the refusal, stamp an empty-page beat or bump the page count.
    server.send(page([], null));
    const afterCrossing = get(chat.value);
    expect(afterCrossing.refused, 'the crossing empty page kept the refusal').toBe(
      'the conversation is gone',
    );
    expect(afterCrossing.reaskAt, 'the crossing empty page stamped no retry beat').toBeNull();
    expect(afterCrossing.pages, 'the crossing empty page bumped no page count').toBe(2);
    expect(
      chat.older(),
      'the crossing empty page stamped no empty-page beat, so older asks at once',
    ).toBe(true);
    stop();
  });

  it('keeps the armed retry beat when a crossing empty page lands', () => {
    vi.useFakeTimers();
    try {
      const { server, chat, stop } = startedChat();
      server.send(record([turn('t1', 'one'), turn('t2', 'two')], 'c0'));
      expect(chat.refresh(), 'precondition: a newest ask goes out').toBe(true);
      server.send(page([], null));
      const armed = get(chat.value);
      expect(armed.reaskAt, 'precondition: the empty read armed the retry beat').not.toBeNull();
      expect(armed.pages, 'precondition: the empty read counted a landing').toBe(2);
      const key = subjectKey({ session: ORCHESTRATOR });

      vi.advanceTimersByTime(500);
      const superseded = noteAsk(server.connection, key);
      forgetAsk(server.connection, key, superseded, { direction: 'newest', before: null });
      server.send(page([], null));

      const afterCrossing = get(chat.value);
      expect(afterCrossing.reaskAt, 'the crossing empty page kept the armed retry beat').toBe(
        armed.reaskAt,
      );
      expect(afterCrossing.pages, 'the crossing empty page bumped no page count').toBe(2);

      vi.advanceTimersByTime(1_500);
      expect(chat.older(), 'the crossing empty page did not widen the empty-page beat').toBe(true);
      stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it('cuts an over-budget window from the newest page floor after a crossing page', () => {
    const { server, chat, stop } = startedChat();
    server.send(
      page(
        [
          stampedRow('r1', 64, '2026-12-06T10:00:00.000Z'),
          stampedRow('r2', 64, '2026-12-06T11:00:00.000Z'),
        ],
        'c0',
      ),
    );
    expect(chat.refresh(), 'precondition: a newest ask goes out').toBe(true);
    server.send(
      page(
        [
          stampedRow('r1', 64, '2026-12-06T10:00:00.000Z'),
          stampedRow('r2', 64, '2026-12-06T11:00:00.000Z'),
        ],
        'c-handle',
      ),
    );
    // A superseded newest crossing brings a turn larger than the whole window.
    const key = subjectKey({ session: ORCHESTRATOR });
    const superseded = noteAsk(server.connection, key);
    forgetAsk(server.connection, key, superseded, { direction: 'newest', before: null });
    server.send(
      page([stampedRow('x1', HISTORY_WINDOW_BYTES + 1024, '2026-12-06T12:00:00.000Z')], 'cx'),
    );

    chat.trim();

    expect(
      get(chat.value).turns.map((row) => row.key),
      'the trim cut from the held newest page floor, not the crossing row',
    ).toEqual(['x1']);
    stop();
  });

  it('reads the kept top cursor from the held page cursor after a crossing page', () => {
    const { server, chat, stop } = startedChat();
    // The seed is the newest page, so its first row is the newest-page floor.
    server.send(page([stampedRow('r1', 64, '2026-12-06T10:00:00.000Z')], 'first-cursor'));
    // The fresh open's fill asks above; answer it with an older page heavy
    // enough that the trim drops it by run while keeping the floor row.
    server.send(
      page([stampedRow('o1', HISTORY_WINDOW_BYTES + 1024, '2026-12-06T09:00:00.000Z')], 'above-o1'),
    );
    expect(chat.refresh(), 'precondition: a newest ask goes out').toBe(true);
    server.send(
      page(
        [
          stampedRow('r1', 64, '2026-12-06T10:00:00.000Z'),
          stampedRow('r2', 64, '2026-12-06T11:00:00.000Z'),
        ],
        'page-handle',
      ),
    );
    const key = subjectKey({ session: ORCHESTRATOR });
    const superseded = noteAsk(server.connection, key);
    forgetAsk(server.connection, key, superseded, { direction: 'newest', before: null });
    server.send(page([stampedRow('x1', 64, '2026-12-06T12:00:00.000Z')], 'cx'));

    chat.trim();

    const held = get(chat.value);
    expect(
      held.turns.map((row) => row.key),
      'the older heavy run dropped and the held newest page stayed',
    ).toEqual(['r1', 'r2', 'x1']);
    expect(
      held.cursor,
      'the kept floor row asks from the held newest page cursor, not its stale before',
    ).toBe('page-handle');
    stop();
  });

  /**
   * **A stale ask cursor keeps a landing from clearing the cut.** A refused
   * 'more' forgets the ask but not the cursor it went out with, and the next
   * answer is not the cut's ask - so the cut stays owed, and the landing
   * neither pays it nor prepends.
   */
  it('keeps the cut when a refused ask leaves its cursor behind', () => {
    const { server, chat, stop } = startedChat();
    server.send(
      page(
        [
          {
            key: 'n0',
            messages: [
              { type: 'system', subtype: 'forge_notice', severity: 'info', text: big('notice') },
            ],
          },
        ],
        null,
      ),
    );
    expect(chat.refresh(), 'the newest page is asked again').toBe(true);
    server.send(
      page(
        [
          rowAt('n1', big('n1'), '2026-12-06T10:00:00.000Z'),
          rowAt('n2', big('n2'), '2026-12-06T10:05:00.000Z'),
        ],
        'c0',
      ),
    );
    expect(chat.older(), 'an older ask is made').toBe(true);
    chat.trim();
    server.refuse('more', 'the read failed', ORCHESTRATOR);
    const before = get(chat.value);

    // A newer stamped snapshot lands under the stale cursor. It is not the
    // cut's answer, so the cut must stay: the walk the landing arms finds the
    // cut still owed and pays it with the page itself, not with the
    // snapshot's cursor - which is what a cleared cut would ask.
    server.send(record([rowAt('n3', big('n3'), '2026-12-06T11:00:00.000Z')], 'c-snap'));
    expect(get(chat.value).prepends, 'the landing prepends nothing').toBe(before.prepends);
    expect(server.more().at(-1)?.before, 'the cut is still owed its page').toBe(null);
    stop();
  });

  /**
   * **A walk the column clears without a landing closes with a line.** Only
   * a stop writes one, so a swap, a dropped socket and a refused page each
   * used to leave a step line with no closing line - and the step count
   * unreadable.
   */
  it('closes a walk the occupant swap clears, naming the swap', () => {
    const records = capturePerf();
    const { server, stop } = walkStarted();
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'new' } });
    const walks = records.filter((held) => held.kind === 'chat' && held.what === 'walk');
    expect(
      walks.map((held) => held.stopped),
      'the step line is followed by its close',
    ).toEqual([undefined, 'replaced']);
    stop();
  });

  /**
   * **A clear with no walk armed writes nothing.** The guard is what keeps a
   * socket drop, a refused read or a swap from claiming a walk that never
   * existed - an empty conversation is not a walk cleared.
   */
  it('writes no walk line when no walk is armed', () => {
    const records = capturePerf();
    const { server, stop } = startedChat();
    server.send(page([turn('t1', 'one')], null));
    const walks = (): number =>
      records.filter((held) => held.kind === 'chat' && held.what === 'walk').length;

    server.reach('closed');
    expect(walks(), 'a dropped socket with no walk writes nothing').toBe(0);
    server.reach('open');
    server.refuse('more', 'the read failed', ORCHESTRATOR);
    expect(walks(), 'a refused read with no walk writes nothing').toBe(0);
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } });
    expect(walks(), 'a swap with no walk writes nothing').toBe(0);
    stop();
  });

  it('closes a walk a dropped socket strands, naming the lost ask', () => {
    const records = capturePerf();
    const { server, chat, stop } = walkStarted();
    server.reach('closed');
    const walks = records.filter((held) => held.kind === 'chat' && held.what === 'walk');
    expect(walks.at(-1)?.stopped, 'the dropped ask closes the walk').toBe('lost');

    // The answer to the dead ask arrives as an untracked page with no ask in
    // flight. It is not the walk's to use: it draws (rule 25) and asks
    // nothing.
    const before = server.more().length;
    server.send(page([turn('c1', 'an untracked page')], 'c-cross'));
    expect(server.more().length, 'an untracked page cannot advance a walk').toBe(before);
    expect(
      get(chat.value).turns.map((held) => held.key),
      'and it still draws its turns',
    ).toContain('c1');
    stop();
  });

  it('closes a walk a refused page strands, naming the lost ask', () => {
    const records = capturePerf();
    const { server, stop } = walkStarted();
    server.refuse('more', 'the transcript read failed', ORCHESTRATOR);
    const walks = records.filter((held) => held.kind === 'chat' && held.what === 'walk');
    expect(walks.at(-1)?.stopped, 'the refused ask closes the walk').toBe('lost');
    stop();
  });

  /**
   * **An untracked page cannot arm a walk.** Its direction is the default,
   * not an answer, and a walk armed from it would step on the next landing
   * that IS answered - an ask for a page nobody asked about. The untracked
   * page lands, then an answered page that reaches the held state (so it
   * computes no walk of its own) must not step one either.
   */
  it('does not arm a walk from an untracked page', () => {
    const records = capturePerf();
    const { server, chat, stop } = walkStarted();
    const walks = (): PerfRecord[] =>
      records.filter((held) => held.kind === 'chat' && held.what === 'walk');

    // The refusal closes the walk and leaves no ask in flight; the would-be
    // answer to the dead ask then lands untracked.
    server.refuse('more', 'the transcript read failed', ORCHESTRATOR);
    server.send(page([turn('c1', 'an untracked page')], 'c-cross'));
    const armed = walks().length;

    // An answered newest page that reaches the held state computes no walk of
    // its own. A walk armed by the untracked page above would surface here -
    // stepped, or closed - and this is where the guard is read.
    expect(chat.refresh(), 'the newest page is asked again').toBe(true);
    server.send(
      page(
        [
          {
            key: 'n2b',
            messages: [
              {
                type: 'user',
                uuid: 'u-and another',
                message: { role: 'user', content: [{ type: 'text', text: 'and another' }] },
              },
            ],
          },
        ],
        'c-reach',
      ),
    );
    expect(walks().length, 'no walk line comes from the crossing').toBe(armed);
    stop();
  });

  /**
   * **A failed read is not the history's end.** The below-floor read answers
   * an unresolvable anchor with zero rows and no cursor, and the fold keeps
   * the walk's cursor for it - so the closing line has to say the read was
   * lost, not that the history ran out.
   */
  it('names a zero-row read a lost walk, not the end', () => {
    const records = capturePerf();
    const { server, stop } = walkStarted();
    server.send(page([], null));
    const walks = records.filter((held) => held.kind === 'chat' && held.what === 'walk');
    expect(walks.at(-1)?.stopped, 'the failed read closes the walk as lost').toBe('lost');
    stop();
  });

  /**
   * **A step is a page the walk asked for.** `older()` can fail without
   * landing anything - a closing link is the everyday case - and counting
   * and writing the step first claimed a page that never went out and spent
   * a page of the budget on it.
   */
  it('does not spend a step on an ask that never went out', () => {
    const records = capturePerf();
    const { server, stop } = walkStarted();
    server.refuseAsks();
    // The first step's answer lands; the step it asks for next cannot go.
    server.send(page([turn('w1', 'a walked page')], 'c1'));

    const walks = records.filter((held) => held.kind === 'chat' && held.what === 'walk');
    expect(
      walks.map((held) => [held.step, held.stopped]),
      'one step went out, and the walk closed on the ask that did not',
    ).toEqual([
      [1, undefined],
      [1, 'lost'],
    ]);
    stop();
  });

  /**
   * A return whose ask was swallowed by one in flight fires when that ask
   * settles: the stale page is not the read a return needs, and the want
   * has to outlive it.
   */
  it("fires the return's ask once the in-flight one settles", () => {
    const { server, chat, stop } = startedChat();
    server.send(record([turn('t1', 'first')], null));

    // A drop lost frames, so a return to the seat holds a read of its own -
    // and the reconnect's ask is already in flight when the seat shows again.
    server.reach('closed');
    server.reach('open');
    chat.leaving();
    chat.showing();
    const asked = server.more().length;
    expect(asked, 'the reconnect asked the newest page').toBe(1);

    server.send(page([turn('t1', 'first')], null));
    expect(server.more().length, 'the held want fires on the settle').toBe(asked + 1);
    stop();
  });

  /**
   * A held return-want dies with the socket. The reconnect answers with an
   * ask of its own, so a want that outlived the drop fires a second ask at
   * the same core for the same page.
   */
  it('drops a held return-want when the socket goes', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    chat.refresh();
    chat.leaving();
    chat.showing();
    // The socket drops before the in-flight ask settles: the want goes with
    // it, and the reconnect's own subscribe is the read a return gets.
    server.reach('closed');
    const asked = server.more().length;
    server.reach('open');
    expect(server.more().length, 'the reconnect asks the newest page').toBe(asked + 1);
    server.send(page([turn('t1', 'first')], null));

    expect(server.more().length, 'and the want did not ask again').toBe(asked + 1);
    stop();
  });

  /**
   * A turn no page can put back survives the reach arm. A `forge_notice` line
   * lives in this conversation alone - the CLI wrote no row for it - so the
   * newest page a reconnect asks for carries no copy, and dropped with the
   * stale tail the row the reader was looking at is gone with no read that
   * can bring it back. The shown seat is the worst case: the reconnect's own
   * read is what empties it.
   */
  it('keeps the row the reader has when a reconnect re-serves around it', () => {
    const { server, chat, stop } = startedChat();
    // A notice on a seat with no turn yet opens its own row, which is its
    // only copy anywhere.
    server.update({ notice: { key: ORCHESTRATOR, severity: 'error', text: 'the plan is spent' } });

    // The socket drops and reconnects; the reconnect asks a newest page of
    // its own, and what lands shares no frame with what is held.
    server.reach('closed');
    server.reach('open');
    server.send(page([turn('t1', 'after the reconnect')], 'c1'));

    const drawn = words(chat);
    expect(drawn, 'the notice row is still drawn').toContain('the plan is spent');
    expect(drawn, 'and the newest page draws').toContain('after the reconnect');
    stop();
  });

  /**
   * The core's own line, which no transcript holds: the CLI never wrote a row
   * for it, so this store is the only place it can be drawn from.
   */
  it("draws the core's own line, at the severity it carries", () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    server.update({ notice: { key: ORCHESTRATOR, severity: 'error', text: 'Usage: /mode <id>' } });
    expect(get(chat.value).turns, 'the row it joined is the one that was there').toHaveLength(1);

    const row = get(chat.value).turns.at(-1);
    expect(JSON.stringify(row?.messages), 'the line is drawn in the turn it arrived in').toContain(
      'Usage: /mode <id>',
    );
    expect(JSON.stringify(row?.messages), 'and it carries the severity it came with').toContain(
      'forge_notice',
    );

    // Nothing to say is nothing to draw: a malformed frame must not put an
    // empty row in front of the reader. Read off the ROWS, not their count -
    // a line that got through joins the turn it arrived in, which leaves the
    // count where it was.
    const drawn = () => JSON.stringify(get(chat.value).turns.at(-1)?.messages);
    const before = drawn();
    server.update({ notice: { key: ORCHESTRATOR, severity: 'info', text: '' } });
    expect(drawn(), 'an empty line is not drawn').toBe(before);
  });

  /**
   * **A notice is one item, and its id keys it on both carriers.** The core
   * holds the line as a message of the seat's conversation (the frame's
   * top-level `uuid`), so a page attaching later reads it; the live frame
   * names the same id, and the row this store appends must carry it too or
   * the two draw under different keys.
   */
  it('keys a notice by the id its held copy carries', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    server.update({
      notice: { key: ORCHESTRATOR, id: 'forge_notice_7', severity: 'info', text: 'one line' },
    });

    const messages = JSON.stringify(get(chat.value).turns.at(-1)?.messages);
    expect(messages, 'the line is drawn').toContain('one line');
    expect(messages, 'under the id the held copy carries').toContain('forge_notice_7');
  });

  /**
   * The review activity notice is the same line one origin over (#1776): a
   * thread's review turn ended, the core batched the tally into the
   * reviewer's session, and no transcript row holds it - the view this client
   * replaced drew it as an info line and this store is the page's only place
   * to draw one.
   */
  it('draws the review activity notice as a line of its own', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    server.update({
      review_activity_notice: {
        key: ORCHESTRATOR,
        branch: 'feat',
        waiting: 1,
        message: 'review #1 · 1 replied',
      },
    });

    const row = get(chat.value).turns.at(-1);
    expect(JSON.stringify(row?.messages), 'the notice text is drawn').toContain(
      'review #1 · 1 replied',
    );
    expect(JSON.stringify(row?.messages), 'as the core own line, at info').toContain(
      'forge_notice',
    );

    // A notice with no words is the same rule as the empty core line: nothing.
    const drawn = () => JSON.stringify(get(chat.value).turns.at(-1)?.messages);
    const before = drawn();
    server.update({ review_activity_notice: { key: ORCHESTRATOR, branch: 'feat', waiting: 1 } });
    expect(drawn(), 'a wordless notice is not drawn').toBe(before);
  });

  /**
   * A connection failure draws its own line, not only the roster row's reason
   * (#1638): the answer of the view this client replaced, the raw why, or the
   * rate-limit explainer when the accounts are exhausted.
   */
  it('draws a connection failure, and the rate-limit explainer for one', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    server.update({
      connection_failed: {
        key: ORCHESTRATOR,
        message: 'connection to claude subprocess failed',
      },
    });

    const drawn = () => JSON.stringify(get(chat.value).turns.at(-1)?.messages);
    expect(drawn(), 'the why is drawn').toContain(
      'Connection failed: connection to claude subprocess failed',
    );
    expect(drawn(), 'as the core own line').toContain('forge_notice');

    server.update({
      connection_failed: { key: ORCHESTRATOR, message: 'All accounts are exhausted' },
    });
    expect(drawn(), 'a rate-limited failure draws the explainer instead').toContain(
      'Waiting for account reset; click another project or wait.',
    );
  });

  /**
   * A dispatch refused before it left the browser draws its line in the seat's
   * own column, where the click was made (#1638): the socket notes the loss
   * and this draws it, rather than the console alone.
   */
  it('draws a refused dispatch in its seat column, and not another seat one', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    const drawn = () => JSON.stringify(get(chat.value).turns.at(-1)?.messages);

    refused({ org: ORCHESTRATOR.org, project: ORCHESTRATOR.project, label: 'somebody-else' });
    expect(drawn(), 'another seat refusal stays out of this column').not.toContain('Not sent');

    refused(ORCHESTRATOR);
    expect(drawn(), 'the line is drawn').toContain('Not sent - the connection is down.');
    expect(drawn(), 'as the core own line').toContain('forge_notice');
    expect(drawn(), 'a warning').toContain('warning');

    const once = drawn();
    refused(ORCHESTRATOR);
    expect(drawn(), 'the same line twice in a row is one row').toBe(once);
  });

  /**
   * The service status the core watches for the whole install arrives keyless,
   * so it rides every seat's stream and each open conversation draws it as the
   * view this client replaced pushed it (#1638) - once per report, and a blank
   * report draws nothing.
   */
  it('draws a service-status report, once per report', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    const drawn = () => JSON.stringify(get(chat.value).turns.at(-1)?.messages);

    // A seat-addressed update for ANOTHER seat must stay out: the door
    // passing keyless updates did not open it to other seats' news.
    server.update({
      connection_failed: {
        key: { org: 'OtherOrg', project: 'other', label: 'orchestrator' },
        message: 'another seat failure',
      },
    });
    expect(drawn(), "another seat's failure stays out").not.toContain('another seat failure');

    server.update({
      service_status: { severity: 'warning', message: 'Elevated error rates on the Anthropic API' },
    });
    expect(drawn(), 'the report is drawn').toContain('Elevated error rates on the Anthropic API');
    expect(drawn(), 'as the core own line').toContain('forge_notice');
    expect(drawn(), 'a warning').toContain('"severity":"warning"');

    server.update({ service_status: { severity: 'error', message: 'The API is down' } });
    expect(drawn(), 'an error report draws as an error').toContain('"severity":"error"');
    expect(drawn()).toContain('The API is down');

    const once = drawn();
    server.update({ service_status: { severity: 'error', message: 'The API is down' } });
    expect(drawn(), 'the same report twice is one row').toBe(once);

    // A report with nothing wordable is no report: a blank message would draw
    // a line saying nothing.
    server.update({ service_status: { severity: 'warning', message: '' } });
    expect(drawn(), 'a blank report draws nothing').toBe(once);
  });

  /**
   * The plan-limit next steps ride the turn's own failure (#1638): the words
   * and steps of the view this client replaced, with the core's own message
   * where that view's summary rode - it is not drawn a line above when a
   * dispatch-side refusal never reached the CLI.
   */
  it('adds the next steps to a plan-limited turn, with the core own words', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    const notice = {
      key: ORCHESTRATOR,
      message: 'Usage limit reached',
      class: 'plan_limit',
      terminal_reason: null,
    };
    server.update({ turn_error: notice });

    const drawn = () => JSON.stringify(get(chat.value).turns.at(-1)?.messages);
    expect(drawn(), 'the core own words ride the line').toContain('Usage limit reached');
    expect(drawn(), 'and the steps are drawn').toContain('Next steps');
    expect(drawn(), 'at the error the terminal draws them').toContain('"severity":"error"');

    // The same incident twice is one line, not two: the view this client
    // replaced upserted.
    const before = drawn();
    server.update({ turn_error: notice });
    expect(drawn(), 'a repeated incident keeps one line').toBe(before);
  });

  /**
   * A seat with no turn yet is the ordinary state, and a line that joins the
   * turn it arrived in has nothing to join there - so the core's own line is
   * the one `system` frame that opens a row. Held back, it would be dropped:
   * its only copy is the live frame.
   */
  it('draws the core line on a seat with no turn to join it to', () => {
    const { server, chat } = startedChat();
    server.send(page([], null));
    expect(get(chat.value).turns, 'precondition: nothing is drawn yet').toHaveLength(0);

    server.update({ notice: { key: ORCHESTRATOR, severity: 'error', text: 'Usage: /mode <id>' } });

    const [row] = get(chat.value).turns;
    expect(JSON.stringify(row), 'the line is drawn rather than dropped').toContain(
      'Usage: /mode <id>',
    );
    // **Not a turn being written.** A live row draws the running strip and its
    // clock, and the core's own header says no turn is in flight for a command
    // that ran none; nothing would clear the strip but a later page.
    expect(row?.live ?? false, 'the line is not a running turn').toBe(false);
  });

  it('draws a mode or a model the CLI refused, which answers through no frame of its own', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    server.update({
      set_mode_failed: { key: ORCHESTRATOR, mode: 'plan', message: 'mode not permitted' },
    });
    const refusedMode = JSON.stringify(get(chat.value).turns.at(-1)?.messages);
    expect(refusedMode, 'the refusal names what was asked for').toContain('plan');
    expect(refusedMode, 'and carries the CLI own words for it').toContain('mode not permitted');

    // The same arm carries a refused model, whose field is the other one: a
    // reader that read `mode` alone would draw "the session was refused".
    server.update({
      set_model_failed: { key: ORCHESTRATOR, model: 'sonnet', message: 'model not available' },
    });
    const refusedModel = JSON.stringify(get(chat.value).turns.at(-1)?.messages);
    expect(refusedModel, 'the refused model is named').toContain('sonnet');
    expect(refusedModel, 'with the CLI own words for that refusal').toContain(
      'model not available',
    );
  });

  it('opens at the latest turn rather than the first', () => {
    const { server, chat } = startedChat();

    // **The subscribe's snapshot is the open's page** (#2420): it carries the
    // newest turns, and no `more` is asked for them - the old ask fetched the
    // same page a second time, 0.66-9.02 MB on the live seats.
    expect(server.more(), 'the switch asks for no page of its own').toEqual([]);
    server.send(record([turn('t1', 'first'), turn('t2', 'second')]));

    const read = get(chat.value);
    expect(read.loaded).toBe(true);
    expect(read.turns.map((held) => held.key)).toEqual(['t1', 't2']);
  });

  it('pages from the cursor the record carries', () => {
    const { server, chat } = startedChat();
    // The record's conversation is a page, handle and all (#2420): the seed
    // is the whole of what the switch reads.
    server.send(record([turn('t2', 'second'), turn('t3', 'third')], '7'));
    expect(server.more(), 'the seed asked nothing').toEqual([]);

    chat.older();
    expect(server.more().at(-1), 'the pull asks from the record handle').toEqual({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: '7',
      turns: MORE_TURNS,
    });
    server.send(page([turn('t1', 'first')], null));
    expect(get(chat.value).turns.map((row) => row.key)).toEqual(['t1', 't2', 't3']);
  });

  /**
   * **A saved conversation reconciles from a newer answer it did not ask for.**
   *
   * The desktop's strip read `78m 43s` for a turn that had ended while a page
   * opened beside it drew the live one (the maintainer, 2026-11-07).
   */
  it('reconciles a saved conversation from a subscribe answer', () => {
    const { server, chat, stop } = startedChat();
    server.send(record([rowAt('t1', 'first', '2026-10-01T10:00:00Z')], null));
    expect(
      get(chat.value).turns.map((row) => row.key),
      'precondition: the load',
    ).toEqual(['t1']);

    server.send(
      record(
        [
          rowAt('t1', 'first', '2026-10-01T10:00:00Z'),
          rowAt('t2', 'second', '2026-10-01T10:01:00Z'),
        ],
        null,
      ),
    );

    expect(
      get(chat.value).turns.map((row) => row.key),
      'the answer carried the turn the saved conversation never heard',
    ).toEqual(['t1', 't2']);
    stop();
  });

  it('refuses a subscribe answer that is older than what is held', () => {
    // A picture the server built before frames this column already has. Read
    // as a newest page it inverts the column - the rows it carries first and
    // the newer ones after - which also moves the trim floor back.
    const cases: Array<{
      name: string;
      run: (server: ReturnType<typeof fakeConnection>, chat: Chat, name: string) => void;
    }> = [
      {
        name: 'refuses a subscribe answer that is older than what is held',
        run: (server, chat, name) => {
          server.send(record([rowAt('t1', 'first', '2026-10-01T10:00:00Z')], null));
          server.send(
            record(
              [
                rowAt('t1', 'first', '2026-10-01T10:00:00Z'),
                rowAt('t2', 'second', '2026-10-01T10:01:00Z'),
              ],
              null,
            ),
          );
          expect(
            get(chat.value).turns.map((row) => row.key),
            `${name}: precondition: the newer answer landed`,
          ).toEqual(['t1', 't2']);

          server.send(record([rowAt('t1', 'first', '2026-10-01T10:00:00Z')], null));

          expect(
            get(chat.value).turns.map((row) => row.key),
            `${name}: the older picture left the column alone`,
          ).toEqual(['t1', 't2']);
        },
      },
      {
        name: 'ignores a stale snapshot on a loaded conversation that missed nothing',
        run: (server, chat, name) => {
          server.send(record([rowAt('t1', 'first', '2026-10-01T10:00:00Z')], '1'));
          // **The fill's own ask is settled first**, so the only thing that can
          // keep the next answer out is the age guard this test is about - an
          // ask left in flight would hold it out for the wrong reason.
          server.send(page([rowAt('t0', 'older', '2026-10-01T09:00:00Z')], '0'));
          const asked = server.more().length;

          server.send(record([rowAt('t0', 'older', '2026-10-01T09:00:00Z')], '0'));

          expect(server.more().length, `${name}: the stale picture is not a read`).toBe(asked);
          expect(
            get(chat.value).turns.map((row) => row.key),
            `${name}: and it does not reorder what is held`,
          ).toEqual(['t0', 't1']);
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      held.run(server, chat, held.name);
      stop();
    }
  });

  it('refuses an answer no newer than the newest frame it holds', () => {
    // The boundary. An answer equal at its newest frame is not newer, and the
    // rows it carries can be older than what is held, so taking it inverts the
    // column exactly as a stale one does.
    const { server, chat, stop } = startedChat();
    server.send(record([rowAt('t1', 'first', '2026-10-01T10:00:00Z')], null));
    server.send(
      record(
        [
          rowAt('t1', 'first', '2026-10-01T10:00:00Z'),
          rowAt('t2', 'second', '2026-10-01T10:01:00Z'),
        ],
        null,
      ),
    );
    server.send(
      record(
        [
          rowAt('t1', 'first', '2026-10-01T10:00:00Z'),
          rowAt('t2', 'second', '2026-10-01T10:01:00Z'),
          rowAt('t3', 'third', '2026-10-01T10:02:00Z'),
        ],
        null,
      ),
    );
    expect(
      get(chat.value).turns.map((row) => row.key),
      'precondition: three rows held',
    ).toEqual(['t1', 't2', 't3']);

    server.send(
      record(
        [
          rowAt('t2', 'second', '2026-10-01T10:01:00Z'),
          rowAt('t1', 'first', '2026-10-01T10:00:00Z'),
          rowAt('t3', 'third', '2026-10-01T10:02:00Z'),
        ],
        null,
      ),
    );

    expect(
      get(chat.value).turns.map((row) => row.key),
      'the answer equal at its newest frame left the column alone',
    ).toEqual(['t1', 't2', 't3']);
    stop();
  });

  it('takes an answer newer by less than a millisecond', () => {
    // The CLI stamps six fractional digits, and `Date.parse` drops the ones
    // below a millisecond - so the compare has to read the fraction whole, or
    // a newer answer is refused and the reconcile never happens.
    const { server, chat, stop } = startedChat();
    server.send(record([rowAt('t1', 'first', '2026-10-01T10:00:00.000500Z')], null));

    server.send(
      record(
        [
          rowAt('t1', 'first', '2026-10-01T10:00:00.000500Z'),
          rowAt('t2', 'second', '2026-10-01T10:00:00.000900Z'),
        ],
        null,
      ),
    );

    expect(
      get(chat.value).turns.map((row) => row.key),
      'the answer newer by four hundred microseconds landed',
    ).toEqual(['t1', 't2']);
    stop();
  });

  it('refuses a subscribe answer for an occupant the seat has left', () => {
    // A `/new` or a `/resume` is a wipe, and an answer encoded under the
    // occupant it replaced is a picture of a conversation this seat no longer
    // runs - merging it would draw the old occupant's rows in the new one, and
    // flip the id a saved place is keyed by.
    const { server, chat, stop } = startedChat();
    server.send(recordOf('a', [rowAt('t1', 'first', '2026-10-01T10:00:00Z')], '1'));
    // The first load's fill ask is settled, so the swap has nothing to forget.
    server.send(page([rowAt('t0', 'older', '2026-10-01T09:00:00Z')], '0'));
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'b' } });

    // The old occupant's answer lands before the new one's: seeding it would
    // make the previous conversation the new occupant's own.
    server.send(recordOf('a', [rowAt('t2', 'late', '2026-10-01T10:05:00Z')], null));

    expect(
      get(chat.value).turns.map((row) => row.key),
      "the old occupant's page is not drawn for the new one",
    ).toEqual([]);
    expect(get(chat.value).sessionId, 'and it does not take the seat back').toBe('b');

    server.send(recordOf('b', [rowAt('t9', 'ninth', '2026-10-01T11:00:00Z')], null));
    expect(
      get(chat.value).turns.map((row) => row.key),
      "the new occupant's own page draws",
    ).toEqual(['t9']);
    stop();
  });

  it('takes no liveness from an occupant the seat has left', () => {
    // The late answer is NEWER by stamp, so age is not what refuses it - the
    // occupant is - and its `turn_in_flight` is the previous occupant's turn,
    // not this one's.
    const { server, chat, stop } = startedChat();
    server.send(recordOf('a', [rowAt('t1', 'first', '2026-10-01T10:00:00Z')], '1'));
    server.send(page([rowAt('t0', 'older', '2026-10-01T09:00:00Z')], '0'));
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'b' } });
    server.send(recordOf('b', [rowAt('t9', 'ninth', '2026-10-01T11:00:00Z')], null));
    const before = get(chat.value).turns.at(-1);
    expect(before?.key, 'precondition: the new occupant drew its own page').toBe('t9');
    expect(before?.running, 'precondition: nothing has marked its turn running').toBeUndefined();

    server.send(recordOf('a', [rowAt('t2', 'late', '2026-10-01T12:00:00Z')], null, true));

    const after = get(chat.value).turns.at(-1);
    expect(after?.key, 'the page is not taken').toBe('t9');
    expect(after?.running, "nor is the old occupant's liveness").toBeUndefined();
    stop();
  });

  it('reports a reconciled snapshot with no handle and asks no page', () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const { server, chat, stop } = startedChat();
    server.send(record([rowAt('t1', 'first', '2026-10-01T10:00:00Z')], '1'));
    // The first load's fill ask is settled, so what this test reads is the
    // reconcile's own ask.
    server.send(page([rowAt('t0', 'older', '2026-10-01T09:00:00Z')], '0'));
    const asked = server.more().length;

    // An older server's record carries no cursor field at all (#2420): the
    // record is malformed, reported, and asks no page.
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: {
        header: {},
        conversation: {
          turns: [rowAt('t2', 'second', '2026-10-01T10:01:00Z')],
          compaction_count: 0,
          handoff: null,
        },
      },
    });

    expect(
      get(chat.value).turns.map((row) => row.key),
      'the page is not taken on a handle the record does not have',
    ).toEqual(['t0', 't1']);
    expect(server.more().length, 'a malformed record asked the page').toBe(asked);
    expect(warn, 'the malformed record was not reported').toHaveBeenCalled();
    warn.mockRestore();
    stop();
  });

  it('asks nothing above a seed whose record carries no handle', () => {
    const { server, chat } = startedChat();
    server.send(record([turn('t1', 'first')], null));

    expect(chat.older(), 'the record named the history end').toBe(false);
    expect(server.more(), 'and no ask went out').toEqual([]);
  });

  it('an empty snapshot with no cursor asks no newest page', () => {
    const { server, chat } = startedChat();
    expect(server.more(), 'the switch asked nothing').toEqual([]);
    server.send(record([]));

    expect(server.more(), 'a null-cursor empty snapshot asked for the page').toEqual([]);
    expect(get(chat.value).loaded, 'the empty snapshot loaded the conversation').toBe(true);
  });

  it('a refused subscribe asks no page until the pushed record lands', () => {
    const { server, chat } = startedChat();
    expect(server.more(), 'the switch asked nothing').toEqual([]);
    server.refuse(
      'subscribe',
      'forge holds no session for TestOrg/proj/orchestrator',
      ORCHESTRATOR,
    );

    expect(server.more(), 'the refused subscribe asked a page').toEqual([]);

    server.send(catchUp([turn('t1', 'first')], 'c1'));
    expect(words(chat), 'the pushed record did not seed the conversation').toContain('first');
    expect(newestReads(server), 'the pushed record asked a newest page').toBe(0);
  });

  it('keeps a superseded seed ask in ledger order so its answer cannot pair with the next ask', () => {
    const server = fakeConnection(seededStore(null, 'refused'));
    const { chat, stop } = startedChat(server);
    const key = subjectKey({ session: ORCHESTRATOR });
    expect(server.more().at(-1), 'precondition: the seed asked the newest page').toMatchObject({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: null,
    });
    expect(pendingAsksFor(server.connection, key), 'precondition: the seed ask is pending').toBe(1);

    // The subscribe snapshot lands first and supersedes the seed's newest ask.
    server.send(record([turn('t1', 'snapshot row'), turn('t1b', 'and another')], 'c1'));
    expect(pendingAsksFor(server.connection, key), 'the seed ask keeps its queue place').toBe(1);
    expect(words(chat), 'the snapshot page landed').toContain('snapshot row');

    // The restore asks the older page behind the tombstone.
    expect(chat.older(), 'the restore asks above the snapshot').toBe(true);
    expect(server.more().at(-1), 'the restore ask carries the snapshot cursor').toMatchObject({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: 'c1',
    });
    expect(pendingAsksFor(server.connection, key), 'both asks await their answers').toBe(2);

    // The server answers the seed ask first: its superseded crossing page
    // folds without clearing or steering the restore ask.
    server.send(page([turn('t2', 'seed answer')], 'c2'));
    expect(words(chat), 'the seed answer folded').toContain('seed answer');
    expect(chat.readOwed(), 'the restore ask is still in flight').toBe(true);
    expect(get(chat.value).askedFor, 'the crossing landing set no askedFor').toBeNull();
    expect(pendingAsksFor(server.connection, key), 'only the restore ask is left').toBe(1);
    expect(
      get(chat.value).turns.map((row) => row.key),
      'the seed answer folded newest',
    ).toEqual(['t1', 't1b', 't2']);
    expect(
      get(chat.value).cursor,
      'the unstamped crossing kept the held cursor instead of assuming the far side',
    ).toBe('c1');

    // The restore ask's own answer pairs with its own token and folds older.
    server.send(page([turn('t0', 'restore answer')], 'c1'));
    expect(words(chat), 'the restore answer folded').toContain('restore answer');
    expect(
      get(chat.value).turns.map((row) => row.key),
      'the restore answer prepended',
    ).toEqual(['t0', 't1', 't1b', 't2']);
    expect(get(chat.value).cursor, 'the older answer moved the cursor').toBe('c1');
    expect(get(chat.value).askedFor, 'the restore ask kept its askedBefore').toBe('c1');
    expect(chat.readOwed(), 'the restore answer cleared the ask slot').toBe(false);
    expect(pendingAsksFor(server.connection, key), 'no ask is left pending').toBe(0);
    stop();
  });

  it('keeps a reconciled-snapshot supersede in ledger order so its answer cannot pair with the next ask', () => {
    const { server, chat, stop } = startedChat();
    const key = subjectKey({ session: ORCHESTRATOR });

    server.send(record([turn('t2', 'kept'), turn('t3', 'newer')], 'c2'));
    expect(chat.older(), 'precondition: an older ask is in flight').toBe(true);
    expect(server.more().at(-1), 'the older ask carries the record cursor').toMatchObject({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: 'c2',
    });
    expect(pendingAsksFor(server.connection, key), 'the older ask is pending').toBe(1);

    // The desktop catch-up supersedes the older ask and lands its newest window.
    server.send(catchUp([turn('t3', 'newer'), turn('t4', 'catch-up')], 'c4'));
    expect(pendingAsksFor(server.connection, key), 'the older ask keeps its queue place').toBe(1);
    expect(words(chat), 'the catch-up landed').toContain('catch-up');

    // A later ask queues behind the tombstone.
    expect(chat.older(), 'the next ask goes out after the catch-up').toBe(true);
    expect(server.more().at(-1), 'the next ask carries the held cursor').toMatchObject({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: 'c2',
    });
    expect(pendingAsksFor(server.connection, key), 'both asks await answers').toBe(2);

    // The superseded ask's older answer arrives first: it folds older as an
    // unasked crossing landing without touching the newer ask.
    server.send(page([turn('t1', 'late older')], 'c1'));
    expect(words(chat), 'the late older answer folded').toContain('late older');
    expect(chat.readOwed(), 'the newer ask is still in flight').toBe(true);
    expect(get(chat.value).askedFor, 'the crossing landing set no askedFor').toBeNull();
    expect(pendingAsksFor(server.connection, key), 'only the newer ask is left').toBe(1);
    expect(
      get(chat.value).turns.map((row) => row.key),
      'the late older answer prepended',
    ).toEqual(['t1', 't2', 't3', 't4']);
    expect(get(chat.value).cursor, 'the late older answer took its handle').toBe('c1');
    expect(
      get(chat.value).turns.find((row) => row.key === 't1')?.before,
      "the crossing older row carries its landing page's response cursor",
    ).toBe('c1');

    // The newer ask's own answer pairs with its own token and folds normally.
    server.send(page([turn('t0', 'newer older')], 'c2'));
    expect(words(chat), 'the newer answer folded').toContain('newer older');
    expect(
      get(chat.value).turns.map((row) => row.key),
      'the newer answer prepended',
    ).toEqual(['t0', 't1', 't2', 't3', 't4']);
    expect(get(chat.value).cursor, 'the newer answer moved the cursor').toBe('c2');
    expect(get(chat.value).askedFor, 'the newer ask kept its askedBefore').toBe('c2');
    expect(chat.readOwed(), 'the newer answer cleared the ask slot').toBe(false);
    expect(pendingAsksFor(server.connection, key), 'no ask is left pending').toBe(0);
    stop();
  });

  it('settles the column ask count on a normal answer, a refusal, and a forgotten ask', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t2', 'two'), turn('t3', 'three')], 'c2'));
    expect(get(chat.value).settledAsks, 'the seed landing answered no ask').toBe(0);
    expect(chat.older(), 'precondition: an older ask goes out').toBe(true);
    chat.markColumnAsk();
    server.send(page([turn('t1', 'one')], 'c1'));
    expect(get(chat.value).settledAsks, 'the normal older answer settled once').toBe(1);

    expect(chat.older(), 'precondition: another older ask goes out').toBe(true);
    chat.markColumnAsk();
    server.refuse('more', 'the read failed', ORCHESTRATOR);
    expect(get(chat.value).settledAsks, 'the refusal settled the ask once').toBe(2);

    expect(chat.older(), 'precondition: a third older ask goes out').toBe(true);
    chat.markColumnAsk();
    chat.leaving();
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } });
    expect(get(chat.value).settledAsks, 'the swap settled the ask it forgot').toBe(3);

    server.send(record([turn('n1', 'new'), turn('n2', 'new two')], 'n2'));
    expect(chat.older(), 'precondition: a fourth column ask goes out').toBe(true);
    chat.markColumnAsk();
    server.reach('closed');
    expect(get(chat.value).settledAsks, 'the dropped socket settled the ask it forgot').toBe(4);
    stop();
  });

  it('settles a column ask a catch-up superseded when the socket closes', () => {
    const server = fakeConnection();
    const key = subjectKey({ session: ORCHESTRATOR });
    const { chat, stop } = startedChat(server);
    server.send(record([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(chat.older(), 'precondition: a column older ask goes out').toBe(true);
    chat.markColumnAsk();
    server.send(catchUp([turn('t1', 'one'), turn('t2', 'two')], 'c2'));
    expect(get(chat.value).settledAsks, 'the catch-up settled no ask').toBe(0);
    expect(pendingAsksFor(server.connection, key), 'the superseded token is still owed').toBe(1);
    expect(chat.readOwed(), 'precondition: no ask is in flight').toBe(false);

    server.reach('closed');

    expect(get(chat.value).dropped, 'the dropped socket forgot the owed token').toBe(1);
    expect(get(chat.value).settledAsks, 'and settled the column ask once').toBe(1);
    stop();
  });

  it('settles a column ask a catch-up superseded when the occupant swaps', () => {
    const server = fakeConnection();
    const key = subjectKey({ session: ORCHESTRATOR });
    const { chat, stop } = startedChat(server);
    server.send(record([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(chat.older(), 'precondition: a column older ask goes out').toBe(true);
    chat.markColumnAsk();
    server.send(catchUp([turn('t1', 'one'), turn('t2', 'two')], 'c2'));
    expect(get(chat.value).settledAsks, 'the catch-up settled no ask').toBe(0);
    expect(pendingAsksFor(server.connection, key), 'the superseded token is still owed').toBe(1);
    chat.leaving();

    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } });

    expect(get(chat.value).dropped, 'the swap forgot the owed token').toBe(1);
    expect(get(chat.value).settledAsks, 'and settled the column ask once').toBe(1);
    stop();
  });

  it('does not bump dropped on an occupant swap with no ask outstanding', () => {
    const server = fakeConnection();
    const key = subjectKey({ session: ORCHESTRATOR });
    const { chat, stop } = startedChat(server);
    server.send(record([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(chat.readOwed(), 'precondition: no ask is in flight').toBe(false);
    expect(pendingAsksFor(server.connection, key), 'precondition: no ask is owed').toBe(0);
    expect(get(chat.value).dropped, 'precondition: no ask has been forgotten').toBe(0);
    expect(get(chat.value).settledAsks, 'precondition: no ask has been settled').toBe(0);

    chat.leaving();
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } });

    expect(get(chat.value).dropped, 'the swap forgot no ask').toBe(0);
    expect(get(chat.value).settledAsks, 'and settled none').toBe(0);

    // A swap with an ask still in flight does forget it.
    server.send(record([turn('n1', 'new'), turn('n2', 'new two')], 'n2'));
    expect(chat.older(), 'precondition: an older ask goes out').toBe(true);
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'third' } });

    expect(get(chat.value).dropped, 'the swap forgot the ask in flight').toBe(1);
    stop();
  });

  it('settles a column ask whose superseded tombstone is later refused', () => {
    const { server, chat, stop } = startedChat();
    server.send(record([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(chat.older(), 'precondition: a column older ask goes out').toBe(true);
    chat.markColumnAsk();
    server.send(catchUp([turn('t1', 'one'), turn('t2', 'two')], 'c2'));
    expect(get(chat.value).settledAsks, 'the catch-up settled no ask').toBe(0);

    server.refuse('more', 'the read failed', ORCHESTRATOR);

    expect(get(chat.value).settledAsks, 'the crossing refusal settled the column ask').toBe(1);
    stop();
  });

  it('does not settle a predecessor tombstone on a crossing refusal', () => {
    const server = fakeConnection();
    const key = subjectKey({ session: ORCHESTRATOR });
    const token = noteAsk(server.connection, key);
    forgetAsk(server.connection, key, token, { direction: 'older', before: 'c0' });
    const { chat, stop } = startedChat(server);
    server.send(record([turn('t1', 'one'), turn('t2', 'two')], 'c1'));

    server.refuse('more', 'the read failed', ORCHESTRATOR);

    expect(get(chat.value).settledAsks, 'the predecessor refusal settles no column ask').toBe(0);
    stop();
  });

  it('does not settle an internal superseded ask on a crossing refusal', () => {
    const { server, chat, stop } = startedChat();
    server.send(record([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(chat.refresh(), 'precondition: an internal newest ask goes out').toBe(true);
    server.send(catchUp([turn('t1', 'one'), turn('t2', 'two')], 'c2'));
    expect(get(chat.value).settledAsks, 'the catch-up settled no ask').toBe(0);

    server.refuse('more', 'the read failed', ORCHESTRATOR);

    expect(get(chat.value).settledAsks, 'the internal refusal settles no column ask').toBe(0);
    stop();
  });

  it('does not settle a column ask on an internal refresh refusal', () => {
    const { server, chat, stop } = startedChat();
    server.send(record([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(chat.refresh(), 'precondition: an internal newest ask goes out').toBe(true);

    server.refuse('more', 'the read failed', ORCHESTRATOR);

    expect(get(chat.value).dropped, 'the refusal dropped the ask').toBe(1);
    expect(get(chat.value).settledAsks, 'the internal refusal settles no column ask').toBe(0);
    stop();
  });

  it('does not settle a column ask when the socket drops an internal refresh', () => {
    const { server, chat, stop } = startedChat();
    server.send(record([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(chat.refresh(), 'precondition: an internal newest ask goes out').toBe(true);

    server.reach('closed');

    expect(get(chat.value).dropped, 'the drop forgot the ask').toBe(1);
    expect(get(chat.value).settledAsks, 'the internal ask settles no column ask').toBe(0);
    stop();
  });

  it('does not advance settledAsks on an internal live answer after a superseded column ask', () => {
    const { server, chat, stop } = startedChat();
    chat.leaving();
    server.send(record([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(chat.older(), 'precondition: a column older ask goes out').toBe(true);
    chat.markColumnAsk();
    // A catch-up supersedes the column ask, leaving its tombstone owed.
    server.send(catchUp([turn('t1', 'one'), turn('t2', 'two')], 'c2'));
    expect(get(chat.value).settledAsks, 'the catch-up settled no ask').toBe(0);

    // An internal refresh goes out behind the tombstone. The wire answers one
    // seat's asks in order, so the tombstone's late answer lands first and
    // settles the column ask once.
    expect(chat.refresh(), 'precondition: an internal newest ask goes out').toBe(true);
    server.send(page([turn('t0', 'column crossing')], 'c0'));
    expect(get(chat.value).settledAsks, 'the tombstone answer settled the column ask once').toBe(1);
    expect(chat.readOwed(), 'precondition: the internal refresh is still in flight').toBe(true);

    // The internal refresh's live answer adds nothing to the column count.
    server.send(page([turn('t3', 'internal live')], 'c3'));
    expect(
      get(chat.value).settledAsks,
      'the internal live answer settles no further column ask',
    ).toBe(1);
    expect(chat.readOwed(), 'the internal live answer cleared the ask slot').toBe(false);
    stop();
  });

  it('settles the column count for column-issued asks only, not an internal superseded ask', () => {
    const { server, chat, stop } = startedChat();
    chat.leaving();
    server.send(
      record(
        [
          rowAt('h1', 'held one', '2026-12-06T12:00:00.000Z'),
          rowAt('h2', 'held two', '2026-12-06T13:00:00.000Z'),
        ],
        'c1',
      ),
    );
    // An internal ask goes out; a catch-up supersedes it into a tombstone.
    expect(chat.refresh(), 'precondition: an internal newest ask goes out').toBe(true);
    server.send(
      catchUp(
        [
          rowAt('h1', 'held one', '2026-12-06T12:00:00.000Z'),
          rowAt('h2', 'held two', '2026-12-06T13:00:00.000Z'),
        ],
        'c2',
      ),
    );
    expect(get(chat.value).settledAsks, 'the catch-up settles no ask').toBe(0);
    expect(chat.older(), 'precondition: a column older ask goes out').toBe(true);
    chat.markColumnAsk();

    // The superseded internal ask answers first: its crossing landing settles
    // nothing the column is holding.
    server.send(page([turn('t0', 'late internal')], 'c0'));
    expect(get(chat.value).settledAsks, 'the internal crossing settles no column ask').toBe(0);
    expect(chat.readOwed(), 'precondition: the column ask is still in flight').toBe(true);

    // The column ask's own answer settles its debt once.
    server.send(page([turn('t1', 'column answer')], 'c1'));
    expect(get(chat.value).settledAsks, 'the column answer settled the column ask').toBe(1);
    expect(chat.readOwed(), 'the column ask cleared the slot').toBe(false);
    stop();
  });

  it('does not settle a predecessor tombstone into this conversation count', () => {
    const server = fakeConnection();
    const key = subjectKey({ session: ORCHESTRATOR });
    const token = noteAsk(server.connection, key);
    forgetAsk(server.connection, key, token, { direction: 'older', before: 'c0' });
    const { chat, stop } = startedChat(server);
    server.send(record([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    server.send(page([turn('t-old', 'predecessor answer')], 'c0'));

    expect(words(chat), 'the predecessor answer still folds in its recorded direction').toContain(
      'predecessor answer',
    );
    expect(get(chat.value).settledAsks, 'but it settles no ask this conversation sent').toBe(0);
    stop();
  });

  it('drops a released seat ask instead of pairing it with a same-slot successor ask', () => {
    const server = fakeConnection();
    const key = subjectKey({ session: ORCHESTRATOR });
    const first = new Chat(server.connection, ORCHESTRATOR);
    const stopFirst = first.start();
    server.send(record([turn('t1', 'first seed'), turn('t2', 'second seed')], 'c1'));
    expect(first.older(), 'precondition: the first seat asked an older page').toBe(true);
    expect(pendingAsksFor(server.connection, key), 'precondition: one ask is pending').toBe(1);

    // The seat's lifetime ends: its pending ask becomes a forgotten tombstone.
    forgetAsks(server.connection, key);
    stopFirst();
    expect(pendingAsksFor(server.connection, key), 'the released ask keeps its queue place').toBe(
      1,
    );

    // A same-slot successor loads and asks its own older page behind the tombstone.
    const successor = new Chat(server.connection, ORCHESTRATOR);
    const stopSuccessor = successor.start();
    server.send(record([turn('t1', 'first seed'), turn('t2', 'second seed')], 'c1'));
    expect(successor.older(), 'the successor asks its own older page').toBe(true);
    expect(pendingAsksFor(server.connection, key), 'the tombstone and successor ask queue').toBe(2);

    // The released seat's answer arrives first: it retires its forgotten token
    // and is dropped without clearing the successor's ask.
    server.send(page([turn('t-old', 'released answer')], 'c0'));
    expect(words(successor), 'the released answer was dropped').not.toContain('released answer');
    expect(successor.readOwed(), 'the successor ask is still in flight').toBe(true);
    expect(pendingAsksFor(server.connection, key), 'only the successor ask remains').toBe(1);

    // The successor's own answer pairs with its own token and folds.
    server.send(page([turn('t0', 'successor answer')], 'c0'));
    expect(words(successor), 'the successor answer folded').toContain('successor answer');
    expect(
      get(successor.value).turns.map((row) => row.key),
      'the successor answer prepended',
    ).toEqual(['t0', 't1', 't2']);
    expect(successor.readOwed(), 'the successor answer cleared its ask slot').toBe(false);
    expect(pendingAsksFor(server.connection, key), 'no ask is left pending').toBe(0);
    stopSuccessor();
  });

  it('folds a superseded ask late answer in its recorded direction after the chat is evicted', () => {
    const server = fakeConnection();
    const first = new Chat(server.connection, ORCHESTRATOR);
    const stopFirst = first.start();
    server.send(page([turn('t2', 'two'), turn('t3', 'three')], 'c2'));
    expect(first.older(), 'precondition: an older ask goes out').toBe(true);
    // A catch-up supersedes it and lands the newest window; the tombstone
    // keeps the ask direction and cursor in the ledger.
    server.send(catchUp([turn('t1', 'one'), turn('t2', 'two'), turn('t3', 'three')], 'c2'));
    stopFirst();

    const second = new Chat(server.connection, ORCHESTRATOR);
    const stopSecond = second.start();
    server.send(record([turn('t3', 'three'), turn('t4', 'four')], 'c2'));
    server.send(page([turn('t1', 'one')], 'c1'));

    expect(
      get(second.value).turns.map((row) => row.key),
      'the late older answer prepended in its recorded direction',
    ).toEqual(['t1', 't3', 't4']);
    expect(get(second.value).cursor, 'the late older answer took its handle').toBe('c1');
    stopSecond();
  });

  it('drops a superseded answer with no ledger metadata instead of guessing newest', () => {
    const server = fakeConnection();
    const key = subjectKey({ session: ORCHESTRATOR });
    const token = noteAsk(server.connection, key);
    forgetAsk(server.connection, key, token);
    const { chat, stop } = startedChat(server);
    server.send(record([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    server.send(page([turn('t-old', 'unrecorded superseded answer')], 'c0'));

    expect(words(chat), 'the unrecorded superseded answer was dropped').not.toContain(
      'unrecorded superseded answer',
    );
    expect(pendingAsksFor(server.connection, key), 'its tombstone retired').toBe(0);
    stop();
  });

  it('drops an old occupant superseded and in-flight answers after session_replaced', () => {
    const { server, chat, stop } = startedChat();
    const key = subjectKey({ session: ORCHESTRATOR });
    server.send(recordOf('old', [turn('t1', 'old seed'), turn('t2', 'old seed two')], 'c0'));
    expect(chat.older(), 'precondition: an old older ask goes out').toBe(true);
    server.send(catchUpOf('old', [turn('t2', 'old seed two'), turn('t3', 'old catchup')], 'c1'));
    expect(pendingAsksFor(server.connection, key), 'the superseded old ask is tombstoned').toBe(1);
    expect(chat.older(), 'precondition: a second old older ask goes out').toBe(true);
    expect(pendingAsksFor(server.connection, key), 'old asks queue for answers').toBe(2);
    const asked = server.more().length;

    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'new' } });
    expect(server.more().length, 'the successor asked a newest page').toBe(asked);
    expect(pendingAsksFor(server.connection, key), 'old asks stay as forgotten tombstones').toBe(2);

    // The old occupant's superseded tombstone answer arrives first.
    server.send(page([turn('t-late-super', 'old superseded answer')], 'c-old'));
    expect(words(chat), 'the old superseded answer was dropped').not.toContain(
      'old superseded answer',
    );
    expect(pendingAsksFor(server.connection, key), 'the old tombstone retired').toBe(1);

    // Then the old occupant's live answer arrives.
    server.send(page([turn('t-late-live', 'old live answer')], 'c-old-2'));
    expect(words(chat), 'the old live answer was dropped').not.toContain('old live answer');
    expect(pendingAsksFor(server.connection, key), 'the old live ask retired').toBe(0);

    // The successor's pushed record carries its own page and seeds the chat.
    server.send(
      catchUpOf('new', [turn('n1', 'successor row'), turn('n2', 'successor second')], 'c-new'),
    );
    expect(words(chat), 'the pushed successor page did not fold').toContain('successor row');
    expect(
      get(chat.value).turns.map((row) => row.key),
      'only the successor rows draw',
    ).toEqual(['n1', 'n2']);
    expect(pendingAsksFor(server.connection, key), 'no ask is left pending').toBe(0);
    stop();
  });

  it("reads the wire's null seat as this seat's, not as a throw", () => {
    const { server } = startedChat();
    // The wire sends `seat: null`, not an absent field: a null-seat subscribe
    // refusal is read the old way - this seat's - and asks no page.
    expect(
      () =>
        server.refuse('subscribe', 'forge holds no session for TestOrg/proj/orchestrator', null),
      'a null-seat refusal threw',
    ).not.toThrow();
    expect(server.more(), 'the refused subscribe asked a page').toEqual([]);
  });

  it('a refused page is drawn and makes no timed re-ask', () => {
    vi.useFakeTimers();
    try {
      const { server, chat, stop } = startedChat();
      server.send(record([turn('t1', 'first'), turn('t2', 'second')], '1'));
      const asked = server.more().length;

      server.refuse(
        'subscribe',
        'forge holds no session for TestOrg/proj/orchestrator',
        ORCHESTRATOR,
      );
      server.refuse('more', 'forge holds no session for TestOrg/proj/orchestrator', ORCHESTRATOR);
      expect(get(chat.value).refused, 'and its refusal reaches the column').toBe(
        'forge holds no session for TestOrg/proj/orchestrator',
      );

      vi.advanceTimersByTime(10_000);
      expect(server.more().length, 'a refused page was asked again on a timer').toBe(asked);
      stop();
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **A refused empty conversation is re-asked when the seat is reopened.**
   * A first page refused leaves a loaded empty record; leaving and returning
   * to the held chat asks the page again rather than keeping the refusal
   * until a remount. A zero-turn window holding a floor cursor retries that
   * cursor; a conversation with no floor handle asks the newest page.
   */
  it('re-asks a refused conversation when it is shown again', () => {
    for (const [name, cursor, before] of [
      ['floor window', 'c0', 'c0'],
      ['no handle', null, null],
    ] as const) {
      const { server, chat, stop } = startedChat();
      server.send(page([], cursor));
      server.refuse('more', 'the conversation is not held yet', ORCHESTRATOR);
      expect(get(chat.value).refused, `${name}: precondition: the refusal stands`).toBe(
        'the conversation is not held yet',
      );
      expect(get(chat.value).turns, `${name}: precondition: no rows`).toHaveLength(0);
      const asked = server.more().length;

      chat.leaving();
      chat.showing();

      expect(server.more().length, `${name}: the return asked the page again`).toBe(asked + 1);
      expect(server.more().at(-1), `${name}: from its own place`).toMatchObject({ before });
      stop();
    }
  });

  it('draws a null-seat more refusal over the conversation it belongs to', () => {
    const { server, chat } = startedChat();
    server.send(record([turn('t1', 'first'), turn('t2', 'second')], '1'));

    server.refuse('more', 'the conversation is not held yet', null);
    expect(get(chat.value).refused, 'the refusal reaches the column').toBe(
      'the conversation is not held yet',
    );
  });

  it('clears the pending asks of every seat on a seatless more refusal', () => {
    const { server, chat, stop } = startedChat();
    server.send(record([turn('t1', 'first')], '1'));
    const evicted = subjectKey({ session: { ...ORCHESTRATOR, label: 'w1' } });
    noteAsk(server.connection, evicted);
    chat.older();
    expect(pendingAsksFor(server.connection, evicted), 'the evicted seat left an ask').toBe(1);
    expect(
      pendingAsksFor(server.connection, subjectKey({ session: ORCHESTRATOR })),
      'the live seat has its own ask in flight',
    ).toBe(1);

    server.refuse('more', 'the conversation is not held yet', null);

    expect(pendingAsksFor(server.connection, evicted), 'the evicted seat was cleared').toBe(0);
    expect(
      pendingAsksFor(server.connection, subjectKey({ session: ORCHESTRATOR })),
      'the live seat was cleared too',
    ).toBe(0);
    stop();
  });

  it('asks nothing for a seatless refusal on a loaded conversation', () => {
    const { server, stop } = startedChat();
    server.send(record([turn('t1', 'first'), turn('t2', 'second')], '1'));

    // An older server names no seat: on a loaded conversation the refusal may
    // belong to any seat, so this one asks nothing (#2420).
    server.refuse('subscribe', 'forge holds no session for TestOrg/proj/w1', null);
    expect(server.more(), "another seat's refusal asks this conversation nothing").toEqual([]);
    stop();
  });

  it('asks nothing for a non-seat subject refusal, even before the first page', () => {
    const { server, stop } = startedChat();

    // The board's refused subscribe is attributed to the board, so an
    // unloaded conversation must not take it for a seat's (#2517).
    server.refuse('subscribe', 'this forge holds no board', null, {
      board: { org: 'TestOrg', name: 'proj' },
    });
    expect(server.more(), "the board's refusal asked this conversation for a page").toEqual([]);
    stop();
  });

  it("leaves another seat's refused subscribe to that seat", () => {
    const { server } = startedChat();
    server.send(record([turn('t1', 'first')], null));
    const other = { org: 'TestOrg', project: 'proj', label: 'w1' };
    server.refuse('subscribe', 'forge holds no session for TestOrg/proj/w1', other);

    expect(server.more(), "another seat's refusal asks this conversation nothing").toEqual([]);
  });

  /**
   * **A seatless subscribe refusal clears the swap's pushed-record wait.**
   * A swap empties the conversation and expects the server's pushed record,
   * which keeps a hidden return from asking beside it. An older server's
   * seatless subscribe refusal names no seat but answers that expectation:
   * the pushed record is not coming, so the wait is cleared.
   */
  it('clears a swap expectation on a seatless subscribe refusal', () => {
    const { server, chat, stop } = startedChat();
    server.send(record([turn('t1', 'old')], null));
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } });
    const state = chat as unknown as { snapshotExpected: boolean };
    expect(state.snapshotExpected, 'precondition: the swap awaits its pushed record').toBe(true);
    expect(get(chat.value).loaded, 'precondition: the swap emptied the chat').toBe(false);

    server.refuse('subscribe', 'x');

    // The private field is a seam precondition: no harness path lets the
    // return tell a cleared wait from a standing one when no read is owed, so
    // the clear itself is read here. The guard's `|| this.missed` arm is
    // deliberately left uncovered: the swap leaves this chat unloaded, so its
    // first arm decides, and the missed arm is not reachable from this case.
    expect(state.snapshotExpected, 'the seatless refusal cleared the push expectation').toBe(false);
    expect(server.more(), 'the seatless refusal asked no page').toEqual([]);
    stop();
  });

  it('asks no page when a settle arrives before the first page', () => {
    const { server, stop } = startedChat();
    // A turn completes while the subscribe's snapshot is still encoding: the
    // refresh must not ship a page beside the snapshot's own (#2420).
    server.update({ turn_complete: { key: ORCHESTRATOR } });
    expect(server.more(), "the load is the subscribe's").toEqual([]);
    stop();
  });

  it('an unloaded reconnect waits for its subscribe rather than asking twice', () => {
    const { server, chat, stop } = startedChat();
    server.reach('closed');
    server.reach('open');
    // Nothing is held yet: the re-subscribe's snapshot is the load, so a page
    // asked here would ship it beside that answer (#2420).
    expect(server.more(), 'the subscribe answers the load').toEqual([]);
    server.send(record([turn('t1', 'first')], '1'));
    expect(get(chat.value).loaded, 'and it seeds the conversation').toBe(true);
    stop();
  });

  it('reads once per reconnect, not on every open the socket reports', () => {
    const { server, stop } = startedChat();
    server.send(record([turn('t1', 'first'), turn('t2', 'second')], '1'));

    server.reach('closed');
    server.reach('open');
    const asked = server.more().length;
    // The reconnect's snapshot lands and clears `missed`; a later open with no
    // drop behind it is not another read.
    server.send(record([turn('t1', 'first'), turn('t2', 'second')], '1'));
    server.reach('open');
    expect(server.more().length, 'a second open asks nothing').toBe(asked);
    stop();
  });

  it('asks no page for a return, whether the seat holds a page or not', () => {
    const { server, chat } = startedChat();
    expect(server.more(), 'the switch asked nothing').toEqual([]);
    // **A conversation with no page yet shows without asking** (#2420): its
    // subscribe answers with the page, so a refresh here would ship it again.
    chat.leaving();
    chat.showing();
    expect(server.more(), 'an unloaded return asks nothing').toEqual([]);

    server.send(record([turn('t1', 'first'), turn('t2', 'second')], '1'));
    expect(server.more(), 'the seed is the subscribe answer').toEqual([]);

    chat.leaving();
    chat.showing();
    expect(server.more(), 'a loaded return reads nothing: the seat stayed subscribed').toEqual([]);
  });

  it('walks history back in place to the held tail or its end', () => {
    const cases: Array<{
      name: string;
      own?: () => {
        server: ReturnType<typeof fakeConnection>;
        chat: Chat;
        stop: () => void;
      };
      run: (server: ReturnType<typeof fakeConnection>, chat: Chat, name: string) => void;
    }> = [
      {
        name: 'draws the walked gap between the tail and the newest page',
        run: (server, chat, name) => {
          server.send(page([turn('t1', 'one'), turn('t2', 'two')], 'c-tail'));

          server.reach('connecting');
          server.reach('open');
          // The newest page, cut at the window's floor: the walk starts toward t2.
          server.send(page([turn('t5', 'five')], 'floor'));
          // The walk's pages, from the page's cursor down - the last one reaches
          // the target and stops the walk.
          server.send(page([turn('t4', 'four')], 'floor-2'));
          const beforeReach = server.more().length;
          server.send(page([turn('t2', 'two'), turn('t3', 'three')], 'c-tail'));

          const keys = get(chat.value).turns.map((row) => row.key);
          expect(keys, `${name}: the recovered stretch draws where it happened`).toEqual([
            't1',
            't2',
            't3',
            't4',
            't5',
          ]);
          expect(
            server.more().length,
            `${name}: and a page reaching the target stops the walk`,
          ).toBe(beforeReach);
        },
      },
      {
        name: 'stops the walk where the history ends',
        run: (server, chat, name) => {
          server.send(page([turn('t1', 'one')], 'c-tail'));

          server.reach('connecting');
          server.reach('open');
          server.send(page([turn('t4', 'four')], 'floor'));
          const beforeEnd = server.more().length;
          server.send(page([turn('t2', 'two'), turn('t3', 'three')], null));

          const keys = get(chat.value).turns.map((row) => row.key);
          expect(keys, `${name}: everything walked still draws`).toEqual(['t1', 't2', 't3', 't4']);
          expect(server.more().length, `${name}: and no further ask follows the end`).toBe(
            beforeEnd,
          );
        },
      },
      {
        name: 'closes a walk at the history end with end',
        own: () => walkStarted(),
        run: (server, _chat, name) => {
          const records = capturePerf();
          server.send(page([turn('x1', 'a last page')], null));
          const closing = records
            .filter((held) => held.kind === 'chat' && held.what === 'walk')
            .find((held) => held.stopped !== undefined);
          expect(closing?.stopped, `${name}: a carried page with no cursor ends the walk`).toBe(
            'end',
          );
        },
      },
      {
        name: 'walks a reconnect page that shares nothing down to the held tail',
        run: (server, chat, name) => {
          // A two-turn held tail, so the walk has an interior to land in.
          server.send(record([turn('t1', 'old one'), turn('t2', 'old two')], null));

          // The reconnect asks its own newest page (#2420); an answer that
          // shares no frame with what is held walks from its own cursor down
          // to the held tail, never leaving the newer page above it.
          server.reach('closed');
          server.reach('open');
          expect(server.more().at(-1), `${name}: the reconnect asks the newest page`).toEqual({
            kind: 'more',
            conversation: ORCHESTRATOR,
            before: null,
            turns: MORE_TURNS,
          });
          server.send(page([turn('t4', 'new')], '3'));
          expect(server.more().at(-1), `${name}: the walk asks from the page handle`).toEqual({
            kind: 'more',
            conversation: ORCHESTRATOR,
            before: '3',
            turns: MORE_TURNS,
          });

          server.send(page([turn('t3', 'mid')], '2'));
          expect(server.more().at(-1), `${name}: and on from there`).toEqual({
            kind: 'more',
            conversation: ORCHESTRATOR,
            before: '2',
            turns: MORE_TURNS,
          });
          server.send(page([turn('t2', 'old two')], '1'));

          const rows = get(chat.value).turns.map((row) => row.key);
          expect(rows, `${name}: the recovery lands between the tail and the newer page`).toEqual([
            't1',
            't2',
            't3',
            't4',
          ]);
        },
      },
    ];

    for (const held of cases) {
      const made =
        held.own?.() ??
        (() => {
          const { server, chat, stop } = startedChat();
          return { server, chat, stop };
        })();
      held.run(made.server, made.chat, held.name);
      made.stop();
    }
  });

  it("a reconnect's own ask keeps a reader's pull from splicing older rows as newest", () => {
    const { server, chat, stop } = startedChat();
    server.send(record([turn('t1', 'one'), turn('t2', 'two')], '2'));

    server.reach('closed');
    server.reach('open');
    expect(server.more().at(-1), 'the reconnect reserves the newest slot').toEqual({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: null,
      turns: MORE_TURNS,
    });
    // The reader's pull waits: an older ask sent now would have its bookkeeping
    // taken by the reconnect's answer, and the older page would land as the
    // newest - older rows below newer ones (#2420).
    expect(chat.older(), 'the pull waits for the reconnect answer').toBe(false);
    server.send(page([turn('t1', 'one'), turn('t2', 'two')], '2'));

    expect(chat.older(), 'and goes after it').toBe(true);
    expect(server.more().at(-1)?.before, 'from the handle the answer carried').toBe('2');
    server.send(page([turn('t0', 'zero')], null));
    expect(
      get(chat.value).turns.map((row) => row.key),
      'the older page keeps its direction',
    ).toEqual(['t0', 't1', 't2']);
    stop();
  });

  it('does not move the reader when an update arrives while they are scrolled up', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first'), turn('t2', 'second')], null));

    // The reader scrolls up: their place is a distance from the newest end,
    // and every turn below them may grow without it changing.
    chat.following(false);
    const before = get(chat.value);

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('a line arriving') } });

    const after = get(chat.value);
    expect(after.following, 'the reader is still where they were, not pulled to the end').toBe(
      false,
    );
    expect(
      after.turns.slice(0, before.turns.length - 1),
      'and nothing above the turn the frame belongs to moved',
    ).toEqual(before.turns.slice(0, before.turns.length - 1));
  });

  /**
   * A delivered burst is one draw, not one per frame (#1670).
   *
   * **The drain a return delivers.** A page that was away comes back to every
   * frame that arrived meanwhile, and a store write each is a paint each -
   * the "frames moving very fast, filling up to the latest" of the report.
   * The fold still applies every frame (nothing is dropped, the held record
   * stays exact); only the draw waits for a painted frame, which is the split
   * the seat's own record already runs (`session/live.ts`'s `soon()`).
   */
  it('draws a burst of delivered frames once, not once per frame', async () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    let draws = 0;
    const stop = chat.value.subscribe(() => {
      draws += 1;
    });
    // The subscription's first call hands over the held value; the count
    // starts after it.
    draws = 0;

    // Five frames delivered back-to-back, the way one task of a resumed drain
    // delivers them.
    for (let n = 0; n < 5; n += 1) {
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: said(`line ${n}`) } });
    }
    await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));

    // Exactly one: `< 5` would tolerate a partial replay, which is the shape
    // the defect had - several draws of the same burst's states.
    expect(draws, 'the burst is one painted state, not a replay').toBe(1);
    expect(
      JSON.stringify(get(chat.value)),
      'and nothing in it is dropped: the last frame is in the drawn record',
    ).toContain('line 4');
    stop();
  });

  /**
   * A paint that never comes must not stop the column.
   *
   * The publish waits for a painted frame (`soon()`), and the ONLY thing that
   * clears the flag is the callback itself - so a callback the browser drops
   * (a suspended page, a lock) would leave every later frame folded and
   * undrawn: the column stops ADDING rows while the rows already drawn stay
   * live, and only a read heals it. The watchdog publishes without the paint.
   */
  it('a paint that never comes does not stop the column', () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    // Captured rather than swallowed, so a case can ALSO paint: the deadline
    // must be spent when the paint wins too, or a stale one publishes again.
    const frames = new Map<number, () => void>();
    let next = 1;
    const raf = vi.spyOn(window, 'requestAnimationFrame').mockImplementation((callback) => {
      const id = next;
      next += 1;
      frames.set(id, callback as () => void);
      return id;
    });
    const paint = (): void => {
      const waiting = [...frames.values()];
      frames.clear();
      for (const run of waiting) run();
    };
    try {
      const { server, chat } = startedChat();
      server.send(page([turn('t1', 'first')], null));
      // Held, because a store nobody draws publishes at once by design - and
      // this case is the page that IS drawing. The drawn value is read off the
      // subscription rather than `get`, because attaching a reader flushes the
      // held state by design (`value`'s own subscribe) and would heal the very
      // wedge under test.
      let drawn = '';
      let publishes = 0;
      const stop = chat.value.subscribe((value) => {
        drawn = JSON.stringify(value);
        publishes += 1;
      });

      server.update({
        chat_appended: { key: ORCHESTRATOR, msg: said('arrived while no paint came') },
      });
      expect(drawn, 'the frame is folded, and its draw waits for the paint').not.toContain(
        'arrived while no paint came',
      );

      vi.advanceTimersByTime(1_000);

      expect(drawn, 'the watchdog draws it without the paint').toContain(
        'arrived while no paint came',
      );

      // And the deadline is spent, not just fired: a watchdog that published
      // without clearing the flag would draw this one and re-wedge on the
      // very next frame.
      server.update({
        chat_appended: { key: ORCHESTRATOR, msg: said('the frame after the deadline') },
      });
      vi.advanceTimersByTime(1_000);
      expect(drawn, 'and the next frame draws too').toContain('the frame after the deadline');

      // The other half of spending it: a paint that lands clears the deadline,
      // so the stale timer must not publish a second time behind it.
      server.update({
        chat_appended: { key: ORCHESTRATOR, msg: said('painted, and no timer behind it') },
      });
      paint();
      expect(drawn, 'the paint draws it').toContain('painted, and no timer behind it');
      const settled = publishes;
      vi.advanceTimersByTime(1_000);
      expect(publishes, 'and the spent deadline publishes nothing more').toBe(settled);
      stop();
    } finally {
      raf.mockRestore();
    }
  });

  /**
   * **A frame armed when the page goes hidden does not swallow the ones after
   * it**, which is this store's half of the gate the seat's own test pins: a
   * display going off mid-turn leaves a frame in flight, and an armed frame
   * never fires on a page that cannot paint. Without this, a revert of this
   * store's order alone would leave the suite green - and this column is
   * where the stall was seen.
   */
  it('draws a frame that arrives when the page is hidden with one already armed', () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    const frames = new Map<number, () => void>();
    let next = 1;
    const raf = vi.spyOn(window, 'requestAnimationFrame').mockImplementation((callback) => {
      const id = next;
      next += 1;
      frames.set(id, callback as () => void);
      return id;
    });
    try {
      const { server, chat } = startedChat();
      server.send(page([turn('t1', 'first')], null));
      // A reader, so the store waits for a paint rather than publishing at
      // once by design.
      let drawn = '';
      const stop = chat.value.subscribe((value) => {
        drawn = JSON.stringify(value);
      });

      server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('armed while visible') } });
      expect(frames.size, 'precondition: the visible frame is armed').toBe(1);

      // The page goes hidden with that frame still armed, and another frame
      // lands: the armed one will never fire, so this one has to draw.
      Object.defineProperty(document, 'hidden', { configurable: true, value: true });
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('arrived while hidden') } });

      expect(
        drawn,
        'the frame pending when the page went hidden swallowed the fold after it',
      ).toContain('arrived while hidden');
      stop();
    } finally {
      raf.mockRestore();
      delete (document as { hidden?: boolean }).hidden;
    }
  });

  /**
   * **The deadline survives a lost paint AND a lost timer** (#2132).
   *
   * A page suspended at the moment a publish is armed loses the paint
   * (WebKit stops producing frames once its window is not being shown) and
   * can lose the deadline timer with it - and a callback is the only thing
   * that ever cleared `queued`, so every frame after the wedge was swallowed
   * by the in-flight guard and the column was dead until a read landed (the
   * playground seat, live, 2026-10-13). The armed-at stamp is wall-clock: a
   * write past the deadline flushes what the paint never did.
   */
  it('flushes a publish that lost its paint and its deadline at the next write past the deadline', () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    // The suspended page's shape: the armed frame is captured and never
    // painted, and the deadline timer is never advanced.
    const raf = vi.spyOn(window, 'requestAnimationFrame').mockImplementation(() => 1);
    const start = Date.now();
    const clock = vi.spyOn(Date, 'now').mockReturnValue(start);
    try {
      const { server, chat } = startedChat();
      server.send(page([turn('t1', 'first')], null));
      let drawn = '';
      const stop = chat.value.subscribe((value) => {
        drawn = JSON.stringify(value);
      });

      server.update({
        chat_appended: { key: ORCHESTRATOR, msg: said('armed, and never painted') },
      });
      expect(drawn, 'folded, and its draw waits for a paint nobody delivers').not.toContain(
        'armed, and never painted',
      );

      // Inside the deadline the guard still holds: the wedge as it stands on
      // the screen, frames folding into a column nobody sees.
      server.update({
        chat_appended: { key: ORCHESTRATOR, msg: said('swallowed inside the deadline') },
      });
      expect(drawn, 'inside the deadline the publish is still waited for').not.toContain(
        'swallowed inside the deadline',
      );

      // Wall-clock time passes - the page spent it suspended - and the next
      // write finds the stamp stale: it flushes instead of being swallowed.
      clock.mockReturnValue(start + 1_000);
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('the frame that heals') } });

      expect(drawn, 'a write past the deadline draws everything the paint never did').toContain(
        'the frame that heals',
      );
      expect(drawn, 'and the frame the wedge began with is in it').toContain(
        'armed, and never painted',
      );

      // And the gate is restored rather than bypassed: the next frame waits
      // for its paint again, and a deadline that does fire still draws it.
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('gate restored') } });
      expect(drawn, 'the next frame waits for a paint again').not.toContain('gate restored');
      vi.advanceTimersByTime(1_000);
      expect(drawn, 'and its own deadline draws it').toContain('gate restored');
      stop();
    } finally {
      clock.mockRestore();
      raf.mockRestore();
    }
  });

  /**
   * **A return draws the publish no paint delivered** (#2132).
   *
   * The other half of the wedge, and the half no frame can give: recovery
   * must not depend on a new frame arriving or on a read being asked. The
   * page becoming reachable again IS the moment - visibility returning, a
   * bfcache restore, the window regaining focus - and what a return draws is
   * everything the suspended page folded.
   */
  it.each([
    [
      'visibilitychange',
      (): void => {
        document.dispatchEvent(new Event('visibilitychange'));
      },
    ],
    [
      'focus',
      (): void => {
        window.dispatchEvent(new Event('focus'));
      },
    ],
    [
      'pageshow',
      (): void => {
        window.dispatchEvent(new Event('pageshow'));
      },
    ],
  ])('a %s return flushes the publish the suspended page never painted', (_door, arrive) => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    const raf = vi.spyOn(window, 'requestAnimationFrame').mockImplementation(() => 1);
    try {
      const { server, chat } = startedChat();
      server.send(page([turn('t1', 'first')], null));
      let drawn = '';
      const stop = chat.value.subscribe((value) => {
        drawn = JSON.stringify(value);
      });

      server.update({
        chat_appended: { key: ORCHESTRATOR, msg: said('folded while the window was away') },
      });
      expect(drawn, 'armed, and no paint is coming').not.toContain(
        'folded while the window was away',
      );

      arrive();

      expect(drawn, 'the return draws it, with no frame and no read').toContain(
        'folded while the window was away',
      );
      stop();
    } finally {
      raf.mockRestore();
    }
  });

  it("joins a skill's body to the turn whose Skill call loaded it, not a row of its own", () => {
    // The CLI injects the body as a user frame, and it can arrive above a
    // settled turn - where it opened a second row telling the same thing the
    // skill lane's call already tells. The store keeps it in that call's turn,
    // which is where the fold pairs the two.
    const { server, chat } = startedChat();
    server.send(
      page(
        [
          {
            key: 't1',
            messages: [
              {
                type: 'assistant',
                uuid: 'a-skill',
                message: {
                  id: 'm-skill',
                  role: 'assistant',
                  model: 'claude-opus-5',
                  content: [
                    { type: 'tool_use', id: 'toolu_s', name: 'Skill', input: { skill: 'unslop' } },
                  ],
                },
              },
              ended(),
            ],
          },
        ],
        null,
      ),
    );

    server.update({
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'user',
          uuid: 'u-body',
          message: {
            role: 'user',
            content: [
              {
                type: 'text',
                text: 'Base directory for this skill: /Users/you/.claude/skills/unslop\n\n# Unslop\n\nEdit text.',
              },
            ],
          },
        },
      },
    });

    const turns = get(chat.value).turns;
    expect(turns, 'one turn, not a row beside it').toHaveLength(1);
    const units = fold(turns[0]?.messages ?? []);
    const [group] = units;
    const calls =
      group?.kind === 'leaves'
        ? group.rows.flatMap((row) => (row.tag === 'call' ? [row] : []))
        : [];
    expect(calls[0]?.leaf.skill, "the call's row is where the body landed").toBe(
      '# Unslop\n\nEdit text.',
    );
  });

  it("joins the harness's image line to the turn that read the picture", () => {
    // The line arrives as a user frame behind the result; on its own row it
    // draws as a separating notice of the reader's, where the agreed shape is
    // the call's own caption.
    const { server, chat } = startedChat();
    server.send(
      page(
        [
          {
            key: 't1',
            messages: [
              {
                type: 'assistant',
                uuid: 'a-read',
                message: {
                  id: 'm-read',
                  role: 'assistant',
                  model: 'claude-opus-5',
                  content: [
                    {
                      type: 'tool_use',
                      id: 'toolu_shot',
                      name: 'Read',
                      input: { file_path: '/Users/you/shot.png' },
                    },
                  ],
                },
              },
              {
                type: 'user',
                uuid: 'u-shot',
                message: {
                  role: 'user',
                  content: [
                    {
                      type: 'tool_result',
                      tool_use_id: 'toolu_shot',
                      content: [
                        {
                          type: 'image',
                          source: { type: 'base64', media_type: 'image/png', data: 'AAAA' },
                        },
                      ],
                    },
                  ],
                },
              },
            ],
          },
        ],
        null,
      ),
    );

    server.update({
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'user',
          uuid: 'u-note',
          message: {
            role: 'user',
            content: [
              {
                type: 'text',
                text: '[Image: original 100x100, displayed at 100x100. Multiply coordinates by 1.00 to map to original image.]',
              },
            ],
          },
        },
      },
    });

    const turns = get(chat.value).turns;
    expect(turns, 'one turn, not a notice beside it').toHaveLength(1);
    const units = fold(turns[0]?.messages ?? []);
    expect(
      units.map((unit) => unit.kind),
      'and no row of its own',
    ).toEqual(['leaves']);
    const [group] = units;
    const calls =
      group?.kind === 'leaves'
        ? group.rows.flatMap((row) => (row.tag === 'call' ? [row] : []))
        : [];
    expect(calls[0]?.leaf.imageNote, "the call's row carries it").toContain('Multiply coordinates');
  });

  it('re-renders only the turn in flight when its frames arrive', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first'), turn('t2', 'second')], null));
    const before = get(chat.value).turns;

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('a line arriving') } });

    const after = get(chat.value).turns;
    // One turn is rebuilt and the rest are the very objects they were, which
    // is what keeps the virtualiser from re-measuring a row the reader is not
    // looking at. A client that mapped every turn into a fresh object on each
    // frame would re-render the whole conversation to grow one row.
    expect(after[0], 'the first turn is the object it was').toBe(before[0]);
    expect(after, 'the frame joined the newest turn, not a third').toHaveLength(2);
    expect(after[1], 'which is the one object rebuilt for it').not.toBe(before[1]);
    expect(JSON.stringify(after[1]?.messages), 'and the line draws with that turn').toContain(
      'a line arriving',
    );
  });

  it('opens no row for a frame the fold draws nothing for', () => {
    const cases: Array<{
      name: string;
      before?: (server: ReturnType<typeof fakeConnection>, chat: Chat, name: string) => void;
      frames: unknown[];
      expected: unknown[];
      rowsWhat: string;
      heldWhat: string;
    }> = [
      {
        name: 'opens no row for a frame the fold draws nothing for',
        before: (server, chat, name) => {
          // Before any page has landed there is no turn for it to join, and
          // it still opens none: a row it opened would draw nothing. It is
          // HELD for the turn that comes rather than dropped (rule 25).
          server.update({ chat_appended: { key: ORCHESTRATOR, msg: counted(1) } });
          expect(
            get(chat.value).turns,
            `${name}: a frame with no turn to join opens no row`,
          ).toEqual([]);
        },
        // The thinking-token counter arrives as a `system` frame and the CLI
        // sends one about every fifty tokens, so a running seat receives
        // thousands. Each one used to open a row of its own that the fold
        // renders nothing into - and a row the reader never scrolls to is
        // never measured, so it holds a whole turn's worth of scroll range
        // rather than the 24px it draws at.
        //
        // It is one subtype of sixteen the CLI emits: the rule is the frame's
        // TYPE, and a second subtype here is what keeps it from being read as
        // this counter's name.
        frames: [counted(50), progressed(), counted(100)],
        // The counter that waited for a turn: the page was cut before it
        // arrived, so it rides the newest row the page brought.
        expected: [counted(1), counted(50), progressed(), counted(100)],
        rowsWhat: 'the frames opened no row of their own',
        heldWhat: 'and are held in the turn they arrived in',
      },
      {
        name: 'opens no row for a frame of any type the fold draws nothing out of',
        // A tool result arrives as a `user` frame and draws nothing, on a
        // running seat it arrives between one turn and the next, so a row
        // apiece is a blank row per tool call.
        //
        // The dispatched frame draws nothing for a reason that is NOT its
        // type - the fold's own dispatch guard - so a rule keyed on types
        // would open a row for it.
        //
        // **A thinking block used to be one of these and is not any more**:
        // it draws the row its words are carried on, which is why it is not
        // in this set. **Nor is a monitor call**: it draws the plain call row
        // every other tool gets (rule 25), which the case below pins.
        frames: [result('call-1'), dispatched()],
        expected: [result('call-1'), dispatched()],
        rowsWhat: 'none of the frames opened a row of its own',
        heldWhat: 'and both are held in the turn they arrived in',
      },
    ];

    for (const held of cases) {
      const { server, chat } = startedChat();
      held.before?.(server, chat, held.name);
      server.send(page([turn('t1', 'first'), turn('t2', 'second')], null));

      for (const frame of held.frames) {
        server.update({ chat_appended: { key: ORCHESTRATOR, msg: frame } });
      }

      const after = get(chat.value).turns;
      expect(after.length, `${held.name}: ${held.rowsWhat}`).toBe(2);
      expect(after[after.length - 1]?.messages, `${held.name}: ${held.heldWhat}`).toEqual([
        ...turn('t2', 'second').messages,
        ...held.expected,
      ]);
    }
  });

  /**
   * A frame that waited for a turn rides the one a later frame opens.
   *
   * The counterpart of the page's newest row above, for a seat no page
   * answers: the counter of a turn whose opening frame is still coming
   * arrives first, so it waits and then leads the turn it was reported for
   * (rule 25 - nothing the seat sent is dropped for want of a turn).
   */
  it('a frame with no turn yet rides the turn the next frame opens', () => {
    const { server, chat } = startedChat();

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: counted(7) } });
    expect(get(chat.value).turns, 'no row of its own while it waits').toEqual([]);

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('the turn it belongs to') } });

    const turns = get(chat.value).turns;
    expect(turns, 'the opening frame made one turn').toHaveLength(1);
    expect(turns[0]?.messages, 'and the counter rode ahead of it').toEqual([
      counted(7),
      said('the turn it belongs to'),
    ]);

    // The wait ENDS with the turn that took it: a reset that never fired would
    // ride the spent counter into every later turn, the seen-twice shape this
    // whole mechanism exists to prevent.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: ended() } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('a second ask') } });

    const after = get(chat.value).turns;
    expect(after, 'the second ask opened its own turn').toHaveLength(2);
    expect(after[1]?.messages, 'and the spent counter did not ride again').toEqual([
      typed('a second ask'),
    ]);
  });

  /**
   * A page that already carries a waiting frame takes its place, once.
   *
   * The frame arrived while the page was in flight and the page's own copy
   * of it landed too: the two are one frame seen twice, so the page's copy
   * stands and the wait ends - drawing both is the doubled counter the
   * reconciliation exists to prevent.
   */
  it('a page that carries a waiting frame takes its place, drawn once', () => {
    const { server, chat } = startedChat();

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: counted(3) } });
    server.send(page([{ key: 'p1', messages: [counted(3), said('the page had it')] }], null));

    const turns = get(chat.value).turns;
    expect(turns, 'the page landed as its own row').toHaveLength(1);
    expect(turns[0]?.messages, 'the frame is carried once, by the page').toEqual([
      counted(3),
      said('the page had it'),
    ]);
  });

  /**
   * An older page takes none of the frames waiting for a turn.
   *
   * They are newer than everything in it, so drawn there they would land in a
   * turn that ran before they were reported - and the wait outlives the page:
   * the next turn that opens still takes them.
   */
  it('leaves a waiting frame off an older page, and the next turn takes it', () => {
    const { server, chat } = startedChat();

    // An empty newest page - a cursor and no rows - so the frame has no turn
    // to join and the walk still has somewhere above to go. The fresh fill
    // asks for what is above it the moment it lands.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: counted(9) } });
    server.send(page([], '5'));
    expect(
      server.more().at(-1),
      'the empty page left somewhere to walk, and the fill asked for it',
    ).toEqual({ kind: 'more', conversation: ORCHESTRATOR, before: '5', turns: MORE_TURNS });

    server.send(page([turn('t0', 'older')], null));

    const held = get(chat.value).turns;
    expect(held, 'the older page drew its own row').toHaveLength(1);
    expect(
      JSON.stringify(held[0]?.messages),
      'and carries none of the frame that was waiting',
    ).not.toContain('thinking-9');

    // Still waiting, not spent: the next turn that opens takes it.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('the next ask') } });
    expect(
      JSON.stringify(get(chat.value).turns.at(-1)?.messages),
      'and the next turn takes it',
    ).toContain('thinking-9');
  });

  /**
   * A ridden frame the page carries is not drawn twice.
   *
   * A ride parks a persisted frame in whatever row was there to take it, and
   * the page's own copy of the same frame can sit in a row the merge never
   * reconciles - a forge notice opens a row of its own on an empty seat, and
   * it is not live. The parked copy is let go when the page that owns the
   * frame lands, so the frame draws once, where the page put it.
   */
  it('heals a ridden frame the page carries, so it draws once', () => {
    const { server, chat } = startedChat();

    // A persisted frame waits; a notice opens a row of its own and takes it.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: boundary() } });
    server.update({ notice: { key: ORCHESTRATOR, severity: 'info', text: 'Usage: /mode <id>' } });
    // The page lands carrying the frame's own copy in the turn it belongs to.
    server.send(page([{ key: 't1', messages: [boundary(), said('the real turn')] }], null));

    const carried = get(chat.value).turns.flatMap((row) => row.messages);
    expect(
      carried.filter((message) => JSON.stringify(message).includes('compact-1')).length,
      'the frame is carried once, by the page',
    ).toBe(1);
  });

  /**
   * A ridden frame never ties a live row to a page row that ran before it.
   *
   * The ride parks a persisted frame in the turn that opened next, and the
   * page can place that same frame in an OLDER turn of its own. Matched
   * through it, the live row would be replaced by the older turn account and
   * the frames that had joined it - a hook run no page copy carries - would
   * be lost, which is the drop rule 25 forbids.
   */
  it('does not let a ridden frame tie a live row to an older turn', () => {
    const { server, chat } = startedChat();

    // The wait, the turn that takes it, and a hook run joining that turn.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: boundary() } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('the new ask') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: hookRun() } });

    // The page carries the frame's own older turn, then the new turn.
    server.send(
      page(
        [
          { key: 't-old', messages: [boundary(), said('the older turn')] },
          { key: 't-new', messages: [typed('the new ask'), said('the new answer')] },
        ],
        null,
      ),
    );

    const carried = get(chat.value).turns.flatMap((row) => row.messages);
    expect(
      carried.filter((message) => JSON.stringify(message).includes('hook-1-uuid')).length,
      'the hook run the page did not carry is still drawn',
    ).toBe(1);
  });

  /**
   * A parked frame the page does NOT carry stays where it was placed.
   *
   * The heal takes a parked copy back only when the page has its own: a frame
   * the page knows nothing about - a live-only counter - has no other copy,
   * and healing it away would be the drop rule 25 forbids.
   */
  it('leaves a parked frame the page does not carry where it was placed', () => {
    const { server, chat } = startedChat();

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: counted(7) } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('the ask') } });
    server.send(page([turn('t1', 'an older row')], null));

    const carried = get(chat.value).turns.flatMap((row) => row.messages);
    expect(
      carried.filter((message) => JSON.stringify(message).includes('thinking-7')).length,
      'the parked counter survives a page that does not carry it',
    ).toBe(1);
  });

  /**
   * A page that took a waiting frame does not give it back to the next page.
   *
   * The first page is cut before the frame arrived, so it lands on that page's
   * newest row; the second repeats the row without the frame, and the wait is
   * over - placed again, the same counter would draw twice on one row.
   */
  it('a page that took a waiting frame does not give it back to the next page', () => {
    const { server, chat } = startedChat();

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: counted(9) } });
    server.send(page([turn('t1', 'first')], '1'));
    server.send(page([turn('t1', 'first')], null));

    const carried = get(chat.value).turns.flatMap((row) => row.messages);
    expect(
      carried.filter((message) => JSON.stringify(message).includes('thinking-9')).length,
      'the taken frame is not placed a second time',
    ).toBe(1);
  });

  /**
   * A frame the PAGE ride placed is healed too, by the page that owns it.
   *
   * The first page was cut before the frame arrived and placed it on its
   * newest row; the next page carries the frame in the row it belongs to, so
   * the parked copy goes and the page's own is the one that draws.
   */
  it('heals a frame the page ride placed, when a later page carries it', () => {
    const { server, chat } = startedChat();

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: boundary() } });
    server.send(page([turn('t1', 'first')], '1'));
    server.send(page([{ key: 't-old', messages: [boundary(), said('the older turn')] }], null));

    const carried = get(chat.value).turns.flatMap((row) => row.messages);
    expect(
      carried.filter((message) => JSON.stringify(message).includes('compact-1')).length,
      'the frame draws once, where the page put it',
    ).toBe(1);
  });

  /**
   * **A result belongs to the turn that holds the call it answers**, even
   * where a frame that draws landed between them.
   *
   * A call is out for seconds, and a delivery arriving in that window opens a
   * turn of its own. The result was then joined to the NEWEST turn - not the
   * one holding its call - so the call's own turn never saw an answer and
   * drew `failed: no result` for a call that came back cleanly, with the card
   * that reads its warning never built (the maintainer, 2026-10-14, #2201).
   */
  it('gives a result back to the turn holding the call it answers', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    // The call lands in a turn that has already ended (a late call joins the
    // turn it was made in), the turn's own result frame is in it, and a
    // delivery - which draws - opens the next turn while the call is still
    // out. The result that follows must come back HERE.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: ended() } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: despawn('call-1') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: delivered('a message mid-call') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: answered('call-1') } });

    const leaves = (messages: readonly unknown[]): ToolLeaf[] =>
      fold(messages).flatMap((unit) =>
        unit.kind === 'leaves'
          ? unit.rows.flatMap((row) => (row.tag === 'call' ? [row.leaf] : []))
          : [],
      );
    const turns = get(chat.value).turns;
    const drawnIn = turns
      .map((held, at) => ({ at, leaf: leaves(held.messages).find((leaf) => leaf.id === 'call-1') }))
      .find((held) => held.leaf !== undefined);

    // The turn the call was made in is the page's own turn, now holding the
    // result and the call: the assistant frame that carries a call opens no
    // turn of its own in the transcript fold, so the call draws there (#2405).
    expect(drawnIn?.at, 'the call draws in the turn it was made in').toBe(0);
    expect(
      drawnIn?.leaf?.forge?.title,
      'and the card its own result built is on that row, not a missing answer',
    ).toBe("closed thread 'residue-cut'");
    expect(
      drawnIn?.leaf?.forge?.pieces,
      'with the warning the result carried said in its body',
    ).toEqual([
      {
        kind: 'warnline',
        label: 'branch',
        text: "branch 'worktree-residue-cut' kept: 10 commits reachable from no other ref.",
      },
    ]);
    expect(drawnIn?.leaf?.body, 'and the row is no longer left with nothing to open').not.toEqual(
      [],
    );
  });

  /**
   * **A question answered minutes later draws its card where it was asked.**
   *
   * A parked ask takes frames while it waits, and the transcript's cut can
   * split the exchange the frames built in one piece: a prompt that arrived
   * mid-wait opens a row of its own on the read path, and the question's
   * assistant frames ride it. The answer must still draw on the row the
   * question was asked in, and the split must not draw the exchange twice
   * (the maintainer, 2026-10-20, #2458).
   */
  it('draws a question answered after a page read in the turn it was asked in', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    // The frames build one turn: the reader's prompt, the model's thought, the
    // question. The seat keeps taking frames while it waits.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('ASK') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('considering') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: asking('toolu_q') } });

    // The page read while parked. Its cut opens a turn at the prompt that
    // arrived mid-wait, so the question's assistant frames sit in the second
    // row while the reader's prompt is in the first.
    server.send(
      page(
        [
          { key: null, messages: [typed('ASK'), blank('sys-a')] },
          {
            key: null,
            messages: [
              typed('while you wait'),
              blank('sys-b'),
              said('considering'),
              asking('toolu_q'),
            ],
          },
        ],
        null,
      ),
    );

    // The answer, minutes later.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: chose('toolu_q') } });

    // The turn continues and settles, and the reader returns: the page now
    // names the second row, which the earlier read could not.
    server.send(
      page(
        [
          { key: null, messages: [typed('ASK'), blank('sys-a')] },
          {
            key: 'settled-turn',
            messages: [
              typed('while you wait'),
              blank('sys-b'),
              said('considering'),
              asking('toolu_q'),
              chose('toolu_q'),
              ended(),
            ],
          },
        ],
        null,
      ),
    );

    const cards = answeredCards(chat);
    expect(cards, 'the answer draws one card').toHaveLength(1);
    const turns = get(chat.value).turns;
    expect(
      turns.filter((held) => JSON.stringify(held.messages).includes('toolu_q')),
      'and the exchange is one row, not two copies of the question',
    ).toHaveLength(1);
    expect(cards[0]?.at, 'and it draws in the last turn, where the question was asked').toBe(
      turns.length - 1,
    );
    expect(
      JSON.stringify(turns.at(-1)?.messages),
      'the turn keeps the reader prompts the page cut apart',
    ).toContain('while you wait');
    expect(
      JSON.stringify(turns.at(-1)?.messages),
      'and the reader prompt that opened it',
    ).toContain('"text":"ASK"');
  });

  /**
   * **A page read never deletes a frame the client holds.** A read can be
   * built before frames the client already has, so the page's copy of a turn
   * can be older than the held one - and a settled row is the whole account
   * of an exchange that is over, which a turn still writing is not. Dropping
   * what the page lacked is how the question left its own row, and the answer
   * then had no card to draw on (#2458).
   */
  it('keeps the frames a page read from before them does not carry', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('ASK') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('considering') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: asking('toolu_q') } });

    // A read from before the assistant's frames, in a page with a row below
    // it: the row reads settled by position while the turn is still written.
    server.send(
      page(
        [
          { key: null, messages: [typed('ASK')] },
          { key: 't2', messages: turn('t2', 'later').messages },
        ],
        null,
      ),
    );

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: chose('toolu_q') } });

    const cards = answeredCards(chat);
    expect(cards, 'the question and its answer still draw one card').toHaveLength(1);
    const asked = get(chat.value).turns.findIndex((held) =>
      JSON.stringify(held.messages).includes('"text":"ASK"'),
    );
    expect(cards[0]?.at, 'on the row the reader asked it in').toBe(asked);
  });

  /**
   * **A delivery the page keeps in an earlier row is never grown into a later
   * one.** The id index `absorbed` reads is built over the page's copies, and
   * a row that joined an earlier one has no entry of its own in `drawn` - so
   * an id found in a later copy can point past the row that carries it. The
   * delivery then drew twice: once where the page put it, once in the turn
   * after (#2390's invariant, regressed by the join).
   */
  it('grows the row that carries a delivery, not the one its copy index names', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    // The frames build a turn, end it, then a delivery opens a turn of its own.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('mine') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('a1') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: ended() } });
    server.update({
      chat_appended: {
        key: ORCHESTRATOR,
        msg: forgedUnder('from forge/gap-timings', 'forge_prompt_1'),
      },
    });

    // The read: the first two rows are one exchange the frames built - both
    // share its frames, so the second joins the first - and the delivery rides
    // that second row. A later turn follows it.
    server.send(
      page(
        [
          { key: null, messages: [typed('mine'), said('a1')] },
          {
            key: null,
            messages: [
              typed('while you wait'),
              said('a2'),
              ended(),
              {
                type: 'user',
                uuid: 'cli-row-1',
                message: {
                  role: 'user',
                  content: [
                    {
                      type: 'queued_command',
                      prompt: 'from forge/gap-timings',
                      source_uuid: 'forge_prompt_1',
                    },
                  ],
                },
              },
            ],
          },
          { key: 't3', messages: [typed('next thing'), said('answered it')] },
        ],
        null,
      ),
    );

    const after = get(chat.value).turns;
    expect(
      JSON.stringify(after).split('from forge/gap-timings').length - 1,
      'the delivery draws once',
    ).toBe(1);
    const carrying = after.filter((row) =>
      JSON.stringify(row.messages).includes('from forge/gap-timings'),
    );
    expect(
      JSON.stringify(carrying[0]?.messages),
      'and in the row the page put it in, not the turn after',
    ).not.toContain('next thing');
    stop();
  });

  /**
   * **A page row that shares no frame with a held turn is not merged into it.**
   * A row pulled out of the page (its words are waiting in the pile) shifts
   * every later row down one, and a name match recorded before that shift
   * belongs to the row that moved, not the one now in its place.
   */
  it('never merges a page row into a held turn it shares no frame with', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'first')], null));
    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'hold me' },
    });

    server.send(
      page(
        [
          { key: null, messages: [forgedUnder('held words', 'p1')] },
          { key: 't1', messages: turn('t1', 'first').messages },
          { key: null, messages: [typed('someone else'), said('unrelated')] },
        ],
        null,
      ),
    );

    const after = get(chat.value).turns;
    const carrying = after.filter((row) => JSON.stringify(row.messages).includes('someone else'));
    expect(carrying, 'the unrelated row stands on its own').toHaveLength(1);
    expect(
      JSON.stringify(carrying[0]?.messages),
      'and is not folded into the turn it shares no frame with',
    ).not.toContain('"text":"first"');
    stop();
  });

  /**
   * **A settled row reconciles on ids, never on prose.** Ids are unique, while
   * two id-less rows saying the same words can be two messages - a delivery
   * repeated is still the reader's next one - so the prose arm is only for the
   * turn a page may have been read while it was still being written.
   */
  it('keeps a settled page row from swallowing the live row that says its words', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    // A frame with no id opens a live turn of its own.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forged('check the build') } });

    // A settled page row saying the same words: it is an older copy of the
    // delivery, and the live row must survive beside it.
    server.send(
      page(
        [
          { key: null, messages: [forged('check the build')] },
          { key: 't2', messages: turn('t2', 'later').messages },
        ],
        null,
      ),
    );

    const after = get(chat.value).turns;
    expect(
      after.filter((row) => JSON.stringify(row.messages).includes('check the build')),
      'the live row is not swallowed by the settled copy',
    ).toHaveLength(2);
    stop();
  });

  it('keeps an id-less row from merging into a settled turn by its words', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([{ key: null, messages: [forged('check the build')] }], null));

    server.send(
      page(
        [
          { key: null, messages: [forged('check the build'), said('again')] },
          { key: 't2', messages: turn('t2', 'later').messages },
        ],
        null,
      ),
    );

    const after = get(chat.value).turns;
    expect(
      after.filter((row) => JSON.stringify(row.messages).includes('check the build')),
      'the repeat is a row of its own',
    ).toHaveLength(2);
    stop();
  });

  it('opens a turn at the first frame that draws when the seat has none', () => {
    // The pre-existing arm beside the prompt rule: a seat with no turn at all
    // (a fresh attach whose page has not landed) opens one at the first frame
    // that draws, whatever its kind - otherwise that frame is held with no
    // row to carry it. That is unchanged by #2405; the prompt rule is what
    // decides every frame above a turn that already exists.
    const { server, chat } = startedChat();
    server.send(page([], null));

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('the first words') } });

    const after = get(chat.value).turns;
    expect(after.length, 'the first drawing frame opened a row').toBe(1);
    expect(after[0]?.live, 'a frames-built turn').toBe(true);
    expect(JSON.stringify(after[0]?.messages), 'and it carries that frame').toContain(
      'the first words',
    );
  });

  it("does not open a live turn at a sub-agent's own task notification", () => {
    // The read fold skips a parented task notification through is_dispatched;
    // the live fold opened a phantom turn at it whenever no call was out,
    // which hid its zero rows behind the list guard and moved a turn boundary
    // the re-read page does not have.
    const { server, chat } = startedChat();
    server.send(
      page(
        [
          {
            key: 't1',
            messages: [
              {
                type: 'assistant',
                uuid: 'a-dispatch',
                message: {
                  id: 'm-dispatch',
                  role: 'assistant',
                  model: 'claude-opus-5',
                  content: [{ type: 'tool_use', id: 'tuple_task', name: 'Task', input: {} }],
                },
              },
              {
                type: 'user',
                uuid: 'u-ack',
                message: {
                  role: 'user',
                  content: [
                    { type: 'tool_result', tool_use_id: 'tuple_task', content: 'launched' },
                  ],
                },
              },
            ],
          },
        ],
        null,
      ),
    );

    server.update({
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'system',
          subtype: 'task_notification',
          task_id: 't-in',
          tool_use_id: 'tuple_inner',
          status: 'completed',
          summary: 'done',
          parent_tool_use_id: 'tuple_task',
        },
      },
    });
    const parented = get(chat.value).turns;
    expect(parented, 'a parented notification opens no turn').toHaveLength(1);
    expect(JSON.stringify(parented[0]?.messages), 'it joins the enclosing turn').toContain(
      'task_notification',
    );

    // The control: the same frame with no parent is the session's own
    // background completion and opens its turn.
    server.update({
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'system',
          subtype: 'task_notification',
          task_id: 't-bg',
          tool_use_id: 'call_bg',
          status: 'completed',
          summary: 'Background command "Watch CI" completed',
        },
      },
    });
    expect(get(chat.value).turns, 'an unparented completion opens its turn').toHaveLength(2);
  });

  /**
   * A monitor is a call like any other and draws (rule 25). The transcript
   * fold opens a turn at a user row only, so over a settled page turn the
   * call joins that turn rather than opening a row beside it - a row of its
   * own was the client's old rule, and it is how one CLI turn split in two
   * once a page settled the same frames (#2405).
   *
   * A thinking frame belongs to the turn the frames before it were writing:
   * the transcript fold opens no turn at an assistant frame, so above a
   * settled page turn it joins that turn (#2405). This pins the row it
   * lands in; that it draws at all is the units fold's, pinned there.
   */
  it('draws a frame that opens no turn inside the turn it arrived in', () => {
    const cases: Array<{
      name: string;
      frame: unknown;
      check: (after: ReadonlyArray<Turn>, name: string) => void;
    }> = [
      {
        name: 'draws a monitor call in the turn it arrived in',
        frame: monitoring(),
        check: (after, name) => {
          expect(after, `${name}: the call joined the turn it arrived in`).toHaveLength(1);
          const units = fold(after[0]?.messages ?? []);
          const calls = units.flatMap((unit) =>
            unit.kind === 'leaves'
              ? unit.rows.flatMap((row) => (row.tag === 'call' ? [row.leaf] : []))
              : [],
          );
          expect(
            calls.map((leaf) => leaf.name),
            `${name}: and the row is the plain call row it is`,
          ).toEqual(['Monitor']);
        },
      },
      {
        name: 'draws a thinking frame in the turn it arrived in',
        frame: {
          type: 'assistant',
          uuid: 'a-thought',
          message: {
            id: 'm-thought',
            role: 'assistant',
            model: 'claude-opus-5',
            content: [{ type: 'thinking', thinking: 'the model wondered' }],
          },
        },
        check: (after, name) => {
          expect(after.length, `${name}: the frame joined the turn it arrived in`).toBe(1);
          expect(
            JSON.stringify(after[0]?.messages),
            `${name}: and the thought still draws with that turn`,
          ).toContain('the model wondered');
        },
      },
    ];

    for (const held of cases) {
      const { server, chat } = startedChat();
      server.send(page([turn('t1', 'first')], null));

      server.update({ chat_appended: { key: ORCHESTRATOR, msg: held.frame } });

      const after = get(chat.value).turns;
      held.check(after, held.name);
    }
  });

  it('carries the reader own words into the turn the frames are writing', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));
    // The core's own record says the seat has a turn in flight, so the row the
    // assistant frame joins below is the turn being written - and the join
    // keeps the running strip on it.
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: { turn_in_flight: true } },
    });

    // An assistant frame joins the turn in flight: the transcript fold opens
    // no turn at one (#2405).
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('working') } });
    // Then the reader says something. The turn it interrupts is the one it
    // belongs to, so the words draw inside it rather than beside it.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('now do this') } });

    const after = get(chat.value).turns;
    expect(after.length, 'one turn, the one being written').toBe(1);
    expect(after[0]?.messages, 'which kept the words rather than losing them to a row').toEqual([
      ...turn('t1', 'first').messages,
      said('working'),
      typed('now do this'),
    ]);
  });

  /**
   * **The interrupt marker opens no turn** (#1323): the CLI writes it as
   * the reader's own row INSIDE the turn it ended - the in-flight call,
   * then this, then the failing result - so a turn opened for it splits
   * the call from the report and failure line that answer it. The server's
   * transcript fold keeps the same rule in the same breath.
   *
   * The shape a page-attached seat meets: a page carries no result frame,
   * so the turn holding the call is settled when the live marker follows,
   * and nothing but this rule keeps the marker in it.
   */
  it('folds the interrupt marker into the turn it ended', () => {
    const { server, chat } = startedChat();
    const inFlight = {
      type: 'user',
      uuid: 'u-call',
      message: {
        role: 'user',
        content: [
          {
            type: 'tool_use',
            id: 'toolu_killed',
            name: 'Bash',
            input: { command: 'just check' },
          },
        ],
      },
    };
    server.send(page([{ key: 't1', messages: [inFlight] }], null));

    server.update({
      chat_appended: { key: ORCHESTRATOR, msg: typed('[Request interrupted by user]') },
    });

    const after = get(chat.value).turns;
    expect(after.length, 'one turn, not a second opened at the marker').toBe(1);
    expect(
      after[0]?.messages,
      'the marker draws inside the turn holding the call it ended',
    ).toEqual([inFlight, typed('[Request interrupted by user]')]);
  });

  /**
   * **The marker is the reader's row, not any frame whose text opens with
   * its words.** An assistant frame saying the same thing is the model
   * talking: it joins the turn it arrived in under the ordinary assistant
   * rule - the transcript fold opens no turn at one (#2405) - so it cannot
   * show whether the marker arm read it. The arm's own effect is on the
   * reader's row: above a settled turn, an ordinary prompt opens the next
   * turn, and the same row carrying the marker joins the turn above instead.
   */
  it('reads the marker only on the reader own row', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    server.update({
      chat_appended: {
        key: ORCHESTRATOR,
        msg: said('[Request interrupted by user] but I keep going'),
      },
    });
    const afterAssistant = get(chat.value).turns;
    expect(afterAssistant.length, 'the assistant words joined the turn they arrived in').toBe(1);
    expect(JSON.stringify(afterAssistant[0]?.messages), 'and draw as the model own').toContain(
      'but I keep going',
    );

    // The reader's prompt opens the next turn, and the turn ends on its own
    // result frame - so the row above is settled when the next user frame
    // arrives.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('an ordinary prompt') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: ended() } });
    expect(get(chat.value).turns.length, 'precondition: two settled rows').toBe(2);

    // A marker above the settled row joins it; without the arm this user
    // frame would open a third row, the way any prompt above a settled turn
    // does.
    server.update({
      chat_appended: { key: ORCHESTRATOR, msg: typed('[Request interrupted by user]') },
    });
    const afterMarker = get(chat.value).turns;
    expect(afterMarker.length, 'the marker joins rather than opening').toBe(2);
    expect(
      JSON.stringify(afterMarker.at(-1)?.messages),
      'and draws inside the row it ended',
    ).toContain('[Request interrupted by user]');
  });

  /**
   * A marker with no turn to join is held rather than opening a row of its
   * own: it belongs to a turn this page has not seen yet, the same way
   * every frame with nothing to attach to is.
   */
  it('holds an interrupt marker arriving before any turn', () => {
    const { server, chat } = startedChat();

    server.update({
      chat_appended: { key: ORCHESTRATOR, msg: typed('[Request interrupted by user]') },
    });

    expect(get(chat.value).turns.length, 'no turn to join yet: held, not a row').toBe(0);
  });

  it('does not draw a keyless turn twice when a frame joined it and a page repeats it', () => {
    const { server, chat } = startedChat();
    // A turn the fold could not name: its key comes from the client.
    server.send(page([turn(null, 'unnamed')], null));
    // A frame joins it, so the turn holds more than the page said it did.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: result('call-1') } });
    // The next page carries that turn as it now stands.
    server.send(
      page([{ key: null, messages: [...turn(null, 'unnamed').messages, result('call-1')] }], null),
    );

    const after = get(chat.value).turns;
    expect(after.length, 'the repeated turn is the one already held, not a second row').toBe(1);
  });

  /**
   * A transcript can carry a block of records twice, and the two copies can
   * fall either side of a page boundary - so the page below hands back turns
   * the page above already drew. They draw once because each copy carries the
   * same `uuid` on its frames, which is what names the turn, and the merge
   * finds the row it already holds by that name rather than adding a second.
   * Change the second copy's ids and the row lands twice, which is the count
   * this pins.
   *
   * The same holds for a page that repeats a held turn or a turn the fold gave
   * no name: a repeat is dropped by the name the conversation gave the turn,
   * which for an unnamed one is its own content.
   */
  it('keeps a repeated turn once and every row keyed as older pages arrive', () => {
    const cases: Array<{
      name: string;
      run: (server: ReturnType<typeof fakeConnection>, chat: Chat, name: string) => void;
    }> = [
      {
        name: 'draws a duplicated block once when a page boundary splits its two copies',
        run: (server, chat, name) => {
          // The newest page holds the later copy of `bravo` and `charlie` ...
          server.send(page([turn(null, 'bravo'), turn(null, 'charlie')], 'cursor-1'));
          // ... and the page below holds the earlier copy of the same block,
          // under the same uuids, which a read of the file alone cannot tell
          // is a repeat.
          chat.older();
          server.send(
            page([turn(null, 'alpha'), turn(null, 'bravo'), turn(null, 'charlie')], null),
          );

          const after = get(chat.value).turns;
          expect(
            after.filter((row) => JSON.stringify(row.messages).includes('bravo')).length,
            `${name}: the block both pages carry is drawn once`,
          ).toBe(1);
          expect(
            after.map((row) => row.key),
            `${name}: the older row stands above the block rather than beside a second copy of it`,
          ).toEqual(['turn-u-alpha', 'turn-u-bravo', 'turn-u-charlie']);
        },
      },
      {
        name: 'keeps every row keyed when older turns arrive',
        run: (server, chat, name) => {
          server.send(page([turn('t2', 'second'), turn('t3', 'third')], '2'));
          const held = get(chat.value).turns.map((row) => row.key);

          chat.older();
          expect(
            server.more()[0],
            `${name}: the pull asks from the handle the page carried`,
          ).toEqual({
            kind: 'more',
            conversation: ORCHESTRATOR,
            before: '2',
            turns: MORE_TURNS,
          });
          server.send(page([turn('t0', 'first'), turn('t2', 'second')], null));

          const rows = get(chat.value).turns;
          // A page may repeat a row the client already holds - the server errs
          // toward repeating rather than toward a gap - so the repeats are
          // dropped and the ones already drawn keep the name they had.
          expect(
            rows.map((row) => row.key),
            `${name}: repeats keep their place`,
          ).toEqual(['t0', 't2', 't3']);
          expect(
            rows.slice(1).map((row) => row.key),
            `${name}: every key survived the prepend`,
          ).toEqual(held);
          expect(
            get(chat.value).cursor,
            `${name}: and a null cursor is the end of the walk`,
          ).toBeNull();
        },
      },
      {
        name: 'draws a repeated turn once even when the fold gave it no name',
        run: (server, chat, name) => {
          server.send(page([turn(null, 'the fold named this one nothing')], null));
          const held = get(chat.value).turns;

          // What a settled turn does is ask for the newest page again, and the
          // server errs toward repeating a row rather than toward a gap - so
          // the page it answers with holds the turn already drawn. A repeat is
          // dropped by the name the conversation gave the turn, which for an
          // unnamed one is its own content: matching only the fold's own name
          // makes every unnamed turn a stranger on the way back in.
          chat.refresh();
          server.send(page([turn(null, 'the fold named this one nothing')], null));

          expect(get(chat.value).turns, `${name}: the repeated turn is one row`).toHaveLength(1);
          expect(
            get(chat.value).turns[0],
            `${name}: and it is the object the reader is looking at`,
          ).toBe(held[0]);
        },
      },
    ];

    for (const held of cases) {
      const { server, chat } = startedChat();
      held.run(server, chat, held.name);
    }
  });

  /**
   * **The live fold and the page's fold can cut one turn at different rows.**
   * A delivered prompt the CLI pressed into the running turn ends a CLI turn
   * where the transcript fold keeps one, so the client holds two rows where
   * the page has one. The page's first row then carries the frames between the
   * two cuts itself, and the page row that opens at the later cut matches the
   * held row whose own leading frames are those same ones. A merge that read
   * each row's copy alone drew that stretch in both rows: one section of the
   * conversation, twice.
   */
  it('draws the stretch between two different cuts once', () => {
    const { server, chat, stop } = startedChat();
    try {
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('ask') } });
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('one') } });
      // The CLI ends the first delivered prompt's turn here, and the frames
      // after it open a row of their own.
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: ended() } });
      for (const frame of [
        typed('midfirst'),
        said('a'),
        typed('midsecond'),
        said('b'),
        typed('midthird'),
        said('c'),
      ]) {
        server.update({ chat_appended: { key: ORCHESTRATOR, msg: frame } });
      }

      // The page keeps one turn across the live cut, and cuts at the last row.
      server.send(
        page(
          [
            {
              key: 't1',
              messages: [
                typed('ask'),
                said('one'),
                typed('midfirst'),
                said('a'),
                typed('midsecond'),
                said('b'),
              ],
            },
            { key: 't2', messages: [typed('midthird'), said('c')] },
          ],
          null,
        ),
      );

      const held = JSON.stringify(get(chat.value).turns);
      // Every frame of the stretch, user and assistant alike: a dedupe that
      // only knew the prompt rows would leave the answers behind.
      for (const id of ['u-midfirst', 'a-a', 'u-midsecond', 'a-b', 'u-midthird', 'a-c']) {
        expect(held.split(`"${id}"`).length - 1, `${id} is drawn once`).toBe(1);
      }
    } finally {
      stop();
    }
  });

  /**
   * **A frame the page moved between its rows belongs to the row it moved to.**
   * The first matching here is by NAME - the page repeats the turn it held
   * under the same key - and a merged row that read only its own copy put a
   * frame the page had left out of this row back into it, beside the row the
   * page moved it to.
   */
  it('leaves a frame the page moved to another row out of a repeated row', () => {
    const { server, chat, stop } = startedChat();
    try {
      server.send(
        page(
          [
            { key: 't1', messages: [typed('turn-one'), said('one-a')] },
            { key: 't2', messages: [typed('turn-two'), said('two-a')] },
          ],
          '1',
        ),
      );
      // The re-read cut the turns differently: the frame that closed t2 now
      // closes t1's repetition, and t2's row no longer carries it.
      server.send(
        page(
          [
            { key: 't1', messages: [typed('turn-one'), said('one-a'), said('two-a')] },
            { key: 't2', messages: [typed('turn-two')] },
          ],
          '2',
        ),
      );

      const held = JSON.stringify(get(chat.value).turns);
      expect(held.split('"a-two-a"').length - 1, 'the frame the page moved draws once').toBe(1);
    } finally {
      stop();
    }
  });

  /**
   * **The same, where the page's rows carry no names.** The merge then finds
   * each held turn by the frame the two copies share, which is the other arm
   * that reconciles a row - and a held frame the page carries in another row
   * must be left there just the same.
   */
  it('leaves a frame the page moved to another row out of an unnamed row', () => {
    const { server, chat, stop } = startedChat();
    try {
      server.send(
        page(
          [
            { key: 't1', messages: [typed('turn-one'), said('one-a')] },
            { key: 't2', messages: [typed('turn-two'), said('two-a')] },
          ],
          '1',
        ),
      );
      // No names on either row, so neither matches by key.
      server.send(
        page(
          [
            { key: null, messages: [typed('turn-one'), said('one-a'), said('two-a')] },
            { key: null, messages: [typed('turn-two')] },
          ],
          '2',
        ),
      );

      const held = JSON.stringify(get(chat.value).turns);
      expect(held.split('"a-two-a"').length - 1, 'the frame the page moved draws once').toBe(1);
    } finally {
      stop();
    }
  });

  /**
   * **A page can cut one running turn into several rows, and a later row never
   * lands above what is drawn.**
   *
   * The fold opens a turn at the mid-turn prompt's own row, so one running turn
   * arrives as the opening row and then a row per prompt with the frames that
   * followed it. **The prompt here is a delivered-prompt frame**, which is the
   * carrier the `placedAt` arm meets: a queued prompt's own row is served at
   * the CLI's start and is its own turn, so it never lands inside this cut.
   * The two-row page is the reduction of the three-row one (a
   * `queued_command` row, then the delivered row, then the tail): the same
   * cut, without the absorbed row in the middle. Both rows match the one live
   * turn by the frames they share, so the second goes through the `placedAt`
   * arm - and that arm placed its frames by their neighbour inside the page
   * row, where the first frame has none. The page the maintainer watched put the
   * row they had already seen back at the bottom: the first page row's frames jumped
   * below the prompt's, and the earlier capacity answer drew as the newest row.
   *
   * Measured on a scratch forge: live frames opening a turn, a mid-turn prompt
   * queued into it, then the newest page read with the fold's own cut. The
   * drawn order was the same before and after the landing.
   */
  it('never moves a drawn row when a page cut at a mid-turn prompt lands', () => {
    const { server, chat, stop } = startedChat();
    try {
      server.send(page([turn('t0', 'earlier')], null));
      for (const frame of [typed('open'), said('call one')]) {
        server.update({ chat_appended: { key: ORCHESTRATOR, msg: frame } });
      }
      // The reader queues a prompt into the running turn, and the CLI's own
      // frames follow it in the transcript's order.
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('mid') } });
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('call two') } });
      const before = names(chat);
      const rows = get(chat.value).turns.map((row) => row.key);

      // The newest page, cut where the transcript folds a turn: one head at the
      // prompt. Both rows are the one live turn, and the last frame is one the
      // live fold never saw - the gap the page is here to fill.
      server.send(
        page(
          [
            { key: null, messages: [typed('open'), said('call one')] },
            { key: null, messages: [typed('mid'), said('call two'), said('missed')] },
          ],
          null,
        ),
      );

      expect(names(chat), 'the rows already drawn keep their order, the gap fills').toEqual([
        ...before,
        'a-missed',
      ]);
      expect(
        get(chat.value).turns.map((row) => row.key),
        'and the later page row joins the row already drawn, rather than opening a second one',
      ).toEqual(rows);
    } finally {
      stop();
    }
  });

  /**
   * **A queued prompt's page row is its own turn at the CLI's start.** The
   * CLI takes a prompt sent while a turn runs at that start - at the turn's
   * end, or absorbed into the running turn - and the scanner places the row
   * there, so the page opens a turn at that point rather than folding the
   * words back into the turn above. Folding them back put the reader's words
   * before work the same turn wrote after the press (#2816).
   */
  it("keeps a queued prompt's page row as its own turn after the interrupted one", () => {
    const { server, chat, stop } = startedChat();
    try {
      server.send(page([turn('t0', 'earlier')], null));
      for (const frame of [typed('open'), said('call one'), said('call two')]) {
        server.update({ chat_appended: { key: ORCHESTRATOR, msg: frame } });
      }
      const queued = {
        type: 'user',
        uuid: 'cli-queued-1',
        message: {
          role: 'user',
          content: [
            {
              type: 'queued_command',
              commandMode: 'prompt',
              prompt: 'the words that never echoed',
              source_uuid: 'forge_mid_1',
            },
          ],
        },
      };

      // The page as the scanner serves it: the interrupted turn's frames,
      // then the prompt's row at the start, carrying what answered it.
      server.send(
        page(
          [
            { key: null, messages: [typed('open'), said('call one'), said('call two')] },
            { key: null, messages: [queued, said('answered it'), said('missed')] },
          ],
          null,
        ),
      );

      const turns = get(chat.value).turns;
      const carriers = turns.filter((row) =>
        JSON.stringify(row.messages).includes('the words that never echoed'),
      );
      expect(carriers, 'the copy draws in one row, not a second one').toHaveLength(1);
      const interrupted = turns.findIndex((row) =>
        JSON.stringify(row.messages).includes('call two'),
      );
      const prompt = turns.findIndex((row) =>
        JSON.stringify(row.messages).includes('the words that never echoed'),
      );
      expect(prompt, 'the prompt opens its own row').toBeGreaterThan(interrupted);
      const order = (carriers[0]?.messages ?? []).map((message) => JSON.stringify(message));
      const at = (needle: string): number => order.findIndex((held) => held.includes(needle));
      expect(
        at('the words that never echoed'),
        'the words sit above what answered them',
      ).toBeLessThan(at('answered it'));
    } finally {
      stop();
    }
  });

  /**
   * **A live frame that landed after the page was read sits at the row's end,
   * and the page's frames never go below it.**
   *
   * It is the mirror of the case above, and it is always inside the window: the
   * page is read, the turn writes on, then the page lands. The read cut through
   * `call two`; `call three` was still arriving. Placing the later page row's
   * frames at the row's end put them under `call three`, which is newer than
   * the page's cut - the same reorder, one frame narrower.
   */
  it('keeps a live frame newer than the page cut at the row end', () => {
    const { server, chat, stop } = startedChat();
    try {
      server.send(page([turn('t0', 'earlier')], null));
      for (const frame of [typed('open'), said('call one'), typed('mid'), said('call two')]) {
        server.update({ chat_appended: { key: ORCHESTRATOR, msg: frame } });
      }
      const rows = get(chat.value).turns.map((row) => row.key);
      // The page was read here; the turn wrote one more frame after it.
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('call three') } });

      server.send(
        page(
          [
            { key: null, messages: [typed('open'), said('call one')] },
            { key: null, messages: [typed('mid'), said('call two'), said('missed')] },
          ],
          null,
        ),
      );

      expect(names(chat), 'the later page row lands where the turn had it').toEqual([
        'u-earlier',
        'u-open',
        'a-call one',
        'u-mid',
        'a-call two',
        'a-missed',
        'a-call three',
      ]);
      expect(
        get(chat.value).turns.map((row) => row.key),
        'and the later page row joins the row already drawn, rather than opening a second one',
      ).toEqual(rows);
    } finally {
      stop();
    }
  });

  /**
   * **A folded run the page carries in a later row still replaces the raw
   * counters the drawn row holds.** Placing the row's frames by hand is easy to
   * write as concatenation, and concatenation leaves the raw counters beside
   * the page's rollup - the figure then counts the run twice. The fold
   * reconciliation is `interleave`'s and the later row keeps it.
   */
  it('a folded run in a later page row replaces the counters the row holds', () => {
    const { server, chat, stop } = startedChat();
    try {
      for (const frame of [typed('open'), clocked(1, 10), clocked(2, 10), typed('mid')]) {
        server.update({ chat_appended: { key: ORCHESTRATOR, msg: frame } });
      }
      expect(figure(chat), 'the raw counters are the figure').toBe(20);

      // The read's tail folds counters 1 and 2 into one frame of its own row.
      server.send(
        page(
          [
            { key: null, messages: [typed('open'), clocked(1, 10), clocked(2, 10)] },
            { key: null, messages: [typed('mid'), folded(1, 2, 20)] },
          ],
          null,
        ),
      );

      expect(names(chat), 'the rollup replaces the counters it covers').toEqual([
        'u-open',
        'thinking-2',
        'u-mid',
      ]);
      expect(figure(chat), 'and the run is counted once, not twice').toBe(20);
    } finally {
      stop();
    }
  });

  /**
   * **The fold reconciliation runs the other way too.** The drawn row can hold
   * the rollup while the page carries the raw counters it covers - a live
   * flush folds a run the transcript keeps raw - and adding those counters
   * beside the rollup counts the same tokens twice. The run here ends past the
   * page's last counter so the two sides do not share an id: the guard, not
   * the frame index, is what has to tell them apart.
   */
  it('a drawn folded run counts the page counters inside it', () => {
    const { server, chat, stop } = startedChat();
    try {
      for (const frame of [typed('open'), folded(1, 4, 40), typed('mid')]) {
        server.update({ chat_appended: { key: ORCHESTRATOR, msg: frame } });
      }
      expect(figure(chat), 'the drawn run is the figure').toBe(40);

      server.send(
        page(
          [
            { key: null, messages: [typed('open')] },
            { key: null, messages: [typed('mid'), clocked(1, 10), clocked(2, 10)] },
          ],
          null,
        ),
      );

      expect(names(chat), 'the counters the drawn run covers are not added again').toEqual([
        'u-open',
        'thinking-4',
        'u-mid',
      ]);
      expect(figure(chat), 'and the figure is the drawn run alone').toBe(40);
    } finally {
      stop();
    }
  });

  /**
   * **A page row that adds nothing keeps the frames the drawn row holds.** A
   * page repeats the held tail, so a landing can carry a row every frame of
   * which is already drawn - and handing that row a fresh copy of the array
   * re-folds it under the reader, the same contract the named arm keeps by
   * returning the array it was given.
   */
  it('a page row that adds nothing keeps the frames the drawn row had', () => {
    const { server, chat, stop } = startedChat();
    try {
      server.send(page([turn('t1', 'open')], null));
      const repeated = page([turn('t1', 'open'), { key: null, messages: [typed('open')] }], null);
      server.send(repeated);
      const kept = get(chat.value).turns[0]?.messages;
      server.send(repeated);

      expect(
        get(chat.value).turns[0]?.messages,
        'the page added no frame, so the row keeps the array it had',
      ).toBe(kept);
    } finally {
      stop();
    }
  });

  it('replaces a turn whose opening frame carries no id', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    // A delivery forge forges and sends as a frame: no id at all, because
    // nothing forge holds can mint the one the CLI will give it. The turn it
    // opens is matched to the page's copy by the frames they SHARE, not by the
    // opening one - which is what the two copies agree on either way.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forged('typed elsewhere') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('answer-1') } });
    const built = get(chat.value).turns.at(-1)?.key ?? '';

    // The page's copy is what the CLI persisted, which carries the id the CLI
    // minted for it - NOT the forged frame's absence of one. The two agree on
    // the assistant frame and on nothing else, which is what makes an id-keyed
    // match fail here rather than passing on `null === null`.
    server.send(
      page([{ key: null, messages: [minted('typed elsewhere'), said('answer-1'), ended()] }], '1'),
    );

    const after = get(chat.value).turns;
    expect(
      after.map((row) => row.key).includes(built),
      'the row the frames built is the one the page settled, not a second one',
    ).toBe(true);
    expect(
      after.filter((row) => JSON.stringify(row.messages).includes('typed elsewhere')).length,
      'and the turn is held once, as the page has it',
    ).toBe(1);
  });

  it('reconciles a forged row the page carries with no id on either copy', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    // The delivery row is forged ONCE and held in the core, and the same row
    // still arrives as a frame - so the page carries what the stream has
    // already drawn, with no id on either copy. Frames are what the
    // reconciliation has by default, and an id-less row shares none, so the
    // prose is the only thing left to match on.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forged('typed elsewhere') } });
    server.send(
      page([turn('t1', 'first'), { key: null, messages: [forged('typed elsewhere')] }], null),
    );

    const after = get(chat.value).turns;
    expect(
      after.filter((row) => JSON.stringify(row.messages).includes('typed elsewhere')).length,
      'the forged row is drawn once, not once per copy',
    ).toBe(1);
    expect(
      JSON.stringify(after).split('typed elsewhere').length - 1,
      'and the words sit in that row once, not once per copy of the frame',
    ).toBe(1);
  });

  it('does not add an id-less frame a repeated row already carries', () => {
    const cases: Array<{
      name: string;
      row: PageTurn;
      check: (after: ReadonlyArray<Turn>, name: string) => void;
    }> = [
      {
        name: 'finds an id-less frame inside a row that carries two user rows',
        // The ordinary shape, as the fold emits it: a delivery rides a turn
        // the reader's own words opened, so one row carries two user rows. The
        // frame being reconciled is IN that row, and a comparison against the
        // whole row's words never equals one frame's - so both user rows read
        // as not carried and are added back to the row that already says them.
        row: {
          key: null,
          messages: [forged('the reader asked'), said('an answer'), forged('a delivery')],
        },
        check: (after, name) => {
          expect(
            JSON.stringify(after).split('a delivery').length - 1,
            `${name}: the delivery is carried by the row, not added to it again`,
          ).toBe(1);
          expect(
            JSON.stringify(after).split('the reader asked').length - 1,
            `${name}: and so is the reader own row`,
          ).toBe(1);
        },
      },
      {
        name: 'does not add an id-less frame a repeated row already carries',
        // The core holds the delivery row, so a page carries it - and the next
        // page repeats that turn, because the server errs toward repeating a
        // row rather than toward a gap. Nothing about a frame with no id says
        // which copy it came from, so a repeat that reads an absent id as "not
        // carried" adds the same words to the row a second time.
        row: { key: null, messages: [forged('check the build')] },
        check: (after, name) => {
          expect(after, `${name}: the repeat is one row`).toHaveLength(1);
          expect(
            JSON.stringify(after).split('check the build').length - 1,
            `${name}: and its words are carried once, not once per page that repeats them`,
          ).toBe(1);
        },
      },
    ];

    for (const held of cases) {
      const { server, chat } = startedChat();
      server.send(page([held.row], '2'));
      server.send(page([held.row], '2'));

      const after = get(chat.value).turns;
      held.check(after, held.name);
    }
  });

  it('keeps a live delivery the page ends on a settled one saying the same words', () => {
    const { server, chat } = startedChat();
    // The page's last row is an OLDER delivery, settled, saying what the next
    // one says - which a repeating schedule makes ordinary. It is in reach of
    // the words fallback, but its exchange is over, and replacing the live row
    // with it drops the row the reader just received.
    const settled = {
      key: null,
      messages: [forged('check the build'), said('answered the old one'), ended()],
    };
    server.send(page([settled], '2'));

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forged('check the build') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('answered the new one') } });
    server.send(page([settled], null));

    const after = get(chat.value).turns;
    expect(
      after.filter((row) => JSON.stringify(row.messages).includes('answered the new one')).length,
      'the row the reader just received is still drawn',
    ).toBe(1);
    expect(
      after.filter((row) => JSON.stringify(row.messages).includes('answered the old one')).length,
      'beside the settled one it was confused with',
    ).toBe(1);
  });

  /**
   * **Two identical deliveries are told apart by which is newer.** A delivery
   * opens its own turn and a turn the frames built stays live until a page or
   * a `settled_turns` delta settles it, so a repeat of the same words leaves
   * two live candidates that both match the page row by prose - and the
   * oldest-first walk took the one already answered, leaving the repeat's own
   * live turn drawn beside it (#1443).
   */
  it('gives the page row of a repeat the newest of two identical deliveries', () => {
    const { server, chat } = startedChat();
    server.send(record([]));

    // The first delivery, answered and over.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forged('check the build') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('answered the old one') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: ended() } });
    // The repeat, still live.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forged('check the build') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('answered the new one') } });

    // The page's own row for the repeat, drawn before its result exists.
    server.send(
      page(
        [{ key: null, messages: [forged('check the build'), said('answered the new one')] }],
        null,
      ),
    );

    const after = get(chat.value).turns;
    expect(
      after.filter((row) => JSON.stringify(row.messages).includes('answered the new one')).length,
      'the repeat keeps the answer it was given',
    ).toBe(1);
    expect(
      after.filter((row) => JSON.stringify(row.messages).includes('answered the old one')).length,
      'and the older exchange keeps its own',
    ).toBe(1);
    expect(
      after.filter((row) => {
        const text = JSON.stringify(row.messages);
        return text.includes('answered the old one') && text.includes('answered the new one');
      }),
      'no row carries both answers: the page row is the repeat, not the copy it replaced',
    ).toHaveLength(0);
  });

  /**
   * **The newest settled copy is the one a page row extends when no live turn
   * matches.** Two settled exchanges share a frame, and a page row carrying
   * that frame plus a new row is one exchange: the fallback's second arm must
   * search from the newest end too, or the row grows into the older exchange
   * (#1443).
   */
  it('gives a page row the newest settled exchange when no live turn matches', () => {
    const { server, chat } = startedChat();
    server.send(
      page(
        [
          {
            key: 'a',
            messages: [minted('the first ask'), said('same answer'), ended()],
          },
          {
            key: 'b',
            messages: [minted('the second ask'), said('same answer'), ended()],
          },
        ],
        null,
      ),
    );

    // A page row carrying the shared frame (by id) plus a new row.
    server.send(page([{ key: null, messages: [said('same answer'), said('a new answer')] }], null));

    const grown = get(chat.value).turns.find((row) =>
      JSON.stringify(row.messages).includes('a new answer'),
    );
    expect(
      grown === undefined ? '' : JSON.stringify(grown.messages),
      'the row grows into the newest settled exchange, not the older one',
    ).toContain('the second ask');
    expect(
      grown === undefined ? '' : JSON.stringify(grown.messages),
      'and never into the exchange before it',
    ).not.toContain('the first ask');
  });

  it('keeps a live forged row apart from an older one saying the same words', () => {
    const { server, chat } = startedChat();
    // A delivery that fired before, which says exactly what the next one will:
    // a repeating schedule is the ordinary case for identical prose.
    server.send(
      page(
        [{ key: null, messages: [forged('check the build'), said('answered the old one')] }],
        '2',
      ),
    );

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forged('check the build') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('answered the new one') } });
    // The page hands back the OLDER exchange, which is not the row being
    // written - so the live one has to survive as its own row. Prose alone
    // cannot tell the two apart, which is why a match is only taken against
    // the page's last row.
    server.send(
      page(
        [
          { key: null, messages: [forged('check the build'), said('answered the old one')] },
          { key: null, messages: [forged('a later one')] },
        ],
        null,
      ),
    );

    const after = get(chat.value).turns;
    expect(
      after.filter((row) => JSON.stringify(row.messages).includes('check the build')).length,
      'the older exchange and the live one are two rows',
    ).toBe(2);
    expect(
      after.filter((row) => JSON.stringify(row.messages).includes('answered the new one')).length,
      'and the live row keeps the frames the page was read too early to have',
    ).toBe(1);
  });

  it('takes a refusal as over when a page finally lands', () => {
    const { server, chat } = startedChat();
    // Two turns, so the fresh fill asks nothing of its own and the reader's
    // walk is the ask this test is about.
    server.send(page([turn('t1', 'first'), turn('t1b', 'and then')], '2'));

    // The reader walks back while the seat's conversation is not held yet, so
    // the ask is refused - and the refusal is about THAT ask, not about the
    // conversation: its own words say asking again may find it. A refusal
    // that outlives its ask makes every later page undrawable.
    chat.older();
    server.refuse('more', 'the conversation is not held yet; asking again may find it');
    expect(get(chat.value).refused, 'the refusal is recorded').toBe(
      'the conversation is not held yet; asking again may find it',
    );

    chat.older();
    server.send(page([turn('t0', 'older')], null));

    const after = get(chat.value);
    expect(after.refused, 'and the ask it refused is over').toBeNull();
    expect(
      after.turns.map((row) => row.key),
      'with the page it waited for',
    ).toEqual(['t0', 't1', 't1b']);
  });

  /**
   * The fill's stop is the conversation's own bookkeeping, written where its
   * ask bookkeeping is (#2411 round 3).
   *
   * **Behaviour cannot separate every edge** - a landing clears the mark
   * whatever it hit - but the state is what the column reads, so the contract
   * is pinned here: an older ask marks the cursor it went out for, a page
   * repeating that cursor keeps it, and a refusal, a dropped socket and a
   * swap each answer the ask with nothing and clear it.
   */
  it('keeps the fill stop in the conversation, and clears it wherever an ask ends', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'first'), turn('t1b', 'and then')], '2'));

    chat.older();
    expect(get(chat.value).askedFor, 'an older ask marks the cursor it went out for').toBe('2');

    server.send(page([turn('t0', 'a repeat')], '2'));
    expect(get(chat.value).askedFor, 'a page that repeats the cursor keeps the stop').toBe('2');

    chat.older();
    server.refuse('more', 'the conversation is not held yet; asking again may find it');
    expect(get(chat.value).askedFor, 'a refusal answers the ask with nothing').toBeNull();

    chat.older();
    server.reach('connecting');
    expect(get(chat.value).askedFor, 'a dropped socket answers the ask with nothing').toBeNull();

    server.reach('open');
    server.send(page([turn('t0', 'a repeat')], '0'));
    expect(get(chat.value).askedFor, "the reconnect's own answer frees the walk cursor").toBeNull();
    chat.older();
    expect(get(chat.value).askedFor, 'the walk marks the cursor it asks').toBe('2');

    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'new-occupant' } });
    expect(get(chat.value).askedFor, 'a swap starts from nothing').toBeNull();
    stop();
  });

  it('opens a new chat on a handoff, the same as a plain swap', () => {
    const { server, chat, stop } = startedChat();
    server.send(record([turn('t1', 'the work so far')]));
    expect(
      get(chat.value).turns.map((held) => held.key),
      'precondition: the page landed',
    ).toContain('t1');

    // The handoff is the swap signal, not a row: nothing joins the two
    // conversations and nothing the record carries is seeded.
    server.update({ handoff: { key: ORCHESTRATOR, handoff: handoffRecord('old', 'new') } });
    expect(
      get(chat.value).turns.map((held) => held.key),
      'no row joins the two conversations',
    ).not.toContain('handoff:old:new');
    expect(
      JSON.stringify(get(chat.value).turns),
      'and the record draws no row of its own',
    ).not.toContain('the client row');

    const asked = server.more().length;
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'new' } });
    expect(get(chat.value).turns, 'the successor opens a new chat').toHaveLength(0);
    expect(server.more().length, 'the swap asked a page').toBe(asked);
    // The successor's pushed record carries its own page and seeds the chat.
    server.send(catchUpOf('new', [turn('n1', 'new words')], 'c1'));
    expect(words(chat), 'the pushed record did not seed the successor').toContain('new words');
    stop();
  });

  it("draws the successor transcript's own handoff procedure row", () => {
    const { server, chat, stop } = startedChat();
    server.update({ handoff: { key: ORCHESTRATOR, handoff: handoffRecord('old', 'new') } });
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'new' } });

    // The successor's transcript opens with the brief forge delivered, and
    // that row is the handoff procedure: the transcript's own, not a record's.
    server.send(
      page(
        [
          {
            key: 'succ-1',
            messages: [
              {
                type: 'user',
                uuid: 'forge_nudge_12_ab12cd34',
                message: {
                  role: 'user',
                  content: [{ type: 'text', text: 'HANDOFF - old -> new\n\nPART 1: GROUND TRUTH' }],
                },
              },
            ],
          },
        ],
        null,
      ),
    );

    const turns = get(chat.value).turns;
    expect(
      turns.map((held) => held.key),
      'the transcript is what draws',
    ).toEqual(['succ-1']);
    const folded = JSON.stringify(fold(turns[0]?.messages ?? [], null, false, true));
    expect(folded, 'and its brief is the handoff procedure').toContain('"tag":"procedure"');
    expect(folded, 'carrying the brief the successor arrived by').toContain('HANDOFF - old -> new');
    stop();
  });

  it('drops the drawn conversation when the seat changes occupant', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'the previous occupant')], '1'));
    const asked = server.more().length;

    // A `/new`, a `/resume`, a login or a logout: the slot keeps its address
    // and its contents are not the conversation drawn here.
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'new-occupant' } });

    const after = get(chat.value);
    expect(after.turns, 'the previous occupant turns are gone').toEqual([]);
    expect(after.loaded, 'and the column is not claiming to hold a page').toBe(false);
    expect(server.more().length, 'the swap asked a page').toBe(asked);
  });

  /**
   * A frame waiting for a turn does not survive the occupant that reported it.
   *
   * The swap clears the held conversation, and the frames still waiting for a
   * turn are part of it: carried over, the last run's counter would ride into
   * the next occupant's first turn as a fact of a run that is not its own.
   */
  it('drops a waiting frame when the seat changes occupant', () => {
    const { server, chat } = startedChat();

    // Between the subscribe and its first page: no turn to join, so it waits.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: counted(5) } });
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'new-occupant' } });

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('the new occupant speaks') } });

    const fresh = get(chat.value).turns;
    expect(fresh, 'the new frame opened its own turn').toHaveLength(1);
    expect(fresh[0]?.messages, 'with none of the last occupant frames in it').toEqual([
      typed('the new occupant speaks'),
    ]);
  });

  it('drops a page an abandoned ask answered after the seat changed occupant', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'the previous occupant')], '1'));

    // The reader reaches the top, which asks for older turns: that ask is in
    // flight when the occupant changes.
    chat.older();
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'new-occupant' } });
    // The page the abandoned ask was waiting for lands after the swap. It
    // carries neither an id nor an occupant, so the only way to know it is not
    // the new occupant's is that an ask was abandoned.
    server.send(page([turn('t0', 'older, previous occupant')], null));

    const after = get(chat.value);
    expect(
      after.turns.map((row) => JSON.stringify(row.messages)),
      'the abandoned answer is not the new occupant conversation',
    ).toEqual([]);
  });

  it('loads the new occupant when the abandoned ask is refused instead', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'the previous occupant')], '1'));

    chat.older();
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'new-occupant' } });
    // A refused ask is answered by no page at all: the count of abandoned asks
    // is spent on a page that is never coming, and the next page - the new
    // occupant's own - would be swallowed as if it were that answer.
    server.refuse('more', 'the conversation is gone');
    server.send(page([turn('n1', 'the new occupant')], null));

    expect(
      get(chat.value).turns.map((row) => JSON.stringify(row.messages)),
      'the new occupant page is drawn',
    ).toEqual([JSON.stringify(turn('n1', 'the new occupant').messages)]);
  });

  it('loads the new occupant after a socket drop took the abandoned ask', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'the previous occupant')], '1'));

    // An ask in flight, then the socket goes: the page it was waiting for dies
    // with it, which is what the reconnect's own ask exists to answer.
    chat.older();
    server.reach('closed');
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'new-occupant' } });
    server.reach('open');
    server.send(page([turn('n1', 'the new occupant')], null));

    expect(
      get(chat.value).turns.map((row) => JSON.stringify(row.messages)),
      'the reconnect answer is drawn, not swallowed as the dead ask reply',
    ).toEqual([JSON.stringify(turn('n1', 'the new occupant').messages)]);
  });

  it('does not let a page read mid-turn split the turn it copies', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    // The reader's prompt opens the turn, its first answer joins it, and the
    // page read while the turn is still being written holds the words and the
    // frame they landed before - and nothing after.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('mine') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('answer-1') } });
    server.send(
      page([turn('t1', 'first'), { key: null, messages: [typed('mine'), said('answer-1')] }], '1'),
    );

    // The rest of the turn arrives after that page.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('answer-2') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('answer-3') } });

    const rows = get(chat.value).turns.map((row) => JSON.stringify(row.messages));
    const mine = rows.filter((messages) => messages.includes('mine'));
    expect(mine.length, 'the reader words and the whole answer are one row').toBe(1);
    expect(mine[0], 'and that row carries the frames that followed the page').toContain('answer-3');
    expect(
      rows.filter((messages) => messages.includes('answer-2')).length,
      'with no second row holding the tail',
    ).toBe(1);
    // The page carries answer-1 and the live frames carry it too: once the row
    // is one, so is the frame - the count that a split would double.
    expect(
      rows.filter((messages) => messages.includes('answer-1')).length,
      'and its frames are held once',
    ).toBe(1);
  });

  it('keeps the turn being written when a page of older turns lands', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], '1'));

    // The reader's prompt opens the turn in flight, and its answer joins it.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('mine') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('answer-1') } });
    // The reader scrolls up, which asks for the turns above what is held. That
    // page is the fold's account of OLDER turns, so it cannot carry this one -
    // and dropping it there leaves the answer nowhere, with nothing asking the
    // server for it again.
    chat.older();
    server.send(page([turn('t0', 'older')], null));

    const held = get(chat.value).turns.map((row) => JSON.stringify(row.messages));
    expect(
      held.some((messages) => messages.includes('answer-1')),
      'an older page does not drop the turn being written',
    ).toBe(true);
    expect(
      get(chat.value).turns.at(-1)?.live,
      'and the row it was writing is still the live one',
    ).toBe(true);
    expect(get(chat.value).turns[0]?.key, 'and the older page still landed above').toBe('t0');
  });

  it('an older page lands below a held turn older than it', () => {
    const { server, chat, stop } = startedChat();
    // Hidden so the first landing's fresh-fill ask does not spend the slot the
    // test drives itself.
    chat.leaving();
    server.send(
      page(
        [
          {
            key: null,
            messages: [
              {
                type: 'user',
                uuid: 'forge_nudge_510_05f79150',
                timestamp: '2026-12-23T05:54:10.079Z',
                message: {
                  role: 'user',
                  content: [{ type: 'text', text: 'HANDOFF - old -> new' }],
                },
              },
            ],
          },
        ],
        'c1',
      ),
    );
    expect(chat.refresh()).toBe(true);
    server.send(page([rowAt('piece', 'the newest piece', '2026-12-23T06:18:00.000Z')], 'c2'));
    expect(chat.older()).toBe(true);
    server.send(
      page(
        [
          rowAt('t11', 't11', '2026-12-23T06:15:39.057Z'),
          rowAt('t10', 't10', '2026-12-23T06:15:49.508Z'),
        ],
        'c1',
      ),
    );

    expect(get(chat.value).turns.map((turn) => turn.key)).toEqual([
      'turn-forge_nudge_510_05f79150',
      't11',
      't10',
      'piece',
    ]);
    stop();
  });

  it('an ordinary older page still prepends above newer held turns', () => {
    const { server, chat, stop } = startedChat();
    // Hidden so the first landing's fresh-fill ask does not spend the slot the
    // test drives itself.
    chat.leaving();
    server.send(page([rowAt('t15', 'newer', '2026-12-23T06:15:00.000Z')], 'c2'));
    expect(chat.older()).toBe(true);
    server.send(page([rowAt('t05', 'older', '2026-12-23T06:05:00.000Z')], 'c1'));

    expect(get(chat.value).turns.map((turn) => turn.key)).toEqual(['t05', 't15']);
    stop();
  });

  it('an unstamped held turn keeps its place under an older page', () => {
    const { server, chat, stop } = startedChat();
    // Hidden so the first landing's fresh-fill ask does not spend the slot the
    // test drives itself.
    chat.leaving();
    server.send(page([turn('plain', 'no stamp')], 'c2'));
    expect(chat.older()).toBe(true);
    server.send(page([rowAt('older', 'older', '2026-12-23T06:05:00.000Z')], 'c1'));

    expect(get(chat.value).turns.map((turn) => turn.key)).toEqual(['older', 'plain']);
    stop();
  });

  it('an unstamped held turn before an old stamped turn keeps the held order', () => {
    const cases: ReadonlyArray<readonly [string, PageTurn[], string[]]> = [
      [
        'an unstamped held turn before an old stamped one blocks the lift',
        [turn('u', 'unstamped held'), rowAt('t', 'old held', '2026-12-23T05:54:10.079Z')],
        ['p', 'u', 't'],
      ],
      [
        'an unstamped held turn after an old stamped one stays behind it',
        [rowAt('t', 'old held', '2026-12-23T05:54:10.079Z'), turn('u', 'unstamped held')],
        ['t', 'p', 'u'],
      ],
    ];

    for (const [name, held, order] of cases) {
      const { server, chat, stop } = startedChat();
      // Hidden so the first landing's fresh-fill ask does not spend the slot
      // the test drives itself.
      chat.leaving();
      server.send(page(held, 'c2'));
      expect(chat.older(), `${name}: precondition: the older page is asked`).toBe(true);
      server.send(page([rowAt('p', 'older page', '2026-12-23T06:15:00.000Z')], 'c1'));

      expect(
        get(chat.value).turns.map((row) => row.key),
        `${name}: the held order is kept around the older page`,
      ).toEqual(order);
      stop();
    }
  });

  it('an unstamped held turn before a running brief keeps the held order on an older landing', () => {
    const noticeFrame = {
      type: 'system',
      subtype: 'forge_notice',
      severity: 'info',
      text: 'notice',
    };
    const { server, chat, stop } = evictedReturn([
      { key: null, messages: [noticeFrame] },
      handoffBriefTurn(),
    ]);
    // Hidden so the seed's landing arms no walk and every ask is the test's own.
    chat.leaving();
    expect(server.more(), 'the seed asks the newest page').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);
    server.send(page([turn('n1', 'n1')], 'c2'));
    expect(chat.older(), 'the older page is asked').toBe(true);
    server.send(page([rowAt('p10', 'p10', '2026-12-23T06:10:00.000Z')], 'c1'));

    const turns = get(chat.value).turns;
    expect(turns[0]?.key, 'the older page lands first').toBe('p10');
    expect(
      turns.map((row) => row.key).at(-1),
      'the brief stays last rather than lifting over the page',
    ).toBe('turn-forge_nudge_510_05f79150');
    expect(
      turns.some((row) => row.key === 'n1'),
      'the unstamped newest-page row stays in held order',
    ).toBe(true);
    expect(turns.at(-1)?.running, 'the brief is not lifted and keeps its running mark').toBe(true);
    stop();
  });

  it('lifts a held turn ahead only when its opening precedes the page oldest row', () => {
    const cases: ReadonlyArray<readonly [string, PageTurn, PageTurn[], string[]]> = [
      [
        'the page oldest row bounds the split, not its newest',
        rowAt('h', 'held at 06:10', '2026-12-23T06:10:00.000Z'),
        [
          rowAt('p05', 'p05', '2026-12-23T06:05:00.000Z'),
          rowAt('p15', 'p15', '2026-12-23T06:15:00.000Z'),
        ],
        ['p05', 'p15', 'h'],
      ],
      [
        'an opening equal to the page oldest row stays below the page',
        rowAt('h', 'held at 06:05', '2026-12-23T06:05:00.000Z'),
        [rowAt('p05', 'p05', '2026-12-23T06:05:00.000Z')],
        ['p05', 'h'],
      ],
      [
        'an unstamped page row is skipped when the page oldest is read',
        rowAt('h', 'held at 06:04', '2026-12-23T06:04:00.000Z'),
        [turn('pu', 'unstamped page row'), rowAt('p05', 'p05', '2026-12-23T06:05:00.000Z')],
        ['h', 'pu', 'p05'],
      ],
      [
        'a page with no stamp keeps the held turn below it',
        rowAt('h', 'held at 05:54', '2026-12-23T05:54:10.079Z'),
        [turn('p', 'no stamp')],
        ['p', 'h'],
      ],
    ];

    for (const [name, held, older, order] of cases) {
      const { server, chat, stop } = startedChat();
      // Hidden so the first landing's fresh-fill ask does not spend the slot
      // the test drives itself.
      chat.leaving();
      server.send(page([held], 'c2'));
      expect(chat.older(), `${name}: precondition: the older page is asked`).toBe(true);
      server.send(page(older, 'c1'));

      expect(
        get(chat.value).turns.map((row) => row.key),
        `${name}: the rows in order`,
      ).toEqual(order);
      stop();
    }
  });

  it('an in-play held turn lifts only when a stamp opens before the page oldest row', () => {
    const cases: ReadonlyArray<readonly [string, PageTurn]> = [
      ['an unstamped running turn stays below the page', turn('r', 'running')],
      [
        'a running turn stamped equal to the page oldest stays below it',
        rowAt('r', 'running', '2026-12-23T06:05:00.000Z'),
      ],
    ];

    for (const [name, held] of cases) {
      const { server, chat, stop } = evictedReturn([held]);
      expect(server.more(), `${name}: the seed asks the newest page`).toEqual([
        { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
      ]);
      expect(get(chat.value).turns[0]?.running, `${name}: the seeded turn is running`).toBe(true);
      server.send(page([], '1'));
      expect(server.more(), `${name}: the empty tail adopts its floor and reads below it`).toEqual([
        { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
        { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
      ]);
      server.send(page([rowAt('p', 'p', '2026-12-23T06:05:00.000Z')], null));

      const turns = get(chat.value).turns;
      expect(
        turns.map((row) => row.key),
        `${name}: the page stays above the turn`,
      ).toEqual(['p', 'r']);
      expect(turns.find((row) => row.key === 'r')?.running, `${name}: the running mark stays`).toBe(
        true,
      );
      stop();
    }
  });

  it("reads a running turn's opening from its oldest stamp on an older landing", () => {
    const later = {
      type: 'assistant',
      uuid: 'a-later',
      timestamp: '2026-12-23T06:15:00.000Z',
      message: {
        id: 'm-later',
        role: 'assistant',
        model: 'claude-opus-5',
        content: [{ type: 'text', text: 'still working' }],
      },
    };
    const { server, chat, stop } = evictedReturn([
      { key: null, messages: [handoffBrief(), later] },
    ]);
    expect(server.more(), 'the seed asks the newest page').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);
    expect(get(chat.value).turns[0]?.running, 'the seeded turn is running').toBe(true);
    server.send(page([], '1'));
    expect(server.more(), 'the empty tail adopts its floor and reads below it').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
    ]);
    server.send(page([rowAt('p10', 'p10', '2026-12-23T06:10:00.000Z')], null));

    const turns = get(chat.value).turns;
    expect(
      turns.map((row) => row.key),
      'the oldest stamp lifts the turn above the page',
    ).toEqual(['turn-forge_nudge_510_05f79150', 'p10']);
    stop();
  });

  it('reads a held turn opening from its oldest stamp, not its first message', () => {
    const { server, chat, stop } = startedChat();
    chat.leaving();
    server.send(
      page(
        [
          {
            key: 'h',
            messages: [
              {
                type: 'user',
                uuid: 'u-h',
                message: { role: 'user', content: [{ type: 'text', text: 'held' }] },
              },
              stamped(endedAs('r-h'), '2026-12-23T05:54:10.079Z'),
            ],
          },
        ],
        'c2',
      ),
    );
    expect(chat.older(), 'precondition: the older page is asked').toBe(true);
    server.send(page([rowAt('p05', 'p05', '2026-12-23T06:05:00.000Z')], 'c1'));

    expect(
      get(chat.value).turns.map((row) => row.key),
      'the result stamp opens the turn and lifts it above the page',
    ).toEqual(['h', 'p05']);
    stop();
  });

  it('lifts a live frame-built turn ahead and clears its live mark', () => {
    const { server, chat, stop } = startedChat();
    // Hidden so the first landing's fresh-fill ask does not spend the slot the
    // test drives itself.
    chat.leaving();
    server.send(page([rowAt('p05', 'p05', '2026-12-23T05:50:00.000Z')], 'c1'));
    server.update({
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'user',
          uuid: 'u-live',
          timestamp: '2026-12-23T05:54:10.079Z',
          message: { role: 'user', content: [{ type: 'text', text: 'live words' }] },
        },
      },
    });
    // A lifted turn is always followed by drawn rows, so `answered()` already
    // clears `running` on it; the `live` mark is what pins the clearing.
    expect(chat.older(), 'precondition: the older page is asked').toBe(true);
    expect(server.more().at(-1), 'precondition: the older ask names the page cursor').toEqual({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: 'c1',
      turns: MORE_TURNS,
    });
    server.send(page([rowAt('p10', 'p10', '2026-12-23T06:10:00.000Z')], null));

    const turns = get(chat.value).turns;
    expect(
      turns.map((row) => row.key),
      'the live turn lifts ahead of the walked page',
    ).toEqual(['p05', 'live:u-live', 'p10']);
    const lifted = turns.find((row) => row.key === 'live:u-live');
    expect(lifted?.live, 'the lifted live turn is not live').not.toBe(true);
    expect(lifted?.running, 'and not running').not.toBe(true);
    stop();
  });

  it('the evicted return keeps the handoff brief first above the pages', () => {
    const olderPages: ReadonlyArray<readonly [string | null, PageTurn]> = [
      ['c10', rowAt('t11', 't11', '2026-12-23T06:15:39.057Z')],
      ['c9', rowAt('t10', 't10', '2026-12-23T06:14:29.323Z')],
      ['c8', rowAt('t9', 't9', '2026-12-23T06:12:41.628Z')],
      ['c7', rowAt('t8', 't8', '2026-12-23T06:10:47.534Z')],
      ['c6', rowAt('t7', 't7', '2026-12-23T06:09:58.012Z')],
      [null, rowAt('t6', 't6', '2026-12-23T06:05:12.363Z')],
    ];

    for (const [name, tail, running] of EVICTED_RETURN_VARIANTS) {
      const { server, chat, stop } = evictedReturn([handoffBriefTurn()], {
        tail,
        compacted: false,
      });
      // Hidden so the newest landing arms no walk of its own over the seeded
      // turn and the test drives every older ask.
      chat.leaving();
      expect(server.more(), `${name}: the seed's one ask`).toEqual([
        { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
      ]);
      expectEvictedSeed(chat, name, running);
      server.send(page([rowAt('piece', 'the newest piece', '2026-12-23T06:18:00.000Z')], 'c11b'));
      for (const [cursor, row] of olderPages) {
        expect(chat.older(), `${name}: asks the page below`).toBe(true);
        server.send(page([row], cursor));
      }

      const turns = get(chat.value).turns;
      expect(
        turns.map((turn) => turn.key),
        `${name}: the brief stays first above the pages`,
      ).toEqual(['turn-forge_nudge_510_05f79150', 't6', 't7', 't8', 't9', 't10', 't11', 'piece']);
      const units = fold(turns[0]?.messages ?? [], null, false, true);
      const rows = units.flatMap((unit) => (unit.kind === 'leaves' ? unit.rows : []));
      const procedures = rows.filter((row) => row.tag === 'procedure');
      expect(procedures, `${name}: the first turn folds to one procedure row`).toHaveLength(1);
      expect(procedures[0]?.text, `${name}: carrying the brief`).toMatch(/^HANDOFF - /);
      expect(procedures[0]?.open, `${name}: open`).toBe(true);
      stop();
    }
  });

  it('compacted evicted-return seed keeps the brief turn first', () => {
    const promptFrame = (uuid: string, at: string, text: string) => ({
      type: 'user',
      uuid,
      timestamp: at,
      message: { role: 'user', content: [{ type: 'text', text }] },
    });
    const replyFrame = (uuid: string, at: string, text: string) => ({
      type: 'assistant',
      uuid,
      timestamp: at,
      message: {
        id: `m-${uuid}`,
        role: 'assistant',
        model: 'claude-opus-5',
        content: [{ type: 'text', text }],
      },
    });
    const briefFrame = handoffBriefFrame();
    const t0955: PageTurn = {
      key: 't0955',
      messages: [
        promptFrame('forge_prompt_1481_38d1e716', '2026-12-25T09:55:11.857Z', 'round 28 queue'),
        endedAs('r-0955'),
      ],
    };
    const t0956: PageTurn = {
      key: 't0956',
      messages: [
        promptFrame('forge_prompt_1485_7473b5bd', '2026-12-25T09:56:05.512Z', 'F600 newline-lead'),
        replyFrame(
          'ba7e4d07-6d8a-492d-801d-75587877f1b2',
          '2026-12-25T09:56:22.632Z',
          'Orchestrator directs',
        ),
        endedAs('r-0956'),
      ],
    };
    const t1000: PageTurn = {
      key: 't1000',
      messages: [
        promptFrame('forge_prompt_1508_fe0ac71d', '2026-12-25T10:00:20.998Z', 'TRIM LOOP TICK'),
        replyFrame(
          '403c1232-1552-4c4e-974e-3defa0b9cbed',
          '2026-12-25T10:00:55.211Z',
          'Tick: still running',
        ),
        endedAs('r-1000'),
      ],
    };
    const t1002: PageTurn = {
      key: 't1002',
      messages: [
        promptFrame(
          '30b76d2e-8a05-493a-a87d-600228c5af85',
          '2026-12-25T10:02:10.619Z',
          '<task-notification>',
        ),
        replyFrame(
          '3979a1c8-4415-43bb-8eba-d8d1c6619822',
          '2026-12-25T10:02:24.988Z',
          'Adapter baseline build finished clean',
        ),
        endedAs('r-1002'),
      ],
    };
    const { server, chat, stop } = evictedReturn([{ key: null, messages: [briefFrame] }], {
      compacted: true,
      tail: [{ chat_appended: { key: ORCHESTRATOR, msg: endedAs('r-1002') } }],
    });
    expect(server.more(), 'the seed asks the newest page').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);
    server.send(page([t0955, t0956, t1000, t1002], '400'));

    const turns = get(chat.value).turns;
    expect(
      turns.map((turn) => turn.key),
      'the brief stays first above the page',
    ).toEqual(['turn-forge_nudge_handoff_701_90169579', 't0955', 't0956', 't1000', 't1002']);
    expect(turns[0]?.messages, 'the brief turn carries only the brief').toHaveLength(1);
    expect(
      turns.at(-1)?.messages.filter((message) => (message as { type?: string }).type === 'result'),
      'the 10:02 turn carries its own one result',
    ).toHaveLength(1);
    expect(
      (turns.at(-1)?.messages.at(-1) as { uuid?: string } | undefined)?.uuid,
      'the result is r-1002',
    ).toBe('r-1002');
    stop();
  });

  it('non-compacted seed still replays the store tail', () => {
    const briefFrame = handoffBriefFrame();
    const { chat, stop } = evictedReturn([{ key: null, messages: [briefFrame] }], {
      compacted: false,
      tail: [{ chat_appended: { key: ORCHESTRATOR, msg: said('tail words') } }],
    });
    const turns = get(chat.value).turns;
    expect(
      turns.map((turn) => turn.key),
      'the brief turn stays the one seeded turn',
    ).toEqual(['turn-forge_nudge_handoff_701_90169579']);
    expect(JSON.stringify(turns[0]?.messages), 'the tail frame replays').toContain('tail words');
    stop();
  });

  it('a non-evicted compacted seed owes the newest-page read', () => {
    const prompt = {
      type: 'user',
      uuid: 'u-1',
      timestamp: '2026-12-25T09:00:00.000Z',
      message: { role: 'user', content: [{ type: 'text', text: 'first' }] },
    };
    const row: PageTurn = { key: 't1', messages: [prompt] };
    const server = fakeConnection(() => ({
      snapshot: () => ({
        header: { session_id: 's', seq: 1, turn_in_flight: true },
        conversation: { turns: [row], cursor: null, compaction_count: 0 },
      }),
      dropped: () => 0,
      compacted: () => true,
      updates: () => [{ chat_appended: { key: ORCHESTRATOR, msg: endedAs('r-1') } }],
      state: () => ({ kind: 'ready' as const }),
    }));
    const { chat, stop } = startedChat(server, false);
    expect(server.more(), 'the compacted seed owes the newest page').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);
    const seeded = get(chat.value).turns;
    expect(
      seeded.map((turn) => turn.key),
      'the tail edge is not replayed',
    ).toEqual(['t1']);
    expect(seeded[0]?.messages, 'the seeded turn carries no edge').toHaveLength(1);
    server.send(page([{ key: 't1', messages: [prompt, endedAs('r-1')] }], null));
    const landed = get(chat.value).turns;
    expect(
      landed.map((turn) => turn.key),
      'the page keeps the one turn',
    ).toEqual(['t1']);
    expect(
      landed[0]?.messages.filter((message) => (message as { type?: string }).type === 'result'),
      'the page lands the result edge',
    ).toHaveLength(1);
    expect(landed[0]?.messages.length, 'the turn carries prompt and result').toBe(2);
    stop();
  });

  it('the evicted return clears an empty newest tail onto the floor and keeps the brief first', () => {
    for (const [name, tail, running] of EVICTED_RETURN_VARIANTS) {
      const { server, chat, stop } = evictedReturn([handoffBriefTurn()], {
        tail,
        compacted: false,
      });
      expect(server.more(), `${name}: the seed's newest ask`).toEqual([
        { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
      ]);
      expectEvictedSeed(chat, name, running);
      server.send(page([], '1'));
      expect(server.more(), `${name}: the empty tail adopts its floor and reads below it`).toEqual([
        { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
        { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
      ]);
      server.send(
        page(
          [
            rowAt('t6', 't6', '2026-12-23T06:05:12.363Z'),
            rowAt('t10', 't10', '2026-12-23T06:14:29.323Z'),
            rowAt('t11', 't11', '2026-12-23T06:15:39.057Z'),
          ],
          null,
        ),
      );

      const turns = get(chat.value).turns;
      expect(
        turns.map((turn) => turn.key),
        `${name}: the brief stays first above the below-floor page`,
      ).toEqual(['turn-forge_nudge_510_05f79150', 't6', 't10', 't11']);
      expect(turns[0]?.running, `${name}: the lifted seed is settled`).not.toBe(true);
      expect(turns[0]?.live, `${name}: and not live`).not.toBe(true);
      stop();
    }
  });

  it('a late older answer keeps a stale held brief first ahead of its page', () => {
    const briefTurn: PageTurn = {
      key: null,
      messages: [handoffBrief(), stamped(endedAs('r-t11'), '2026-12-23T06:15:49.508Z')],
    };
    const { server, chat, stop } = crossingBase(
      [briefTurn],
      'c1',
      'older',
      [rowAt('n1', 'newer', '2026-12-23T06:20:00.000Z')],
      'c2',
    );
    expect(get(chat.value).cursor, 'precondition: the catch-up moved the held cursor').toBe('c2');

    server.send(
      page(
        [
          rowAt('t11', 't11', '2026-12-23T06:15:39.057Z'),
          rowAt('t10', 't10', '2026-12-23T06:14:29.323Z'),
        ],
        'cx',
      ),
    );

    expect(
      get(chat.value).turns.map((row) => row.key),
      'the stale held brief stays first, once, above the late older page',
    ).toEqual(['turn-forge_nudge_510_05f79150', 't11', 't10', 'n1']);
    stop();
  });

  it('lifts the ahead turns on a walk landing when they are not in walkBelow', () => {
    const tailRow = rowAt('tail', 'tail', '2026-12-23T06:30:00.000Z');
    // Shown, so the newest page that does not reach the held turns arms the
    // walk over the settled tail while the running brief stays in play.
    const { server, chat, stop } = evictedReturn([tailRow, handoffBriefTurn()]);
    expect(server.more(), 'the seed asks the newest page').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);
    const seeded = get(chat.value).turns;
    expect(seeded[0]?.running, 'the settled tail is not running').not.toBe(true);
    expect(seeded[1]?.running, 'the brief is the running seed').toBe(true);
    // A newest landing opens no ahead lift; the walk arms below it, and the
    // walked page's 06:35 oldest stamp follows tail's 06:30, n1's 05:00 and
    // the brief's 05:54, so the leading run keeps tail, n1 and the brief.
    server.send(page([rowAt('n1', 'n1', '2026-12-23T05:00:00.000Z')], 'c2'));
    expect(server.more().at(-1), 'the newest page arms the walk below it').toEqual({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: 'c2',
      turns: MORE_TURNS,
    });
    expect(
      get(chat.value).turns.map((row) => row.key),
      'the held turns keep their order under the newest page',
    ).toEqual(['tail', 'n1', 'turn-forge_nudge_510_05f79150']);
    expect(
      get(chat.value).turns[2]?.running,
      'the brief is still running after the newest page',
    ).toBe(true);
    server.send(page([rowAt('p35', 'p35', '2026-12-23T06:35:00.000Z')], 'c1'));

    const turns = get(chat.value).turns;
    expect(
      turns.map((row) => row.key),
      'the lifted turns stand ahead of the walked page',
    ).toEqual(['tail', 'n1', 'turn-forge_nudge_510_05f79150', 'p35']);
    expect(
      turns.find((row) => row.key === 'turn-forge_nudge_510_05f79150')?.running,
      'the lifted brief is settled',
    ).not.toBe(true);
    expect(
      turns.find((row) => row.key === 'turn-forge_nudge_510_05f79150')?.live,
      'and not live',
    ).not.toBe(true);
    stop();

    // Settled seed: the newest page leaves both settled turns above it and
    // arms the walk below the carriable tail.
    const settled = evictedReturn(
      [handoffBriefTurn(), rowAt('tail', 'tail', '2026-12-23T06:40:00.000Z')],
      { inFlight: false },
    );
    expect(settled.server.more(), 'the settled seed asks the newest page').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);
    settled.server.send(page([turn('n1', 'n1')], 'c-newest'));
    expect(settled.server.more().at(-1), 'the settled newest page arms the walk below it').toEqual({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: 'c-newest',
      turns: MORE_TURNS,
    });
    settled.server.send(page([rowAt('p20', 'p20', '2026-12-23T06:20:00.000Z')], 'c-walk'));

    const settledTurns = get(settled.chat.value).turns;
    expect(
      settledTurns.map((row) => row.key),
      'the lifted brief stands ahead of the walkBelow tail and the walked page',
    ).toEqual(['turn-forge_nudge_510_05f79150', 'tail', 'p20', 'n1']);
    settled.stop();

    // A stale held brief that the newest page does not reach stays first once
    // above the walked page.
    const stale = evictedReturn(
      [
        {
          key: null,
          messages: [handoffBrief(), stamped(endedAs('r-t11'), '2026-12-23T06:15:49.508Z')],
        },
      ],
      { inFlight: false },
    );
    // Shown, so the newest page that does not reach the brief arms the walk.
    expect(stale.server.more(), 'the seed asks the newest page').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);
    stale.server.send(page([rowAt('n1', 'a newer turn', '2026-12-23T06:20:00.000Z')], 'c-newest'));
    expect(stale.server.more().at(-1), 'the newest page arms the walk below it').toEqual({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: 'c-newest',
      turns: MORE_TURNS,
    });
    stale.server.send(
      page(
        [
          rowAt('w10', 'walked ten', '2026-12-23T06:15:00.000Z'),
          rowAt('w05', 'walked five', '2026-12-23T06:10:00.000Z'),
        ],
        'c-walk',
      ),
    );

    const staleTurns = get(stale.chat.value).turns;
    expect(
      staleTurns.map((turn) => turn.key),
      'the stale brief stays first, once, above the walked page',
    ).toEqual(['turn-forge_nudge_510_05f79150', 'w10', 'w05', 'n1']);
    stale.stop();
  });

  it('keeps a settled ahead turn before a lifted in-play one in held order', () => {
    const turned = rowAt('a', 'a', '2026-12-23T05:50:00.000Z');
    const { server, chat, stop } = evictedReturn([turned, handoffBriefTurn()]);
    expect(server.more(), 'the seed asks the newest page').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);
    expect(
      get(chat.value).turns.map((row) => row.key),
      'the seed carries the settled turn before the running brief',
    ).toEqual(['a', 'turn-forge_nudge_510_05f79150']);
    expect(get(chat.value).turns[1]?.running, 'the brief is the running seed').toBe(true);
    server.send(page([], '1'));
    expect(server.more(), 'the empty tail adopts its floor and reads below it').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
    ]);
    server.send(page([rowAt('p05', 'p05', '2026-12-23T06:05:00.000Z')], null));

    const turns = get(chat.value).turns;
    expect(
      turns.map((row) => row.key),
      'both turns lift ahead in the order they were held',
    ).toEqual(['a', 'turn-forge_nudge_510_05f79150', 'p05']);
    expect(
      turns.find((row) => row.key === 'turn-forge_nudge_510_05f79150')?.running,
      'the lifted brief is settled',
    ).not.toBe(true);
    stop();
  });

  it('keeps a lifted turn ahead on a superseded crossing answer during a walk', () => {
    // Shown, so the newest page arms the walk and its own step goes out.
    const { server, chat, stop } = evictedReturn(
      [rowAt('tail', 'tail', '2026-12-23T06:30:00.000Z')],
      { inFlight: false },
    );
    expect(server.more(), 'the seed asks the newest page').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);
    server.send(page([turn('n1', 'n1')], 'c2'));
    expect(server.more().at(-1), 'the newest page arms the walk below it').toEqual({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: 'c2',
      turns: MORE_TURNS,
    });
    // A pushed record moves the cursor and supersedes the walk's ask.
    server.send(catchUp([rowAt('n2', 'n2', '2026-12-23T06:40:00.000Z')], 'c2b'));
    expect(server.more().at(-1), 'the pushed record steps the walk from its cursor').toEqual({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: 'c2b',
      turns: MORE_TURNS,
    });
    // The superseded walk answer lands off-cursor with a row newer than tail.
    server.send(page([rowAt('p35', 'p35', '2026-12-23T06:35:00.000Z')], 'c1'));

    expect(
      get(chat.value).turns.map((row) => row.key),
      'the lifted turn stands first above the crossing page',
    ).toEqual(['tail', 'n1', 'p35', 'n2']);
    stop();
  });

  it('keeps a live turn a newest page was serialized without', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('answer-1') } });
    // A newest page that repeats what it held before that frame landed.
    server.send(page([turn('t1', 'first')], '1'));

    const held = get(chat.value).turns.map((row) => JSON.stringify(row.messages));
    expect(
      held.some((messages) => messages.includes('answer-1')),
      'a page that does not share a frame with the turn does not drop it',
    ).toBe(true);
  });

  /**
   * **A turn a newer page has run past is settled, and it is not the newest
   * row** (#2503).
   *
   * A resume hands the client a page whose turn is days ahead of the live turn
   * the frames built, and that turn carries no result frame - the transcript
   * holds none - so the only thing that settles it is a newer turn following
   * it. Kept in the live tail it became the newest row, and the pin drew its
   * clock counting the downtime.
   */
  it('settles a live turn a newer page has run past, and lands it above', () => {
    const { server, chat } = startedChat();
    for (const message of PRE_RESUME) {
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: message } });
    }
    server.send(page([{ key: RESUME_KEY, messages: RESUME }], 'c1'));
    // The core's own answer for the resumed turn, which its page has no result
    // frame to say.
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: { turn_in_flight: true } },
    });

    const turns = get(chat.value).turns;
    expect(turns.length, 'the page and the turn it ran past are two rows').toBe(2);
    expect(turns.at(-1)?.key, 'the resumed turn is the newest row').toBe(RESUME_KEY);
    expect(
      turns[0]?.messages.some((message) => (message as { uuid?: string }).uuid === PRE_RESUME_OPEN),
      'and the turn the page ran past sits above it',
    ).toBe(true);
    expect(turns[0]?.live, 'the turn the page ran past is settled').toBe(false);
    const newest = turns[turns.length - 1];
    expect(
      newest !== undefined && beingWritten(newest),
      'and the turn being written is the resumed one',
    ).toBe(true);
  });

  /**
   * **The other side of that rule** (#2503): a newest page read BEFORE the live
   * turn's frames landed has a newest row older than the turn, and the turn
   * stays where it is - last, and still being written. Settling on stamps
   * alone would take the clock off the turn the reader is watching and seat it
   * above a page that is older than it.
   */
  it('keeps a live turn a newest page is older than, below and still being written', () => {
    const { server, chat } = startedChat();
    server.update({
      chat_appended: { key: ORCHESTRATOR, msg: stamped(typed('mine'), '2026-10-22T10:30:00.000Z') },
    });
    server.update({
      chat_appended: {
        key: ORCHESTRATOR,
        msg: stamped(said('answer'), '2026-10-22T10:35:00.000Z'),
      },
    });
    // A newest page read a moment before those frames landed: an older, settled
    // turn, and the newest row it carries ends before the live turn does.
    server.send(
      page(
        [
          {
            key: 'turn-older',
            messages: [
              stamped(typed('before'), '2026-10-22T09:00:00.000Z'),
              stamped(ended(), '2026-10-22T09:55:00.000Z'),
            ],
          },
        ],
        'c0',
      ),
    );

    const turns = get(chat.value).turns;
    expect(turns.length, 'the page lands as a row of its own').toBe(2);
    const newest = turns[turns.length - 1];
    expect(
      newest !== undefined && beingWritten(newest),
      'the live turn is still being written',
    ).toBe(true);
    expect(
      newest?.messages.some((message) => (message as { uuid?: string }).uuid === 'u-mine'),
      'and it is still the last row',
    ).toBe(true);
    expect(turns[0]?.key, 'with the older page above it').toBe('turn-older');
  });

  /**
   * **`running` is a carrier of its own** (#2503, #2405): a page settles a turn
   * and frames arriving after it continue that same turn, which leaves it
   * `running` while `live` is false. A sweep that read only `live` would pass
   * it by and draw it below the resume for good.
   */
  it('settles a turn the frames continued when a newer page runs past it', () => {
    const { server, chat } = startedChat();
    // A settled page row, which the core still has in flight. No cursor: a
    // page of history that has ended, so the next page is a newest one.
    server.send(
      page(
        [
          {
            key: 'turn-before',
            messages: [
              stamped(typed('before'), '2026-10-19T09:00:00.000Z'),
              stamped(ended(), '2026-10-19T09:01:00.000Z'),
            ],
          },
        ],
        null,
      ),
    );
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: { turn_in_flight: true } },
    });
    // The continuation arrives after the page settled the turn: `running` is
    // the only mark left, because a page row is never `live` (#2405).
    server.update({
      chat_appended: {
        key: ORCHESTRATOR,
        msg: stamped(said('continued'), '2026-10-19T09:05:00.000Z'),
      },
    });
    const continued = get(chat.value).turns.at(-1);
    expect(continued?.live, 'precondition: the page row is not live').toBe(false);
    expect(continued?.running, 'precondition: the continuation marks it running').toBe(true);

    server.send(page([{ key: RESUME_KEY, messages: RESUME }], 'c1'));

    const turns = get(chat.value).turns;
    expect(turns[0]?.running, 'the continued turn is settled').toBe(false);
    expect(turns.at(-1)?.key, 'and the resume page is the newest row').toBe(RESUME_KEY);
  });

  it('replaces a live turn from the page copy of the row it already holds', () => {
    // The reader's prompt opens a live turn and its answers join it - the
    // order the stream has, since a turn opens at a user row. The fold's own
    // account of that turn is settled: it carries the result frame, so it is
    // not a page read while the turn was still being written. A repeated row
    // is handed back as the object already held, whose messages are older -
    // asking THAT object is asking the wrong copy.
    const cases: Array<{
      name: string;
      answers: string[];
      check: (after: ReadonlyArray<Turn>, rows: string[], built: string, name: string) => void;
    }> = [
      {
        name: 'replaces a live turn with the page that settled it',
        answers: ['answer-1'],
        check: (after, rows, built, name) => {
          expect(
            after.map((row) => row.key).includes(built),
            `${name}: the row the frames built is the one the page settled, not a second one`,
          ).toBe(true);
          expect(
            rows.filter((messages) => messages.includes('answer-1')).length,
            `${name}: and the turn is held once, as the page has it`,
          ).toBe(1);
        },
      },
      {
        name: 'replaces a live turn from the page own copy of a row it already holds',
        answers: ['answer-1', 'answer-2'],
        check: (after, rows, built, name) => {
          expect(
            rows.filter((messages) => messages.includes('answer-2')).length,
            `${name}: the turn is held once, not as a stale copy beside a live one`,
          ).toBe(1);
          expect(rows.length, `${name}: and no extra row survives it`).toBe(2);
          expect(
            after.map((row) => row.key).includes(built),
            `${name}: the row kept the name it was built with`,
          ).toBe(true);
        },
      },
    ];

    for (const held of cases) {
      const { server, chat } = startedChat();
      server.send(page([turn('t1', 'first')], null));
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('mine') } });
      for (const answer of held.answers) {
        server.update({ chat_appended: { key: ORCHESTRATOR, msg: said(answer) } });
      }
      const built = get(chat.value).turns.at(-1)?.key ?? '';

      server.send(
        page(
          [
            turn('t1', 'first'),
            {
              key: null,
              messages: [typed('mine'), ...held.answers.map((answer) => said(answer)), ended()],
            },
          ],
          '1',
        ),
      );

      const after = get(chat.value).turns;
      const rows = after.map((row) => JSON.stringify(row.messages));
      held.check(after, rows, built, held.name);
    }
  });

  it('keeps a call and the frames that update it in one turn', () => {
    // The live path's own half of #1322, and #1359's rule is what holds it: a
    // frame the fold draws nothing out of is not a row, so a call's own result
    // - which arrives in a user frame - joins the turn the call is in rather
    // than opening one. Without that, the task frames land in a turn of their
    // own, where an update naming only its task can never find its call, and a
    // backgrounded command draws as finished for the rest of the session.
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    const launch = {
      type: 'assistant',
      message: {
        id: 'm-launch',
        role: 'assistant',
        model: 'claude-opus-5',
        content: [
          {
            type: 'tool_use',
            id: 'toolu_01Bg',
            name: 'Bash',
            input: { command: 'sleep 30', run_in_background: true },
          },
        ],
      },
    };
    const started = {
      type: 'system',
      subtype: 'task_started',
      task_id: 'bj5g0t2kq',
      tool_use_id: 'toolu_01Bg',
      uuid: 'task-1',
    };

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: launch } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: result('toolu_01Bg') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: started } });

    const after = get(chat.value).turns;
    // The launch is an assistant frame, and the transcript fold opens no turn
    // at one (#2405) - so the call, its result and the task frame all draw in
    // the turn the page left open.
    expect(after.length, 'the answer opened no turn of its own').toBe(1);
    expect(after[0]?.messages, 'and is held with the call it answers').toEqual([
      ...turn('t1', 'first').messages,
      launch,
      result('toolu_01Bg'),
      started,
    ]);
  });

  it('draws a peer message the socket sends as a forged frame', () => {
    // #1376: the server forges the frame a delivery needs and sends it beside
    // the typed update, so the client draws a peer message with the
    // `chat_appended` it already handles rather than with an arm of its own.
    // **What this pins is the seam between the two**: the frame carries the
    // envelope PROSE, and the fold is what reads it back as traffic rather than
    // as the reader's own words.
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    const envelope = {
      type: 'user',
      uuid: 'u-envelope',
      message: {
        role: 'user',
        content: [
          {
            type: 'text',
            text: "[Message id=t-9c1 from agent 'forge/steward' (org 'Busytools')]\n\npicking it up",
          },
        ],
      },
    };
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: envelope } });

    const held = get(chat.value).turns.at(-1)?.messages ?? [];
    expect(
      fold(held, ORCHESTRATOR).map((unit) => unit.kind),
      'the forged frame draws as traffic, not as the reader own turn',
    ).toEqual(['leaves']);
  });

  it('does not end the walk on a page that came back empty', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t2', 'second')], 'r:900'));
    chat.older();
    expect(server.more()[0], 'the walk asked from the page it holds').toEqual({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: 'r:900',
      turns: MORE_TURNS,
    });

    // The seat's below-floor read answers EMPTY - no rows, no cursor - when it
    // cannot resolve the anchor the walk holds (`transcript_page_unavailable`,
    // `page_boundary_unresolved`; measured on the playground orchestrator seat). That
    // is a read that failed, not the history's end: a cursor taken from it as
    // null ends the walk for the life of the conversation, because `older()`
    // refuses forever after - the reader's own next pull is never asked and
    // everything above stays unreachable.
    server.send(page([], null));
    expect(
      get(chat.value).turns.map((row) => row.key),
      'an empty page draws nothing',
    ).toEqual(['t2']);

    // The retry is paced - one ask a beat, not one per scroll event, because
    // each ask costs the server a transcript read below the window - so the
    // clock is driven rather than waited on. Two seconds is the beat
    // (`RETRY_MS` in `conversation.ts`), and the retry below is what has to
    // answer by then.
    expect(chat.older(), 'a pull inside the beat is held back').toBe(false);
    vi.useFakeTimers();
    try {
      vi.advanceTimersByTime(2_000);
      expect(chat.older(), 'and the reader can walk again').toBe(true);
    } finally {
      vi.useRealTimers();
    }
    expect(server.more().at(-1), 'from the same place the walk stopped at').toEqual({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: 'r:900',
      turns: MORE_TURNS,
    });
  });

  it('widens the empty-page retry per consecutive empty answer', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t2', 'second')], 'r:900'));
    vi.useFakeTimers();
    try {
      chat.older();
      server.send(page([], null));
      // The first beat is `RETRY_MS`: held inside it, and it goes after it.
      expect(chat.older(), 'inside the first beat').toBe(false);
      vi.advanceTimersByTime(2_000);
      expect(chat.older(), 'the first retry goes').toBe(true);

      // A second empty in a row doubles the wait - a futile retry searches the
      // 84MB seat's transcript back every time it goes.
      server.send(page([], null));
      vi.advanceTimersByTime(2_000);
      expect(chat.older(), 'inside the doubled beat').toBe(false);
      vi.advanceTimersByTime(2_000);
      expect(chat.older(), 'the doubled retry goes').toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it("records each older landing's outcome for the restore and consumes it once", () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'second')], 'c0'));
    expect(chat.takeOlderLanding(), 'no older landing yet').toBeNull();

    chat.older();
    server.send(page([turn('t0', 'first')], 'c0'));
    expect(
      chat.takeOlderLanding(),
      'a non-empty older landing that repeats the cursor is recorded as repeated',
    ).toEqual({ before: 'c0', result: 'repeated' });
    expect(chat.takeOlderLanding(), 'the outcome is consumed once').toBeNull();

    chat.older();
    server.send(page([turn('t-1', 'older')], 'c1'));
    expect(
      chat.takeOlderLanding(),
      'an older landing that moved the cursor is recorded as progress',
    ).toEqual({ before: 'c0', result: 'progress' });

    chat.older();
    server.send(page([turn('t-2', 'last')], null));
    expect(chat.takeOlderLanding(), 'an older landing that ended the history is progress').toEqual({
      before: 'c1',
      result: 'progress',
    });

    expect(chat.refresh(), 'precondition: the newest page is asked').toBe(true);
    server.send(page([turn('t2', 'newest')], 'c0'));
    expect(chat.takeOlderLanding(), 'a newest landing records nothing').toBeNull();
  });

  it('retires an older landing outcome when a new older ask goes out', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'second')], 'c0'));
    chat.older();
    server.send(page([turn('t0', 'first')], 'c0'));
    // Leave the repeated outcome unconsumed and ask again from the same cursor.
    chat.older();
    expect(chat.takeOlderLanding(), 'a new older ask retires the previous outcome').toBeNull();
  });

  it('retires an older landing outcome when a newest ask goes out', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'second')], 'c0'));
    chat.older();
    server.send(page([turn('t0', 'first')], 'c0'));
    // Leave the repeated outcome unconsumed; a newest ask retires it too.
    expect(chat.refresh(), 'precondition: the newest page is asked').toBe(true);
    expect(chat.olderAskBefore(), 'the newest ask names no older cursor').toBeNull();
    expect(chat.takeOlderLanding(), 'a newest ask retires the previous outcome').toBeNull();
  });

  it('reports an older ask cursor and none for a cut newest ask', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', big('t1')), turn('t2', big('t2')), turn('t3', big('t3'))], 'c0'));
    expect(chat.older(), 'precondition: an older ask goes out').toBe(true);
    expect(chat.olderAskBefore(), 'an older ask reports the cursor it went out with').toBe('c0');
    server.send(page([turn('t0', big('t0'))], 'c0'));
    expect(chat.takeOlderLanding(), 'precondition: a repeated older outcome is stored').toEqual({
      before: 'c0',
      result: 'repeated',
    });
    // Store the outcome again with a second repeated landing, then arm a cut.
    chat.older();
    server.send(page([turn('t-1', big('t-1'))], 'c0'));
    chat.trim();
    expect(chat.older(), 'precondition: the cut re-fetches the newest page').toBe(true);
    expect(server.more().at(-1)?.before, 'the cut re-fetch is a newest ask').toBeNull();
    expect(chat.olderAskBefore(), 'the cut newest ask reports no older cursor').toBeNull();
    expect(chat.takeOlderLanding(), 'the cut newest ask retired the stale outcome').toBeNull();
    stop();
  });

  it('clears the previous older ask cursor when a newest ask cannot go out', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one'), turn('t2', 'two')], 'c0'));
    expect(chat.older(), 'precondition: an older ask goes out').toBe(true);
    expect(chat.olderAskBefore(), 'precondition: the older ask recorded its cursor').toBe('c0');
    server.send(page([turn('t0', 'zero')], 'c1'));
    server.refuseAsks();
    expect(chat.refresh(), 'the newest ask cannot go out').toBe(false);
    expect(chat.olderAskBefore(), 'a failed ask clears the older ask cursor').toBeNull();
    stop();
  });

  it('records a zero-row null-cursor older landing as a failed read', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'second')], 'c0'));
    chat.older();
    server.send(page([], null));
    expect(
      chat.takeOlderLanding(),
      'a zero-row null-cursor answer is a failed read, not a repeated history',
    ).toEqual({ before: 'c0', result: 'failed' });
  });

  it('records nothing for a crossing older answer or a newest landing', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first'), turn('t2', 'second')], 'c0'));
    expect(chat.older(), 'precondition: an older ask goes out').toBe(true);
    // A catch-up snapshot supersedes the older ask; its late answer is a
    // crossing landing and must not be read as the restore's outcome.
    server.send(catchUp([turn('t1', 'first'), turn('t2', 'second')], 'c0'));
    server.send(page([turn('t0', 'old')], 'c0'));
    expect(get(chat.value).askedFor, 'the crossing older page sets no fill stop').toBeNull();
    expect(chat.takeOlderLanding(), 'a crossing older answer records nothing').toBeNull();

    expect(chat.refresh(), 'precondition: the newest page is asked').toBe(true);
    server.send(page([turn('t2', 'second'), turn('t3', 'newest')], 'c0'));
    expect(chat.takeOlderLanding(), 'a newest landing records nothing').toBeNull();
  });

  it('owes the evicted return newest-page read before it has gone out', () => {
    const server = fakeConnection(seededStore(null, 'loading'));
    const { chat, stop } = startedChat(server, true);
    expect(server.more(), 'the loading store seeds nothing to ask from').toHaveLength(0);
    expect(chat.readOwed(), 'the evicted return read is owed before it is in flight').toBe(true);
    stop();
  });

  it('draws its shell and says so when a seat has no history', () => {
    const { server, chat } = startedChat();
    server.send(page([], null));

    const read = get(chat.value);
    expect(read.loaded, 'an empty conversation is a state, not a page still loading').toBe(true);
    expect(read.turns).toEqual([]);
    expect(read.refused, 'and nothing was refused').toBeNull();
  });

  it('names a turn the fold did not, and does not rename it when one is prepended', () => {
    const { server, chat } = startedChat();
    server.send(page([turn(null, 'the fold named this one nothing')], '1'));

    const [named] = get(chat.value).turns;
    expect(named, 'the turn is held').toBeDefined();
    // A key taken from the turn's POSITION would survive this by accident and
    // break on the next prepend, which is the defect: the row above the
    // reader's place is the one whose name must not move.
    expect(named?.key, 'a turn the fold could not name is named here').toBeTruthy();

    chat.older();
    server.send(page([turn('t0', 'older')], null));

    const rows = get(chat.value).turns;
    expect(
      rows.map((row) => row.key),
      'the older turn went above it',
    ).toEqual(['t0', named?.key]);
  });

  it('does not lose the walk back when a turn settles', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t2', 'second')], '2'));
    // The reader walks a page back, so the handle they hold names a place
    // well above the newest page.
    chat.older();
    server.send(page([turn('t1', 'first')], '1'));

    // A turn settles and the chat asks for the newest page again. The handle
    // it then holds must still be the reader's place in the walk: taking the
    // fresh page's own handle instead sends the walk back to the top of the
    // conversation, and every page between is fetched a second time.
    chat.refresh();
    expect(get(chat.value).cursor, 'the walk is where it was').toBe('1');
    expect(server.more()[1]).toEqual({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: null,
      turns: MORE_TURNS,
    });
    server.send(page([turn('t2', 'second'), turn('t3', 'third')], '2'));

    expect(get(chat.value).cursor, 'and it is still where it was').toBe('1');
    expect(get(chat.value).turns.map((row) => row.key)).toEqual(['t1', 't2', 't3']);
  });

  it('takes a page it asked for as its own, and leaves another message alone', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    // The socket hands a listener every message the server sends, so a page
    // that took any error as its own would draw a refused subscription, or a
    // refused command, as a conversation this forge will not answer for.
    server.send({ kind: 'error', what: 'dispatch', why: 'the socket is not open' });

    expect(get(chat.value).refused).toBeNull();
    expect(get(chat.value).loaded).toBe(true);
  });

  it('holds the reader when the socket drops, and takes the new page when it returns', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));
    const held = get(chat.value).turns;

    // A drop takes the connection's stores with it and the reconnect answers
    // with a snapshot. The chat's turns are its own, so a page arriving from
    // the fresh subscription is merged into them the same way an older page
    // is - and the reader does not watch the conversation empty and refill.
    server.send(page([turn('t1', 'first')], null));

    expect(get(chat.value).turns.map((row) => row.key)).toEqual(['t1']);
    expect(get(chat.value).turns[0]).toBe(held[0]);
  });

  it('draws no two rows under one key when a page repeats an exchange the words arm can reach', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    // The delivery opens a live turn, so its name is the ordinal and its
    // opener carries no id.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forged('check the build') } });

    // A page read while that turn is in flight, whose last row is the ordinary
    // two-user-row shape. The claim lands on the words, and the live turn's
    // messages become the page's copy - so its opener now carries an id while
    // its name stays the one it was opened with.
    server.send(
      page(
        [
          turn('t1', 'first'),
          { key: null, messages: [typed('mine'), said('answer-1'), forged('check the build')] },
        ],
        null,
      ),
    );

    // A later page: the settled account of that exchange, and then a fresh row
    // repeating the same words. The repeat is an exchange of its own, and a
    // claim landing on it too draws both rows under the live turn's key, which
    // the list throws on.
    server.send(
      page(
        [
          turn('t1', 'first'),
          {
            key: null,
            messages: [typed('mine'), said('answer-1'), forged('check the build'), ended()],
          },
          { key: null, messages: [forged('check the build')] },
        ],
        null,
      ),
    );

    const after = get(chat.value).turns;
    const keys = after.map((row) => row.key);
    expect(new Set(keys).size, 'no two rows are drawn under one key').toBe(keys.length);
    expect(after, 'and the repeat keeps a row of its own beside the exchange').toHaveLength(3);
  });

  it('lets one row of a page take a live turn, not two', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    // A delivery with no id opens a live turn, and the answer joins it - so the
    // opener carries no id and the words arm stays in reach.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forged('check the build') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('answer-1') } });

    // The page carries the settled account of that exchange - which shares the
    // answer frame - and, last, a fresh delivery repeating the words. The
    // account is what the live turn is, and the repeat must not take it as
    // well: two rows under one key is what the list throws on.
    server.send(
      page(
        [
          turn('t1', 'first'),
          { key: null, messages: [minted('check the build'), said('answer-1'), ended()] },
          { key: null, messages: [forged('check the build')] },
        ],
        null,
      ),
    );

    const keys = get(chat.value).turns.map((row) => row.key);
    expect(new Set(keys).size, 'no two rows are drawn under one key').toBe(keys.length);
  });

  /**
   * **A delivery the CLI pressed into the running turn draws with that turn.**
   *
   * The delivery frame can land just after the previous turn's result - the
   * core clears its turn on the result, while the CLI still takes the prompt
   * inside the turn it was writing - so the frames build a turn for it. The
   * fold keeps the envelope row inside the turn above, so the page's row for
   * that turn carries the same message under the prompt's id. Kept as a live
   * turn of its own, the row drew twice: once in the turn that carries it,
   * once below that turn's report (#2390).
   *
   * The page carries a later turn too, so what the read could not see has a
   * wrong row to land in as well as a missing one: it still goes in the row
   * the page put the delivery in, not in the row that happens to draw last.
   */
  it('draws a delivery the page keeps in the turn above only once', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    // The turn the delivery landed in, at the moment the core handed it over:
    // its result is in, and the delivery frame follows the result.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('do the thing') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('worked on it') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: ended() } });
    server.update({
      chat_appended: {
        key: ORCHESTRATOR,
        msg: forgedUnder('from forge/gap-timings', 'forge_prompt_1'),
      },
    });
    // The CLI's turn carries on before the read: the page cannot hold this.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('carried on') } });

    // The page read that follows: the fold keeps a pressed-in row in the turn
    // it was writing, so its row rides the turn above, and the page's copy
    // carries the prompt's id. A later turn rides below it.
    server.send(
      page(
        [
          {
            key: null,
            messages: [
              typed('do the thing'),
              said('worked on it'),
              ended(),
              forgedUnder('from forge/gap-timings', 'forge_prompt_1'),
            ],
          },
          { key: null, messages: [typed('next thing'), said('answered it')] },
        ],
        null,
      ),
    );

    const after = get(chat.value).turns;
    const carrying = after.filter((row) =>
      JSON.stringify(row.messages).includes('from forge/gap-timings'),
    );
    expect(carrying, 'the delivery is drawn in one row').toHaveLength(1);
    expect(
      JSON.stringify(carrying[0]?.messages ?? []).includes('carried on'),
      'the frame the read came too early for stays in that row',
    ).toBe(true);
    const later = after.find((row) => JSON.stringify(row.messages).includes('next thing'));
    expect(later, 'precondition: the page did land its later turn').toBeDefined();
    expect(
      JSON.stringify(later?.messages ?? []).includes('carried on'),
      "the later turn takes none of the running turn's own frames",
    ).toBe(false);
    expect(after, 'and no row is left beside it for the same frames').toHaveLength(3);
    stop();
  });

  /**
   * **A page that already carries the delivery whole still takes the live
   * row.** The read can land between the delivery and the next frame, so the
   * absorb has nothing to grow - and the live turn has to go anyway, or the
   * message draws once per copy.
   *
   * **The page's copy of a mid-turn prompt rides its attachment, not the row's
   * own id.** The transcript's attachment row carries the CLI's uuid while the
   * prompt's id rides `source_uuid`, so the lookup has to read the block or
   * the carrier regresses while #2390 returns.
   */
  it('absorbs a page copy of a delivery into the live turn', () => {
    const cases: Array<{
      name: string;
      before: (server: ReturnType<typeof fakeConnection>) => void;
      page: PageTurn[];
      after: (turns: ReadonlyArray<Turn>, name: string) => void;
    }> = [
      {
        name: 'absorbs a delivery the page already carries whole',
        before: (server) => {
          server.update({
            chat_appended: {
              key: ORCHESTRATOR,
              msg: forgedUnder('from forge/gap-timings', 'forge_prompt_1'),
            },
          });
        },
        page: [
          {
            key: null,
            messages: [
              typed('do the thing'),
              said('worked on it'),
              ended(),
              forgedUnder('from forge/gap-timings', 'forge_prompt_1'),
            ],
          },
        ],
        after: (turns, name) => {
          expect(
            JSON.stringify(turns).split('from forge/gap-timings').length - 1,
            `${name}: the delivery is drawn once even when the page needed nothing added`,
          ).toBe(1);
          expect(turns, `${name}: and the live row it was is gone`).toHaveLength(2);
        },
      },
      {
        name: 'finds the page copy of a delivery that rides a queued attachment',
        before: (server) => {
          server.update({
            chat_appended: {
              key: ORCHESTRATOR,
              msg: forgedUnder('mid-turn words', 'forge_prompt_1'),
            },
          });
        },
        page: [
          {
            key: null,
            messages: [
              typed('do the thing'),
              said('worked on it'),
              ended(),
              {
                type: 'user',
                uuid: 'cli-row-1',
                message: {
                  role: 'user',
                  content: [
                    {
                      type: 'queued_command',
                      prompt: 'mid-turn words',
                      source_uuid: 'forge_prompt_1',
                    },
                  ],
                },
              },
            ],
          },
        ],
        after: (turns, name) => {
          expect(
            JSON.stringify(turns).split('mid-turn words').length - 1,
            `${name}: the delivery draws once, found by the id its attachment carries`,
          ).toBe(1);
        },
      },
      {
        name: 'keeps both deliveries a page carries in one row',
        before: (server) => {
          // Two prompts pressed into the one CLI turn: the second joins the first.
          server.update({
            chat_appended: { key: ORCHESTRATOR, msg: forgedUnder('first delivery', 'p1') },
          });
          server.update({
            chat_appended: { key: ORCHESTRATOR, msg: forgedUnder('second delivery', 'p2') },
          });
        },
        page: [
          {
            key: null,
            messages: [
              typed('do the thing'),
              said('worked on it'),
              ended(),
              forgedUnder('first delivery', 'p1'),
            ],
          },
        ],
        after: (turns, name) => {
          const drawn = JSON.stringify(turns);
          expect(drawn.split('first delivery').length - 1, `${name}: the first draws once`).toBe(1);
          expect(
            drawn.split('second delivery').length - 1,
            `${name}: and the second does too`,
          ).toBe(1);
          const carrying = turns.filter((row) =>
            JSON.stringify(row.messages).includes('first delivery'),
          );
          expect(
            JSON.stringify(carrying[0]?.messages ?? []).includes('second delivery'),
            `${name}: the second grows the same row rather than a row of its own`,
          ).toBe(true);
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      server.send(page([turn('t1', 'first')], null));
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('do the thing') } });
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('worked on it') } });
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: ended() } });
      held.before(server);

      // The page carries the first and not the second, so the second is grown.
      server.send(page(held.page, null));

      const after = get(chat.value).turns;
      held.after(after, held.name);
      stop();
    }
  });

  /**
   * **An id-less opening is never paired with a row by its words.** A delivery
   * frame with no id and a page row saying the same words can be two
   * messages - a repeat, which the reader's new row must survive - and the
   * merge only ever pairs a turn by the id its opening carries.
   */
  it('keeps an id-less delivery the page only repeats words of', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'first')], null));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('mine') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('answer') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: ended() } });
    // The reader's new delivery, with no id of its own.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forged('check the build') } });

    // The page's row ends on an older delivery saying the same words.
    server.send(
      page(
        [
          {
            key: null,
            messages: [typed('mine'), said('answer'), ended(), forged('check the build')],
          },
        ],
        null,
      ),
    );

    const after = get(chat.value).turns;
    expect(
      JSON.stringify(after).split('check the build').length - 1,
      'the new delivery draws beside the row that says the same words',
    ).toBe(2);
    stop();
  });

  /**
   * **The CLI's continuation after a stale page stays in the turn its page
   * settled** (#2405). A delivery written after a turn's result is pressed by
   * the CLI into the turn it was still writing; the page read at that
   * boundary carries the earlier result and keeps the delivery in that turn,
   * so the turn draws as one settled row. The continuation a model round trip
   * later is an ASSISTANT frame, and the transcript fold opens a turn only at
   * a user row - so it belongs to that turn, and a row of its own is one CLI
   * turn drawn twice, with the report between the halves.
   */
  it('keeps the continuation in the turn its page settled', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'first')], null));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('do the thing') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('worked on it') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: ended() } });
    server.update({
      chat_appended: {
        key: ORCHESTRATOR,
        msg: forgedUnder('from forge/gap-timings', 'forge_prompt_1'),
      },
    });

    // The page read at the boundary: one turn holding the delivery and the
    // result that came before it.
    server.send(
      page(
        [
          {
            key: null,
            messages: [
              typed('do the thing'),
              said('worked on it'),
              ended(),
              forgedUnder('from forge/gap-timings', 'forge_prompt_1'),
            ],
          },
        ],
        null,
      ),
    );
    // The seat is still running the continued turn.
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: { turn_in_flight: true } },
    });
    // The continuation, a round trip later.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('carried on') } });

    const after = get(chat.value).turns;
    expect(after, 'one row per CLI turn').toHaveLength(2);
    const joined = after.find((row) => JSON.stringify(row.messages).includes('do the thing'));
    expect(
      JSON.stringify(joined?.messages ?? []).includes('carried on'),
      'and the continuation draws inside it',
    ).toBe(true);
    expect(
      after.filter((row) => JSON.stringify(row.messages).includes('carried on')),
      'not beside it',
    ).toHaveLength(1);
    expect(joined?.running, 'with the strip on the row being written').toBe(true);

    // The next page carries the turn as it now stands: a repeated row is the
    // one already held, not a second copy of the continuation. It also lands
    // AFTER the running answer, over a row that already carries the result -
    // the ordering the strip has to survive.
    server.send(
      page(
        [
          {
            key: null,
            messages: [
              typed('do the thing'),
              said('worked on it'),
              ended(),
              forgedUnder('from forge/gap-timings', 'forge_prompt_1'),
              said('carried on'),
            ],
          },
        ],
        null,
      ),
    );
    const repeated = get(chat.value).turns;
    expect(
      repeated.filter((row) => JSON.stringify(row.messages).includes('carried on')),
      'still one row after the page',
    ).toHaveLength(1);
    const repeatedRow = repeated.find((row) => JSON.stringify(row.messages).includes('carried on'));
    expect(repeatedRow?.running, 'and the strip survives the page landing').toBe(true);

    // The turn really ends: the core's own answer clears the strip and the
    // row stays the one it was.
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: { turn_in_flight: false } },
    });
    const endedRow = get(chat.value).turns.find((row) =>
      JSON.stringify(row.messages).includes('carried on'),
    );
    expect(endedRow?.running, 'and the strip clears with the turn').toBe(false);
    stop();
  });

  /**
   * **A compaction's continuation belongs in the boundary's turn on the live
   * path too.** The transcript fold keeps the continuation prompt in the turn
   * holding its boundary (`crates/forge-server/src/transcript.rs`), so a live
   * frame that opens a turn of its own splits what the server folds as one
   * turn: the boundary's turn draws a compaction row, and the continuation's
   * own turn draws a second, summary-only one. A page read then puts the
   * prompt back where the server has it, so the row the reader is looking at
   * changes under them.
   */
  it('keeps a live continuation in the boundary turn, and a re-read draws the same', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    const continued = typed(
      'This session is being continued from a previous conversation that ran out of context.',
    );
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: boundary() } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: continued } });

    /** What the column draws, folded turn by turn as `Turn.svelte` does. */
    const drawn = (): string =>
      JSON.stringify(get(chat.value).turns.map((row) => fold(row.messages)));

    const live = get(chat.value).turns;
    const before = drawn();
    const cuts = get(chat.value)
      .turns.flatMap((row) => fold(row.messages))
      .filter((unit) => unit.kind === 'compaction');
    expect(cuts, 'one boundary draws one compaction row').toHaveLength(1);
    expect(live, 'and the continuation opens no turn of its own').toHaveLength(1);
    const [row] = cuts;
    expect(
      row?.kind === 'compaction' ? row.summary : null,
      'with the continuation riding that row',
    ).toContain('being continued');

    // The page the server answers with: the same two frames in the one turn
    // its own fold places them in.
    server.send(page([{ key: 't1', messages: [typed('first'), boundary(), continued] }], null));

    expect(get(chat.value).turns, 'and a re-read keeps the turn the live path drew').toHaveLength(
      1,
    );
    expect(drawn(), 'and draws exactly what was already drawn').toBe(before);
    stop();
  });

  /**
   * The issue's fresh-connect ordering: a second reader attaches, its page
   * stops before the continuation, and the continuation then arrives as a
   * live frame while the seat says a turn is in flight. It joins the settled
   * turn the page carried, so the fresh client draws one row - a client that
   * opened a row of its own for it would draw the CLI's one turn twice, which
   * is what this fails against on main.
   */
  it('keeps the continuation in one row when a second client attaches', () => {
    const server = fakeConnection();
    const first = new Chat(server.connection, ORCHESTRATOR);
    const stopFirst = first.start();
    server.send(page([turn('t1', 'first')], null));

    // The second reader attaches and its page is the turn as the store holds
    // it at that moment: the settled turn, stopped before the continuation.
    const second = new Chat(server.connection, ORCHESTRATOR);
    const stopSecond = second.start();
    server.send(
      page(
        [
          turn('t1', 'first'),
          {
            key: null,
            messages: [
              typed('do the thing'),
              said('worked on it'),
              ended(),
              forgedUnder('from forge/gap-timings', 'forge_prompt_1'),
            ],
          },
        ],
        null,
      ),
    );

    // The seat is still running the continued turn, and the continuation
    // reaches the fresh client as a live frame.
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: { turn_in_flight: true } },
    });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('carried on') } });

    const rows = get(second.value).turns;
    expect(
      rows.filter((row) => JSON.stringify(row.messages).includes('carried on')),
      'one row on the fresh client',
    ).toHaveLength(1);
    expect(rows, 'and no second row beside it').toHaveLength(2);
    stopFirst();
    stopSecond();
  });

  it('keeps a repeat from taking a live turn an id-bearing frame opened', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    // A delivery, its answer, and a page read while the turn was in flight: the
    // claim lands and the live turn's messages become the page's copy, so its
    // opener now carries an id and its name stays the one it was opened with.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forged('check the build') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('answer-1') } });
    server.send(
      page(
        [
          turn('t1', 'first'),
          { key: null, messages: [typed('mine'), said('answer-1'), forged('check the build')] },
        ],
        null,
      ),
    );
    const exchange = get(chat.value).turns.at(-1)?.key ?? '';

    // The repeat: another delivery of the same words, which opens a live turn
    // of its own, and the page that hands it back without reaching back as far
    // as the exchange. A turn an id-bearing frame opened is reconciled by ids,
    // so the repeat finds its own live turn rather than the exchange - which
    // would take the exchange's row and hand it the repeat's opening frame.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forged('check the build') } });
    server.send(
      page([turn('t1', 'first'), { key: null, messages: [forged('check the build')] }], null),
    );

    const after = get(chat.value).turns;
    expect(
      after.find((row) => row.key === exchange)?.messages[0],
      'the exchange row still opens on its own frame',
    ).toEqual(typed('mine'));
  });

  /**
   * **A repeated row the page carries draws once on the repair and live paths.**
   *
   * A repair answers with the frames the client asked for, and one of them can
   * be a row the page already carried - the fold's own identity is what says
   * the two are one, rather than a second copy of the same words under the
   * first. A replayed or re-delivered row crosses the live path the same way
   * it crosses a repair, and one row told twice is the same defect on either
   * path. The fold's identity is the row's id.
   */
  it('draws a repeated row the page carries only once on the repair and live paths', () => {
    const cases: Array<{
      name: string;
      deliver: (server: ReturnType<typeof fakeConnection>, repeated: SessionUpdate) => void;
      what: string;
    }> = [
      {
        name: 'draws a repaired frame whose row is already there only once',
        deliver: (server, repeated) =>
          server.send({
            kind: 'seat_frames',
            slot: ORCHESTRATOR,
            epoch: null,
            ask: 0,
            frames: [{ seq: 5, update: repeated }],
          }),
        what: 'the same row drew twice, so the repair copied a row the page already held',
      },
      {
        name: 'draws a live repeat of a row the page carries only once',
        deliver: (server, repeated) => server.send({ kind: 'update', update: repeated }),
        what: 'a live repeat of a carried row drew it twice',
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      server.send(page([turn('t1', 'the same words')], null));
      const repeated: SessionUpdate = {
        chat_appended: {
          key: ORCHESTRATOR,
          msg: {
            type: 'user',
            uuid: 'u-the same words',
            message: { role: 'user', content: [{ type: 'text', text: 'the same words' }] },
          },
        },
      };

      held.deliver(server, repeated);

      const drawn = words(chat).split('"u-the same words"').length - 1;
      expect(drawn, `${held.name}: ${held.what}`).toBe(1);
      stop();
    }
  });

  /**
   * **A forwarded duplicate of a numbered frame Chat already folded is
   * skipped.** The gate passes below-expecting frames through for the seat
   * store's missed-range replay; a numbered frame whose number Chat already
   * folded must not append its non-idempotent client line a second time.
   */
  it('skips a forwarded duplicate of a numbered non-idempotent frame', () => {
    const cases: Array<{ name: string; update: SessionUpdate; marker: string }> = [
      {
        name: 'review_activity_notice',
        update: {
          review_activity_notice: {
            key: ORCHESTRATOR,
            branch: 'feat',
            waiting: 1,
            message: 'review tally',
          },
        },
        marker: 'review tally',
      },
      {
        name: 'set_mode_failed',
        update: {
          set_mode_failed: { key: ORCHESTRATOR, mode: 'plan', message: 'mode not permitted' },
        },
        marker: 'plan was refused',
      },
      {
        name: 'set_model_failed',
        update: {
          set_model_failed: {
            key: ORCHESTRATOR,
            model: 'sonnet',
            message: 'model not available',
          },
        },
        marker: 'sonnet was refused',
      },
      {
        name: 'notice without id',
        update: { notice: { key: ORCHESTRATOR, severity: 'warning', text: 'idless line' } },
        marker: 'idless line',
      },
    ];
    for (const entry of cases) {
      const { server, chat, stop } = startedChat();
      server.send(recordOf('occ', [turn('t1', 'first')], 'c1'));
      server.send({ kind: 'update', update: entry.update, seq: 5, span: 1 });
      // A later distinct row keeps adjacent-line dedupe from masking a copy.
      server.send({
        kind: 'update',
        update: { chat_appended: { key: ORCHESTRATOR, msg: said('between rows') } },
        seq: 6,
        span: 1,
      });
      expect(
        words(chat).split(entry.marker).length - 1,
        `${entry.name} precondition: drawn once live`,
      ).toBe(1);

      server.send({
        kind: 'seat_frames',
        slot: ORCHESTRATOR,
        epoch: 'occ',
        ask: 0,
        frames: [{ seq: 5, update: entry.update }],
      });

      expect(
        words(chat).split(entry.marker).length - 1,
        `${entry.name} drew twice from the forwarded repair`,
      ).toBe(1);
      stop();
    }
  });

  it('folds a repaired non-idempotent frame Chat never folded live', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('occ', [turn('t1', 'first')], 'c1'));

    server.send({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      ask: 0,
      frames: [
        {
          seq: 9,
          update: {
            review_activity_notice: {
              key: ORCHESTRATOR,
              branch: 'feat',
              waiting: 1,
              message: 'missed tally',
            },
          },
        },
      ],
    });

    expect(words(chat), 'the repaired notice did not fold').toContain('missed tally');
    stop();
  });

  it('folds a repaired dispatch_elided placeholder into no row and no ask', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('occ', [turn('t1', 'first')], 'c1', false, 3));
    const before = server.more().length;
    server.send({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      ask: 0,
      frames: [
        { seq: 4, update: { dispatch_elided: { key: ORCHESTRATOR } } },
        {
          seq: 5,
          update: {
            chat_appended: { key: ORCHESTRATOR, msg: said('after the placeholder') },
          },
        },
      ],
    });

    const text = words(chat);
    expect(text, 'the placeholder draws no row').not.toContain('dispatch_elided');
    expect(text, 'the frame numbered after it still folds').toContain('after the placeholder');
    expect(text, 'the page it held stays').toContain('first');
    expect(server.more().length, 'and the placeholder asks no page').toBe(before);
    stop();
  });

  it('does not skip a numbered frame of a restarted run after a numbered seal', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('occ', [turn('t1', 'first')], 'c1'));
    server.send({
      kind: 'update',
      update: { notice: { key: ORCHESTRATOR, severity: 'warning', text: 'first run line' } },
      seq: 1,
      span: 1,
    });
    server.send({
      kind: 'update',
      update: { connected: { key: ORCHESTRATOR, session_id: 'occ' } },
      seq: 2,
      span: 1,
    });
    server.send({
      kind: 'update',
      update: { notice: { key: ORCHESTRATOR, severity: 'warning', text: 'second run line' } },
      seq: 1,
      span: 1,
    });

    expect(words(chat), 'the restarted run frame was skipped').toContain('second run line');
    stop();
  });

  /**
   * **A reconnect answer that lowers the run's count clears the folded set.**
   *
   * The server restarted its per-seat counter for the same occupant while the
   * socket was down. The reconnect's own newest-page ask is in flight when the
   * subscribe's record lands, so no page is taken - yet the new run's live
   * frames carry numbers the old run already folded and must not be dropped.
   *
   * **An unloaded conversation's reconnect answer clears the old run too.** A
   * conversation still in its first load asks no newest page on the reconnect
   * - the subscribe's snapshot is its next answer - so the drop itself has to
   * capture the folded high-water the lowered count is judged against.
   */
  it('folds a new-run frame after a lowered reconnect answer, loaded or not', () => {
    const cases: Array<{
      name: string;
      loaded: boolean;
      foldWhat: string;
      reconnectWhat: string;
      reads: number;
    }> = [
      {
        name: 'folds a live frame of a lowered reconnect answer inside the old folded range',
        loaded: true,
        foldWhat: 'precondition: the old run folded',
        reconnectWhat: 'the reconnect asked the newest page',
        reads: 1,
      },
      {
        name: 'folds a new-run frame after a lowered reconnect answer on an unloaded conversation',
        loaded: false,
        foldWhat: 'precondition: the old run folded while unloaded',
        reconnectWhat: 'the unloaded reconnect asked a newest page',
        reads: 0,
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      if (held.loaded) server.send(recordOf('occ', [turn('t1', 'first')], 'c1'));
      for (const [seq, text] of [
        [1, 'old run one'],
        [2, 'old run two'],
        [3, 'old run three'],
      ] as const) {
        server.send({
          kind: 'update',
          update: { notice: { key: ORCHESTRATOR, severity: 'warning', text } },
          seq,
          span: 1,
        });
      }
      expect(words(chat), `${held.name}: ${held.foldWhat}`).toContain('old run three');

      server.reach('closed');
      server.reach('open');
      expect(newestReads(server), `${held.name}: ${held.reconnectWhat}`).toBe(held.reads);

      // The subscribe answer lands while that ask is in flight: same occupant,
      // lowered count, and no page taken.
      server.send(recordOf('occ', [], 'c1', false, 1));

      server.send({
        kind: 'update',
        update: { notice: { key: ORCHESTRATOR, severity: 'warning', text: 'new run line' } },
        seq: 1,
        span: 1,
      });
      expect(words(chat), `${held.name}: the new run frame was skipped as a duplicate`).toContain(
        'new run line',
      );
      stop();
    }
  });

  /**
   * **An answer outrun by frames folded during the first load leaves the
   * dedupe set alone.** Those numbers belong to the run the answer's count
   * lags behind, not to a restarted one; wiping them would let a forwarded
   * repair of an already-folded number draw it a second time.
   */
  it('keeps a first-load folded frame when the snapshot answer is outrun', () => {
    const { server, chat, stop } = startedChat();
    const streak = {
      notice: { key: ORCHESTRATOR, severity: 'warning', text: 'early line' },
    };
    server.send({ kind: 'update', update: streak, seq: 5, span: 1 });
    expect(words(chat), 'precondition: the frame folded while loading').toContain('early line');

    // The subscribe record was encoded before seq 5: its count is at or below
    // the number already folded.
    server.send(recordOf('occ', [turn('t1', 'first')], 'c1', false, 5));
    expect(
      words(chat).split('early line').length - 1,
      'precondition: the folded frame drew once',
    ).toBe(1);

    server.send({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      ask: 0,
      frames: [{ seq: 5, update: streak }],
    });
    expect(
      words(chat).split('early line').length - 1,
      'a forwarded duplicate refolded after the outrun answer',
    ).toBe(1);

    server.send({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      ask: 0,
      frames: [
        {
          seq: 4,
          update: {
            chat_appended: { key: ORCHESTRATOR, msg: said('covered by the first record') },
          },
        },
      ],
    });
    expect(words(chat), 'a first-record repair below its coverage folded').not.toContain(
      'covered by the first record',
    );
    stop();
  });

  it('judges folded frames against the record coverage across lowered and seq-less answers', () => {
    const cases: Array<{
      name: string;
      coverage: number;
      updates: ReadonlyArray<readonly [number, string]>;
      answer: () => ServerMessage;
      frames: SeatFrame[];
      check: (chat: Chat, name: string) => void;
    }> = [
      {
        name: 'uses the record coverage as the high-water when lower frames are folded',
        coverage: 10,
        updates: [[2, 'low line']],
        answer: () => recordOf('occ', [], 'c1', false, 1),
        frames: [
          {
            seq: 5,
            update: {
              chat_appended: { key: ORCHESTRATOR, msg: said('restarted run repair') },
            },
          },
        ],
        check: (chat, name) => {
          expect(
            words(chat),
            `${name}: a lower folded frame masked the record high-water`,
          ).toContain('restarted run repair');
        },
      },
      {
        name: 'keeps the folded set when an answer matches the high-water',
        coverage: 2,
        updates: [
          [2, 'first run two'],
          [3, 'first run three'],
        ],
        answer: () => recordOf('occ', [], 'c1', false, 4),
        frames: [
          {
            seq: 3,
            update: {
              review_activity_notice: {
                key: ORCHESTRATOR,
                branch: 'feat',
                waiting: 1,
                message: 'old tally',
              },
            },
          },
        ],
        check: (chat, name) => {
          expect(
            words(chat),
            `${name}: an answer at the high-water cleared the folded set`,
          ).not.toContain('old tally');
        },
      },
      {
        name: 'clears the folded set when a pushed record lowers the count',
        coverage: 2,
        updates: [
          [2, 'first run two'],
          [3, 'first run three'],
        ],
        answer: () => pushedOf(recordOf('occ', [turn('t1', 'the first page')], 'c1', false, 3)),
        frames: [
          {
            seq: 3,
            update: {
              chat_appended: { key: ORCHESTRATOR, msg: said('after the pushed restart') },
            },
          },
        ],
        check: (chat, name) => {
          expect(words(chat), `${name}: a pushed lowered record kept the old folded set`).toContain(
            'after the pushed restart',
          );
        },
      },
      {
        name: 'keeps the record boundary when a snapshot answer carries no sequence',
        coverage: 10,
        updates: [[2, 'early line']],
        answer: () => recordOf('occ', [turn('t1', 'the first page')], 'c1', false),
        frames: [
          {
            seq: 4,
            update: { chat_appended: { key: ORCHESTRATOR, msg: said('below kept boundary') } },
          },
        ],
        check: (chat, name) => {
          expect(
            words(chat),
            `${name}: a seq-less answer lowered the record boundary`,
          ).not.toContain('below kept boundary');
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      server.send(recordOf('occ', [turn('t1', 'the first page')], 'c1', false, held.coverage));
      for (const [seq, text] of held.updates) {
        server.send({
          kind: 'update',
          update: { notice: { key: ORCHESTRATOR, severity: 'warning', text } },
          seq,
          span: 1,
        });
      }
      server.reach('closed');
      server.reach('open');
      server.send(held.answer());
      server.send({
        kind: 'seat_frames',
        slot: ORCHESTRATOR,
        epoch: 'occ',
        ask: 0,
        frames: held.frames,
      });
      held.check(chat, held.name);
      stop();
    }
  });

  it('lowers or keeps the record boundary on a restarted run', () => {
    const cases: Array<{
      name: string;
      turns: PageTurn[];
      coverage: number | undefined;
      before?: (server: ReturnType<typeof fakeConnection>, chat: Chat, name: string) => void;
      answer: () => ServerMessage;
      frames: SeatFrame[];
      check: (chat: Chat, name: string) => void;
    }> = [
      {
        name: 'folds the first repair after a count-less record',
        turns: [],
        coverage: undefined,
        answer: () => recordOf('occ', [], 'c1', false, 1),
        frames: [
          { seq: 1, update: { chat_appended: { key: ORCHESTRATOR, msg: said('first repair') } } },
        ],
        check: (chat, name) => {
          expect(
            words(chat),
            `${name}: the first repair after a count-less record was skipped`,
          ).toContain('first repair');
        },
      },
      {
        name: 'rewinds the record boundary with a lowered reconnect answer',
        turns: [turn('t1', 'the first page')],
        coverage: 5,
        before: (server, chat, name) => {
          server.send({
            kind: 'seat_frames',
            slot: ORCHESTRATOR,
            epoch: 'occ',
            ask: 0,
            frames: [
              {
                seq: 2,
                update: { chat_appended: { key: ORCHESTRATOR, msg: said('below load') } },
              },
            ],
          });
          expect(
            words(chat),
            `${name}: precondition: the load boundary skips a row below it`,
          ).not.toContain('below load');
          server.send({
            kind: 'update',
            update: { notice: { key: ORCHESTRATOR, severity: 'warning', text: 'old run line' } },
            seq: 5,
            span: 1,
          });
        },
        answer: () => recordOf('occ', [], 'c1', false, 2),
        frames: [
          {
            seq: 1,
            update: {
              chat_appended: { key: ORCHESTRATOR, msg: said('below restarted boundary') },
            },
          },
          {
            seq: 2,
            update: { chat_appended: { key: ORCHESTRATOR, msg: said('restarted run row') } },
          },
        ],
        check: (chat, name) => {
          expect(
            words(chat),
            `${name}: a repair below the restarted boundary was folded`,
          ).not.toContain('below restarted boundary');
          expect(
            words(chat),
            `${name}: a repair above the restarted boundary was skipped`,
          ).toContain('restarted run row');
        },
      },
      {
        name: 'lowers the record boundary on a restarted run with no folded frames',
        turns: [turn('t1', 'the first page')],
        coverage: 10,
        answer: () => recordOf('occ', [], 'c1', false, 1),
        frames: [
          {
            seq: 5,
            update: { chat_appended: { key: ORCHESTRATOR, msg: said('new run repair') } },
          },
        ],
        check: (chat, name) => {
          expect(
            words(chat),
            `${name}: a restarted run repair was skipped by the stale boundary`,
          ).toContain('new run repair');
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      server.send(recordOf('occ', held.turns, 'c1', false, held.coverage));
      held.before?.(server, chat, held.name);
      server.reach('closed');
      server.reach('open');
      server.send(held.answer());
      server.send({
        kind: 'seat_frames',
        slot: ORCHESTRATOR,
        epoch: 'occ',
        ask: 0,
        frames: held.frames,
      });
      held.check(chat, held.name);
      stop();
    }
  });

  /**
   * **A repaired stretch below the fresh snapshot's record draws no
   * record-backed row.** On a reconnect whose missed stretch outruns the
   * snapshot window, the fresh answer covers through its `header.seq` and its
   * page carries only the newest turns; the missed-range answer that follows
   * carries older `chat_appended` frames the record already stands for. They
   * must not append below the newest page - the seat store skips them for the
   * same reason - while a momentary frame in the same stretch still folds.
   */
  it('skips record-backed repairs below the reconnect snapshot record and folds the moments', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('occ', [turn('t1', 'the first page')], 'c0', false, 2));
    for (const [seq, text] of [
      [2, 'live two'],
      [3, 'live three'],
    ] as const) {
      server.send({
        kind: 'update',
        update: { chat_appended: { key: ORCHESTRATOR, msg: said(text) } },
        seq,
        span: 1,
      });
    }
    expect(words(chat), 'precondition: the live frames folded').toContain('live three');

    server.reach('closed');
    server.reach('open');
    server.send(page([turn('t1', 'the first page'), turn('t8', 'the newest page')], 'c0'));
    server.send(
      recordOf(
        'occ',
        [turn('t1', 'the first page'), turn('t8', 'the newest page')],
        'c1',
        false,
        8,
      ),
    );

    server.send({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      ask: 0,
      frames: [
        {
          seq: 2,
          update: {
            review_activity_notice: {
              key: ORCHESTRATOR,
              branch: 'feat',
              waiting: 1,
              message: 'old tally',
            },
          },
        },
        {
          seq: 4,
          update: { chat_appended: { key: ORCHESTRATOR, msg: said('older missed row') } },
        },
        {
          seq: 5,
          update: {
            notice: { key: ORCHESTRATOR, severity: 'warning', text: 'missed notice' },
          },
        },
        {
          seq: 8,
          update: { chat_appended: { key: ORCHESTRATOR, msg: said('after snapshot row') } },
        },
      ],
    });

    expect(
      words(chat),
      'an older record-backed repair appended below the newest page',
    ).not.toContain('older missed row');
    expect(words(chat), 'the momentary repair was dropped with the record-backed ones').toContain(
      'missed notice',
    );
    expect(words(chat), 'an above-boundary record-backed repair was skipped').toContain(
      'after snapshot row',
    );
    expect(
      words(chat),
      'a forward answer cleared the folded set and refolded an old line',
    ).not.toContain('old tally');

    // Rule 25: an older page still carries history below the skipped stretch.
    expect(chat.older(), 'precondition: an older page ask goes out for c0').toBe(true);
    server.send(page([rowAt('t0', 'older missed row', '2026-01-01T00:00:01.000Z')], null));
    expect(
      words(chat).split('u-older missed row').length - 1,
      'the older page carries the row once',
    ).toBe(1);
    stop();
  });

  it('folds the below-boundary frames the snapshot cannot rebuild', () => {
    const cases: Array<{
      name: string;
      frames: SeatFrame[];
      check: (chat: Chat, name: string) => void;
    }> = [
      {
        name: 'folds the below-boundary repairs the snapshot cannot rebuild',
        frames: [
          {
            seq: 4,
            update: {
              prompt_queued: {
                key: ORCHESTRATOR,
                uuid: 'p-missed',
                source: 'you',
                text: 'queued while away',
              },
            },
          },
          {
            seq: 5,
            update: {
              prompt_lifecycle: {
                key: ORCHESTRATOR,
                uuid: 'p-missed',
                state: 'sent',
                source: 'cli',
              },
            },
          },
          {
            seq: 6,
            update: {
              connection_failed: { key: ORCHESTRATOR, message: 'the process exited' },
            },
          },
          {
            seq: 7,
            update: {
              turn_error: { key: ORCHESTRATOR, class: 'plan_limit', message: 'out of quota' },
            },
          },
          {
            seq: 8,
            update: {
              chat_appended: { key: ORCHESTRATOR, msg: said('already carried') },
            },
          },
        ],
        check: (chat, name) => {
          expect(
            words(chat),
            `${name}: the queued words were dropped below the boundary`,
          ).toContain('queued while away');
          expect(words(chat), `${name}: the failure line was dropped below the boundary`).toContain(
            'Connection failed: the process exited',
          );
          expect(
            words(chat),
            `${name}: the plan-limit notice was dropped below the boundary`,
          ).toContain('Turn blocked by account or plan limits');
          expect(
            words(chat),
            `${name}: a record-carried row was folded below the boundary`,
          ).not.toContain('already carried');
        },
      },
      {
        name: 'folds a cancelled prompt below the record boundary',
        frames: [
          {
            seq: 4,
            update: {
              prompt_queued: {
                key: ORCHESTRATOR,
                uuid: 'p-cancelled',
                source: 'you',
                text: 'cancelled while away',
              },
            },
          },
          {
            seq: 5,
            update: {
              prompt_cancel_resolved: { key: ORCHESTRATOR, uuid: 'p-cancelled', cancelled: true },
            },
          },
        ],
        check: (chat, name) => {
          const carry = chat.evictCarry();
          expect(carry.waiting, `${name}: the cancelled prompt stayed held`).toEqual([]);
          expect(carry.drained, `${name}: the cancelled prompt kept a drained row`).toEqual([]);
          expect(words(chat), `${name}: the cancelled prompt drew its words`).not.toContain(
            'cancelled while away',
          );
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      server.send(recordOf('occ', [turn('t1', 'the first page')], 'c1', false, 9));
      server.send({
        kind: 'seat_frames',
        slot: ORCHESTRATOR,
        epoch: 'occ',
        ask: 0,
        frames: held.frames,
      });
      held.check(chat, held.name);
      stop();
    }
  });

  it('keeps the record boundary when a snapshot answer carries no valid page', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('occ', [turn('t1', 'the first page')], 'c1', false, 4));
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: { session_id: 'occ', seq: 9 }, conversation: { turns: [] } },
    });
    server.send({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      ask: 0,
      frames: [
        {
          seq: 6,
          update: { chat_appended: { key: ORCHESTRATOR, msg: said('above the old boundary') } },
        },
      ],
    });
    expect(words(chat), 'a malformed answer raised the record boundary').toContain(
      'above the old boundary',
    );
    stop();
  });

  it('keeps the folded set and boundary when a malformed snapshot lowers the count', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('occ', [turn('t1', 'the first page')], 'c1', false, 10));
    server.send({
      kind: 'update',
      update: { notice: { key: ORCHESTRATOR, severity: 'warning', text: 'early line' } },
      seq: 2,
      span: 1,
    });
    server.reach('closed');
    server.reach('open');
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: { session_id: 'occ', seq: 1 }, conversation: { turns: [] } },
    });
    server.send({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      ask: 0,
      frames: [
        {
          seq: 2,
          update: { chat_appended: { key: ORCHESTRATOR, msg: said('refolded old line') } },
        },
        {
          seq: 8,
          update: { chat_appended: { key: ORCHESTRATOR, msg: said('below the old boundary') } },
        },
      ],
    });
    expect(words(chat), 'the malformed answer rewound the folded set').not.toContain(
      'refolded old line',
    );
    expect(words(chat), 'the malformed answer lowered the record boundary').not.toContain(
      'below the old boundary',
    );
    stop();
  });

  it('does not suppress a repair row after an ignored same-occupant snapshot', () => {
    const server = fakeConnection();
    const chat = new Chat(server.connection, ORCHESTRATOR);
    const stop = chat.start();
    server.send(
      recordOf('occ', [rowAt('t1', 'first page', '2026-01-01T00:00:05.000Z')], 'c0', false, 5),
    );
    expect(words(chat), 'precondition: loaded').toContain('first page');
    // An untracked same-occupant answer with a higher count whose newest stamp
    // is not newer than what Chat already holds, so its page is ignored as stale.
    server.send(
      recordOf('occ', [rowAt('t1', 'first page', '2026-01-01T00:00:05.000Z')], 'c0', false, 20),
    );
    server.send({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      ask: 0,
      frames: [
        { seq: 6, update: { chat_appended: { key: ORCHESTRATOR, msg: said('repaired row') } } },
      ],
    });
    expect(words(chat), 'the repaired row was suppressed by the ignored page boundary').toContain(
      'repaired row',
    );
    stop();
  });

  it('ignores an empty same-occupant record while an older-history ask is in flight', () => {
    const server = fakeConnection();
    const chat = new Chat(server.connection, ORCHESTRATOR);
    const stop = chat.start();
    server.send(recordOf('occ', [turn('t1', 'first page')], 'c1', false, 4));
    expect(server.more(), 'precondition: the load asks older history').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: 'c1', turns: MORE_TURNS },
    ]);
    // The empty record lands while the older ask is out, so its boundary is
    // ignored and the numbered repair below the raised count still folds.
    server.send(recordOf('occ', [], 'c1', false, 20));
    server.send({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      ask: 0,
      frames: [
        { seq: 6, update: { chat_appended: { key: ORCHESTRATOR, msg: said('older ask repair') } } },
      ],
    });
    expect(
      words(chat),
      'the in-flight older ask let the empty record raise the boundary',
    ).toContain('older ask repair');
    stop();
  });

  it('adopts the record boundary from an empty same-occupant record with no ask in flight', () => {
    const server = fakeConnection();
    const chat = new Chat(server.connection, ORCHESTRATOR);
    const stop = chat.start();
    // Two turns, so the fresh open's fill asks nothing and no ask is in flight.
    server.send(
      recordOf('occ', [turn('t1', 'first page'), turn('t2', 'second page')], 'c1', false, 4),
    );
    expect(server.more(), 'precondition: no ask is in flight').toEqual([]);
    server.send(recordOf('occ', [], 'c1', false, 20));
    server.send({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      ask: 0,
      frames: [
        {
          seq: 6,
          update: { chat_appended: { key: ORCHESTRATOR, msg: said('below advanced boundary') } },
        },
        {
          seq: 20,
          update: { chat_appended: { key: ORCHESTRATOR, msg: said('above advanced boundary') } },
        },
      ],
    });
    expect(words(chat), 'the empty record did not advance the boundary').not.toContain(
      'below advanced boundary',
    );
    expect(words(chat), 'an above-boundary repair was dropped').toContain(
      'above advanced boundary',
    );
    stop();
  });

  it('sets the record boundary from a record source', () => {
    const cases: Array<{
      name: string;
      epoch: string;
      answers: () => ServerMessage[];
      frames: SeatFrame[];
      belowWhat: string;
      belowText: string;
      aboveWhat: string;
      aboveText: string;
    }> = [
      {
        name: 'sets the record boundary from a pushed snapshot record',
        epoch: 'occ',
        answers: () => [pushedOf(recordOf('occ', [turn('t1', 'the first page')], 'c1', false, 8))],
        frames: [
          {
            seq: 4,
            update: { chat_appended: { key: ORCHESTRATOR, msg: said('below pushed record') } },
          },
          {
            seq: 8,
            update: { chat_appended: { key: ORCHESTRATOR, msg: said('above pushed record') } },
          },
        ],
        belowWhat: 'a repair below the pushed record was folded',
        belowText: 'below pushed record',
        aboveWhat: 'a repair above the pushed record was skipped',
        aboveText: 'above pushed record',
      },
      {
        name: 'sets the record boundary from an occupant change answer',
        epoch: 'occ2',
        answers: () => [recordOf('occ2', [turn('t9', 'the new occupant page')], 'c1', false, 8)],
        frames: [
          {
            seq: 4,
            update: { chat_appended: { key: ORCHESTRATOR, msg: said('below new occupant') } },
          },
          {
            seq: 8,
            update: { chat_appended: { key: ORCHESTRATOR, msg: said('above new occupant') } },
          },
        ],
        belowWhat: 'a repair below the new occupant was folded',
        belowText: 'below new occupant',
        aboveWhat: 'a repair above the new occupant was skipped',
        aboveText: 'above new occupant',
      },
      {
        name: 'keeps the record boundary when a stale occupant answer arrives',
        epoch: 'occ2',
        answers: () => [
          recordOf('occ2', [turn('t2', 'the new occupant page')], 'c1', false, 5),
          recordOf('occ', [turn('t-stale', 'the stale answer')], 'c1', false, 20),
        ],
        frames: [
          {
            seq: 2,
            update: { chat_appended: { key: ORCHESTRATOR, msg: said('below the held boundary') } },
          },
          {
            seq: 8,
            update: { chat_appended: { key: ORCHESTRATOR, msg: said('above the stale boundary') } },
          },
        ],
        belowWhat: 'the stale answer skipped a row below the held boundary',
        belowText: 'below the held boundary',
        aboveWhat: 'the stale answer raised the record boundary',
        aboveText: 'above the stale boundary',
      },
      {
        name: 'sets the record boundary from a pushed occupant-change record',
        epoch: 'occ2',
        answers: () => [
          pushedOf(recordOf('occ2', [turn('t9', 'the new occupant page')], 'c1', false, 8)),
        ],
        frames: [
          {
            seq: 4,
            update: { chat_appended: { key: ORCHESTRATOR, msg: said('below pushed occupant') } },
          },
          {
            seq: 8,
            update: { chat_appended: { key: ORCHESTRATOR, msg: said('above pushed occupant') } },
          },
        ],
        belowWhat: 'a repair below the pushed occupant record was folded',
        belowText: 'below pushed occupant',
        aboveWhat: 'a repair above the pushed occupant record was skipped',
        aboveText: 'above pushed occupant',
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      server.send(recordOf('occ', [turn('t1', 'the first page')], 'c1', false, 2));
      for (const answer of held.answers()) server.send(answer);
      server.send({
        kind: 'seat_frames',
        slot: ORCHESTRATOR,
        epoch: held.epoch,
        ask: 0,
        frames: held.frames,
      });
      expect(words(chat), `${held.name}: ${held.belowWhat}`).not.toContain(held.belowText);
      expect(words(chat), `${held.name}: ${held.aboveWhat}`).toContain(held.aboveText);
      stop();
    }
  });

  it('clears the record boundary on a numbered connected seal', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('occ', [turn('t1', 'the first page')], 'c1', false, 10));
    server.send({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      ask: 0,
      frames: [
        { seq: 4, update: { chat_appended: { key: ORCHESTRATOR, msg: said('below load') } } },
      ],
    });
    expect(words(chat), 'precondition: the load boundary skips a row below it').not.toContain(
      'below load',
    );

    server.send({
      kind: 'update',
      update: { connected: { key: ORCHESTRATOR, session_id: 'occ' } },
      seq: 2,
      span: 1,
    });
    server.send({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      ask: 0,
      frames: [
        { seq: 1, update: { chat_appended: { key: ORCHESTRATOR, msg: said('after the seal') } } },
      ],
    });
    expect(words(chat), 'the seal reset the boundary so the new run repairs fold').toContain(
      'after the seal',
    );
    stop();
  });

  it('clears the record boundary on an unnumbered session replacement', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('occ', [turn('t1', 'the first page')], 'c1', false, 10));
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'occ2' } });
    server.send({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: 'occ2',
      ask: 0,
      frames: [
        {
          seq: 1,
          update: { chat_appended: { key: ORCHESTRATOR, msg: said('new occupant first row') } },
        },
      ],
    });
    expect(words(chat), 'the old boundary skipped the new occupant first repair').toContain(
      'new occupant first row',
    );
    stop();
  });

  it('keeps the record boundary when an answered snapshot is outrun', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('occ', [turn('t1', 'the first page')], 'c1', false, 10));
    server.reach('closed');
    server.reach('open');
    for (const [seq, text] of [
      [10, 'post-ask one'],
      [11, 'post-ask two'],
    ] as const) {
      server.send({
        kind: 'update',
        update: { notice: { key: ORCHESTRATOR, severity: 'warning', text } },
        seq,
        span: 1,
      });
    }
    server.send(recordOf('occ', [turn('t1', 'the first page')], 'c1', false, 5));
    server.send({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      ask: 0,
      frames: [
        {
          seq: 8,
          update: { chat_appended: { key: ORCHESTRATOR, msg: said('below earlier coverage') } },
        },
        {
          seq: 12,
          update: { chat_appended: { key: ORCHESTRATOR, msg: said('above earlier coverage') } },
        },
      ],
    });
    expect(words(chat), 'the outrun answer lowered the record boundary').not.toContain(
      'below earlier coverage',
    );
    expect(words(chat), 'an above-boundary row was dropped').toContain('above earlier coverage');
    stop();
  });

  it('rewinds the record boundary when the lowered count lands on the pre-ask high-water', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('occ', [turn('t1', 'the first page')], 'c1', false, 2));
    for (const [seq, text] of [
      [2, 'first run two'],
      [3, 'first run three'],
    ] as const) {
      server.send({
        kind: 'update',
        update: { notice: { key: ORCHESTRATOR, severity: 'warning', text } },
        seq,
        span: 1,
      });
    }
    server.reach('closed');
    server.reach('open');
    server.send(recordOf('occ', [], 'c1', false, 3));
    server.send({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      ask: 0,
      frames: [
        {
          seq: 2,
          update: { chat_appended: { key: ORCHESTRATOR, msg: said('below retaken count') } },
        },
        {
          seq: 3,
          update: { chat_appended: { key: ORCHESTRATOR, msg: said('at retaken count') } },
        },
      ],
    });
    expect(words(chat), 'a repair below the retaken count was folded').not.toContain(
      'below retaken count',
    );
    expect(words(chat), 'a repair at the retaken count was skipped').toContain('at retaken count');
    stop();
  });

  it('keeps the record boundary exact at the first frame and for unnumbered repairs', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('occ', [turn('t1', 'the first page')], 'c1', false, 1));
    server.send({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      ask: 0,
      frames: [
        {
          seq: 1,
          update: { chat_appended: { key: ORCHESTRATOR, msg: said('first frame repair') } },
        },
        {
          update: { chat_appended: { key: ORCHESTRATOR, msg: said('unnumbered repair') } },
        } as unknown as SeatFrame,
      ],
    });
    expect(words(chat), 'the first repair after a zero-coverage record was skipped').toContain(
      'first frame repair',
    );
    expect(words(chat), 'an unnumbered repair was skipped by the boundary').toContain(
      'unnumbered repair',
    );
    stop();
  });

  it('sets the record boundary when seeded from the seat store', () => {
    const server = fakeConnection(() => ({
      snapshot: () => ({
        header: { session_id: 'occ', seq: 8 },
        conversation: { turns: [turn('t1', 'the seeded page')], cursor: 'c1', handoff: null },
      }),
      dropped: () => 0,
      compacted: () => false,
      updates: () => [],
    }));
    const { chat, stop } = startedChat(server);
    expect(words(chat), 'precondition: the store page seeded the chat').toContain(
      'the seeded page',
    );
    server.send({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: 'occ',
      ask: 0,
      frames: [
        {
          seq: 4,
          update: { chat_appended: { key: ORCHESTRATOR, msg: said('below seeded page') } },
        },
        {
          seq: 8,
          update: { chat_appended: { key: ORCHESTRATOR, msg: said('above seeded page') } },
        },
      ],
    });
    expect(words(chat), 'a repair below the seeded page was folded').not.toContain(
      'below seeded page',
    );
    expect(words(chat), 'a repair above the seeded page was skipped').toContain(
      'above seeded page',
    );
    stop();
  });

  /**
   * **A repaired stretch folds into the turn it belongs to.**
   *
   * A range ask is answered with the frames the seat emitted in the gap, and
   * they arrive after the frames that came in while the reader was away - so
   * the fold takes each into the turn that was open when it was written,
   * through the same path a live frame takes, rather than opening turns of
   * its own at the foot.
   */
  it('folds a repaired stretch into the turn it belongs to', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'the settled turn')], null));
    // The turn in flight, as the live stream writes it.
    server.update({ chat_appended: { key: ORCHESTRATOR, source: 'you', msg: typed('go') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('first words') } });
    const opened = get(chat.value).turns.length;

    // The stretch that crossed while the reader was away, arriving after the
    // newest frame did - the newest-first order a repair has.
    server.send({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: null,
      ask: 0,
      frames: [
        {
          seq: 2,
          update: { chat_appended: { key: ORCHESTRATOR, msg: said('the missed middle') } },
        },
      ],
    });

    const turns = get(chat.value).turns;
    expect(turns, 'the repair opened no turn of its own').toHaveLength(opened);
    expect(
      JSON.stringify(turns.at(-1)),
      'and the missed words joined the turn they were written in',
    ).toContain('the missed middle');
    stop();
  });
});

describe('the chat holds a queued prompt until the CLI takes it', () => {
  afterEach(() => {
    // The pending send outlives the store, so a case that leaves one behind
    // would hand it to the next.
    echoes.clearSeat(subjectKey({ session: ORCHESTRATOR }));
  });

  it('holds the forged row while the pile is drawing it, and drains it at started', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    // The core announces the queue and forges the user turn beside it, in
    // that order: the pile draws the card, and the chat holds its copy.
    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'hold me' },
    });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forgedUnder('hold me', 'p1') } });
    expect(words(chat), 'the card is the only thing drawing it').not.toContain('hold me');

    // A state this build does not act on keeps the hold: dropping on a parse
    // miss is the one failure nobody can see.
    server.update({ prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'queued' } });
    expect(words(chat), 'queued keeps the wait').not.toContain('hold me');

    // `started` is the drain, and the wait is written on the row.
    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
    });
    expect(words(chat), 'the drain draws the words').toContain('hold me');
    expect(words(chat), 'an instant wait is sent, said plainly').toContain('"forge_note":"sent"');

    // The lifecycle repeats (a second frame for the same id) and the row is
    // not drawn twice.
    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
    });
    expect(words(chat).split('hold me').length - 1, 'one row, once').toBe(1);
  });

  /**
   * **A trigger the queue alone carried still draws.** A board chase is a
   * prompt like any other - forge mints its id and the CLI queues it - but
   * the CLI never echoes a stdin prompt back, so the queue's announcement is
   * the only carrier its words have in a live view. A drain that dropped
   * them when no frame had forged a row drew the next turn opening on its
   * first tool row, with nothing saying what started it.
   */
  it('draws the trigger plainly when the queue carried the only copy', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    const chase = 'task board: thread mic-default-name holds no row - feed it or despawn it.';
    const id = 'forge_prompt_98_46bd5f17';
    server.update({ prompt_queued: { key: ORCHESTRATOR, uuid: id, source: 'forge', text: chase } });
    server.update({ prompt_lifecycle: { key: ORCHESTRATOR, uuid: id, state: 'queued' } });
    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: id, state: 'sent', source: 'cli' },
    });

    expect(words(chat), 'the drain draws the words the announcement carried').toContain(chase);
    expect(words(chat).split(chase).length - 1, 'one row, once').toBe(1);

    // The page's own copy of the same prompt is the same row by id: the read
    // path and the live path are one obligation, so the row pairs rather
    // than drawing a second time beside itself.
    server.send(
      page([turn('t1', 'first'), { key: null, messages: [forgedUnder(chase, id)] }], null),
    );
    expect(words(chat).split(chase).length - 1, 'the page pairs with it, once').toBe(1);
  });

  /**
   * **The drain and the frame that forged the row race, and the row draws
   * once.** The lifecycle frames and the dispatch's own frame reach a view
   * over one stream, and the drain can land first - so the row the drain
   * draws from the announcement's words is the same row the frame then
   * carries, by the prompt's id, and it must not draw beside itself.
   */
  it('draws one row when the drain beats the frame that forged it', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    const chase = 'task board: thread mic-default-name holds no row - feed it or despawn it.';
    const id = 'forge_prompt_98_46bd5f17';
    server.update({ prompt_queued: { key: ORCHESTRATOR, uuid: id, source: 'forge', text: chase } });
    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: id, state: 'sent', source: 'cli' },
    });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forgedUnder(chase, id) } });

    expect(words(chat).split(chase).length - 1, 'one row, once').toBe(1);
  });

  it('retracts a machinery row the announcement follows, which is its wire order', () => {
    // A machinery prompt's forged row goes out as it is dispatched; the task's
    // announcement comes a beat behind, so the frame usually arrives first.
    // The hold has to come from that side of the race too, or the machinery's
    // words are drawn by the chat and the pile at once. A person's send has no
    // forged row before `started` any more.
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forgedUnder('raced words', 'p1') } });
    expect(words(chat), 'the frame lands first and is drawn').toContain('raced words');

    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'forge', text: 'raced words' },
    });
    expect(words(chat), 'the announcement pulls it back into the hold').not.toContain(
      'raced words',
    );

    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
    });
    expect(words(chat), 'and the drain draws it once, when it starts').toContain('raced words');
    expect(words(chat).split('raced words').length - 1, 'once').toBe(1);
  });

  // The transport keeps the forged turn it was sent, so a read taken while
  // the prompt waits hands the words back as conversation - and a reader
  // attaching mid-queue would meet the card and the row at once.
  //
  // The server's fold opens a turn AT the forged user row and the frames that
  // follow join that span - so the row never stands alone, and a quieting
  // that only spliced when a row EMPTIED would keep the copy beside the card
  // and drain it a second time.
  it('holds a page-carried forged row until the drain', () => {
    const cases: Array<{
      name: string;
      queued: string;
      messages: () => unknown[];
      hiddenWhat: string;
      beforeDrain?: (chat: Chat, name: string) => void;
      afterDrain: (chat: Chat, text: string, name: string) => void;
    }> = [
      {
        name: 'holds the row a page carries while the prompt still waits',
        queued: 'page-carried',
        messages: () => [forgedUnder('page-carried', 'p1')],
        hiddenWhat: 'the card is the only drawing, page or not',
        afterDrain: (chat, text, name) => {
          expect(words(chat), `${name}: the drain draws it`).toContain(text);
          expect(words(chat).split(text).length - 1, `${name}: once`).toBe(1);
        },
      },
      {
        name: 'holds a forged row a page joins frames to, which is the ordinary shape',
        queued: 'partial words',
        messages: () => [forgedUnder('partial words', 'p1'), said('answer in between')],
        hiddenWhat: 'the card is the only drawing of the words',
        beforeDrain: (chat, name) => {
          expect(words(chat), `${name}: while the frames around them still draw`).toContain(
            'answer in between',
          );
        },
        afterDrain: (chat, text, name) => {
          expect(words(chat).split(text).length - 1, `${name}: the drain draws it once`).toBe(1);
          expect(words(chat), `${name}: with the wait on it`).toContain('"forge_note":"sent"');
        },
      },
    ];

    for (const held of cases) {
      const { server, chat } = startedChat();
      server.send(page([turn('t1', 'first')], null));

      server.update({
        prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: held.queued },
      });
      server.send(page([turn('t1', 'first'), { key: 't2', messages: held.messages() }], null));
      expect(words(chat), `${held.name}: ${held.hiddenWhat}`).not.toContain(held.queued);
      held.beforeDrain?.(chat, held.name);

      server.update({
        prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
      });
      held.afterDrain(chat, held.queued, held.name);
    }
  });

  // **The card is what carries a waiting prompt's words.** The mark stands in
  // for the row the words will occupy - and the pile's card IS that row while
  // the prompt waits, so the mark left up would draw the words twice: once in
  // the pile, once in the chat saying "sending" (the maintainer's live find,
  // 2026-10-04). Keyed on the id, like the cancel: two sends of the same text
  // compare equal by words.
  //
  // The cancelled arm settles a mark the queue arm has not: a cancel that
  // beats its own queueing frame, or one for a send the core took another way
  // - so a regression here leaves "sending" up forever. And it keys on the ID:
  // two sends of the same text compare equal by words, so the words cannot be
  // what separates them.
  it('settles a pending mark by its own id on queue or cancel, and only its own', () => {
    const cases: Array<{
      name: string;
      mark: { uuid: string; text: string };
      other: (server: ReturnType<typeof fakeConnection>, seatKey: string) => void;
      otherCheck: (seatKey: string, name: string) => void;
      own: (server: ReturnType<typeof fakeConnection>, seatKey: string) => void;
      ownCheck: (seatKey: string, name: string) => void;
    }> = [
      {
        name: 'settles the pending mark when its own prompt reaches the queue, and only its own',
        mark: { uuid: 'p9', text: 'queue words' },
        other: (server) => {
          server.update({
            prompt_queued: { key: ORCHESTRATOR, uuid: 'p-other', source: 'you', text: 'x' },
          });
        },
        otherCheck: (seatKey, name) => {
          expect(
            echoes.of(seatKey).map((held) => held.uuid),
            `${name}: another prompt's queueing is not this send's to settle`,
          ).toEqual(['p9']);
        },
        own: (server) => {
          server.update({
            prompt_queued: { key: ORCHESTRATOR, uuid: 'p9', source: 'you', text: 'queue words' },
          });
        },
        ownCheck: (seatKey, name) => {
          expect(
            echoes.of(seatKey),
            `${name}: the card carries them now, so the mark goes with it`,
          ).toHaveLength(0);
        },
      },
      {
        name: 'settles the pending mark when its own prompt is cancelled, and only its own',
        mark: { uuid: 'e-other', text: 'same words' },
        other: (server) => {
          server.update({
            prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'same words' },
          });
          server.update({
            chat_appended: { key: ORCHESTRATOR, msg: forgedUnder('same words', 'p1') },
          });
          server.update({
            prompt_lifecycle: {
              key: ORCHESTRATOR,
              uuid: 'p1',
              state: { not_sent: { reason: 'the CLI cancelled it before it ran' } },
              source: 'cli',
            },
          });
        },
        otherCheck: (seatKey, name) => {
          expect(
            echoes.of(seatKey).map((held) => held.uuid),
            `${name}: a second send of the same words is not this cancel's to settle`,
          ).toEqual(['e-other']);
        },
        own: (server, seatKey) => {
          echoes.post(seatKey, 'p2', 'other words', true, echoes.mint());
          server.update({
            prompt_queued: { key: ORCHESTRATOR, uuid: 'p2', source: 'you', text: 'other words' },
          });
          server.update({
            chat_appended: { key: ORCHESTRATOR, msg: forgedUnder('other words', 'p2') },
          });
          server.update({
            prompt_lifecycle: {
              key: ORCHESTRATOR,
              uuid: 'p2',
              state: { not_sent: { reason: 'the CLI cancelled it before it ran' } },
              source: 'cli',
            },
          });
        },
        ownCheck: (seatKey, name) => {
          expect(
            echoes.of(seatKey).map((held) => held.uuid),
            `${name}: the prompt's own mark goes with it, and the other send is untouched`,
          ).toEqual(['e-other']);
        },
      },
    ];

    for (const held of cases) {
      const seatKey = subjectKey({ session: ORCHESTRATOR });
      const { server } = startedChat();
      server.send(page([turn('t1', 'first')], null));

      echoes.post(seatKey, held.mark.uuid, held.mark.text, true, echoes.mint());
      held.other(server, seatKey);
      held.otherCheck(seatKey, held.name);
      held.own(server, seatKey);
      held.ownCheck(seatKey, held.name);
    }
  });

  /**
   * **The cancel's own answer settles the hold even alone.** The control's
   * reply usually arrives beside the CLI's terminal lifecycle frame, but the
   * reply is the word this client asked for: a stream that lost the other
   * frame must not leave a held row no read will ever drain.
   */
  it('settles a held row on the cancel answer alone', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'cancel me' },
    });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forgedUnder('cancel me', 'p1') } });
    // Only the control's answer, with no lifecycle frame after it.
    server.update({ prompt_cancel_resolved: { key: ORCHESTRATOR, uuid: 'p1', cancelled: true } });

    expect(words(chat), 'the cancelled row never draws').not.toContain('cancel me');
  });

  it('walks the floor cursor when a cancelled prompt leaves a loaded window with no turns', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('p1', 'first queued'), turn('p2', 'second queued')], 'c0'));
    server.update({
      prompt_queued: {
        key: ORCHESTRATOR,
        uuid: 'u-first queued',
        source: 'you',
        text: 'first queued',
      },
    });
    server.update({
      prompt_queued: {
        key: ORCHESTRATOR,
        uuid: 'u-second queued',
        source: 'you',
        text: 'second queued',
      },
    });
    expect(server.more(), 'precondition: no ask is out before the rows drop').toEqual([]);
    server.update({
      prompt_cancel_resolved: { key: ORCHESTRATOR, uuid: 'u-first queued', cancelled: true },
    });
    expect(server.more(), 'one held row still stands, so no floor walk yet').toEqual([]);
    server.update({
      prompt_cancel_resolved: { key: ORCHESTRATOR, uuid: 'u-second queued', cancelled: true },
    });
    const held = get(chat.value);
    expect(held.loaded, 'the window stays loaded').toBe(true);
    expect(held.turns, 'the cancelled rows left no turns').toEqual([]);
    expect(held.cursor, 'the cursor stays held').toBe('c0');
    expect(server.more(), 'the floor-waiting window sends its below-floor read').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: 'c0', turns: MORE_TURNS },
    ]);
    server.send(page([turn('t1', 'the history below the floor')], null));
    expect(words(chat), 'the below-floor page draws').toContain('the history below the floor');
    stop();
  });

  it("arms from the read's own queue, which is all a fresh attacher is handed", () => {
    // A socket client attaching mid-queue gets no backlog of `prompt_queued`
    // frames - the pending backlog goes to the first-ever subscriber alone -
    // so the snapshot's queue is the only word this reader ever gets, and the
    // card deliberately comes from the read for exactly this reader.
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: {
        header: { turn_in_flight: true },
        state: { queue: [{ uuid: 'p1', source: 'you', text: 'fresh words' }] },
      },
    });
    server.send(
      page(
        [
          turn('t1', 'first'),
          { key: 't2', messages: [forgedUnder('fresh words', 'p1'), said('answer in between')] },
        ],
        null,
      ),
    );
    expect(words(chat), 'no announcement ever came, and the row is still held').not.toContain(
      'fresh words',
    );

    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
    });
    expect(words(chat).split('fresh words').length - 1, 'the drain draws it once').toBe(1);
    expect(words(chat), 'with the wait on it').toContain('"forge_note":"sent"');
  });

  it('a read asked before the send answers after it, and the hold stays', () => {
    // **The read is a round trip: its listing is taken when the server
    // answers, not when the client asked.** A snapshot requested a beat
    // before a send carries a queue that PREDATES the prompt - releasing on
    // it would draw the row the pile is holding, and no later snapshot comes
    // until the next re-read.
    const { server, chat } = startedChat();
    // The store's own first snapshot, which every subscribe is answered with.
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: { turn_in_flight: false }, state: { queue: [] } },
    });
    server.send(page([turn('t1', 'first')], null));

    server.update({
      chat_appended: { key: ORCHESTRATOR, msg: forgedUnder('stale racing words', 'p1') },
    });
    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'stale racing words' },
    });
    expect(words(chat), 'held while the queue lists it').not.toContain('stale racing words');

    // The read's answer, whose queue was snapshotted before the prompt.
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: { turn_in_flight: true }, state: { queue: [] } },
    });
    expect(words(chat), 'an older listing must not draw the row').not.toContain(
      'stale racing words',
    );

    // And the lifecycle still drains it when the CLI takes the prompt.
    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
    });
    expect(words(chat), 'the drain draws it').toContain('stale racing words');
  });

  it('releases a hold the read no longer lists, so a drop cannot strand the words', () => {
    // Queued, then the socket drops: the prompt settles during the gap and
    // its lifecycle frames die on the dead connection. The reconnect's
    // snapshot is the first word after it, and the invariant is that the
    // hold never outlives the queue's listing of the id - a uuid it no
    // longer lists has settled, so the words DRAW rather than being filtered
    // from every surface forever with the card gone too.
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'lost words' },
    });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forgedUnder('lost words', 'p1') } });
    expect(words(chat), 'held while the queue lists it').not.toContain('lost words');

    server.reach('closed');
    server.reach('open');
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: { turn_in_flight: false }, state: { queue: [] } },
    });
    expect(words(chat), 'the read no longer lists it, so it draws').toContain('lost words');

    server.send(
      page([turn('t1', 'first'), { key: 't2', messages: [forgedUnder('lost words', 'p1')] }], null),
    );
    expect(words(chat).split('lost words').length - 1, 'and the page pairs with it, once').toBe(1);
  });

  it('pulls back a copy drawn before the snapshot armed, which is the page-first order', () => {
    // A cold load asks `more` before it re-subscribes, so the page can land
    // FIRST - with the forged row unfiltered, because nothing had armed yet.
    // The snapshot then lists the uuid and must retract that copy, or the
    // words stand in both surfaces for the whole wait.
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    server.send(
      page(
        [
          turn('t1', 'first'),
          { key: 't2', messages: [forgedUnder('early words', 'p1'), said('answer in between')] },
        ],
        null,
      ),
    );
    expect(words(chat), 'the page landed first, unfiltered').toContain('early words');

    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: {
        header: { turn_in_flight: true },
        state: { queue: [{ uuid: 'p1', source: 'you', text: 'early words' }] },
      },
    });
    expect(words(chat), 'the read claims it, and the drawn copy is pulled back').not.toContain(
      'early words',
    );
    expect(words(chat), 'while the frames around it stay').toContain('answer in between');

    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
    });
    expect(words(chat).split('early words').length - 1, 'the drain draws it once').toBe(1);
    expect(words(chat), 'with the wait on it').toContain('"forge_note":"sent"');
  });

  it('settles the pending mark on the id even when the hold has been released', () => {
    // The cancel is the mark's only settler, and it must survive a hold
    // cleared out from under it: a snapshot release (a drop mid-queue)
    // between the send and the cancel would otherwise leave "sending" up
    // forever.
    const seatKey = subjectKey({ session: ORCHESTRATOR });
    const { server } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    echoes.post(seatKey, 'p1', 'orphan words', true, echoes.mint());
    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'orphan words' },
    });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forgedUnder('orphan words', 'p1') } });
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: { turn_in_flight: true }, state: { queue: [] } },
    });

    server.update({
      prompt_lifecycle: {
        key: ORCHESTRATOR,
        uuid: 'p1',
        state: { not_sent: { reason: 'the CLI cancelled it before it ran' } },
        source: 'cli',
      },
    });
    expect(echoes.of(seatKey), 'the id is the whole test, held row or not').toHaveLength(0);
  });

  it('draws the frame the last pull named, which is what the hold keeps', () => {
    // The two pulls do not order themselves - a page can land before the
    // frame or after it - and whichever names the uuid LAST holds the copy
    // that draws at the drain. The words are the same either way; only the
    // frame differs, so the choice is pinned rather than left to drift back
    // behind a keep-first guard nothing measures.
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'either words' },
    });
    server.send(
      page(
        [
          turn('t1', 'first'),
          {
            key: 't2',
            messages: [
              {
                type: 'user',
                uuid: 'p1',
                message: { role: 'user', content: [{ type: 'text', text: 'either words' }] },
                forge_marker: 'page',
              },
            ],
          },
        ],
        null,
      ),
    );
    server.update({
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'user',
          uuid: 'p1',
          message: { role: 'user', content: [{ type: 'text', text: 'either words' }] },
          forge_marker: 'live',
        },
      },
    });

    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
    });
    expect(words(chat), 'the last pull holds the frame that draws').toContain(
      '"forge_marker":"live"',
    );
    expect(words(chat).split('either words').length - 1, 'and it draws once').toBe(1);
  });

  it('writes the wait the row spent in the pile, in the pile vocabulary', () => {
    vi.useFakeTimers();
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'cron', text: 'wait for it' },
    });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forgedUnder('wait for it', 'p1') } });
    vi.advanceTimersByTime(4_000);
    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
    });

    expect(words(chat), 'four seconds of waiting, and the drain').toContain(
      'queued 0:04 \u{b7} sent',
    );
  });

  it('draws no row for a prompt that never starts', () => {
    // Refused, discarded and cancelled all never reached a model, so no turn
    // carries their words and the page copy never does either; the pile's own
    // ending line is where they are read (#2816).
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    for (const [uuid, text, state] of [
      ['p1', 'refuse me', 'refused'],
      ['p2', 'discard me', 'discarded'],
      ['p3', 'cancel me', 'cancelled'],
    ] as const) {
      server.update({ prompt_queued: { key: ORCHESTRATOR, uuid, source: 'you', text } });
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: forgedUnder(text, uuid) } });
      server.update({ prompt_lifecycle: { key: ORCHESTRATOR, uuid, state } });
      expect(words(chat), `a ${state} prompt draws nothing`).not.toContain(text);
    }
  });

  it('draws the row when completed is the first settled state', () => {
    // **A reattached client can miss `started`.** The snapshot's queue arms
    // the hold, and `completed` is the drain that saves it - the row draws
    // once, with the wait it spent in the pile.
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: {
        header: { turn_in_flight: true },
        state: { queue: [{ uuid: 'p1', source: 'you', text: 'completed words' }] },
      },
    });
    expect(words(chat), 'the snapshot arms the hold').not.toContain('completed words');

    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
    });
    expect(words(chat), 'completed drains the hold').toContain('completed words');
    expect(words(chat).split('completed words').length - 1, 'one row, once').toBe(1);
  });

  it('releases a held row when the process that would start it fails', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'doomed' },
    });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forgedUnder('doomed', 'p1') } });
    server.update({
      connection_failed: { key: ORCHESTRATOR, message: 'the process exited' },
    });

    // A later lifecycle for the dead occupant's id draws nothing: the wait
    // went with the process that held it.
    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
    });
    expect(words(chat), 'no start is owed to a dead occupant').not.toContain('doomed');
  });

  /**
   * The pulled prompt's row stays mounted, keyed, across the hold.
   *
   * Removed (the old shape), the list's virtualiser splices the last row's
   * size away and the drain re-adds it uncached - drawn at the estimate for
   * one frame, which is the chat-wide up-and-down on every Enter (#1890,
   * confirmed live 2026-10-09). Kept, the size survives and the words land
   * back in the row they left.
   */
  it('keeps a pulled prompt row mounted, so the list cannot flash', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'kept')], null));

    // The row arrives before the pile hears about the queue (the race the
    // retraction exists for): it opens the live turn...
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forgedUnder('the words', 'p1') } });
    const opened = get(chat.value).turns;
    const key = opened[opened.length - 1]?.key;
    expect(key, 'the row opened a turn').toBeDefined();
    expect(JSON.stringify(opened), 'precondition: the words drew').toContain('the words');

    // ...and the queue's announcement pulls them into the card - the row must
    // STAY, under the same key, drawing nothing.
    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'the words' },
    });
    const held = get(chat.value).turns;
    expect(held[held.length - 1]?.key, 'the row keeps its key').toBe(key);
    expect(held[held.length - 1]?.held, 'and is marked held').toBe(true);
    expect(JSON.stringify(held), 'and draws nothing while it waits').not.toContain('the words');

    // The drain fills the row in place: the same key, the hold over, the words
    // back.
    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
    });
    const drained = get(chat.value).turns;
    expect(drained[drained.length - 1]?.key, 'the drain lands in the same row').toBe(key);
    expect(drained[drained.length - 1]?.held, 'and the hold is over').toBe(false);
    expect(JSON.stringify(drained), 'with the words back in it').toContain('the words');
    stop();
  });

  /**
   * A row the READ built is filled in place too.
   *
   * The row above is one the frames built, which the drain joins because it is
   * still being written; a row the transcript gave this page carries neither
   * `live` nor `running`, so the drain opened a new row below and left the
   * emptied one drawing nothing - the blank band the maintainer reported after a queued
   * send (2026-10-27).
   */
  it('fills the row the read built when the drain lands, in place', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'kept')], null));

    // A page landing before the hold arms draws the forged row as a row of the
    // transcript's: no frame built it here, so it carries neither flag.
    server.send(
      page([turn('t1', 'kept'), { key: null, messages: [forgedUnder('the words', 'p1')] }], null),
    );
    const built = get(chat.value).turns.at(-1);
    expect(built?.key, 'precondition: the page built the row').toBeDefined();

    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'the words' },
    });
    const held = get(chat.value).turns;
    expect(held.at(-1)?.key, 'the retraction keeps the row under its key').toBe(built?.key);
    expect(held.at(-1)?.held, 'and marks it held').toBe(true);

    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
    });
    const drained = get(chat.value).turns;
    expect(
      drained.filter((row) => fold(row.messages).length === 0),
      'no row is left drawing nothing',
    ).toHaveLength(0);
    expect(drained.at(-1)?.key, 'the drain lands in the row the read built').toBe(built?.key);
    expect(drained.at(-1)?.held, 'and the hold is over').toBe(false);
    expect(JSON.stringify(drained.at(-1)?.messages), 'with the words in it').toContain('the words');
    stop();
  });

  /**
   * **The drained row stays at the tail when a page does not carry it.**
   *
   * A page landing after the drain is the ordinary path (`turn_complete` asks
   * for one), and a newest page that leaves the row out must not file it above
   * itself as another reach of the conversation: the reader's own send drifts
   * to the oldest end of the window, where a trim can drop it.
   */
  /**
   * **A page landing between the retraction and the drain finds the row held**,
   * which is the reconnect or missed-frame shape: the read carries no row for a
   * prompt the CLI has not taken, and the held row must stay at the tail rather
   * than being filed above the page.
   */
  it('keeps the prompt row at the tail across a newest page', () => {
    const cases: Array<{
      name: string;
      run: (server: ReturnType<typeof fakeConnection>, chat: Chat, name: string) => void;
    }> = [
      {
        name: 'keeps a drained row at the end when a newest page does not carry it',
        run: (server, chat, name) => {
          server.update({
            prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'the words' },
          });
          server.update({
            prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
          });
          const sent = get(chat.value).turns.at(-1)?.key;
          expect(
            JSON.stringify(get(chat.value).turns.at(-1)?.messages),
            `${name}: precondition: drained`,
          ).toContain('the words');

          // A newest page read before the CLI wrote the prompt's own turn.
          server.send(page([turn('t1', 'kept')], null));

          expect(
            get(chat.value).turns.map((row) => row.key),
            `${name}: the sent row keeps the foot it was at`,
          ).toEqual(['t1', String(sent)]);
        },
      },
      {
        name: 'keeps the held row at the end of a page that lands mid-wait',
        run: (server, chat, name) => {
          const built = get(chat.value).turns.at(-1)?.key;
          server.update({
            prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'the words' },
          });
          expect(get(chat.value).turns.at(-1)?.held, `${name}: precondition: the row is held`).toBe(
            true,
          );

          server.send(page([turn('t1', 'kept')], null));
          expect(
            get(chat.value).turns.map((row) => row.key),
            `${name}: the held row stays at the foot`,
          ).toEqual(['t1', String(built)]);

          server.update({
            prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
          });
          const drained = get(chat.value).turns;
          expect(
            drained.filter((row) => fold(row.messages).length === 0),
            `${name}: no row is left drawing nothing`,
          ).toHaveLength(0);
          expect(drained.at(-1)?.key, `${name}: and the drain still lands in it`).toBe(built);
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      server.send(page([turn('t1', 'kept')], null));
      server.send(
        page([turn('t1', 'kept'), { key: null, messages: [forgedUnder('the words', 'p1')] }], null),
      );
      held.run(server, chat, held.name);
      stop();
    }
  });

  /**
   * **A frame that joined the emptied row while the prompt waited is kept.**
   *
   * The drain's redirect matches a row that is still held AND empty; a row a
   * continuation grew is neither, so the words open a row below it rather than
   * replacing the frame with themselves.
   *
   * **A cancel leaves a row a continuation grew alone.** The cancel drops the
   * row it emptied, and that is the row still held AND empty; a frame that
   * joined it while the prompt waited is not the cancelled prompt's to take.
   */
  it('keeps a continuation that joined the emptied row through the drain or cancel', () => {
    const cases: Array<{
      name: string;
      finish: (server: ReturnType<typeof fakeConnection>, chat: Chat, name: string) => void;
    }> = [
      {
        name: 'keeps a continuation that joined the emptied row before the drain',
        finish: (server, chat, name) => {
          server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('answer in between') } });
          const joined = get(chat.value).turns;
          expect(
            JSON.stringify(joined),
            `${name}: precondition: the frame joined the emptied row`,
          ).toContain('answer in between');
          expect(joined.at(-1)?.held, `${name}: and the row is held no longer`).toBe(false);

          server.update({
            prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
          });
          const drained = get(chat.value).turns;
          expect(JSON.stringify(drained), `${name}: the frame survives the drain`).toContain(
            'answer in between',
          );
          expect(drained, `${name}: and the words open a row of their own below it`).toHaveLength(
            3,
          );
          expect(JSON.stringify(drained.at(-1)?.messages), `${name}: carrying the words`).toContain(
            'the words',
          );
        },
      },
      {
        name: 'keeps a continuation when the cancelled prompt emptied a row it grew',
        finish: (server, chat, name) => {
          server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('answer in between') } });
          server.update({
            prompt_lifecycle: {
              key: ORCHESTRATOR,
              uuid: 'p1',
              state: { not_sent: { reason: 'the CLI cancelled it before it ran' } },
              source: 'cli',
            },
          });

          const turns = get(chat.value).turns;
          expect(
            JSON.stringify(turns),
            `${name}: the frame the cancel did not own survives`,
          ).toContain('answer in between');
          expect(turns, `${name}: and no row was dropped for it`).toHaveLength(2);
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      server.send(page([turn('t1', 'kept')], null));
      server.send(
        page([turn('t1', 'kept'), { key: null, messages: [forgedUnder('the words', 'p1')] }], null),
      );
      server.update({
        prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'the words' },
      });
      held.finish(server, chat, held.name);
      stop();
    }
  });

  /**
   * **The reconnect arm fills the emptied row too.** A hold the read no longer
   * lists draws its words where the row already stands; without the redirect
   * the released row is left empty and a second one opens beside it.
   */
  it('fills the emptied row when a reconnect releases the hold', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'kept')], null));
    server.send(
      page([turn('t1', 'kept'), { key: null, messages: [forgedUnder('the words', 'p1')] }], null),
    );
    const built = get(chat.value).turns.at(-1)?.key;

    // The first read arms the hold and retracts the page's copy; the seat says
    // no turn is in flight, so nothing marks the emptied row as being written.
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: {
        header: { turn_in_flight: false },
        state: { queue: [{ uuid: 'p1', source: 'you', text: 'the words' }] },
      },
    });
    expect(get(chat.value).turns.at(-1)?.held, 'precondition: the row is held').toBe(true);

    // The socket drops and the prompt settles while it is down; the return's
    // read no longer lists it, so the hold releases.
    server.reach('closed');
    server.reach('open');
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: { turn_in_flight: false }, state: { queue: [] } },
    });

    const turns = get(chat.value).turns;
    expect(
      turns.filter((row) => fold(row.messages).length === 0),
      'no row is left drawing nothing',
    ).toHaveLength(0);
    expect(turns.at(-1)?.key, 'the words draw in the row the read built').toBe(built);
    expect(JSON.stringify(turns.at(-1)?.messages), 'with the words in it').toContain('the words');
    stop();
  });

  /**
   * A cancelled prompt takes the row it was held in with it.
   *
   * No drain is coming for a prompt the reader deleted, so the emptied row
   * would stand at `.turn`'s floor for good - the same blank band, on the arm
   * that unmounts its row rather than filling it.
   */
  it('drops the emptied row when its prompt is cancelled', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'kept')], null));
    server.send(
      page([turn('t1', 'kept'), { key: null, messages: [forgedUnder('the words', 'p1')] }], null),
    );
    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'the words' },
    });
    expect(get(chat.value).turns.at(-1)?.held, 'precondition: the row is held').toBe(true);

    server.update({
      prompt_lifecycle: {
        key: ORCHESTRATOR,
        uuid: 'p1',
        state: { not_sent: { reason: 'the CLI cancelled it before it ran' } },
        source: 'cli',
      },
    });

    const turns = get(chat.value).turns;
    expect(
      turns.filter((row) => fold(row.messages).length === 0),
      'no row is left drawing nothing',
    ).toHaveLength(0);
    expect(turns, 'and the row itself is gone').toHaveLength(1);
    stop();
  });

  /**
   * **A queued send is the reader acting** (the maintainer, 2026-10-11: "when I press a
   * message, the chat does not scroll to my message"). A prompt the CLI queues
   * never folds as a user unit - the one thing the fold engages the follow for
   * - so sending mid-turn left the column wherever the reader had it while
   * their words went to the pile below the fold. The claim puts the foot back
   * under their eyes, the same way a folded user frame does.
   */
  it('engages the follow when a send is queued, which folds no user unit', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'kept')], null));
    chat.following(false);
    expect(get(chat.value).following, 'precondition: the reader is away from the foot').toBe(false);

    // The press this client makes: the queue announcement carries the id it
    // minted, which is what tells this send from one made on another client.
    echoes.post(subjectKey({ session: ORCHESTRATOR }), 'p1', 'the words', true, echoes.mint());
    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'the words' },
    });

    expect(get(chat.value).following, 'the queued send put the foot back under the reader').toBe(
      true,
    );
    stop();
  });

  /**
   * **`source: 'you'` is every client the reader owns.** A send from the phone
   * is nobody's press here: the id is not the one this client minted, so the
   * column stays where the reader parked and the badge counts the turn.
   */
  it("does not arm the follow for the reader's own send from another client", () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'kept')], null));
    chat.following(false);

    server.update({
      chat_appended: {
        key: ORCHESTRATOR,
        source: 'you',
        msg: {
          type: 'user',
          uuid: 'from-the-phone',
          message: { role: 'user', content: [{ type: 'text', text: 'sent from the phone' }] },
        },
      },
    });
    expect(get(chat.value).following, "a phone's frame is not this press").toBe(false);

    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'phone-queued', source: 'you', text: 'q' },
    });
    expect(get(chat.value).following, "a phone's queued send is not this press either").toBe(false);
    stop();
  });

  /**
   * A reconnect that takes the queue with it must not leave a held row standing
   * empty: clearing the hold bookkeeping without the row strands it, no drain
   * can fill it, and the page that later carries the prompt draws it again.
   */
  it('releases a held row when a reconnect takes the queue that held it', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'kept')], null));

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: forgedUnder('the words', 'p1') } });
    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'the words' },
    });
    expect(get(chat.value).turns.at(-1)?.held, 'precondition: the row is held').toBe(true);

    // The process is gone, and its queue with it.
    server.update({ connected: { key: ORCHESTRATOR, session_id: 's-2', cwd: '/tmp' } });

    expect(
      get(chat.value).turns.some((row) => row.held === true),
      'no row is left held',
    ).toBe(false);

    // And a page carrying the same prompt draws it once, not beside a blank row.
    server.send(
      page([turn('t1', 'kept'), { key: null, messages: [forgedUnder('the words', 'p1')] }], null),
    );
    const rows = get(chat.value).turns.filter((row) =>
      JSON.stringify(row.messages).includes('the words'),
    );
    expect(rows, 'the words draw in one row').toHaveLength(1);
    stop();
  });

  it('pairs the drained row with the page copy carried by its attachment', () => {
    const { server, chat } = startedChat();
    server.send(page([turn('t1', 'first')], null));

    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'mid-turn words' },
    });
    server.update({
      chat_appended: { key: ORCHESTRATOR, msg: forgedUnder('mid-turn words', 'p1') },
    });
    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
    });
    expect(words(chat), 'precondition: the drain drew it').toContain('mid-turn words');

    // The page's own copy of a mid-turn prompt is its attachment row, whose top
    // uuid is the CLI's while the prompt's id rides `source_uuid`. A copy that
    // matched on the top uuid would land as a SECOND row for one prompt.
    server.send(
      page(
        [
          turn('t1', 'first'),
          {
            key: null,
            messages: [
              {
                type: 'user',
                uuid: 'cli-row-1',
                message: {
                  role: 'user',
                  content: [
                    {
                      type: 'queued_command',
                      prompt: 'mid-turn words',
                      source_uuid: 'p1',
                    },
                  ],
                },
              },
            ],
          },
        ],
        null,
      ),
    );

    expect(words(chat).split('mid-turn words').length - 1, 'one prompt, one row').toBe(1);
  });

  /**
   * The queue's own frames fold while the seat is away: the lifecycle that
   * lets a held prompt go is what no read repeats - dropped, the return's
   * page re-withheld the row its own started frame had released, and the
   * words appeared nowhere (the echo draws nothing for a queued send).
   */
  /**
   * A connect that lands while the seat is away releases the queue hold: the
   * process is gone and its queue with it, and a connect is that fact from
   * the other side. It is home news, so it reaches an away seat - dropped,
   * the hold outlives the queue and the return's page re-withholds a row
   * nothing will ever release.
   */
  it('releases a held prompt when its release lands while the seat is away', () => {
    const cases: Array<{
      name: string;
      release: (server: ReturnType<typeof fakeConnection>) => void;
    }> = [
      {
        name: 'lets a held prompt go when its start lands while the seat is away',
        release: (server) =>
          server.update({
            prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
          }),
      },
      {
        name: 'lets a connect that lands while the seat is away release the queue hold',
        release: (server) =>
          server.update({ connected: { key: ORCHESTRATOR, session_id: 's-2', cwd: '/tmp' } }),
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      server.send(page([turn('t1', 'first')], null));

      server.update({
        prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', source: 'you', text: 'held words' },
      });
      chat.leaving();
      held.release(server);
      chat.showing();
      server.send(
        page(
          [turn('t1', 'first'), { key: 't2', messages: [forgedUnder('held words', 'p1')] }],
          null,
        ),
      );

      expect(words(chat), `${held.name}: the row draws on the return`).toContain('held words');
      stop();
    }
  });
});

describe('the record settles a pending send', () => {
  afterEach(() => {
    echoes.clearSeat(subjectKey({ session: ORCHESTRATOR }));
  });

  const seatKey = subjectKey({ session: ORCHESTRATOR });

  it("takes a running pending send when a fresh snapshot's queue lists it", () => {
    const { server } = startedChat();
    echoes.post(seatKey, 'p-queue', 'queued words', true, echoes.mint());
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: {
        header: { turn_in_flight: true },
        state: { queue: [{ uuid: 'p-queue', source: 'you', text: 'queued words' }] },
      },
    });
    expect(echoes.isPending(seatKey, 'p-queue'), 'the queue listing settles the row').toBe(false);
  });

  it('takes a running pending send when the loaded snapshot page carries its user row', () => {
    const { server } = startedChat();
    echoes.post(seatKey, 'p-row', 'page words', true, echoes.mint());
    server.send(
      record(
        [
          {
            key: 't1',
            messages: [
              {
                type: 'user',
                uuid: 'p-row',
                message: { role: 'user', content: [{ type: 'text', text: 'page words' }] },
              },
            ],
          },
        ],
        null,
      ),
    );
    expect(echoes.isPending(seatKey, 'p-row'), 'the page row settles the row').toBe(false);
  });

  it('takes a running pending send when a live chat row with its id arrives', () => {
    const { server } = startedChat();
    echoes.post(seatKey, 'p-live', 'live words', true, echoes.mint());
    server.update({
      chat_appended: {
        key: ORCHESTRATOR,
        msg: {
          type: 'user',
          uuid: 'p-live',
          message: { role: 'user', content: [{ type: 'text', text: 'live words' }] },
        },
      },
    });
    expect(echoes.isPending(seatKey, 'p-live'), 'the live row settles the row').toBe(false);
  });

  it('keeps a refused pending row when a fresh snapshot lists it', () => {
    const { server } = startedChat();
    echoes.post(seatKey, 'p-refused', 'refused words', true, echoes.mint());
    echoes.refuse(seatKey, 'p-refused', 'the socket closed');
    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: {
        header: { turn_in_flight: true },
        state: { queue: [{ uuid: 'p-refused', source: 'you', text: 'refused words' }] },
      },
    });
    const held = echoes.of(seatKey).find((row) => row.uuid === 'p-refused');
    expect(held?.state, 'a refused row stays until the reader answers it').toBe('not_sent');
  });
});

describe('the answer a call-output read leaves behind', () => {
  afterEach(() => {
    outputs.clear(subjectKey({ session: ORCHESTRATOR }));
  });

  /**
   * The answer is kept where the row that asked reads it - by the call's own
   * id - and a swap takes the OUTGOING occupant's answers with it: they are
   * about calls the new occupant never made.
   */
  it('keeps the answer for its call, and drops it with the occupant', () => {
    const { server, stop } = startedChat();

    server.update({
      call_output: { key: ORCHESTRATOR, call_id: 'tu-1', output: { lines: ['one'] } },
    });
    expect(outputs.of('tu-1'), 'the answer is readable by the id it was asked with').toEqual({
      kind: 'lines',
      lines: ['one'],
    });

    server.update({ session_replaced: { key: ORCHESTRATOR } });
    expect(outputs.of('tu-1'), "the going occupant's answers go with it").toBeUndefined();
    stop();
  });

  it('draws an answer it cannot name rather than reading it as nothing', () => {
    // Rule 25 at the seam: a shape this build does not know is kept as
    // `unknown` and drawn plainly, so a future answer cannot reach the row
    // as a blank.
    const { server, stop } = startedChat();

    server.update({ call_output: { key: ORCHESTRATOR, call_id: 'tu-2', output: { novel: true } } });
    expect(outputs.of('tu-2')).toEqual({ kind: 'unknown' });
    stop();
  });
});

/**
 * The index the merge asks instead of scanning, and the four arms of the
 * question it answers.
 *
 * **Same answers as the scan it replaced, by construction**: an id-bearing
 * frame is matched only by id, an id-less one by the words it says, `prose:
 * false` narrows the words arm away, and a frame with neither an id nor words
 * is never found - which repeats it rather than dropping it.
 */
describe('the frame index', () => {
  /** A frame that says `text`, a person's own words, and carries no id. */
  const unnamed = (text: string): unknown => ({
    type: 'user',
    message: {
      role: 'user',
      content: [{ type: 'text', text }],
    },
  });

  /** A frame that carries neither an id nor words to say. */
  const blank = (): unknown => ({
    type: 'assistant',
    message: { id: 'm-quiet', role: 'assistant', model: 'claude-opus-5', content: [] },
  });

  it('finds a frame by its id, and only by it', () => {
    const index = new Frames([minted('one')]);

    expect(index.carries(minted('one')), 'the same id under another object').toBe(true);
    // **Only by it**: a frame with a different id saying the same words is a
    // different frame, which is what keeps a repeat from taking an
    // id-bearing row.
    const same = minted('one') as { uuid: string };
    expect(index.carries({ ...same, uuid: 'a-other' }), 'a different id').toBe(false);
  });

  it('finds a frame with no id by the words it says', () => {
    const index = new Frames([unnamed('delivered')]);

    expect(index.carries(unnamed('delivered')), 'the same words, no id on either').toBe(true);
    expect(index.carries(unnamed('something else')), 'the words it does not say').toBe(false);
  });

  it('finds an id-less frame by the words of one that carries an id', () => {
    // The pair a return meets: the page's copy carries the id the CLI minted,
    // and the delivery row arrives with the same words and none - the words
    // arm is the only thing that can pair them.
    const built = new Frames([minted('delivered')]);
    expect(built.carries(unnamed('delivered')), 'an id-less copy against a held minted frame').toBe(
      true,
    );
  });

  it('narrows the words arm away when asked not to match prose', () => {
    const index = new Frames([unnamed('delivered')]);

    expect(index.carries(unnamed('delivered'), false), 'the words arm under prose: false').toBe(
      false,
    );
  });

  it('never finds a frame with neither an id nor words', () => {
    const index = new Frames([blank()]);

    expect(index.carries(blank()), 'a tool result or a thought, repeated rather than found').toBe(
      false,
    );
  });
});

describe('the settled-turn delta and the hidden-seat ask gates', () => {
  /** A turn-end delta, as the server pushes it after the turn_complete update. */
  const delta = (turns: PageTurn[]): ServerMessage => ({
    kind: 'settled_turns',
    slot: ORCHESTRATOR,
    turns,
    seq: 1,
    reread: false,
  });

  const idsOf = (messages: readonly unknown[] | undefined): Array<string | null> =>
    (messages ?? []).map((message) => (message as { uuid?: string }).uuid ?? null);

  const bigText = (name: string, mb: number): string =>
    `${name} ${'x'.repeat(Math.floor(mb * (1 << 20)))}`;

  const bigSaid = (id: string, text: string): unknown => ({
    type: 'assistant',
    uuid: id,
    message: { id, role: 'assistant', model: 'm', content: [{ type: 'text', text }] },
  });

  /** Run a case on a fresh started Chat, stopping it once the body returns. */
  const onFreshChat = <T>(
    body: (server: ReturnType<typeof fakeConnection>, chat: Chat) => T,
  ): T => {
    const { server, chat, stop } = startedChat();
    const result = body(server, chat);
    stop();
    return result;
  };

  /** Run one delta/page parity pair, returning its rows, bytes and any extra witness. */
  const parityRun = (
    seed: (server: ReturnType<typeof fakeConnection>) => void,
    answer: (server: ReturnType<typeof fakeConnection>) => void,
    extra?: (chat: Chat) => Record<string, unknown>,
  ): { rows: Array<{ key: string; messages: unknown[] }>; bytes: number; [key: string]: unknown } =>
    onFreshChat((server, chat) => {
      seed(server);
      answer(server);
      const held = get(chat.value);
      return { ...(extra?.(chat) ?? {}), rows: rowShape(held), bytes: held.bytes };
    });

  /** A complete short window whose newest page holds every turn. */
  const adoptedFloor = (): {
    server: ReturnType<typeof fakeConnection>;
    chat: Chat;
    stop: () => void;
    keys: Array<string | null>;
  } => {
    const { server, chat, stop } = startedChat();
    const keys = turnRange(0, 24).map((row) => row.key);
    server.send(page(turnRange(0, 24), null));
    return { server, chat, stop, keys };
  };

  it('asks no page on a turn end, shown or hidden', () => {
    for (const hidden of [false, true]) {
      const { server, chat, stop } = startedChat();
      server.send(page([turn('t1', 'one'), turn('t1b', 'and then')], 'c1'));
      if (hidden) chat.leaving();
      const asked = server.more().length;
      server.update({ turn_complete: { key: ORCHESTRATOR } });
      server.update({ turn_cancelled: { key: ORCHESTRATOR } });
      server.update({ turn_error: { key: ORCHESTRATOR } });
      expect(
        server.more().length,
        hidden ? 'a hidden seat asked on a turn end' : 'a shown seat asked on a turn end',
      ).toBe(asked);
      stop();
    }
  });

  it('settles a live turn from a settled_turns delta', () => {
    vi.useFakeTimers();
    try {
      const { server, chat, stop } = startedChat();
      // A page with a row and a handle; its fill asks once and the empty
      // answer leaves the retry beat on the record.
      server.send(page([turn('t-seed', 'seed')], 'c0'));
      expect(server.more(), 'precondition: the fill asked above the page').toHaveLength(1);
      server.send(page([], null));
      vi.advanceTimersByTime(2_000);
      // A refused older ask leaves the refusal and a retry beat armed, and a
      // second older ask in flight establishes the fill stop.
      expect(chat.older(), 'precondition: an older ask went out').toBe(true);
      server.refuse('more', 'the conversation is not held yet', ORCHESTRATOR);
      expect(chat.older(), 'precondition: the fill-stop ask went out').toBe(true);
      // A live turn the frames built, with a client-only notice line in it.
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: promptRow('live') } });
      server.update({ notice: { id: 'n1', severity: 'warning', text: 'kept' } });
      const before = get(chat.value);
      expect(before.turns, 'precondition: the live turn opened').toHaveLength(2);
      expect(before.refused, 'precondition: the refusal is set').not.toBeNull();
      expect(before.reaskAt, 'precondition: the empty-page beat is set').not.toBeNull();
      expect(before.askedFor, 'precondition: the fill stop names its cursor').toBe('c0');
      const asked = server.more().length;

      server.send(delta([{ key: null, messages: [promptRow('live'), said('answer'), ended()] }]));

      const after = get(chat.value);
      expect(server.more().length, 'the delta asked for no page').toBe(asked);
      expect(after.turns, 'the seed row and the live turn stay two rows').toHaveLength(2);
      const settled = after.turns.at(-1);
      expect(settled, 'the live turn is held').toBeDefined();
      expect(inFlight(settled as NonNullable<typeof settled>), 'the turn is settled').toBe(false);
      expect(beingWritten(settled as NonNullable<typeof settled>), 'and not being written').toBe(
        false,
      );
      expect(JSON.stringify(after.turns), 'the client-only notice survived the merge').toContain(
        'kept',
      );
      const ids = (settled?.messages ?? []).map(
        (message) => (message as { uuid?: string }).uuid ?? null,
      );
      expect(
        ids.filter((id) => id === 'a-answer' || id === 'r-1'),
        'the delta new frames joined in order',
      ).toEqual(['a-answer', 'r-1']);
      expect(after.cursor, 'the cursor is untouched').toBe(before.cursor);
      expect(after.refused, 'the refusal is untouched').toBe(before.refused);
      expect(after.reaskAt, 'the beat is untouched').toBe(before.reaskAt);
      expect(after.askedFor, 'the fill stop is untouched').toBe(before.askedFor);
      expect(after.pages, 'the page count is untouched').toBe(before.pages);
      expect(chat.refresh(), 'the in-flight ask still holds the slot').toBe(false);
      chat.leaving();
      chat.showing();
      expect(server.more().length, 'the return asks nothing').toBe(asked);
      stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it('leaves an in-flight ask alone on a settled_turns delta', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one'), turn('t1b', 'and then')], 'c1'));
    expect(chat.older(), 'precondition: an older ask went out').toBe(true);
    expect(server.more().at(-1)).toEqual({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: 'c1',
      turns: MORE_TURNS,
    });
    expect(get(chat.value).askedFor, 'precondition: the fill stop names the cursor').toBe('c1');

    server.send(
      delta([{ key: null, messages: [promptRow('one'), said('settled answer'), ended()] }]),
    );

    const settled = get(chat.value);
    expect(JSON.stringify(settled.turns), 'the delta folded into the held turn').toContain(
      'settled answer',
    );
    expect(
      inFlight(
        settled.turns.find((row) => row.key === 't1') as NonNullable<(typeof settled.turns)[0]>,
      ),
      'the settled row is not in flight',
    ).toBe(false);
    expect(settled.askedFor, 'the fill stop is preserved').toBe('c1');
    expect(chat.refresh(), 'the in-flight ask still holds the slot').toBe(false);
    expect(server.more(), 'the delta asked for no page').toHaveLength(1);

    const prepends = settled.prepends;
    server.send(page([turn('t0', 'older words'), turn('t1', 'one')], 'c1'));
    expect(
      get(chat.value).turns.map((row) => row.key),
      'the in-flight page answer still landed',
    ).toContain('t0');
    expect(get(chat.value).prepends, 'as a prepend').toBe(prepends + 1);
    expect(get(chat.value).askedFor, 'and the fill stop still names the cursor').toBe('c1');
    expect(server.more(), 'no second ask went out').toHaveLength(1);
    stop();
  });

  it('holds a settled_turns delta that arrives before the snapshot and applies it when the snapshot lands', () => {
    const { server, chat, stop } = startedChat();
    // A live turn the frames built while the first page is still loading.
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: promptRow('live') } });
    server.send(delta([{ key: null, messages: [promptRow('live'), said('answer'), ended()] }]));
    expect(JSON.stringify(get(chat.value).turns), 'the delta waits for the load').not.toContain(
      'a-answer',
    );
    expect(server.more(), 'and no page was asked for').toEqual([]);

    // The snapshot was encoded before the turn ended, so it carries only the
    // opening the delta settles.
    server.send(record([{ key: 't1', messages: [promptRow('live')] }], null));
    const turns = get(chat.value).turns;
    expect(turns, 'the snapshot and the held delta are one row').toHaveLength(1);
    const settled = turns[0] as NonNullable<(typeof turns)[0]>;
    expect(JSON.stringify(settled.messages), 'the held delta folded into the turn').toContain(
      'a-answer',
    );
    expect(beingWritten(settled), 'and settled it').toBe(false);
    stop();
  });

  it('drops a pending settled_turns delta when the occupant swaps', () => {
    const { server, chat, stop } = startedChat();
    server.send(delta([{ key: null, messages: [promptRow('old'), ended()] }]));
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'new' } });
    server.send(recordOf('new', [turn('n1', 'new words'), turn('n2', 'and more')], 'c1'));
    const drawn = words(chat);
    expect(drawn, 'the new occupant draws').toContain('new words');
    expect(drawn, 'and the swapped-away delta never folded').not.toContain('u-old');
    stop();
  });

  it('ignores a settled_turns delta addressed to another seat', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one'), turn('t1b', 'and then')], null));
    server.send({
      kind: 'settled_turns',
      slot: { ...ORCHESTRATOR, label: 'other' },
      turns: [{ key: null, messages: [promptRow('other'), ended()] }],
      seq: 1,
      reread: false,
    });
    expect(
      JSON.stringify(get(chat.value).turns),
      'another seat delta is not folded here',
    ).not.toContain('u-other');
    stop();
  });

  it('does not clear an owed hidden ask on a settled_turns delta', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one'), turn('t1b', 'and then')], 'c1'));
    chat.leaving();
    // A reread cue owes the hidden seat a newest-page read.
    server.send(rereadFrame());
    expect(server.more(), 'the hidden cue asked nothing').toEqual([]);

    server.send(
      delta([{ key: null, messages: [promptRow('one'), said('settled answer'), ended()] }]),
    );
    expect(JSON.stringify(get(chat.value).turns), 'the delta folded into the held turn').toContain(
      'settled answer',
    );
    expect(server.more(), 'the delta asked nothing either').toEqual([]);
    chat.showing();
    expect(server.more(), 'the return spends the owed ask once').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);
    stop();
  });

  it('settles an oversized turn served in pieces, keyed or not', () => {
    const cases: Array<{
      name: string;
      rowsWhat: string;
      pieces: PageTurn[];
      after: (turns: ReadonlyArray<Turn>, name: string) => void;
    }> = [
      {
        name: 'settles an oversized turn served in pieces',
        rowsWhat: 'the pieces settled the one live turn',
        pieces: [
          { key: 'piece-1', messages: [promptRow('go'), said('one')] },
          { key: 'piece-2', messages: [said('two'), ended()] },
        ],
        after: (turns, name) => {
          const messages = turns[0]?.messages ?? [];
          const uuids = messages.map((message) => (message as { uuid?: string }).uuid ?? null);
          expect(uuids, `${name}: the frames land once, in order`).toEqual([
            'u-go',
            'a-one',
            'a-two',
            'r-1',
          ]);
          expect(
            inFlight(turns[0] as NonNullable<(typeof turns)[0]>),
            `${name}: the turn is not in flight`,
          ).toBe(false);
        },
      },
      {
        name: 'settles an oversized turn served in same-key pieces',
        rowsWhat: 'both same-key pieces settled the one live turn',
        pieces: [
          { key: 'K', messages: [promptRow('go'), said('one')] },
          { key: 'K', messages: [said('two'), ended()] },
        ],
        after: (turns, name) => {
          const settled = turns[0] as NonNullable<(typeof turns)[0]>;
          const uuids = settled.messages.map(
            (message) => (message as { uuid?: string }).uuid ?? null,
          );
          expect(uuids, `${name}: the frames land once, in order`).toEqual([
            'u-go',
            'a-one',
            'a-two',
            'r-1',
          ]);
          expect(settled.key, `${name}: the live turn keeps its key`).toBe('live:u-go');
          expect(settled.also, `${name}: and the piece key as an alias`).toContain('K');
          expect(beingWritten(settled), `${name}: the turn is settled`).toBe(false);
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      server.send(page([], null));
      expect(get(chat.value).loaded, `${held.name}: precondition: the conversation is loaded`).toBe(
        true,
      );
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: promptRow('go') } });
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('one') } });
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('two') } });

      server.send(delta(held.pieces));

      const turns = get(chat.value).turns;
      expect(turns, `${held.name}: ${held.rowsWhat}`).toHaveLength(1);
      held.after(turns, held.name);
      stop();
    }
  });

  it('merges a suffix-only delta row into the held live turn', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([], null));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: promptRow('go') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('one') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('two') } });

    server.send(delta([{ key: null, messages: [said('two'), ended()] }]));

    const turns = get(chat.value).turns;
    expect(turns, 'the suffix settled the live turn').toHaveLength(1);
    const settled = turns[0] as NonNullable<(typeof turns)[0]>;
    const uuids = settled.messages.map((message) => (message as { uuid?: string }).uuid ?? null);
    expect(uuids, 'the opening rows stay and the result joins once').toEqual([
      'u-go',
      'a-one',
      'a-two',
      'r-1',
    ]);
    expect(beingWritten(settled), 'the turn is settled').toBe(false);
    stop();
  });

  /**
   * **A swap's snapshot is the new occupant's page, not an abandoned answer.**
   * `replaced` counts the old ask as abandoned, but the subscribe snapshot is
   * not that answer; it must load the new page, spend the hidden ask, and
   * leave the old page answer to be discarded without folding stale turns.
   */
  it('loads a swap snapshot before the old page answer and discards the old answer', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('old', 'old words'), turn('oldb', 'more old words')], 'c1'));
    expect(chat.older(), 'precondition: an ask is in flight').toBe(true);
    chat.leaving();
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'new' } });
    expect(server.more(), 'the hidden swap asked nothing').toHaveLength(1);

    server.send(record([turn('n1', 'new words')], 'c2'));
    const loaded = words(chat);
    expect(loaded, 'the snapshot page loads').toContain('new words');
    expect(loaded, 'and the old occupant is gone').not.toContain('old words');

    server.send(page([turn('late', 'late old answer')], 'c3'));
    const after = words(chat);
    expect(after, 'the abandoned answer is discarded').not.toContain('late old answer');
    expect(after, 'and the new occupant stays').toContain('new words');
    chat.showing();
    expect(server.more(), 'the snapshot page paid the hidden ask').toHaveLength(1);
    stop();
  });

  it('clears a deferred hidden ask when a reconciled swap carries a named page', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('occupant-A', [turn('a1', 'old words'), turn('a2', 'and more')], 'c0'));
    chat.leaving();
    server.send(catchUpOf('occupant-B', [turn('b1', 'new words'), turn('b2', 'and more')], 'c1'));
    const drawn = words(chat);
    expect(drawn, 'the renamed snapshot page loads').toContain('new words');
    expect(drawn, 'and the old occupant is gone').not.toContain('old words');

    chat.showing();
    expect(server.more(), 'the named snapshot page paid the owed hidden read').toEqual([]);
    stop();
  });

  it('clears an owed hidden ask when a newest page lands while hidden', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one'), turn('t1b', 'and then')], 'c1'));
    chat.leaving();
    server.refuse('subscribe', 'x', ORCHESTRATOR);
    expect(server.more(), 'the hidden refusal asked nothing').toEqual([]);

    server.send(page([turn('t1', 'one'), turn('t1b', 'and then'), turn('t2', 'new')], 'c2'));
    expect(server.more(), 'the landing asked nothing either').toEqual([]);
    chat.showing();
    expect(server.more(), 'the newest landing paid the owed hidden read').toEqual([]);
    stop();
  });

  it('settles a result-less turn_cancelled delta row', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([], null));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: promptRow('stopped') } });
    server.update({ turn_cancelled: { key: ORCHESTRATOR } });
    server.send(delta([{ key: null, messages: [promptRow('stopped'), said('partial')] }]));

    const turns = get(chat.value).turns;
    expect(turns, 'the live turn stayed one row').toHaveLength(1);
    const settled = turns[0] as NonNullable<(typeof turns)[0]>;
    expect(beingWritten(settled), 'the row is settled').toBe(false);
    expect(inPlayRow(settled), 'and is no longer in play').toBe(false);
    stop();
  });

  it('a hidden refusal asks nothing hidden or on the return', () => {
    const cases: Array<{
      name: string;
      refuse: (server: ReturnType<typeof fakeConnection>) => void;
      hiddenWhat: string;
    }> = [
      {
        name: 'a hidden refused subscribe asks nothing hidden or on the return',
        refuse: (server) => server.refuse('subscribe', 'x', ORCHESTRATOR),
        hiddenWhat: 'the hidden refusal asked nothing',
      },
      {
        name: 'a hidden seatless refusal asks nothing hidden or on the return',
        refuse: (server) => server.refuse('subscribe', 'x'),
        hiddenWhat: 'the hidden seatless refusal asked nothing',
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      chat.leaving();
      held.refuse(server);
      expect(server.more(), `${held.name}: ${held.hiddenWhat}`).toEqual([]);
      chat.showing();
      expect(server.more(), `${held.name}: the return asked the page once`).toEqual([]);
      stop();
    }
  });

  it('asks no page for a hidden swap and the pushed record seeds it on return', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one'), turn('t1b', 'and then')], 'c1'));
    chat.leaving();
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'new' } });
    const asked = server.more().length;
    expect(server.more().length, 'the swap asked nothing while hidden').toBe(asked);

    server.send(catchUpOf('new', [turn('n1', 'new one'), turn('n2', 'new two')], 'c2'));
    expect(newestReads(server), 'the pushed record asked a newest page').toBe(0);
    expect(JSON.stringify(get(chat.value).turns), 'the pushed page landed').toContain('new one');

    chat.showing();
    expect(server.more().length, 'the pushed page paid the owed read').toBe(asked);
    stop();
  });

  it("a hidden swap's return waits for the pushed record with a page", () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one'), turn('t1b', 'and then')], 'c1'));
    chat.leaving();
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'new' } });
    chat.showing();
    expect(server.more(), 'the return waits for the pushed record').toEqual([]);

    server.send(catchUpOf('new', [turn('n1', 'new words'), turn('n2', 'and more')], 'c2'));
    expect(JSON.stringify(get(chat.value).turns), 'the pushed page lands').toContain('new words');
    expect(server.more(), 'the pushed page paid the return read').toEqual([]);
    chat.leaving();
    chat.showing();
    expect(server.more(), 'the deferred ask was spent once').toEqual([]);
    stop();
  });

  it('holds a return want from firing while the seat is hidden', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one'), turn('t1b', 'and then')], '2'));
    server.reach('closed');
    server.reach('open');
    expect(server.more(), 'the reconnect asked the newest page').toHaveLength(1);

    chat.leaving();
    chat.showing();
    expect(server.more(), 'the return asked nothing beside the in-flight read').toHaveLength(1);

    chat.leaving();
    server.send(page([turn('t1', 'one'), turn('t1b', 'and then')], '2'));
    expect(server.more(), 'the landing asked nothing for a hidden seat').toHaveLength(1);

    chat.showing();
    expect(server.more(), 'the next return spends the want once').toHaveLength(2);
    expect(server.more().at(-1), 'for the newest page').toMatchObject({ before: null });
    stop();
  });

  it('keeps a held return want across a settled_turns delta', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one'), turn('t1b', 'and then')], '2'));
    server.reach('closed');
    server.reach('open');
    expect(server.more(), 'the reconnect asked the newest page').toHaveLength(1);
    chat.leaving();
    chat.showing();
    expect(server.more(), 'the return want waits behind the in-flight ask').toHaveLength(1);

    server.send(delta([{ key: null, messages: [promptRow('live'), ended()] }]));
    expect(server.more(), 'the delta asked nothing and spent no want').toHaveLength(1);

    server.send(page([turn('t1', 'one'), turn('t1b', 'and then')], '2'));
    expect(server.more(), 'the ask answer fires the held want').toHaveLength(2);
    stop();
  });

  it('keeps a mid-turn turn_complete live through a settled_turns delta until the seat is idle', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('occupant', [turn('t1', 'one')], null, true));
    expect(
      get(chat.value).turns[0]?.running,
      'precondition: the record says a turn is in flight',
    ).toBe(true);
    server.update({ turn_complete: { key: ORCHESTRATOR } });
    server.send(
      delta([
        {
          key: 't1',
          messages: [...turn('t1', 'one').messages, said('mid answer'), ended()],
        },
      ]),
    );

    const settledTurns = get(chat.value).turns;
    const settled = settledTurns[0] as NonNullable<(typeof settledTurns)[0]>;
    const drawn = JSON.stringify(settled.messages);
    expect(drawn, 'the delta answer frame landed').toContain('a-mid answer');
    expect(drawn, 'and its result frame').toContain('r-1');
    expect(settled.running, 'the record mark survives the delta').toBe(true);
    expect(beingWritten(settled), 'the turn is still being written').toBe(true);
    expect(inFlight(settled), 'and still in flight').toBe(true);

    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      data: { header: { session_id: 'occupant', turn_in_flight: false }, state: { queue: [] } },
    });
    const idleTurns = get(chat.value).turns;
    const idle = idleTurns[0] as NonNullable<(typeof idleTurns)[0]>;
    expect(idle.running, 'the idle record clears the mark').toBe(false);
    expect(beingWritten(idle), 'nothing is being written').toBe(false);
    expect(inFlight(idle), 'nor in flight').toBe(false);
    stop();
  });

  it('applies a new-occupant settled_turns delta while an abandoned ask is outstanding', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('old', [turn('old1', 'old words'), turn('old2', 'more old')], 'c1'));
    expect(chat.older(), 'precondition: an older ask is in flight').toBe(true);
    chat.leaving();
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'new' } });
    expect(server.more(), 'the hidden swap asked nothing').toHaveLength(1);

    server.send(recordOf('new', [turn('n1', 'new words')], 'c2'));
    expect(words(chat), 'the swap snapshot loaded').toContain('new words');

    server.send(
      delta([
        {
          key: 'n1',
          messages: [...turn('n1', 'new words').messages, said('settled new'), ended()],
        },
      ]),
    );
    expect(words(chat), 'the new occupant delta applied with the old ask abandoned').toContain(
      'settled new',
    );

    server.send(page([turn('late', 'late old answer')], 'c3'));
    expect(words(chat), 'the old page answer is discarded').not.toContain('late old answer');
    expect(words(chat), 'and the new occupant stays').toContain('settled new');
    stop();
  });

  it('applies a queued new-occupant delta when the swap snapshot lands with an abandoned ask', () => {
    const { server, chat, stop } = startedChat();
    server.send(recordOf('old', [turn('old1', 'old words'), turn('old2', 'more old')], 'c1'));
    expect(chat.older(), 'precondition: an older ask is in flight').toBe(true);
    chat.leaving();
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'new' } });
    server.send(
      delta([
        {
          key: 'n1',
          messages: [...turn('n1', 'new words').messages, said('settled new'), ended()],
        },
      ]),
    );
    expect(words(chat), 'the delta waits for the new snapshot').not.toContain('settled new');

    server.send(recordOf('new', [turn('n1', 'new words')], 'c2'));
    expect(words(chat), 'the swap snapshot loaded and drained the delta').toContain('settled new');
    server.send(page([turn('late', 'late old answer')], 'c3'));
    expect(words(chat), 'the old answer is still discarded').not.toContain('late old answer');
    stop();
  });

  it('loads a hidden empty snapshot and applies later settled_turns deltas at once', () => {
    const { server, chat, stop } = startedChat();
    chat.leaving();
    server.send(record([], null));
    expect(get(chat.value).loaded, 'the empty snapshot loaded the conversation').toBe(true);
    expect(server.more(), 'the hidden snapshot asked nothing').toEqual([]);

    for (const name of ['d1', 'd2', 'd3']) {
      server.send(
        delta([
          { key: name, messages: [promptRow(name), said(`answer ${name}`), endedAs(`r-${name}`)] },
        ]),
      );
    }
    expect(
      get(chat.value).turns.map((row) => row.key),
      'every delta applied at once',
    ).toEqual(['d1', 'd2', 'd3']);
    expect(
      (chat as unknown as { settledPending: unknown[] }).settledPending,
      'nothing was queued behind the load',
    ).toEqual([]);
    expect(server.more(), 'the hidden deltas asked nothing').toEqual([]);

    chat.showing();
    expect(server.more(), 'the return asked a page for the named empty snapshot').toEqual([]);
    stop();
  });

  it('keeps unrelated held turns by identity and counts only the delta into bytes', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one'), turn('t2', 'two'), turn('t3', 'three')], 'c1'));
    const before = get(chat.value);
    const [t1, t2, t3] = before.turns;

    server.send(
      delta([
        {
          key: 't3',
          messages: [...turn('t3', 'three').messages, said('settled t3'), ended()],
        },
      ]),
    );

    const after = get(chat.value);
    expect(after.turns, 'still three turns').toHaveLength(3);
    expect(after.turns[0], 'the first unrelated turn is the same object').toBe(t1);
    expect(after.turns[1], 'and the second').toBe(t2);
    expect(after.turns[2], 'the settled turn is rebuilt').not.toBe(t3);
    expect(JSON.stringify(after.turns[2]?.messages), 'with the delta frames').toContain(
      'settled t3',
    );
    const bytesOf = (rows: readonly { messages: unknown[] }[]): number =>
      rows.reduce(
        (sum: number, row) =>
          sum +
          row.messages.reduce(
            (held: number, message: unknown) => held + (JSON.stringify(message)?.length ?? 0),
            0,
          ),
        0,
      );
    expect(after.bytes, 'bytes stayed consistent with the held turns').toBe(bytesOf(after.turns));
    expect(after.bytes - before.bytes, 'and grew by the delta messages alone').toBe(
      (JSON.stringify(said('settled t3'))?.length ?? 0) + (JSON.stringify(ended())?.length ?? 0),
    );

    const mid = after;
    server.send(
      delta([
        {
          key: 't2',
          messages: [...turn('t2', 'two').messages, said('settled t2'), endedAs('r-2')],
        },
      ]),
    );
    const last = get(chat.value);
    expect(last.turns[0], 'an untouched turn keeps its identity across deltas').toBe(t1);
    expect(last.turns[2], 'and so does the turn settled by the previous delta').toBe(mid.turns[2]);
    expect(JSON.stringify(last.turns[1]?.messages), 'the second delta settled its turn').toContain(
      'settled t2',
    );
    expect(last.bytes, 'and the bytes stay consistent').toBe(bytesOf(last.turns));
    stop();
  });

  it('leaves a small held conversation the same record on a hidden trim', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one')], null));
    const before = get(chat.value);
    chat.leaving();
    expect(get(chat.value), 'a window under budget is not rebuilt').toBe(before);
    stop();
  });

  it('lets a pending swap snapshot pay a missed reconnect with no read', () => {
    const { server, chat, stop } = startedChat();
    chat.leaving();
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'new' } });
    server.reach('closed');
    server.reach('open');
    chat.showing();
    expect(
      server.more(),
      'the return waits for the pushed record even with a missed reconnect behind it',
    ).toEqual([]);

    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      push: 'replacement',
      data: {
        header: { session_id: 'new', turn_in_flight: false },
        conversation: {
          turns: [turn('n1', 'new words'), turn('n2', 'and more')],
          cursor: 'c2',
          compaction_count: 0,
          handoff: null,
        },
        state: { queue: [] },
      },
    });
    expect(words(chat), 'the pushed page lands').toContain('new words');
    expect(server.more(), 'the pushed record paid the debt with no read').toEqual([]);
    chat.leaving();
    chat.showing();
    expect(server.more(), 'a later return asks nothing').toEqual([]);
    stop();
  });

  it('drops queued settled_turns deltas when the conversation stops and restarts', () => {
    const server = fakeConnection();
    const chat = new Chat(server.connection, ORCHESTRATOR);
    let stop = chat.start();
    server.send(
      delta([{ key: 'stale', messages: [promptRow('stale'), said('stale answer'), ended()] }]),
    );
    stop();
    stop = chat.start();
    server.send(record([turn('fresh', 'fresh words')], null));
    expect(words(chat), 'the restarted conversation loads its own snapshot').toContain(
      'fresh words',
    );
    expect(words(chat), 'and the pre-stop delta is gone').not.toContain('stale answer');
    expect(
      get(chat.value).turns.map((row) => row.key),
      'only the fresh turn is held',
    ).toEqual(['fresh']);
    stop();
  });

  it('drains queued settled_turns deltas when the pushed record loads the conversation', () => {
    const { server, chat, stop } = startedChat();
    server.send(
      delta([{ key: 'd1', messages: [promptRow('queued'), said('queued answer'), ended()] }]),
    );
    expect(words(chat), 'precondition: the delta waits for a load').not.toContain('queued answer');
    server.refuse('subscribe', 'x', ORCHESTRATOR);
    expect(server.more(), 'the refused load asked nothing').toEqual([]);
    server.send(catchUp([turn('t1', 'one')], 'c1'));
    expect(get(chat.value).loaded, 'the pushed record loads the conversation').toBe(true);
    expect(words(chat), 'and the queued delta folds with it').toContain('queued answer');
    stop();
  });

  it('merges distinct-key pieces with no held match when they share frames', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([], null));
    server.send(
      delta([
        { key: 'piece-a', messages: [promptRow('go'), said('one')] },
        { key: 'piece-b', messages: [said('one'), said('two'), ended()] },
      ]),
    );
    const turns = get(chat.value).turns;
    expect(turns, 'the frames sharing pieces settled one row').toHaveLength(1);
    const settled = turns[0] as NonNullable<(typeof turns)[0]>;
    expect(settled.key, 'the first piece names the row').toBe('piece-a');
    expect(
      settled.messages.map((message) => (message as { uuid?: string }).uuid ?? null),
      'each frame lands once, in order',
    ).toEqual(['u-go', 'a-one', 'a-two', 'r-1']);
    expect(settled.also, 'and the second piece key joins as an alias').toContain('piece-b');
    stop();
  });

  it('keeps a page-stamped before handle when a settled delta settles a live turn', () => {
    const { server, chat, stop } = startedChat();
    const bigUser = (id: string, name: string, mb: number): unknown => ({
      type: 'user',
      uuid: id,
      message: {
        role: 'user',
        content: [{ type: 'text', text: `${name} ${'x'.repeat(Math.floor(mb * (1 << 20)))}` }],
      },
    });
    const bigSaid = (id: string, name: string, mb: number): unknown => ({
      type: 'assistant',
      uuid: id,
      message: {
        role: 'assistant',
        model: 'claude-opus-5',
        content: [{ type: 'text', text: `${name} ${'x'.repeat(Math.floor(mb * (1 << 20)))}` }],
      },
    });
    primeCut(server, chat);
    server.send(delta([{ key: 'd1', messages: [bigUser('u-d1', 'd1', 1), endedAs('r-d1')] }]));
    server.send(delta([{ key: 'd2', messages: [bigUser('u-d2', 'd2', 4), endedAs('r-d2')] }]));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: promptRow('live') } });
    // The newest page lands on the live turn, stamping the cursor as its before.
    server.send(
      page(
        [{ key: 't-live', messages: [promptRow('live'), bigSaid('a-big', 'answer', 5)] }],
        'c-handle',
      ),
    );
    const stamped = get(chat.value).turns.at(-1);
    expect(stamped?.before, 'precondition: the page stamped its cursor').toBe('c-handle');
    expect(stamped?.live, 'precondition: the frame-built turn is still live').toBe(true);
    expect(get(chat.value).bytes, 'precondition: the window is over budget').toBeGreaterThan(
      HISTORY_WINDOW_BYTES,
    );

    server.send(
      delta([
        {
          key: null,
          messages: [promptRow('live'), bigSaid('a-big', 'answer', 5), ended()],
        },
      ]),
    );

    const settled = get(chat.value).turns.at(-1);
    expect(settled?.before, 'the delta kept the page handle').toBe('c-handle');
    expect(beingWritten(settled as NonNullable<typeof settled>), 'and settled the turn').toBe(
      false,
    );

    chat.trim();
    const kept = get(chat.value);
    expect(
      kept.turns.map((row) => row.key),
      'the trim keeps the newest turn',
    ).toEqual([stamped?.key]);
    expect(kept.turns[0]?.before, 'with its handle').toBe('c-handle');
    expect(chat.older(), 'the trimmed history stays askable').toBe(true);
    expect(server.more().at(-1), 'through the kept handle, not the whole newest page').toEqual({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: 'c-handle',
      turns: MORE_TURNS,
    });
    stop();
  });

  it('does not count a fresh empty snapshot as an empty more landing beat', () => {
    vi.useFakeTimers();
    try {
      const { server, chat, stop } = startedChat();
      server.send(record([]));
      const now = Date.now();
      server.send(page([], null));
      expect(get(chat.value).reaskAt, 'the empty answer counts the first beat only').toBe(
        now + 2_000,
      );
      stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it('answers a reread settled_turns frame with exactly one newest-page read', () => {
    const { server, stop } = startedChat();
    server.send(page([turn('t1', 'one'), turn('t1b', 'and then')], 'c1'));
    expect(server.more(), 'precondition: no ask is out').toEqual([]);

    server.send(delta([]));
    expect(server.more(), 'an ordinary empty delta asks nothing').toEqual([]);

    server.send(rereadFrame());
    expect(server.more(), 'the reread asks the newest page once').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);

    server.send(delta([]));
    expect(server.more(), 'a later normal delta asks nothing').toHaveLength(1);
    stop();
  });

  it('defers a reread settled_turns frame while hidden until showing', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one'), turn('t1b', 'and then')], 'c1'));
    chat.leaving();
    server.send(rereadFrame());
    expect(server.more(), 'nothing asked while hidden').toEqual([]);
    chat.showing();
    expect(server.more(), 'the return asks the newest page once').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);
    chat.leaving();
    chat.showing();
    expect(server.more(), 'the read was owed once').toHaveLength(1);
    stop();
  });

  it('answers a reread cue pending on a refused subscribe once the pushed record lands', () => {
    const { server, stop } = startedChat();
    server.send(rereadFrame());
    expect(server.more(), 'nothing asked before the load').toEqual([]);

    server.refuse(
      'subscribe',
      'forge holds no session for TestOrg/proj/orchestrator',
      ORCHESTRATOR,
    );
    expect(server.more(), 'the refused subscribe asked the newest page').toEqual([]);

    server.send(catchUp([turn('t1', 'one'), turn('t1b', 'and then')], 'c1'));
    expect(server.more(), 'the pushed record fired the cue once').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);

    server.send(page([turn('t1', 'one'), turn('t1b', 'and then')], 'c1'));
    expect(server.more(), 'the landing asks no second read for the cue').toHaveLength(1);
    stop();
  });

  it('keeps a pending reread cue when the refused more retry finds the ask slot busy', () => {
    vi.useFakeTimers();
    try {
      const { server, chat, stop } = startedChat();
      server.send(rereadFrame());
      expect(server.more(), 'nothing asked before the load').toEqual([]);

      server.refuse('more', 'the conversation is not held yet', ORCHESTRATOR);
      expect(server.more(), 'the refusal asks nothing until the retry beat').toEqual([]);

      expect(chat.refresh(), 'precondition: another newest-page ask takes the slot').toBe(true);
      expect(server.more(), 'precondition: the slot is busy').toHaveLength(1);

      vi.advanceTimersByTime(2_100);
      expect(server.more(), 'the retry beat is swallowed by the busy ask').toHaveLength(1);

      server.send(page([turn('t1', 'one'), turn('t1b', 'and then')], 'c1'));
      expect(server.more(), 'the landing fires the cue once the busy ask settles').toEqual([
        { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
        { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
      ]);
      stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it('keeps one newest-page follow-up read for a busy ask or a hidden return want', () => {
    const cases: Array<{
      name: string;
      turns: PageTurn[];
      run: (server: ReturnType<typeof fakeConnection>, chat: Chat, name: string) => void;
    }> = [
      {
        name: 'follows a busy ask with one newest-page read for a reread frame',
        turns: [turn('t1', 'one'), turn('t1b', 'and then')],
        run: (server, chat, name) => {
          expect(chat.older(), `${name}: precondition: an older ask is out`).toBe(true);
          expect(server.more(), `${name}: precondition: one ask is in flight`).toHaveLength(1);

          server.send(rereadFrame());
          expect(server.more(), `${name}: no second concurrent ask`).toHaveLength(1);
          expect(chat.refresh(), `${name}: the slot is still held`).toBe(false);

          server.send(page([turn('t0', 'older words')], null));
          expect(
            server.more(),
            `${name}: one follow-up newest-page read fires when it settles`,
          ).toEqual([
            { kind: 'more', conversation: ORCHESTRATOR, before: 'c1', turns: MORE_TURNS },
            { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
          ]);
        },
      },
      {
        name: 'showing follow-up want fires when owed ask is swallowed',
        turns: [turn('t1', 'one'), turn('t2', 'two')],
        run: (server, chat, name) => {
          expect(chat.older(), `${name}: precondition: an older ask is in flight`).toBe(true);
          expect(server.more(), `${name}: precondition: one older ask went out`).toHaveLength(1);
          chat.leaving();
          server.send(rereadFrame());
          chat.showing();
          expect(
            server.more(),
            `${name}: the owed return ask was swallowed by the in-flight ask`,
          ).toHaveLength(1);
          server.send(page([turn('t0', 'older words')], null));
          expect(server.more(), `${name}: the landing fires one newest follow-up read`).toEqual([
            { kind: 'more', conversation: ORCHESTRATOR, before: 'c1', turns: MORE_TURNS },
            { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
          ]);
        },
      },
      {
        name: 'returnIfWanted owes a hidden deferredAsk',
        turns: [turn('t1', 'one'), turn('t2', 'two')],
        run: (server, chat, name) => {
          expect(chat.older(), `${name}: precondition: an older ask is in flight`).toBe(true);
          chat.leaving();
          server.send(rereadFrame());
          chat.showing();
          expect(
            server.more(),
            `${name}: the owed return ask was swallowed while shown`,
          ).toHaveLength(1);
          chat.leaving();
          server.send(page([turn('t0', 'older words')], null));
          expect(server.more(), `${name}: the hidden landing asks nothing`).toHaveLength(1);
          chat.showing();
          expect(server.more(), `${name}: the next return spends the owed newest-page ask`).toEqual(
            [
              { kind: 'more', conversation: ORCHESTRATOR, before: 'c1', turns: MORE_TURNS },
              { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
            ],
          );
        },
      },
      {
        name: 'older page keeps a hidden owed deferredAsk',
        turns: [turn('t1', 'one'), turn('t2', 'two')],
        run: (server, chat, name) => {
          expect(chat.older(), `${name}: precondition: an older ask is in flight`).toBe(true);
          chat.leaving();
          server.send(rereadFrame());
          expect(server.more(), `${name}: the hidden cue asked nothing more`).toHaveLength(1);
          server.send(page([turn('t0', 'older words')], null));
          expect(
            server.more(),
            `${name}: the older landing asked nothing while hidden`,
          ).toHaveLength(1);
          chat.showing();
          expect(server.more(), `${name}: the return spends the owed ask once`).toEqual([
            { kind: 'more', conversation: ORCHESTRATOR, before: 'c1', turns: MORE_TURNS },
            { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
          ]);
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      server.send(page(held.turns, 'c1'));
      held.run(server, chat, held.name);
      stop();
    }
  });

  it('settles a cancelled result-less delta row by continuing a folded counter run like a page', () => {
    const run = (answer: (server: ReturnType<typeof fakeConnection>) => void) =>
      parityRun((server) => {
        server.send(page([{ key: null, messages: [promptRow('work'), folded(0, 9, 100)] }], null));
      }, answer);
    const suffix: unknown[] = [folded(4, 9, 60), clocked(10, 10)];
    const viaDelta = run((server) => {
      server.update({ turn_cancelled: { key: ORCHESTRATOR } });
      server.send(delta([{ key: null, messages: suffix }]));
    });
    const viaPage = run((server) => {
      server.send(page([{ key: null, messages: suffix }], null));
    });
    expect(viaDelta.rows, 'the delta matches the page landing').toEqual(viaPage.rows);
    expect(viaDelta.bytes, 'and counts the same bytes').toBe(viaPage.bytes);
    expect(viaDelta.rows, 'the delta continued the held run as one turn').toHaveLength(1);
    expect(
      viaDelta.rows[0]?.messages.map((message) => (message as { uuid?: string }).uuid ?? null),
      'the held run stays whole and the delta row lands after it',
    ).toEqual(['u-work', 'thinking-9', 'thinking-10']);
  });

  it('adopts and rides unturned frames on a settled delta like a page landing', () => {
    const run = (answer: (server: ReturnType<typeof fakeConnection>) => void) =>
      parityRun((server) => {
        server.send(page([], null));
        server.update({ chat_appended: { key: ORCHESTRATOR, msg: hook('h1', 'hook_started') } });
        server.update({ chat_appended: { key: ORCHESTRATOR, msg: counted(5) } });
      }, answer);
    const row = { key: 't1', messages: [promptRow('work'), hookCopy('h1')] };
    const viaDelta = run((server) => {
      server.send(delta([row]));
    });
    const viaPage = run((server) => {
      server.send(page([row], null));
    });
    expect(viaDelta.rows, 'the delta matches the page landing').toEqual(viaPage.rows);
    expect(viaDelta.bytes, 'and counts the same bytes').toBe(viaPage.bytes);
    expect(viaDelta.rows, 'one turn settled').toHaveLength(1);
    expect(
      viaDelta.rows[0]?.messages.map((message) => {
        const frame = message as { hook_id?: string; subtype?: string; uuid?: string };
        return frame.hook_id !== undefined ? `${frame.hook_id}:${frame.subtype ?? ''}` : frame.uuid;
      }),
      'the live hook adopted the copy in place and the counter rode after it',
    ).toEqual(['u-work', 'h1:hook_started', 'thinking-5']);
  });

  it('splits a carried delta row across turns like a page landing', () => {
    const run = (answer: (server: ReturnType<typeof fakeConnection>) => void) =>
      parityRun((server) => {
        server.send(page([turn('t1', 'a')], null));
        server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('b') } });
        server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('b-answer') } });
      }, answer);
    const row = {
      key: null,
      messages: [typed('a'), said('a-new'), said('b-answer'), endedAs('r-b')],
    };
    const viaDelta = run((server) => {
      server.send(delta([row]));
    });
    const viaPage = run((server) => {
      server.send(page([row], null));
    });
    expect(viaDelta.rows, 'the delta matches the page landing').toEqual(viaPage.rows);
    expect(viaDelta.bytes, 'and counts the same bytes').toBe(viaPage.bytes);
    expect(
      viaDelta.rows.map((row) => row.key),
      'the carried frame stays in its earlier turn and the delta joins the later one',
    ).toEqual(['t1', 'live:u-b']);
    const ids = (messages: unknown[] | undefined): Array<string | null> =>
      (messages ?? []).map((message) => (message as { uuid?: string }).uuid ?? null);
    expect(ids(viaDelta.rows[0]?.messages), 'the earlier turn gained its new frame once').toEqual([
      'u-a',
      'a-a-new',
    ]);
    expect(ids(viaDelta.rows[1]?.messages), 'and the later turn its result').toEqual([
      'u-b',
      'a-b-answer',
      'r-b',
    ]);
  });

  it('heals a ridden frame from a settled delta like a page landing', () => {
    const run = (answer: (server: ReturnType<typeof fakeConnection>) => void) =>
      parityRun(
        (server) => {
          server.send(page([], null));
          server.update({ chat_appended: { key: ORCHESTRATOR, msg: boundary() } });
          server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('ask') } });
        },
        answer,
        (chat) => ({ ridden: (chat as unknown as { ridden: Set<unknown> }).ridden.size }),
      );
    const row = {
      key: null,
      messages: [typed('ask'), boundary(), said('answer'), ended()],
    };
    const viaDelta = run((server) => {
      server.send(delta([row]));
    });
    const viaPage = run((server) => {
      server.send(page([row], null));
    });
    expect(viaDelta.rows, 'the delta matches the page landing').toEqual(viaPage.rows);
    expect(viaDelta.bytes, 'and counts the same bytes').toBe(viaPage.bytes);
    expect(viaDelta.ridden, 'the ridden frame was released').toBe(0);
    expect(viaDelta.rows, 'one turn holds the exchange').toHaveLength(1);
    expect(
      viaDelta.rows[0]?.messages.map((message) => (message as { uuid?: string }).uuid ?? null),
      'the parked copy moved to the page order and drew once',
    ).toEqual(['u-ask', 'compact-1', 'a-answer', 'r-1']);
    expect(
      JSON.stringify(viaDelta.rows).split('"compact-1"').length - 1,
      'the healed frame appears once',
    ).toBe(1);
  });

  it('drops the oldest queued settled_turns delta past the pending cap', () => {
    const { server, chat, stop } = startedChat();
    for (let at = 0; at <= 64; at += 1) {
      server.send(
        delta([
          {
            key: `d${at}`,
            messages: [promptRow(`p${at}`), said(`a${at}`), endedAs(`r-${at}`)],
          },
        ]),
      );
    }
    expect(
      (chat as unknown as { settledPending: unknown[] }).settledPending,
      'the queue holds the cap, not all 65',
    ).toHaveLength(64);
    server.send(record([], null));
    const turns = get(chat.value).turns;
    expect(turns, '64 deltas applied').toHaveLength(64);
    expect(
      turns.map((row) => row.key),
      'the oldest was dropped and the rest applied in arrival order',
    ).toEqual(Array.from({ length: 64 }, (_, index) => `d${index + 1}`));
    expect(JSON.stringify(turns), 'd0 never folded').not.toContain('u-p0');
    expect(
      (chat as unknown as { settledPending: unknown[] }).settledPending,
      'the queue drained empty',
    ).toEqual([]);
    stop();
  });

  it('stop clears deferredAsk and pendingReread', () => {
    const one = fakeConnection();
    const first = new Chat(one.connection, ORCHESTRATOR);
    let stop = first.start();
    one.send(page([turn('t1', 'one')], 'c1'));
    const asked = one.more().length;
    first.leaving();
    one.send(rereadFrame());
    expect(one.more().length, 'the hidden cue asked while hidden').toBe(asked);
    stop();
    stop = first.start();
    first.showing();
    expect(one.more().length, 'the restart did not clear the owed deferred ask').toBe(asked);
    stop();

    const two = fakeConnection();
    const second = new Chat(two.connection, ORCHESTRATOR);
    stop = second.start();
    two.send(rereadFrame());
    expect(two.more(), 'the cue waits for the load').toEqual([]);
    stop();
    stop = second.start();
    two.send(record([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(two.more(), 'the restart cleared the pending reread cue').toEqual([]);
    stop();
  });

  it('reread cue answers once after a successful load', () => {
    const { server, stop } = startedChat();
    server.send(rereadFrame());
    expect(server.more(), 'nothing asked before the load').toEqual([]);
    server.send(record([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(server.more(), 'the cue answered the load with one newest-page read').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);
    server.send(page([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(server.more(), 'the landing fired no second newest-page read').toHaveLength(1);
    stop();
  });

  it('reread cue re-arms a failed send', () => {
    const { server, stop } = startedChat();
    server.send(rereadFrame());
    server.failNextAsk();
    server.send(record([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(server.more(), 'the cue re-armed its failed send').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);
    stop();
  });

  it('reread cue waits while hidden and pays on return', () => {
    const { server, chat, stop } = startedChat();
    server.send(rereadFrame());
    chat.leaving();
    server.send(record([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(server.more(), 'the hidden landing asked nothing').toEqual([]);
    chat.showing();
    expect(server.more(), 'the return asks the newest page once').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);
    stop();
  });

  it('walks the floor cursor of an empty reconciled swap page', () => {
    const { server, stop } = startedChat();
    server.send(recordOf('occupant-A', [turn('a1', 'old words'), turn('a2', 'and more')], 'c0'));
    server.send(catchUpOf('occupant-B', [], 'c0'));
    expect(server.more(), 'the empty tail window sends the below-floor read').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: 'c0', turns: MORE_TURNS },
    ]);
    stop();
  });

  it('fresh named catch-up page asks nothing', () => {
    const { server, stop } = startedChat();
    server.send(catchUp([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(server.more(), 'the named catch-up page asks nothing').toEqual([]);
    stop();
  });

  it('loaded catch-up empty asks nothing', () => {
    const { server, stop } = startedChat();
    server.send(record([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(server.more(), 'precondition: the snapshot asked nothing').toEqual([]);
    server.send(catchUp([], null));
    expect(server.more(), 'the loaded empty catch-up asks nothing').toEqual([]);
    stop();
  });

  /**
   * **An empty page with a cursor is a tail window, not an empty seat.** The
   * column sends the below-floor read the transcript answers rather than
   * asking for the newest page again.
   */
  it('walks the floor cursor of an empty snapshot instead of asking for the newest page again', () => {
    const { server, chat, stop } = startedChat();
    server.send(record([], '1'));
    expect(server.more(), 'the empty tail window sends the below-floor read').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
    ]);
    const waiting = get(chat.value);
    expect(waiting.loaded, 'the snapshot loaded the conversation').toBe(true);
    expect(waiting.turns, 'and drew no rows yet').toEqual([]);
    server.send(page([turn('t1', 'the kept conversation')], null));
    const held = get(chat.value);
    expect(held.turns.map((turn) => turn.key)).toEqual(['t1']);
    expect(held.cursor, 'the transcript page ended the floor').toBeNull();
    stop();
  });

  it('ends the floor when the below-floor read yields nothing new', () => {
    const cases: Array<{
      name: string;
      cursor: string | null;
      after: (chat: Chat) => void;
    }> = [
      {
        name: 'ends the floor when the below-floor read answers nothing',
        cursor: null,
        after: (chat) => {
          // The transcript holds no rows to show for this seat: the floor ends
          // rather than leaving the column in its read wait for good.
          const held = get(chat.value);
          expect(held.loaded, 'the empty answer is a loaded answer').toBe(true);
          expect(held.turns, 'nothing to draw').toEqual([]);
          expect(held.cursor, 'the floor ended with nothing below').toBeNull();
          expect(held.reaskAt, 'no retry beat is armed').toBeNull();
          const beat = chat as unknown as { emptyAt: number; emptyBeats: number };
          expect(beat.emptyAt, 'the floor end clears the empty-page beat clock').toBe(0);
          expect(beat.emptyBeats, 'and its consecutive-empty count').toBe(0);
          expect(chat.older(), 'the ended floor asks nothing more').toBe(false);
        },
      },
      {
        name: 'ends the floor when a below-floor read repeats its cursor',
        cursor: '1',
        after: (chat) => {
          const held = get(chat.value);
          expect(held.loaded, 'the landing is a loaded answer').toBe(true);
          expect(held.turns, 'nothing to draw').toEqual([]);
          expect(held.cursor, 'the repeated cursor ends the floor').toBeNull();
          expect(held.reaskAt, 'no retry beat is armed').toBeNull();
          // Returning must not re-walk an ended floor: showing() sends nothing.
          chat.leaving();
          chat.showing();
          expect(chat.older(), 'the stopped floor asks nothing more').toBe(false);
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      server.send(record([], '1'));
      expect(server.more(), `${held.name}: the floor cursor is walked`).toEqual([
        { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
      ]);
      server.send(page([], held.cursor));
      held.after(chat);
      expect(server.more(), `${held.name}: and no second ask went out`).toHaveLength(1);
      stop();
    }
  });

  it('leaves the floor when the below-floor read answers zero-row turns with a next cursor', () => {
    const { server, chat, stop } = startedChat();
    server.send(record([], '1'));
    expect(server.more(), 'precondition: the empty tail walks the floor cursor').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
    ]);
    expect(fold(zeroRowTurn()), 'precondition: the turn folds to zero rows').toEqual([]);

    server.send(page([{ key: 't-child', messages: zeroRowTurn() }], '2'));
    const held = get(chat.value);
    expect(held.turns.length, 'the zero-row page landed a turn').toBeGreaterThan(0);
    expect(held.cursor, 'and carries the next handle').toBe('2');
    expect(floorWaiting(held), 'a page of zero-row turns is not a floor wait').toBe(false);
    stop();
  });

  it('ends the floor when a cancelled prompt empties a window whose cursor was already asked and repeated', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('p1', 'first queued')], 'c0'));
    expect(server.more(), 'precondition: the fresh fill asks above the page').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: 'c0', turns: MORE_TURNS },
    ]);
    server.update({
      prompt_queued: {
        key: ORCHESTRATOR,
        uuid: 'u-first queued',
        source: 'you',
        text: 'first queued',
      },
    });
    // The in-flight fill read repeats the cursor it was asked with.
    server.send(page([], 'c0'));
    const waiting = get(chat.value);
    expect(
      waiting.turns.map((row) => row.key),
      'precondition: the held row stays until the cancel',
    ).toEqual(['p1']);
    expect(waiting.cursor, 'precondition: the repeated cursor stays held on the rows window').toBe(
      'c0',
    );
    expect(waiting.askedFor, 'precondition: the cursor was asked and repeated').toBe('c0');
    expect(server.more(), 'precondition: the repeated cursor sent no further ask').toHaveLength(1);

    server.update({
      prompt_cancel_resolved: { key: ORCHESTRATOR, uuid: 'u-first queued', cancelled: true },
    });
    const ended = get(chat.value);
    expect(ended.turns, 'nothing to draw').toEqual([]);
    expect(ended.cursor, 'the repeated cursor ends the floor').toBeNull();
    expect(ended.askedFor, 'and its ask mark clears').toBeNull();
    expect(ended.reaskAt, 'with no retry beat armed').toBeNull();
    expect(floorWaiting(ended), 'the empty copy is reachable').toBe(false);
    expect(server.more(), 'and no further ask goes out').toHaveLength(1);
    stop();
  });

  it('walks the floor cursor on return when a hidden drop cleared the rows window beat', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'first'), turn('t2', 'second')], 'c0'));
    expect(server.more(), 'precondition: two rows ask nothing on the first landing').toEqual([]);

    expect(chat.older(), 'precondition: the failed read is asked').toBe(true);
    server.send(page([], null));
    const failed = get(chat.value);
    expect(failed.reaskAt, 'precondition: the empty read armed the retry beat').not.toBeNull();
    expect(failed.cursor, 'precondition: the rows window kept its cursor').toBe('c0');

    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'u-first', source: 'you', text: 'first' },
    });
    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'u-second', source: 'you', text: 'second' },
    });
    chat.leaving();
    server.update({
      prompt_cancel_resolved: { key: ORCHESTRATOR, uuid: 'u-first', cancelled: true },
    });
    server.update({
      prompt_cancel_resolved: { key: ORCHESTRATOR, uuid: 'u-second', cancelled: true },
    });
    const dropped = get(chat.value);
    expect(dropped.turns, 'precondition: the cancelled rows left no turns').toEqual([]);
    expect(dropped.cursor, 'precondition: the window is floor-waiting').toBe('c0');
    expect(dropped.reaskAt, 'the rows window beat is cleared with the rows').toBeNull();
    expect(server.more(), 'precondition: the hidden seat asked nothing').toHaveLength(1);

    chat.showing();
    expect(server.more(), 'the return walks the floor cursor immediately').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: 'c0', turns: MORE_TURNS },
      { kind: 'more', conversation: ORCHESTRATOR, before: 'c0', turns: MORE_TURNS },
    ]);
    stop();
  });

  it('keeps the rows window beat when a cancel leaves another turn held', () => {
    vi.useFakeTimers();
    try {
      const { server, chat, stop } = startedChat();
      server.send(page([turn('p1', 'first queued'), turn('p2', 'second queued')], 'c0'));
      expect(server.more(), 'precondition: two rows ask nothing on the first landing').toEqual([]);

      expect(chat.older(), 'precondition: the first failed read goes').toBe(true);
      server.send(page([], null));
      vi.advanceTimersByTime(2_000);
      expect(chat.older(), 'precondition: the second failed read goes after the first beat').toBe(
        true,
      );
      server.send(page([], null));
      const failed = get(chat.value);
      expect(failed.reaskAt, 'precondition: two empty reads armed the doubled beat').not.toBeNull();
      expect(failed.cursor, 'precondition: the rows window kept its cursor').toBe('c0');

      server.update({
        prompt_queued: {
          key: ORCHESTRATOR,
          uuid: 'u-first queued',
          source: 'you',
          text: 'first queued',
        },
      });
      server.update({
        prompt_queued: {
          key: ORCHESTRATOR,
          uuid: 'u-second queued',
          source: 'you',
          text: 'second queued',
        },
      });
      server.update({
        prompt_cancel_resolved: { key: ORCHESTRATOR, uuid: 'u-first queued', cancelled: true },
      });
      const left = get(chat.value);
      expect(
        left.turns.map((row) => row.key),
        'precondition: one held row remains',
      ).toEqual(['p2']);
      expect(left.reaskAt, 'the armed beat stays with the rows window').toBe(failed.reaskAt);
      const beat = chat as unknown as { emptyAt: number; emptyBeats: number };
      expect(beat.emptyAt, 'and the beat clock is retained').toBeGreaterThan(0);
      expect(beat.emptyBeats, 'as is its consecutive-empty count').toBe(2);
      expect(chat.older(), 'a too-soon older read is still paced out').toBe(false);
      vi.advanceTimersByTime(4_000);
      expect(chat.older(), 'and the doubled beat lets the next read go').toBe(true);
      expect(server.more().at(-1), 'on the retained cursor').toEqual({
        kind: 'more',
        conversation: ORCHESTRATOR,
        before: 'c0',
        turns: MORE_TURNS,
      });
      stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it('keeps the floor while its cursor ask is in flight and lets the landing end it', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('p1', 'first queued')], 'c0'));
    expect(server.more(), 'precondition: the fresh fill asks above the page').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: 'c0', turns: MORE_TURNS },
    ]);
    server.update({
      prompt_queued: {
        key: ORCHESTRATOR,
        uuid: 'u-first queued',
        source: 'you',
        text: 'first queued',
      },
    });
    server.update({
      prompt_cancel_resolved: { key: ORCHESTRATOR, uuid: 'u-first queued', cancelled: true },
    });
    const waiting = get(chat.value);
    expect(waiting.turns, 'the cancelled row leaves no turns').toEqual([]);
    expect(waiting.cursor, 'the floor stays while its ask is in flight').toBe('c0');
    expect(waiting.askedFor, 'the in-flight ask marks the floor cursor').toBe('c0');
    expect(floorWaiting(waiting), 'the shortened window stays floor-waiting').toBe(true);
    expect(server.more(), 'and the fold sends no second ask').toHaveLength(1);

    server.send(page([], 'c0'));
    const ended = get(chat.value);
    expect(ended.turns, 'nothing to draw').toEqual([]);
    expect(ended.cursor, 'the in-flight landing ends the floor').toBeNull();
    expect(ended.askedFor, 'and its ask mark clears').toBeNull();
    expect(ended.reaskAt, 'with no retry beat armed').toBeNull();
    expect(floorWaiting(ended), 'the empty copy is reachable').toBe(false);
    expect(server.more(), 'and no further ask goes out').toHaveLength(1);
    stop();
  });

  it('adopts the floor cursor from an empty newest tail on a complete short window and prepends the history below in order', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'the only turn')], null));
    expect(server.more(), 'precondition: the complete short window asks nothing').toEqual([]);
    expect(chat.refresh(), 'precondition: a newest read is asked').toBe(true);

    server.send(page([], '1'));
    const held = get(chat.value);
    expect(
      held.turns.map((row) => row.key),
      'the held row stays above the tail',
    ).toEqual(['t1']);
    expect(held.cursor, 'the empty newest tail adopts its floor cursor').toBe('1');
    expect(server.more(), 'and the below-floor read asks below that floor').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
    ]);

    server.send(page([turn('t0', 'earlier history')], '2'));
    const first = get(chat.value);
    expect(
      first.turns.map((row) => row.key),
      'the below-floor page prepends above the held row, oldest first',
    ).toEqual(['t0', 't1']);
    expect(first.cursor, 'the below-floor page carries the next handle').toBe('2');
    expect(
      server.more(),
      'the plain older landing starts no automatic walk step of its own',
    ).toHaveLength(2);

    expect(chat.older(), 'the reader pulls the page above').toBe(true);
    server.send(page([turn('tm1', 'oldest history')], null));
    const last = get(chat.value);
    expect(
      last.turns.map((row) => row.key),
      'each older page prepends above, oldest first',
    ).toEqual(['tm1', 't0', 't1']);
    expect(last.cursor, 'the chain ends at a null cursor').toBeNull();
    expect(chat.older(), 'nothing more is asked above a null cursor').toBe(false);
    expect(server.more(), 'and no extra ask went out').toHaveLength(3);
    expect(words(chat), 'the history above the window lands').toContain('earlier history');
    stop();
  });

  it('keeps the held order when the adopted-floor page repeats the newest held rows', () => {
    const { server, chat, stop, keys } = adoptedFloor();
    expect(
      get(chat.value).turns.map((row) => row.key),
      'precondition: the complete window holds every turn',
    ).toEqual(keys);
    expect(chat.refresh(), 'precondition: a newest read is asked').toBe(true);
    expect(server.more(), 'precondition: the newest read went out').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);

    server.send(page([], '1'));
    expect(server.more(), 'the empty tail adopts its floor and reads below it').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
    ]);

    // The server answers `before="1"` from the transcript's newest turns: the
    // newest twenty rows repeat and the oldest five stay outside the page.
    server.send(page(turnRange(5, 24), '2'));
    const landed = get(chat.value);
    expect(
      landed.turns.map((row) => row.key),
      'the repeated rows keep their places instead of prepending above the oldest five',
    ).toEqual(keys);
    expect(landed.cursor, 'the below-floor page carries the next handle').toBe('2');
    expect(server.more(), 'the landing arms no extra ask of its own').toHaveLength(2);
    stop();
  });

  it('keeps the held rows before a newer adopted-floor page', () => {
    const { server, chat, stop } = startedChat();
    const keys = turnRange(0, 24).map((row) => row.key);
    server.send(page(stampedRange(0, 4), null));
    expect(
      get(chat.value).turns.map((row) => row.key),
      'precondition: the complete short window holds five turns',
    ).toEqual(keys.slice(0, 5));
    expect(chat.refresh(), 'precondition: a newest read is asked').toBe(true);
    server.send(page([], '1'));
    expect(server.more(), 'the empty tail adopts its floor and reads below it').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
    ]);

    // The transcript's newest twenty turns are all newer than the held five.
    server.send(page(stampedRange(5, 24), '2'));
    const landed = get(chat.value);
    expect(
      landed.turns.map((row) => row.key),
      'the newer page lands after the older held rows, not above them',
    ).toEqual(keys);
    expect(landed.cursor, 'the below-floor page carries the next handle').toBe('2');
    expect(server.more(), 'the landing arms no extra ask of its own').toHaveLength(2);
    stop();
  });

  it('keeps a live tail last when the adopted-floor page repeats the newest held rows', () => {
    const { server, chat, stop, keys } = adoptedFloor();
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('live tail') } });
    const liveKey = get(chat.value).turns.at(-1)?.key;
    expect(liveKey, 'precondition: the live turn is the held tail').toBe('live:u-live tail');
    expect(chat.refresh(), 'precondition: a newest read is asked').toBe(true);
    server.send(page([], '1'));
    expect(server.more(), 'the empty tail adopts its floor and reads below it').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
    ]);

    server.send(page(turnRange(5, 24), '2'));
    const landed = get(chat.value);
    expect(
      landed.turns.map((row) => row.key),
      'the live tail stays the last row',
    ).toEqual([...keys, 'live:u-live tail']);
    expect(landed.turns.at(-1)?.live, 'and is still the live turn').toBe(true);
    expect(landed.cursor, 'the below-floor page carries the next handle').toBe('2');
    expect(server.more(), 'the landing arms no extra ask of its own').toHaveLength(2);
    stop();
  });

  it('walks the adopted floor cursor on return after a hidden empty newest tail', () => {
    const { server, chat, stop, keys } = adoptedFloor();
    expect(chat.refresh(), 'precondition: a newest read is asked').toBe(true);
    chat.leaving();
    server.send(page([], '1'));
    const held = get(chat.value);
    expect(
      held.turns.map((row) => row.key),
      'precondition: the hidden empty tail keeps the rows',
    ).toEqual(keys);
    expect(held.cursor, 'the hidden empty tail adopts its floor cursor').toBe('1');
    expect(server.more(), 'a hidden seat asks nothing for the empty tail').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);

    chat.showing();
    expect(server.more(), 'the return walks the adopted floor cursor').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
    ]);
    server.send(page(turnRange(5, 24), '2'));
    const landed = get(chat.value);
    expect(
      landed.turns.map((row) => row.key),
      'the below-floor page lands in the held order',
    ).toEqual(keys);
    expect(landed.cursor, 'the below-floor page carries the next handle').toBe('2');
    stop();
  });

  it('keeps the adopted floor cursor through a drop or a refusal', () => {
    const cases: Array<{
      name: string;
      step: (server: ReturnType<typeof fakeConnection>, chat: Chat) => void;
      lands: string;
    }> = [
      {
        name: 'keeps the adopted-floor placement when a dropped socket clears the ask',
        step: (server, chat) => {
          server.reach('closed');
          server.reach('open');
          expect(server.more().at(-1), 'the reconnect walks the adopted floor cursor').toEqual({
            kind: 'more',
            conversation: ORCHESTRATOR,
            before: '1',
            turns: MORE_TURNS,
          });
          server.send(page([], '1'));
          expect(get(chat.value).cursor, 'the empty tail keeps the adopted floor cursor').toBe('1');
          expect(chat.older(), 'the reader pulls the page below the floor').toBe(true);
        },
        lands: 'the below-floor page lands in the held order after the drop',
      },
      {
        name: 'keeps the adopted-floor retry on the floor cursor after a refusal',
        step: (server, chat) => {
          server.refuse(
            'more',
            'the conversation is not held yet; asking again may find it',
            ORCHESTRATOR,
          );
          expect(get(chat.value).refused, 'precondition: the refusal stands').not.toBeNull();

          // A refusal makes no timed re-ask: the reader's reopen retries the
          // adopted floor cursor rather than asking the newest page.
          chat.leaving();
          chat.showing();
          expect(server.more().at(-1), 'the reopen walks the adopted floor cursor').toEqual({
            kind: 'more',
            conversation: ORCHESTRATOR,
            before: '1',
            turns: MORE_TURNS,
          });
        },
        lands: 'the below-floor page lands in the held order after the refusal',
      },
    ];

    for (const held of cases) {
      const { server, chat, stop, keys } = adoptedFloor();
      expect(chat.refresh(), `${held.name}: precondition: a newest read is asked`).toBe(true);
      server.send(page([], '1'));
      expect(
        server.more(),
        `${held.name}: precondition: the empty tail walks its floor cursor`,
      ).toEqual([
        { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
        { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
      ]);

      held.step(server, chat);
      server.send(page(turnRange(5, 24), '2'));
      const landed = get(chat.value);
      expect(
        landed.turns.map((row) => row.key),
        `${held.name}: ${held.lands}`,
      ).toEqual(keys);
      expect(landed.cursor, `${held.name}: the below-floor page carries the next handle`).toBe('2');
      stop();
    }
  });

  it('places a late adopted-floor answer after a catch-up supersedes it', () => {
    const { server, chat, stop, keys } = adoptedFloor();
    expect(chat.refresh(), 'precondition: a newest read is asked').toBe(true);
    server.send(page([], '1'));
    expect(server.more(), 'precondition: the empty tail walks its floor cursor').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
    ]);

    server.send(catchUp([], '1'));
    const caught = get(chat.value);
    expect(
      caught.turns.map((row) => row.key),
      'the catch-up keeps the held rows',
    ).toEqual(keys);
    expect(caught.cursor, 'and the floor cursor the adopted read went out for').toBe('1');

    server.send(page(turnRange(5, 24), '2'));
    const landed = get(chat.value);
    expect(
      landed.turns.map((row) => row.key),
      'the superseded answer places its rows into the held order',
    ).toEqual(keys);
    expect(landed.cursor, 'the below-floor page carries the next handle').toBe('2');
    stop();
  });

  it('places a clockless adopted-floor page before newer held rows whatever their keys', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('1111-newer-held', 'the newer held row')], null));
    expect(chat.refresh(), 'precondition: a newest read is asked').toBe(true);
    server.send(page([], '1'));
    expect(server.more(), 'precondition: the empty tail walks its floor cursor').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
    ]);

    server.send(page([turn('9999-older-history', 'the older history row')], '2'));
    const landed = get(chat.value);
    expect(
      landed.turns.map((row) => row.key),
      'the older page row lands above the newer held row',
    ).toEqual(['9999-older-history', '1111-newer-held']);
    expect(landed.cursor, 'the below-floor page carries the next handle').toBe('2');
    stop();
  });

  it('keeps a refused below-floor retry on the floor cursor after a rows window dropped inside its beat', () => {
    vi.useFakeTimers();
    try {
      const { server, chat, stop } = startedChat();
      server.send(page([turn('p1', 'first queued'), turn('p2', 'second queued')], 'c0'));
      expect(server.more(), 'precondition: two rows ask nothing on the first landing').toEqual([]);

      expect(chat.older(), 'precondition: the first failed read goes').toBe(true);
      server.send(page([], null));
      vi.advanceTimersByTime(2_000);
      expect(chat.older(), 'precondition: the second failed read goes after the first beat').toBe(
        true,
      );
      server.send(page([], null));
      const failed = get(chat.value);
      expect(failed.reaskAt, 'precondition: two empty reads armed the doubled beat').not.toBeNull();
      expect(failed.cursor, 'precondition: the rows window kept its cursor').toBe('c0');

      // A newest ask is not beat-gated and goes out while the rows stand.
      expect(chat.refresh(), 'precondition: the newest read is not beat-gated').toBe(true);
      server.update({
        prompt_queued: {
          key: ORCHESTRATOR,
          uuid: 'u-first queued',
          source: 'you',
          text: 'first queued',
        },
      });
      server.update({
        prompt_queued: {
          key: ORCHESTRATOR,
          uuid: 'u-second queued',
          source: 'you',
          text: 'second queued',
        },
      });
      // The cancelled prompts drop the last rows while the newest ask is in flight.
      server.update({
        prompt_cancel_resolved: { key: ORCHESTRATOR, uuid: 'u-first queued', cancelled: true },
      });
      server.update({
        prompt_cancel_resolved: { key: ORCHESTRATOR, uuid: 'u-second queued', cancelled: true },
      });
      const dropped = get(chat.value);
      expect(dropped.turns, 'precondition: the cancel left no turns').toEqual([]);
      expect(dropped.cursor, 'precondition: the cursor stays held').toBe('c0');

      server.refuse('more', 'the conversation is not held yet', ORCHESTRATOR);
      expect(get(chat.value).refused, 'precondition: the refusal stands').not.toBeNull();
      const asked = server.more().length;

      // The reader's retry control, not a timer, reaches the floor cursor.
      expect(chat.retryRefused(), 'the reader retries the refused floor window').toBe(true);
      const more = server.more();
      expect(more, 'the retry reaches the floor cursor').toHaveLength(asked + 1);
      expect(more.at(-1), 'and walks below the floor rather than asking newest').toEqual(
        expect.objectContaining({ kind: 'more', conversation: ORCHESTRATOR, before: 'c0' }),
      );
      stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it('re-asks the newest page when a rows window refused its newest read', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'first held'), turn('t2', 'second held')], 'c0'));
    expect(server.more(), 'precondition: the rows window asks nothing').toEqual([]);
    expect(chat.refresh(), 'precondition: a newest read is asked').toBe(true);
    expect(server.more().at(-1), 'precondition: the read is the newest page').toEqual(
      expect.objectContaining({ kind: 'more', conversation: ORCHESTRATOR, before: null }),
    );

    server.refuse('more', 'the conversation is not held yet', ORCHESTRATOR);
    const refused = get(chat.value);
    expect(refused.refused, 'precondition: the refusal stands').not.toBeNull();
    expect(refused.turns.length, 'precondition: the window holds turns').toBe(2);
    expect(refused.cursor, 'precondition: the window holds an older cursor').toBe('c0');
    const asked = server.more().length;

    expect(
      chat.retryRefused(),
      'the refused rows window retries the refused newest read, not the older cursor',
    ).toBe(true);
    const more = server.more();
    expect(more, 'the retry sends one read').toHaveLength(asked + 1);
    expect(
      more.at(-1),
      'the retry asks the newest page rather than walking the older cursor',
    ).toEqual(expect.objectContaining({ kind: 'more', conversation: ORCHESTRATOR, before: null }));
    stop();
  });

  it('walks the floor cursor for a held return want when a repeated-cursor page leaves the floor waiting', () => {
    const { server, chat, stop } = startedChat();
    server.send(record([], '1'));
    expect(server.more(), 'precondition: the empty tail sends the below-floor read').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
    ]);
    server.send(rereadFrame());
    expect(server.more(), 'the reread waits behind the in-flight read').toHaveLength(1);

    const queued = 'u-queued';
    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: queued, source: 'you', text: 'queued' },
    });
    // The in-flight answer repeats the cursor; its row stays in the pile's
    // hold, leaving the window floor-waiting with askedFor on that cursor.
    server.send(page([{ key: null, messages: [forgedUnder('queued', queued)] }], '1'));
    const held = get(chat.value);
    expect(held.turns, 'precondition: the held-back row draws nothing').toEqual([]);
    expect(held.cursor, 'precondition: the window stays floor-waiting').toBe('1');
    expect(held.askedFor, 'precondition: the repeated cursor is marked asked').toBe('1');
    expect(server.more().at(-1), 'the held return want still walks the floor cursor').toEqual({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: '1',
      turns: MORE_TURNS,
    });
    stop();
  });

  it('walks the adopted floor cursor when a newest ask in flight at the return settles', () => {
    const { server, chat, stop, keys } = adoptedFloor();
    expect(server.more(), 'precondition: the complete short window asks nothing').toEqual([]);

    chat.leaving();
    expect(chat.refresh(), 'precondition: a newest read goes out while hidden').toBe(true);
    server.send(page([], '1'));
    const hidden = get(chat.value);
    expect(hidden.cursor, 'precondition: the hidden empty tail adopts its floor cursor').toBe('1');
    expect(server.more(), 'precondition: the hidden seat asks nothing for the empty tail').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);

    expect(chat.refresh(), 'precondition: a newest ask is in flight at the return').toBe(true);
    chat.showing();
    expect(server.more(), 'the return sends nothing beside the in-flight ask').toHaveLength(2);

    server.send(page([], '1'));
    expect(server.more(), 'the settling newest landing walks the adopted floor cursor').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
    ]);

    server.send(page(turnRange(5, 24), '2'));
    const landed = get(chat.value);
    expect(
      landed.turns.map((row) => row.key),
      'the below-floor page lands in the held order',
    ).toEqual(keys);
    expect(landed.cursor, 'and carries the next handle').toBe('2');
    expect(server.more(), 'the landing arms no further ask').toHaveLength(3);
    stop();
  });

  it('holds the return or reconnect inside the empty-page beat until it passes', () => {
    const cases: Array<{
      name: string;
      askedWhat: string;
      trigger: (server: ReturnType<typeof fakeConnection>, chat: Chat) => void;
      triggerWhat: string;
      newestWhat: string;
    }> = [
      {
        name: 'holds the adopted floor return want through the empty-page beat and clears it after the landing',
        askedWhat: 'precondition: a hidden seat asks nothing',
        trigger: (_server, chat) => {
          chat.showing();
        },
        triggerWhat: 'the return inside the beat sends nothing',
        newestWhat: 'the landing sends no spurious newest read',
      },
      {
        name: 'sends no ask when a reconnect falls inside the empty-page beat and walks the floor cursor after it',
        askedWhat: 'precondition: the hidden seat asked once',
        trigger: (server) => {
          server.reach('closed');
          server.reach('open');
        },
        triggerWhat: 'the reconnect inside the beat sends no ask',
        newestWhat: 'no newest-page ask goes out while the beat holds',
      },
    ];

    vi.useFakeTimers();
    try {
      for (const held of cases) {
        const { server, chat, stop, keys } = adoptedFloor();
        expect(
          server.more(),
          `${held.name}: precondition: the complete short window asks nothing`,
        ).toEqual([]);

        chat.leaving();
        server.send(page([], '1'));
        expect(
          get(chat.value).cursor,
          `${held.name}: precondition: the hidden empty tail adopts its floor cursor`,
        ).toBe('1');

        expect(chat.refresh(), `${held.name}: precondition: a hidden newest read is asked`).toBe(
          true,
        );
        server.send(page([], null));
        const failed = get(chat.value);
        expect(
          failed.cursor,
          `${held.name}: precondition: the failed empty answer keeps the adopted cursor`,
        ).toBe('1');
        expect(
          failed.reaskAt,
          `${held.name}: precondition: the failed empty answer arms the retry beat`,
        ).not.toBeNull();
        expect(server.more(), `${held.name}: ${held.askedWhat}`).toHaveLength(1);

        held.trigger(server, chat);
        expect(server.more(), `${held.name}: ${held.triggerWhat}`).toHaveLength(1);

        vi.advanceTimersByTime(2_000);
        expect(
          chat.older(),
          `${held.name}: the reader pulls the page below the floor after the beat`,
        ).toBe(true);
        expect(
          server.more().at(-1),
          `${held.name}: the pull walks the adopted floor cursor`,
        ).toEqual({
          kind: 'more',
          conversation: ORCHESTRATOR,
          before: '1',
          turns: MORE_TURNS,
        });

        server.send(page(turnRange(5, 24), '2'));
        const landed = get(chat.value);
        expect(
          landed.turns.map((row) => row.key),
          `${held.name}: the adopted-floor page lands in the held order`,
        ).toEqual(keys);
        expect(landed.cursor, `${held.name}: and carries the next handle`).toBe('2');
        expect(newestReads(server), `${held.name}: ${held.newestWhat}`).toBe(1);
        expect(server.more(), `${held.name}: and no further ask goes out`).toHaveLength(2);
        stop();
      }
    } finally {
      vi.useRealTimers();
    }
  });

  it('keeps the reconnect missed read owed to the return when a settling landing clears the floor', () => {
    vi.useFakeTimers();
    try {
      const { server, chat, stop, keys } = adoptedFloor();
      expect(server.more(), 'precondition: the complete short window asks nothing').toEqual([]);

      chat.leaving();
      server.send(page([], '1'));
      expect(
        get(chat.value).cursor,
        'precondition: the hidden empty tail adopts its floor cursor',
      ).toBe('1');

      expect(chat.refresh(), 'precondition: a hidden newest read is asked').toBe(true);
      server.send(page([], null));
      const failed = get(chat.value);
      expect(failed.cursor, 'precondition: the failed empty answer keeps the adopted cursor').toBe(
        '1',
      );
      expect(
        failed.reaskAt,
        'precondition: the failed empty answer arms the retry beat',
      ).not.toBeNull();
      expect(server.more(), 'precondition: the hidden seat asked once').toHaveLength(1);

      server.reach('closed');
      server.reach('open');
      expect(server.more(), 'the reconnect inside the beat sends no ask').toHaveLength(1);

      // The reconnect's record lands while hidden: a fresh row moves the
      // window past the adopted floor cursor and the empty queue listing
      // clears the stale missed flag.
      server.send({
        kind: 'snapshot',
        subject: { session: ORCHESTRATOR },
        push: 'session',
        data: {
          header: {},
          state: { queue: [] },
          conversation: {
            turns: [turn('t25', 'new')],
            cursor: '2',
            compaction_count: 0,
            handoff: null,
          },
        },
      });
      const moved = get(chat.value);
      expect(moved.cursor, 'the settling landing moves the window past the adopted floor').toBe(
        '2',
      );
      expect(
        moved.turns.map((row) => row.key),
        'the fresh row lands after the held rows',
      ).toEqual([...keys, 't25']);
      expect(server.more(), 'the hidden landing asks nothing on its own').toHaveLength(1);

      const asksBefore = server.more().length;
      chat.showing();
      expect(server.more().length, 'the return sends the held missed read').toBe(asksBefore + 1);
      expect(server.more().at(-1), 'the return spends the held missed read once').toEqual({
        kind: 'more',
        conversation: ORCHESTRATOR,
        before: null,
        turns: MORE_TURNS,
      });
      expect(newestReads(server), 'the missed read is the only newest ask after the drop').toBe(2);
      stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it('walks the adopted floor cursor on a reconnect rather than asking the newest page', () => {
    const cases: Array<{
      name: string;
      parts: (server: ReturnType<typeof fakeConnection>, chat: Chat) => void;
    }> = [
      {
        name: 'walks the adopted floor cursor on a reconnect instead of asking the newest page',
        parts: (server) => {
          server.reach('open');
          expect(server.more().at(-1), 'the reconnect walks the adopted floor cursor').toEqual({
            kind: 'more',
            conversation: ORCHESTRATOR,
            before: '1',
            turns: MORE_TURNS,
          });
          expect(newestReads(server), 'with no newest-page ask on the reconnect').toBe(1);
        },
      },
      {
        name: 'walks the adopted floor cursor on a reconnect after a closed-socket return want',
        parts: (server, chat) => {
          // The socket drops and the seat returns while it is still closed: the
          // below-floor read cannot go out, so the return holds a floor want.
          server.refuseAsks();
          chat.showing();
          expect(
            server.more(),
            'precondition: the closed socket sends nothing on the return',
          ).toEqual([
            { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
          ]);

          // The socket reopens: the reconnect walks the adopted floor cursor
          // rather than asking newest, and the empty tail answer spends the
          // want without a newest-page read.
          server.allowAsks();
          server.reach('open');
          expect(server.more().at(-1), 'the reconnect walks the adopted floor cursor').toEqual({
            kind: 'more',
            conversation: ORCHESTRATOR,
            before: '1',
            turns: MORE_TURNS,
          });
          server.send(page([], '1'));
          expect(
            server.more(),
            'the empty tail landing spends the want without a newest-page ask',
          ).toHaveLength(2);
          expect(newestReads(server), 'only the hidden newest read went out').toBe(1);
          expect(get(chat.value).cursor, 'the below-floor answer keeps the floor cursor').toBe('1');

          expect(chat.older(), 'the reader pulls the page below the floor').toBe(true);
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop, keys } = adoptedFloor();
      chat.leaving();
      expect(chat.refresh(), 'precondition: a newest read goes out while hidden').toBe(true);
      server.send(page([], '1'));
      expect(
        get(chat.value).cursor,
        'precondition: the hidden empty tail adopts its floor cursor',
      ).toBe('1');
      expect(
        server.more(),
        'precondition: the hidden seat asks nothing for the empty tail',
      ).toEqual([{ kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS }]);

      server.reach('closed');
      held.parts(server, chat);
      server.send(page(turnRange(5, 24), '2'));
      const landed = get(chat.value);
      expect(
        landed.turns.map((row) => row.key),
        `${held.name}: the below-floor page lands in the held order`,
      ).toEqual(keys);
      expect(landed.cursor, `${held.name}: and carries the next handle`).toBe('2');
      stop();
    }
  });

  it('spends a floor return want on the ended floor without asking the newest page', () => {
    const { server, chat, stop } = startedChat();
    chat.leaving();
    server.send(record([], '1'));
    expect(server.more(), 'precondition: a hidden floor-waiting seat asks nothing').toEqual([]);

    server.reach('closed');
    server.refuseAsks();
    chat.showing();
    expect(server.more(), 'precondition: the closed socket sends nothing on the return').toEqual(
      [],
    );

    server.allowAsks();
    server.reach('open');
    expect(server.more().at(-1), 'the reconnect walks the floor cursor').toEqual({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: '1',
      turns: MORE_TURNS,
    });
    server.send(page([], '1'));
    const ended = get(chat.value);
    expect(ended.cursor, 'the repeated cursor ends the floor').toBeNull();
    expect(floorWaiting(ended), 'the empty copy is reachable').toBe(false);
    expect(
      server.more(),
      'the ended floor sends no newest-page read for the held want',
    ).toHaveLength(1);
    expect(newestReads(server), 'no newest-page read went out').toBe(0);
    stop();
  });

  it('keeps a non-floor return want on the floor read while the adopted-floor beat holds', () => {
    vi.useFakeTimers();
    try {
      const { server, chat, stop, keys } = adoptedFloor();

      chat.leaving();
      server.send(page([], '1'));
      expect(
        get(chat.value).cursor,
        'precondition: the hidden empty tail adopts its floor cursor',
      ).toBe('1');

      // A newest ask is in flight when the seat returns, and a reread arrives:
      // the newest reread read is swallowed and held as a return want.
      expect(chat.refresh(), 'precondition: a newest read goes out while hidden').toBe(true);
      chat.showing();
      expect(server.more(), 'the return sends nothing beside the in-flight ask').toEqual([
        { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
      ]);
      server.send(rereadFrame());
      expect(server.more(), 'the reread waits behind the in-flight ask').toHaveLength(1);

      // The in-flight newest ask settles with an empty failed page: the beat
      // is re-armed, the adopted floor cursor stays held, and the held want
      // is routed to the floor cursor and cleared there. The beat blocks that
      // ask, so no newest-page read goes out, and the reader pulls the page
      // below the floor once the beat has passed.
      server.send(page([], null));
      const failed = get(chat.value);
      expect(failed.cursor, 'precondition: the failed empty answer keeps the adopted cursor').toBe(
        '1',
      );
      expect(failed.reaskAt, 'precondition: the failed answer arms the beat').not.toBeNull();
      expect(
        newestReads(server),
        'the held want sends no newest-page read while the beat holds',
      ).toBe(1);
      expect(server.more(), 'and no ask goes out inside the beat').toHaveLength(1);

      vi.advanceTimersByTime(2_000);
      expect(chat.older(), 'the reader pulls the page below the floor after the beat').toBe(true);
      server.send(page(turnRange(5, 24), '2'));
      const landed = get(chat.value);
      expect(
        landed.turns.map((row) => row.key),
        'the below-floor page lands in the held order',
      ).toEqual(keys);
      expect(newestReads(server), 'no spurious newest read followed').toBe(1);
      stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it('arms no cursor walk for an empty snapshot with a live turn held, and asks nothing', () => {
    const { server, chat, stop } = startedChat();
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('a live row') } });
    server.send(record([], 'c0'));
    const held = get(chat.value);
    expect(held.loaded, 'the snapshot loaded the window').toBe(true);
    expect(held.turns, 'the live turn stays held').toHaveLength(1);
    expect(
      server.more(),
      'no cursor walk is armed; the authoritative snapshot asks nothing',
    ).toEqual([]);
    stop();
  });

  it('walks the moved cursor of a later empty landing', () => {
    const { server, chat, stop } = startedChat();
    server.send(record([], 'c0'));
    expect(server.more(), 'the first floor cursor is walked').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: 'c0', turns: MORE_TURNS },
    ]);
    server.send(page([], 'c1'));
    expect(server.more(), 'the moved cursor is walked next').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: 'c0', turns: MORE_TURNS },
      { kind: 'more', conversation: ORCHESTRATOR, before: 'c1', turns: MORE_TURNS },
    ]);
    const held = get(chat.value);
    expect(held.cursor, 'the moved cursor is held').toBe('c1');
    stop();
  });

  it('walks the floor cursor when the seat returns, not while it is hidden', () => {
    const { server, chat, stop } = startedChat();
    chat.leaving();
    server.send(record([], '1'));
    expect(server.more(), 'a hidden seat pulls nothing').toEqual([]);
    chat.showing();
    expect(server.more(), 'the return walks the floor cursor').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
    ]);
    stop();
  });

  it('walks the floor cursor on a reconnect instead of asking the newest page', () => {
    const { server, stop } = startedChat();
    server.send(record([], '1'));
    expect(server.more(), 'the floor cursor is walked').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
    ]);
    server.reach('closed');
    server.reach('open');
    expect(server.more(), 'the reconnect walks the floor cursor again').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
    ]);
    stop();
  });

  it('asks no newest page on a return after a hidden empty floor-cursor snapshot', () => {
    for (const [name, answer] of [
      ['plain snapshot', record([], '1')],
      ['catch-up snapshot', catchUp([], '1')],
    ] as const) {
      const { server, chat, stop } = startedChat();
      chat.leaving();
      server.send(answer);
      expect(server.more(), `${name}: a hidden seat asks nothing for the snapshot`).toEqual([]);
      server.update({
        chat_appended: { key: ORCHESTRATOR, msg: typed('arrived while hidden') },
      });
      chat.showing();
      expect(server.more(), `${name}: the return asks no newest page for the snapshot`).toEqual([]);
      stop();
    }
  });

  it('keeps the held cursor when a newest page answers an empty tail window after the floor walk', () => {
    const { server, chat, stop } = startedChat();
    server.send(record([], '1'));
    expect(server.more(), 'precondition: the empty snapshot sends the below-floor read').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
    ]);
    server.send(page([turn('t1', 'the kept conversation')], 'r:100:u-9'));
    expect(get(chat.value).cursor, 'precondition: the below-floor page set the cursor').toBe(
      'r:100:u-9',
    );
    server.reach('closed');
    server.reach('open');
    expect(server.more(), 'the reconnect asks the newest page').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);

    // The server's rebuilt tail answers the newest ask with its empty page.
    server.send(page([], '1'));
    const held = get(chat.value);
    expect(
      held.turns.map((row) => row.key),
      'the rows the floor walk landed stay held',
    ).toEqual(['t1']);
    expect(held.cursor, 'the newest empty tail window keeps the cursor the floor walk set').toBe(
      'r:100:u-9',
    );
    expect(held.reaskAt, 'no empty-page beat is armed').toBeNull();
    expect(server.more(), 'and no walk re-asks the floor').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);
    stop();
  });

  it('snapshot for another occupant leaves swap expectation', () => {
    const { server, chat, stop } = startedChat();
    chat.leaving();
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'new' } });
    expect(server.more(), 'the hidden swap asked nothing').toEqual([]);
    server.send(recordOf('other', [turn('o1', 'other words')], 'c1'));
    chat.showing();
    expect(server.more(), 'the return still waits for the new occupant snapshot').toEqual([]);
    stop();
  });

  it('empty page answer keeps a hidden owed deferredAsk', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    chat.leaving();
    server.send(rereadFrame());
    server.send(page([], null));
    expect(server.more(), 'the empty crossing page asked nothing while hidden').toEqual([]);
    chat.showing();
    expect(server.more(), 'the return spends the owed ask once').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);
    stop();
  });

  it('registers an alias from a page or a delta for the next delta', () => {
    const cases: Array<{
      name: string;
      origin: string;
      alias: string;
      first: (server: ReturnType<typeof fakeConnection>) => void;
      second: PageTurn[];
      check: (turns: ReadonlyArray<{ key: string; messages: unknown[] }>) => void;
    }> = [
      {
        name: 'lookup aliases after page settle merges alias-keyed delta',
        origin: 'page',
        alias: 'P',
        first: (server) =>
          server.send(
            page([{ key: 'P', messages: [promptRow('work'), said('answer'), ended()] }], null),
          ),
        second: [{ key: 'P', messages: [promptRow('other'), said('x'), endedAs('r-x')] }],
        check: (turns) => {
          expect(turns[0]?.key, 'page settle: the live key stays').toBe('live:u-work');
          expect(
            idsOf(turns[0]?.messages),
            'page settle: the held frames stay and the new frames joined',
          ).toEqual(['u-work', 'a-answer', 'r-1', 'u-other', 'a-x', 'r-x']);
        },
      },
      {
        name: 'delta-created alias registered for next delta',
        origin: 'delta',
        alias: 'K',
        first: (server) =>
          server.send(delta([{ key: 'K', messages: [promptRow('work'), said('first'), ended()] }])),
        second: [{ key: 'K', messages: [promptRow('other'), said('other-ans')] }],
        check: (turns) => {
          expect(turns[0]?.key, 'delta created: the live key stays').toBe('live:u-work');
          expect(
            JSON.stringify(turns[0]?.messages),
            'delta created: the new frames joined',
          ).toContain('a-other-ans');
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      server.send(page([], null));
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: promptRow('work') } });
      held.first(server);
      const settled = get(chat.value).turns[0];
      expect(
        get(chat.value).turns,
        `${held.name}: precondition: the live turn settled in place`,
      ).toHaveLength(1);
      expect(
        settled?.also,
        `${held.name}: precondition: the ${held.origin} key joined as alias`,
      ).toEqual([held.alias]);
      server.send(delta(held.second));
      const turns = get(chat.value).turns;
      expect(turns, 'the alias-keyed delta merged into the settled turn').toHaveLength(1);
      held.check(turns);
      stop();
    }
  });

  it('empty delta leaves record identity', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one'), turn('t2', 'two')], null));
    const before = get(chat.value);
    server.send(delta([]));
    expect(get(chat.value), 'the empty delta published nothing new').toBe(before);
    stop();
  });

  it('empty delta queued pre-load drains without being kept', () => {
    const { server, chat, stop } = startedChat();
    server.send(delta([]));
    server.send(record([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(
      (chat as unknown as { settledPending: unknown[] }).settledPending,
      'the queued empty delta drained away',
    ).toEqual([]);
    expect(get(chat.value).turns, 'the snapshot loaded').toHaveLength(2);
    server.send(page([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(get(chat.value).turns, 'no stale empty row folded in').toHaveLength(2);
    expect(
      (chat as unknown as { settledPending: unknown[] }).settledPending,
      'nothing remained queued after the landing',
    ).toEqual([]);
    stop();
  });

  it('same-key delta pieces follow page order across rows', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([{ key: 't1', messages: [promptRow('a'), said('x'), promptRow('c')] }], 'c1'));
    server.send(
      delta([
        { key: 't1', messages: [promptRow('a'), promptRow('c')] },
        { key: 't1', messages: [promptRow('c'), promptRow('a'), promptRow('d')] },
      ]),
    );
    const turns = get(chat.value).turns;
    expect(turns, 'one row').toHaveLength(1);
    expect(turns[0]?.key, 'the key stays t1').toBe('t1');
    expect(turns[0]?.also, 'the key joined as its own alias').toEqual(['t1']);
    expect(idsOf(turns[0]?.messages), 'page order places the re-carried frames').toEqual([
      'u-a',
      'a-x',
      'u-c',
      'u-d',
    ]);
    stop();
  });

  it('appended row is mapped for next delta', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([], null));
    server.send(delta([{ key: 't1', messages: [said('f1')] }]));
    server.send(delta([{ key: 't1', messages: [said('f1'), said('f2')] }]));
    const turns = get(chat.value).turns;
    expect(turns, 'the second delta merged into the appended row').toHaveLength(1);
    expect(JSON.stringify(turns[0]?.messages), 'the new frame joined').toContain('a-f2');
    stop();
  });

  it('unchanged delta keeps turn and list identity', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one')], null));
    const before = get(chat.value);
    server.send(delta([{ key: 't1', messages: [promptRow('one')] }]));
    const after = get(chat.value);
    expect(after.turns, 'the turns list stays the same array').toBe(before.turns);
    expect(after.turns[0], 'the unchanged turn keeps its object').toBe(before.turns[0]);
    stop();
  });

  it('subset reordered repeated row keeps held order and identity', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([{ key: 't1', messages: [promptRow('a'), promptRow('b')] }], null));
    const before = get(chat.value).turns[0];
    server.send(delta([{ key: 't1', messages: [promptRow('b'), promptRow('a')] }]));
    const turns = get(chat.value).turns;
    expect(turns, 'one row').toHaveLength(1);
    expect(turns[0], 'the reordered subset keeps the held turn object').toBe(before);
    expect(idsOf(turns[0]?.messages), 'the held order stays').toEqual(['u-a', 'u-b']);
    stop();
  });

  it('replaced row remapped for next delta', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    server.send(delta([{ key: 't1', messages: [said('f1')] }]));
    server.send(delta([{ key: 't1', messages: [said('f2')] }]));
    const turns = get(chat.value).turns;
    expect(turns, 'two rows').toHaveLength(2);
    expect(turns[0]?.key).toBe('t1');
    const drawn = JSON.stringify(turns[0]?.messages);
    expect(drawn, 'the first delta frame stayed').toContain('a-f1');
    expect(drawn, 'and the second joined').toContain('a-f2');
    stop();
  });

  it('fresh appended row keyed for next delta name match', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([], null));
    server.send(delta([{ key: 't1', messages: [said('f1')] }]));
    server.send(delta([{ key: 't1', messages: [said('other')] }]));
    const turns = get(chat.value).turns;
    expect(turns, 'the unrelated keyed delta merged into the appended row').toHaveLength(1);
    expect(turns[0]?.key).toBe('t1');
    const drawn = JSON.stringify(turns[0]?.messages);
    expect(drawn, 'the held frame stays').toContain('a-f1');
    expect(drawn, 'and the new frame joined').toContain('a-other');
    stop();
  });

  it('merges same-key delta rows with no shared frames into one turn', () => {
    const cases: Array<{
      name: string;
      seed: PageTurn[];
      pieces: PageTurn[];
      rowsWhat: string;
      key: string;
      keyWhat: string;
      alias: string[] | null;
      aliasWhat: string;
      idsWhat: string;
      ids: Array<string | null>;
    }> = [
      {
        name: 'repeated keyed row keeps held-only frames',
        seed: [turn('t1', 'one')],
        pieces: [{ key: 't1', messages: [promptRow('other'), said('ans'), ended()] }],
        rowsWhat: 'one row',
        key: 't1',
        keyWhat: 'the held key stays',
        alias: null,
        aliasWhat: 'the held key is not recorded as a fresh alias',
        idsWhat: 'the held-only frame stays and the new frames join',
        ids: ['u-one', 'u-other', 'a-ans', 'r-1'],
      },
      {
        name: 'same-key delta pieces with no shared frames merge',
        seed: [],
        pieces: [
          { key: 'K', messages: [promptRow('a'), said('a-ans'), endedAs('r-a')] },
          { key: 'K', messages: [promptRow('b'), endedAs('r-b')] },
        ],
        rowsWhat: 'the two same-key pieces merged into one row',
        key: 'K',
        keyWhat: 'the piece key names the row',
        alias: ['K'],
        aliasWhat: 'the piece key is recorded once',
        idsWhat: 'both pieces landed',
        ids: ['u-a', 'a-a-ans', 'r-a', 'u-b', 'r-b'],
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      server.send(page(held.seed, null));
      server.send(delta(held.pieces));
      const turns = get(chat.value).turns;
      expect(turns, `${held.name}: ${held.rowsWhat}`).toHaveLength(1);
      expect(turns[0]?.key, `${held.name}: ${held.keyWhat}`).toBe(held.key);
      if (held.alias === null) {
        expect(turns[0]?.also, `${held.name}: ${held.aliasWhat}`).toBeUndefined();
      } else {
        expect(turns[0]?.also, `${held.name}: ${held.aliasWhat}`).toEqual(held.alias);
      }
      expect(idsOf(turns[0]?.messages), `${held.name}: ${held.idsWhat}`).toEqual(held.ids);
      stop();
    }
  });

  it('delta rows with queued prompt held back and skipped', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([{ key: 't1', messages: [forgedUnder('queued', 'q1')] }], null));
    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'q1', source: 'you', text: 'queued' },
    });
    const before = get(chat.value).turns[0];
    expect(before?.messages, 'precondition: the announcement emptied the row').toEqual([]);
    server.send(
      delta([
        { key: 't1', messages: [forgedUnder('queued', 'q1')] },
        { key: 'fresh', messages: [forgedUnder('queued', 'q1')] },
      ]),
    );
    const turns = get(chat.value).turns;
    expect(turns, 'the held-back rows added no turn').toHaveLength(1);
    expect(turns[0], 'the emptied row stayed the same object').toBe(before);
    expect(turns[0]?.messages, 'and carries no queued frame').toEqual([]);
    server.send(
      delta([
        { key: 't1', messages: [forgedUnder('queued', 'q1'), promptRow('keep')] },
        { key: 'fresh', messages: [forgedUnder('queued', 'q1'), promptRow('keep2')] },
      ]),
    );
    const kept = get(chat.value).turns;
    expect(kept, 'the partially held-back rows landed').toHaveLength(2);
    expect(
      kept.map((row) => row.key),
      'the repeated row kept its key and the fresh row opened its own',
    ).toEqual(['t1', 'fresh']);
    expect(
      kept.map((row) => idsOf(row.messages)),
      'only the held-back frames were stripped',
    ).toEqual([['u-keep'], ['u-keep2']]);
    expect(JSON.stringify(kept), 'the queued uuid never reached a row').not.toContain('q1');
    stop();
  });

  it('resolves multi-row deltas onto held and placed rows', () => {
    const cases: Array<{
      name: string;
      rows: string;
      pieces: () => PageTurn[];
      key: string | null;
      frames: Array<{ what: string; frame: string }>;
    }> = [
      {
        name: 'distinct-key chain into placed row',
        rows: 'the chain merged into one row',
        pieces: () => {
          const mid1 = said('mid1');
          const next2 = said('next2');
          const fresh3 = promptRow('fresh3');
          return [
            { key: 'r1', messages: [promptRow('one'), mid1, endedAs('e1')] },
            { key: 'B', messages: [mid1, next2, endedAs('e2')] },
            { key: 'B', messages: [fresh3, endedAs('e3')] },
          ];
        },
        key: null,
        frames: [
          { what: 'mid1 stayed', frame: 'a-mid1' },
          { what: 'next2 joined', frame: 'a-next2' },
          { what: 'fresh3 joined', frame: 'u-fresh3' },
        ],
      },
      {
        name: 'delta row matching held turn then same-key no-share piece',
        rows: 'one row',
        pieces: () => [
          { key: 'r1', messages: [promptRow('one'), said('mid1')] },
          { key: 'r1', messages: [said('mid2')] },
        ],
        key: null,
        frames: [
          { what: 'the match frame stayed', frame: 'a-mid1' },
          { what: 'the same-key piece joined', frame: 'a-mid2' },
        ],
      },
      {
        name: 'two delta rows on one held turn keep both frames',
        rows: 'one row',
        pieces: () => [
          { key: 'r1', messages: [promptRow('one'), said('mid1')] },
          { key: 't1', messages: [said('mid2')] },
        ],
        key: 't1',
        frames: [
          { what: 'the matched frame stayed', frame: 'a-mid1' },
          { what: 'the second row frame joined', frame: 'a-mid2' },
        ],
      },
      {
        name: 'foundToken fallback keeps later row matching changed working row',
        rows: 'both rows merged into one',
        pieces: () => [
          { key: 't1', messages: [promptRow('one'), said('mid'), ended()] },
          { key: 'other', messages: [said('mid'), said('next'), endedAs('r-2')] },
        ],
        key: 't1',
        frames: [
          { what: 'the shared frame stayed', frame: 'a-mid' },
          { what: 'the later row frame joined', frame: 'a-next' },
        ],
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      server.send(page([turn('t1', 'one')], null));
      server.send(delta(held.pieces()));
      const turns = get(chat.value).turns;
      expect(turns, `${held.name}: ${held.rows}`).toHaveLength(1);
      if (held.key !== null) {
        expect(turns[0]?.key, `${held.name}: the held key stays`).toBe(held.key);
      }
      const drawn = JSON.stringify(turns[0]?.messages);
      for (const frame of held.frames) {
        expect(drawn, `${held.name}: ${frame.what}`).toContain(frame.frame);
      }
      stop();
    }
  });

  it('merges a counter-opening delta only on a folded run start', () => {
    const cases: Array<{
      name: string;
      seed: PageTurn[];
      at: number;
      count: number;
      countWhat: string;
      index: number;
      key: string;
      check?: (row: { key: string; messages: unknown[] } | undefined, name: string) => void;
    }> = [
      {
        name: 'counter-opening delta with non-folded last turn appends',
        seed: [{ key: 't1', messages: [promptRow('work'), said('one')] }],
        at: 5,
        count: 2,
        countWhat: 'the counter opened its own row',
        index: 1,
        key: 'd1',
        check: (row, name) => {
          expect(idsOf(row?.messages), `${name}: the counter frames`).toEqual(['thinking-5']);
        },
      },
      {
        name: 'counter before folded run appends not merges',
        seed: [{ key: 't1', messages: [promptRow('work'), folded(10, 20, 100)] }],
        at: 5,
        count: 2,
        countWhat: 'the earlier counter opened its own row',
        index: 1,
        key: 'd1',
      },
      {
        name: 'counter after folded run appends not merges',
        seed: [{ key: 't1', messages: [promptRow('work'), folded(10, 20, 100)] }],
        at: 25,
        count: 2,
        countWhat: 'the later counter opened its own row',
        index: 1,
        key: 'd1',
      },
      {
        name: 'counter on folded run start merges',
        seed: [{ key: 't1', messages: [promptRow('work'), folded(10, 20, 100)] }],
        at: 10,
        count: 1,
        countWhat: 'the on-run counter continued the folded turn',
        index: 0,
        key: 't1',
        check: (row, name) => {
          expect(JSON.stringify(row?.messages), `${name}: the folded run stayed`).toContain(
            'thinking-20',
          );
        },
      },
      {
        name: 'counter-opening delta on empty conversation appends',
        seed: [],
        at: 5,
        count: 1,
        countWhat: 'the counter opened one row',
        index: 0,
        key: 'd1',
        check: (row, name) => {
          expect(idsOf(row?.messages), `${name}: the counter frames`).toEqual(['thinking-5']);
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      server.send(page(held.seed, null));
      server.send(delta([{ key: 'd1', messages: [clocked(held.at, 10)] }]));
      const turns = get(chat.value).turns;
      expect(turns, `${held.name}: ${held.countWhat}`).toHaveLength(held.count);
      expect(turns[held.index]?.key, `${held.name}: the counter row key`).toBe(held.key);
      held.check?.(turns[held.index], held.name);
      stop();
    }
  });

  it('found match not overwritten by continues', () => {
    const { server, chat, stop } = startedChat();
    server.send(
      page(
        [
          { key: 't1', messages: [promptRow('one'), clocked(15, 10)] },
          { key: 't2', messages: [promptRow('two'), folded(10, 20, 100)] },
        ],
        null,
      ),
    );
    const before = get(chat.value).turns;
    expect(before, 'precondition: two held turns').toHaveLength(2);
    server.send(delta([{ key: 'x', messages: [clocked(15, 10), said('extra')] }]));
    const turns = get(chat.value).turns;
    expect(turns, 'still two turns').toHaveLength(2);
    expect(turns[1], 'the folded tail turn is untouched').toBe(before[1]);
    expect(
      JSON.stringify(turns[0]?.messages),
      'the matched turn received the extra frame',
    ).toContain('a-extra');
    stop();
  });

  it('live preference among hits-and-shares candidates', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([], null));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: promptRow('live') } });
    server.send(delta([{ key: 'n', messages: [promptRow('other')] }]));
    const before = get(chat.value).turns;
    expect(
      before.map((row) => row.key),
      'precondition: live then newer held',
    ).toEqual(['live:u-live', 'n']);
    server.send(
      delta([{ key: 'copy', messages: [promptRow('live'), promptRow('other'), said('extra')] }]),
    );
    const turns = get(chat.value).turns;
    expect(turns, 'still two turns').toHaveLength(2);
    expect(turns[0]?.key, 'the live candidate won').toBe('live:u-live');
    expect(JSON.stringify(turns[0]?.messages), 'the copy merged into the live turn').toContain(
      'a-extra',
    );
    expect(turns[1]?.key, 'the newer turn kept its key').toBe('n');
    expect(idsOf(turns[1]?.messages), 'the newer turn kept its own frame').toEqual(['u-other']);
    expect(JSON.stringify(turns[1]?.messages), 'the newer turn is untouched').not.toContain(
      'a-extra',
    );
    stop();
  });

  it('prefers the hits and folded match over shares-only candidates', () => {
    const cases: Array<{
      name: string;
      seed: (server: ReturnType<typeof fakeConnection>) => void;
      beforeWhat: string;
      beforeKeys: string[];
      copy: PageTurn[];
      after: (turns: ReadonlyArray<{ key: string; messages: unknown[] }>, name: string) => void;
    }> = [
      {
        name: 'folded live shares candidate vs newer hits candidate',
        seed: (server) => {
          server.send(delta([{ key: 'n', messages: [promptRow('n-frame')] }]));
          server.update({ chat_appended: { key: ORCHESTRATOR, msg: promptRow('l-open') } });
          server.update({ chat_appended: { key: ORCHESTRATOR, msg: clocked(3, 10) } });
        },
        beforeWhat: 'precondition: older id turn then live newer',
        beforeKeys: ['n', 'live:u-l-open'],
        copy: [{ key: 'copy', messages: [promptRow('n-frame'), folded(0, 9, 100)] }],
        after: (turns, name) => {
          expect(turns[0]?.key, `${name}: the older id-hit turn won`).toBe('n');
          expect(JSON.stringify(turns[0]?.messages), `${name}: the copy merged into it`).toContain(
            'thinking-9',
          );
          expect(turns[1]?.key, `${name}: the live shares-only turn stayed`).toBe('live:u-l-open');
          const live = JSON.stringify(turns[1]?.messages);
          expect(live, `${name}: with its raw counter`).toContain('thinking-3');
          expect(live, `${name}: and none of the copy`).not.toContain('thinking-9');
        },
      },
      {
        name: 'folded scans do not overwrite a found match',
        seed: (server) => {
          server.update({ chat_appended: { key: ORCHESTRATOR, msg: promptRow('l2-open') } });
          server.update({ chat_appended: { key: ORCHESTRATOR, msg: clocked(3, 10) } });
          server.send(delta([{ key: 'n', messages: [promptRow('n-frame')] }]));
        },
        beforeWhat: 'precondition: live older then newer id turn',
        beforeKeys: ['live:u-l2-open', 'n'],
        copy: [{ key: 'copy', messages: [promptRow('n-frame'), folded(0, 9, 100)] }],
        after: (turns, name) => {
          expect(turns[0]?.key, `${name}: the live shares-only turn stayed`).toBe('live:u-l2-open');
          const live = JSON.stringify(turns[0]?.messages);
          expect(live, `${name}: with its raw counter`).toContain('thinking-3');
          expect(live, `${name}: and none of the copy`).not.toContain('thinking-9');
          expect(turns[1]?.key, `${name}: the id-hit turn won`).toBe('n');
          expect(JSON.stringify(turns[1]?.messages), `${name}: and received the copy`).toContain(
            'thinking-9',
          );
        },
      },
      {
        name: 'folded match not overwritten by newer shares-only turn',
        seed: (server) => {
          server.update({ chat_appended: { key: ORCHESTRATOR, msg: promptRow('l-open') } });
          server.update({ chat_appended: { key: ORCHESTRATOR, msg: clocked(3, 10) } });
          server.send(delta([{ key: 'n', messages: [clocked(4, 10)] }]));
        },
        beforeWhat: 'precondition: live older then newer counter turn',
        beforeKeys: ['live:u-l-open', 'n'],
        copy: [{ key: 'copy', messages: [folded(0, 9, 100)] }],
        after: (turns, name) => {
          expect(turns[0]?.key, `${name}: the live folded match won`).toBe('live:u-l-open');
          const live = JSON.stringify(turns[0]?.messages);
          expect(live, `${name}: and received the folded run`).toContain('thinking-9');
          expect(live, `${name}: without its covered raw counter`).not.toContain('thinking-3');
          expect(turns[1]?.key, `${name}: the newer counter turn stayed`).toBe('n');
          const newer = JSON.stringify(turns[1]?.messages);
          expect(newer, `${name}: with its raw counter`).toContain('thinking-4');
          expect(newer, `${name}: and none of the copy`).not.toContain('thinking-9');
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      server.send(page([], null));
      held.seed(server);
      const before = get(chat.value).turns;
      expect(
        before.map((row) => row.key),
        `${held.name}: ${held.beforeWhat}`,
      ).toEqual(held.beforeKeys);
      server.send(delta(held.copy));
      const turns = get(chat.value).turns;
      expect(turns, `${held.name}: still two turns`).toHaveLength(2);
      held.after(turns, held.name);
      stop();
    }
  });

  it('unmatched folded delta with live turn appends', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([], null));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: promptRow('live') } });
    server.send(delta([{ key: 'f', messages: [folded(0, 9, 100)] }]));
    const turns = get(chat.value).turns;
    expect(turns, 'the unmatched folded row opened its own turn').toHaveLength(2);
    expect(turns[0]?.key, 'the live turn stayed').toBe('live:u-live');
    expect(idsOf(turns[0]?.messages), 'the live turn kept its own frame').toEqual(['u-live']);
    expect(JSON.stringify(turns[0]?.messages), 'without the folded run').not.toContain(
      'thinking-9',
    );
    expect(turns[1]?.key, 'the folded row was appended').toBe('f');
    expect(idsOf(turns[1]?.messages)).toEqual(['thinking-9']);
    stop();
  });

  it('non-live folded match merges through shares scan', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([{ key: 't1', messages: [promptRow('one'), clocked(3, 10)] }], null));
    server.send(delta([{ key: 'f', messages: [folded(0, 9, 100)] }]));
    const turns = get(chat.value).turns;
    expect(turns, 'the folded copy merged into the held turn').toHaveLength(1);
    expect(turns[0]?.key).toBe('t1');
    expect(idsOf(turns[0]?.messages), 'the raw covered counter was replaced').toEqual([
      'u-one',
      'thinking-9',
    ]);
    stop();
  });

  it('keeps a split piece row settled and merges later rows into it', () => {
    const cases: Array<{
      name: string;
      extra: PageTurn[];
      after: (turns: ReadonlyArray<Turn>, name: string) => void;
    }> = [
      {
        name: 'split piece row is settled not live',
        extra: [],
        after: (turns, name) => {
          const piece = turns[0] as NonNullable<(typeof turns)[0]>;
          expect(beingWritten(piece), `${name}: the earlier piece row is settled`).toBe(false);
          expect(inFlight(piece), `${name}: and not in flight`).toBe(false);
          expect(idsOf(piece.messages), `${name}: the earlier row gained its frame`).toEqual([
            'u-a',
            'a-a-new',
          ]);
        },
      },
      {
        name: 'later same-key row merges into split piece row',
        extra: [{ key: 't1', messages: [said('a-second')] }],
        after: (turns, name) => {
          const drawn = JSON.stringify(turns[0]?.messages);
          expect(drawn, `${name}: the split frame stayed`).toContain('a-a-new');
          expect(drawn, `${name}: and the later same-key frame joined`).toContain('a-a-second');
        },
      },
      {
        name: 'later distinct-key row matching split piece row merges',
        extra: [{ key: 'z', messages: [said('a-new'), said('extra-z')] }],
        after: (turns, name) => {
          const drawn = JSON.stringify(turns[0]?.messages);
          expect(drawn, `${name}: the split frame stayed`).toContain('a-a-new');
          expect(drawn, `${name}: and the distinct-key row joined`).toContain('a-extra-z');
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      server.send(page([{ key: 't1', messages: [promptRow('a')] }], null));
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('b') } });
      server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('b-answer') } });
      server.send(
        delta([
          {
            key: null,
            messages: [typed('a'), said('a-new'), said('b-answer'), endedAs('r-b')],
          },
          ...held.extra,
        ]),
      );
      const turns = get(chat.value).turns;
      expect(
        turns.map((row) => row.key),
        `${held.name}: the split kept two rows`,
      ).toEqual(['t1', 'live:u-b']);
      held.after(turns, held.name);
      stop();
    }
  });

  it('non-live held turn delta applies pairHookRuns', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([{ key: 't1', messages: [promptRow('one')] }], null));
    server.send(
      delta([
        {
          key: 'x',
          messages: [promptRow('one'), hook('h1', 'hook_started'), hookCopy('h1'), ended()],
        },
      ]),
    );
    const turns = get(chat.value).turns;
    expect(turns, 'one row').toHaveLength(1);
    const drawn = JSON.stringify(turns[0]?.messages);
    expect(drawn, 'the live hook stayed').toContain('hook_started');
    expect(drawn, 'the transcript hook copy was paired away').not.toContain('"transcript":true');
    stop();
  });

  it('live grown-zero row keeps raw prepared row', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([], null));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: promptRow('work') } });
    server.send(
      delta([
        {
          key: 'p',
          messages: [promptRow('work'), hook('h1', 'hook_started'), hookCopy('h1'), ended()],
        },
      ]),
    );
    const turns = get(chat.value).turns;
    expect(turns, 'the live turn settled in place').toHaveLength(1);
    const drawn = JSON.stringify(turns[0]?.messages);
    expect(drawn, 'the live hook stayed').toContain('hook_started');
    expect(drawn, 'and the transcript hook copy stayed').toContain('"transcript":true');
    stop();
  });

  it('single-match also records exactly the piece key', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([], null));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: promptRow('work') } });
    server.send(delta([{ key: 'S', messages: [promptRow('work'), said('extra'), ended()] }]));
    const turns = get(chat.value).turns;
    expect(turns, 'one row').toHaveLength(1);
    expect(turns[0]?.key).toBe('live:u-work');
    expect(turns[0]?.also, 'only the piece key is recorded').toEqual(['S']);
    stop();
  });

  it('mergeInto alias adds and keeps identity', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([], null));
    const pG = promptRow('go');
    const sO = said('one');
    const eR = endedAs('r-a');
    server.send(
      delta([
        { key: 'K', messages: [pG, sO, eR] },
        { key: 'B', messages: [pG, sO, eR] },
      ]),
    );
    const first = get(chat.value).turns;
    expect(first, 'same frames merged into one row').toHaveLength(1);
    expect(first[0]?.key).toBe('K');
    expect(first[0]?.also, 'the later alias is recorded without a sentinel').toEqual(['B']);
    server.send(
      delta([
        { key: 'K', messages: [pG, sO, eR] },
        { key: 'K', messages: [pG, sO, eR] },
      ]),
    );
    const afterAlias = get(chat.value).turns[0];
    expect(afterAlias?.also, 'the key joins the alias list').toEqual(['B', 'K']);
    server.send(
      delta([
        { key: 'K', messages: [pG, sO, eR] },
        { key: 'K', messages: [pG, sO, eR] },
      ]),
    );
    expect(get(chat.value).turns[0], 'the unchanged merge keeps its object').toBe(afterAlias);
    stop();
  });

  it('borrowed piece ownFrames folded counter not duplicated', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([], null));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('l-open') } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: clocked(5, 10) } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: said('l-frame') } });
    server.send(page([{ key: 't1', messages: [promptRow('a')] }], null));
    expect(
      get(chat.value).turns.map((row) => row.key),
      'precondition: the live turn opened',
    ).toEqual(['t1', 'live:a-l-open']);
    server.send(
      delta([
        {
          key: null,
          messages: [promptRow('a'), folded(0, 9, 100), said('l-frame'), endedAs('r-l')],
        },
      ]),
    );
    const turns = get(chat.value).turns;
    expect(
      turns.map((row) => row.key),
      'the split kept both rows',
    ).toEqual(['t1', 'live:a-l-open']);
    expect(JSON.stringify(turns[0]?.messages), 'the earlier piece gained the folded run').toContain(
      'thinking-9',
    );
    const later = JSON.stringify(turns[1]?.messages);
    expect(later, 'the live row keeps its opening').toContain('a-l-open');
    expect(later, 'and its closing frame').toContain('a-l-frame');
    expect(later, 'and the result').toContain('r-l');
    expect(later, 'the raw covered counter is not duplicated').not.toContain('thinking-5');
    stop();
  });

  it('live field spread keeps before and running', () => {
    const run = (messages: unknown[]) =>
      onFreshChat((server, chat) => {
        server.send(page([], null));
        server.update({ chat_appended: { key: ORCHESTRATOR, msg: promptRow('live') } });
        server.send(recordOf('occupant', [], null, true));
        expect(
          get(chat.value).turns.at(-1)?.running,
          'precondition: the record marks the turn running',
        ).toBe(true);
        server.send(
          page(
            [
              {
                key: 't-live',
                messages: [promptRow('live'), bigSaid('a-big', bigText('answer', 5))],
              },
            ],
            'c-handle',
          ),
        );
        const stamped = get(chat.value).turns.at(-1);
        expect(stamped?.before, 'precondition: the page stamped the handle').toBe('c-handle');
        expect(stamped?.running, 'precondition: the running mark survived the page').toBe(true);
        server.send(delta([{ key: null, messages }]));
        return get(chat.value).turns.at(-1);
      });
    const grown = run([promptRow('live'), ended()]);
    expect(grown?.before, 'the grown settle kept the page handle').toBe('c-handle');
    expect(grown?.running, 'and the running mark').toBe(true);
    const unchanged = run([promptRow('live'), bigSaid('a-big', bigText('answer', 5))]);
    expect(unchanged?.before, 'the grown-zero settle kept the page handle').toBe('c-handle');
    expect(unchanged?.running, 'and the running mark').toBe(true);
  });

  it('unturned counter covered by page folded run is not ridden raw', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([], null));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: clocked(5, 10) } });
    server.send(delta([{ key: 't1', messages: [promptRow('work'), folded(0, 9, 100)] }]));
    const turns = get(chat.value).turns;
    expect(turns, 'one row').toHaveLength(1);
    expect(idsOf(turns[0]?.messages), 'the covered counter was not ridden raw').toEqual([
      'u-work',
      'thinking-9',
    ]);
    stop();
  });

  it('unturned hook with no drawn row does not throw and stays unturned', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([], null));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: hook('h1', 'hook_started') } });
    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'u-q', source: 'you', text: 'queued' },
    });
    server.send(delta([{ key: 'x', messages: [forgedUnder('queued', 'u-q')] }]));
    expect(get(chat.value).turns, 'no drawn row left the turns empty').toEqual([]);
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: promptRow('after') } });
    const turns = get(chat.value).turns;
    expect(turns, 'the new prompt opened one turn').toHaveLength(1);
    const drawn = JSON.stringify(turns[0]?.messages);
    expect(drawn, 'carrying the kept hook frame').toContain('h1');
    expect(drawn, 'and the prompt').toContain('u-after');
    stop();
  });

  it('unturned bytes stay finite with held-back delta', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([], null));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: clocked(5, 10) } });
    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'u-q', source: 'you', text: 'queued' },
    });
    const before = get(chat.value);
    expect(Number.isFinite(before.bytes), 'precondition: bytes are finite').toBe(true);
    server.send(delta([{ key: 'x', messages: [forgedUnder('queued', 'u-q')] }]));
    const after = get(chat.value);
    expect(Number.isFinite(after.bytes), 'bytes stayed finite').toBe(true);
    expect(after.bytes, 'and unchanged by the held-back delta').toBe(before.bytes);
    stop();
  });

  it('unturned cleared when page carries every frame', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([], null));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: clocked(5, 10) } });
    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'thinking-9', source: 'you', text: 'queued' },
    });
    server.send(delta([{ key: 'x', messages: [folded(0, 9, 100)] }]));
    expect(get(chat.value).turns, 'the held-back row drew nothing').toEqual([]);
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: promptRow('after') } });
    const turns = get(chat.value).turns;
    expect(turns, 'the new prompt opened one turn').toHaveLength(1);
    expect(idsOf(turns[0]?.messages), 'the covered unturned frame was cleared').toEqual([
      'u-after',
    ]);
    stop();
  });

  it('ridden frame healed once when page carries its copy', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([], null));
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: clocked(5, 10) } });
    server.send(delta([{ key: 't1', messages: [promptRow('work'), ended()] }]));
    expect(
      JSON.stringify(get(chat.value).turns),
      'precondition: the counter rode the delta',
    ).toContain('thinking-5');
    const row = {
      key: 't1',
      messages: [promptRow('work'), ended(), clocked(5, 40)],
    };
    server.send(page([row], null));
    const turns = get(chat.value).turns;
    const drawn = JSON.stringify(turns);
    expect(drawn.split('thinking-5').length - 1, 'thinking-5 appears exactly once').toBe(1);
    expect(drawn, 'the page copy replaced the ridden frame').toContain('"estimated_tokens":40');
    expect(drawn, 'the stale ridden copy is gone').not.toContain('"estimated_tokens":10');
    stop();
  });

  it('hidden settle delta trims the window', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([], null));
    chat.leaving();
    server.send(delta([{ key: 'a', messages: [promptRow('a')] }]));
    server.send(delta([{ key: 'b', messages: [bigSaid('a-b', bigText('b', 5))] }]));
    server.send(delta([{ key: 'c', messages: [bigSaid('a-c', bigText('c', 5))] }]));
    const held = get(chat.value);
    expect(held.bytes, 'the hidden window is inside the byte budget').toBeLessThanOrEqual(
      HISTORY_WINDOW_BYTES,
    );
    expect(
      held.turns.map((row) => row.key),
      'only the newest row fits the budget',
    ).toEqual(['c']);
    stop();
  });

  it('keeps a delta landing BLOCK when the window is trimmed', () => {
    const cases: Array<{
      name: string;
      t2: unknown[];
      delta: PageTurn[];
      check?: (chat: Chat, name: string) => void;
    }> = [
      {
        name: 'atNamed delta-replaced row keeps landing BLOCK on trim',
        t2: [promptRow('b')],
        delta: [
          { key: 't1', messages: [promptRow('a'), bigSaid('a-big1', bigText('big1', 5))] },
          { key: 'x', messages: [promptRow('b'), bigSaid('a-big2', bigText('big2', 4))] },
        ],
      },
      {
        name: 'single-match delta row keeps landing BLOCK on trim',
        t2: [promptRow('b')],
        delta: [
          { key: 'x', messages: [promptRow('a'), bigSaid('a-big1', bigText('big1', 5))] },
          { key: 't2', messages: [promptRow('b'), bigSaid('a-big2', bigText('big2', 4))] },
        ],
      },
      {
        name: 'split-piece delta row keeps landing BLOCK on trim',
        t2: [promptRow('b'), said('b-answer')],
        delta: [
          {
            key: null,
            messages: [
              typed('a'),
              bigSaid('a-big-piece', bigText('piece', 5)),
              said('b-answer'),
              bigSaid('a-big-match', bigText('match', 4)),
            ],
          },
        ],
        check: (chat, name) => {
          expect(
            get(chat.value).turns.map((row) => row.key),
            `${name}: the carried split replaced both older rows`,
          ).toEqual(['t1', 't2', 's1']);
        },
      },
    ];

    for (const held of cases) {
      const { server, chat, stop } = startedChat();
      server.send(page([{ key: 's1', messages: [promptRow('s')] }], 'c0'));
      server.send(
        page(
          [
            { key: 't1', messages: [promptRow('a')] },
            { key: 't2', messages: held.t2 },
          ],
          'c1',
        ),
      );
      expect(
        get(chat.value).turns.map((row) => row.key),
        `${held.name}: the older rows sit above the newest page floor`,
      ).toEqual(['t1', 't2', 's1']);
      server.send(delta(held.delta));
      held.check?.(chat, held.name);
      expect(
        get(chat.value).bytes,
        `${held.name}: the delta landed over the window`,
      ).toBeGreaterThan(HISTORY_WINDOW_BYTES);
      chat.trim();
      const trimmed = get(chat.value);
      expect(
        trimmed.turns.map((row) => row.key),
        `${held.name}: the landing run was dropped whole`,
      ).toEqual(['s1']);
      expect(
        trimmed.bytes,
        `${held.name}: the kept window is inside the budget`,
      ).toBeLessThanOrEqual(HISTORY_WINDOW_BYTES);
      stop();
    }
  });

  it('replaced shown asks no page and an empty pushed landing asks nothing', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'new' } });
    expect(server.more(), 'the swap asked a newest page').toEqual([]);
    server.send(catchUp([], null));
    chat.leaving();
    chat.showing();
    expect(server.more(), 'the empty pushed landing asked anything').toEqual([]);
    stop();
  });

  it('beforeOutside route for later merged row', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([], null));
    for (const msg of [promptRow('open'), folded(0, 9, 100), said('l-frame')]) {
      server.update({ chat_appended: { key: ORCHESTRATOR, msg } });
    }
    const held = get(chat.value).turns;
    expect(
      held.map((row) => row.key),
      'precondition: the live turn carries the open, the folded run and the frame',
    ).toEqual(['live:u-open']);
    expect(
      idsOf(held[0]?.messages),
      'precondition: the folded run sits between the page frames',
    ).toEqual(['u-open', 'thinking-9', 'a-l-frame']);
    server.send(
      delta([
        { key: 'r1', messages: [promptRow('open')] },
        { key: 'r2', messages: [said('l-frame')] },
      ]),
    );
    const turns = get(chat.value).turns;
    expect(
      turns.map((row) => row.key),
      'the two delta rows merged into the live turn',
    ).toEqual(['live:u-open']);
    expect(
      idsOf(turns[0]?.messages),
      'the re-carried frame stays after the drawn-only folded run',
    ).toEqual(['u-open', 'thinking-9', 'a-l-frame']);
    expect(turns[0]?.also, 'both route keys joined as aliases').toEqual(['r1', 'r2']);
    stop();
  });

  it('a hidden refused subscribe leaves a pending reread cue for the pushed record', () => {
    const { server, chat, stop } = startedChat();
    server.send(rereadFrame());
    expect(server.more(), 'the cue waits for the load').toEqual([]);
    chat.leaving();
    server.refuse('subscribe', 'x', ORCHESTRATOR);
    expect(server.more(), 'the hidden refusal asked nothing').toEqual([]);
    chat.showing();
    expect(server.more(), 'the return asked the newest page').toEqual([]);
    server.send(catchUp([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(server.more(), 'the pushed record fired the cue once').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);
    stop();
  });

  it('a seatless refusal asks no page', () => {
    const { server, stop } = startedChat();
    server.send(page([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(server.more(), 'precondition: the loaded page asked nothing').toEqual([]);
    server.reach('closed');
    server.refuse('subscribe', 'x');
    expect(server.more(), 'the seatless refusal asked a page').toEqual([]);
    server.send(page([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(server.more(), 'the landing asked a page').toEqual([]);
    stop();
  });

  it('folded-coverage delta matches by run', () => {
    const run = (messages: unknown[]) =>
      onFreshChat((server, chat) => {
        server.send(page([], null));
        server.update({ chat_appended: { key: ORCHESTRATOR, msg: promptRow('l-open') } });
        server.update({ chat_appended: { key: ORCHESTRATOR, msg: clocked(3, 10) } });
        server.send(delta([{ key: 'm', messages }]));
        return get(chat.value).turns;
      });
    const mixed = run([folded(0, 9, 100), said('after')]);
    expect(mixed, 'the mixed folded row merged into the live turn').toHaveLength(1);
    const mixedDrawn = JSON.stringify(mixed[0]?.messages);
    expect(mixedDrawn, 'carrying the folded run').toContain('thinking-9');
    expect(mixedDrawn, 'and the plain frame').toContain('a-after');
    expect(mixedDrawn, 'without the covered raw counter').not.toContain('thinking-3');
    const foldedOnly = run([folded(0, 9, 100)]);
    expect(foldedOnly, 'the folded-only row merged into the live turn').toHaveLength(1);
    const foldedDrawn = JSON.stringify(foldedOnly[0]?.messages);
    expect(foldedDrawn, 'carrying the folded run').toContain('thinking-9');
    expect(foldedDrawn, 'without the covered raw counter').not.toContain('thinking-3');
  });

  it('delta row sharing only words with id-less row does not match', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([{ key: 't1', messages: [forged('echo')] }], null));
    server.send(delta([{ key: 'x', messages: [folded(0, 9, 100), forged('echo')] }]));
    const turns = get(chat.value).turns;
    expect(turns, 'the words-only row opened its own turn').toHaveLength(2);
    expect(turns.map((row) => row.key)).toEqual(['t1', 'x']);
    stop();
  });

  it('id-overlap beats shares-only match across turns', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([{ key: 't1', messages: [promptRow('one')] }], null));
    server.send(delta([{ key: 't2', messages: [promptRow('two'), clocked(3, 10)] }]));
    server.send(
      delta([{ key: 'x', messages: [promptRow('one'), folded(0, 9, 100), said('extra')] }]),
    );
    const turns = get(chat.value).turns;
    expect(turns, 'still two turns').toHaveLength(2);
    expect(turns[0]?.key).toBe('t1');
    const first = JSON.stringify(turns[0]?.messages);
    expect(first, 'the id-hit turn received the copy').toContain('a-extra');
    expect(first, 'and the folded run').toContain('thinking-9');
    expect(turns[1]?.key).toBe('t2');
    const second = JSON.stringify(turns[1]?.messages);
    expect(second, 'the newer shares-only turn stayed').toContain('thinking-3');
    expect(second, 'without the copy').not.toContain('a-extra');
    stop();
  });
});

describe('a conversation returned after eviction', () => {
  it('a conversation returned after eviction asks one newest page after seeding', () => {
    const server = fakeConnection(
      seededStore({
        header: { session_id: 's' },
        conversation: { turns: [turn('t1', 'old')], cursor: null },
      }),
    );
    const { chat, stop } = startedChat(server, true);
    expect(server.more()).toHaveLength(1);
    expect(server.more()[0]).toMatchObject({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: null,
    });
    server.send(page([turn('t2', 'fresh')], null));
    expect(words(chat), 'the seed is kept').toContain('old');
    expect(words(chat), 'and the newest-page read merges on top').toContain('fresh');
    stop();
  });

  it('a first visit asks nothing extra with a seeded store', () => {
    const server = fakeConnection(
      seededStore({
        header: { session_id: 's' },
        conversation: { turns: [turn('t1', 'old')], cursor: null },
      }),
    );
    const { chat, stop } = startedChat(server);
    expect(server.more(), 'a first visit asks no extra page').toHaveLength(0);
    expect(words(chat)).toContain('old');
    stop();
  });

  it('an empty seeded tail walks its floor cursor', () => {
    const server = fakeConnection(
      seededStore({
        header: { session_id: 's' },
        conversation: { turns: [], cursor: '1' },
      }),
    );
    const { chat, stop } = startedChat(server);
    expect(server.more(), 'the empty seed walks its floor cursor').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
    ]);
    const seeded = get(chat.value);
    expect(seeded.loaded, 'the seed loaded the conversation').toBe(true);
    expect(seeded.turns, 'with no rows yet').toEqual([]);
    server.send(page([turn('t1', 'the history below the floor')], null));
    expect(words(chat)).toContain('the history below the floor');
    stop();
  });

  it('keeps the floor cursor and asks nothing newest on an evicted return with an empty tail window seed', () => {
    const server = fakeConnection(
      seededStore({
        header: { session_id: 's' },
        conversation: { turns: [], cursor: '1' },
      }),
    );
    const { chat, stop } = startedChat(server, true);
    expect(server.more(), 'the empty tail window seed sends its below-floor read once').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
    ]);
    server.send(page([turn('t1', 'the history below the floor')], 'r:100:u-9'));
    const held = get(chat.value);
    expect(
      held.turns.map((row) => row.key),
      'the below-floor page draws',
    ).toEqual(['t1']);
    expect(held.cursor, 'the floor cursor the below-floor page moved is kept').toBe('r:100:u-9');
    expect(
      server.more(),
      'the below-floor read serves the evicted return, so no newest ask follows',
    ).toEqual([{ kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS }]);
    stop();
  });

  it('keeps an ended floor ended when a newest page answers an empty tail window', () => {
    const server = fakeConnection(
      seededStore({
        header: { session_id: 's' },
        conversation: { turns: [], cursor: '1' },
      }),
    );
    const { chat, stop } = startedChat(server, true);
    expect(server.more(), 'precondition: the seed sends the below-floor read').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
    ]);
    server.send(page([], null));
    expect(get(chat.value).cursor, 'the floor ended with nothing below').toBeNull();
    expect(server.more(), 'the ended floor asks nothing newest').toHaveLength(1);

    // A reconnect after the floor ended asks a newest page; the server's
    // rebuilt tail window answers with an empty tail window again.
    server.reach('closed');
    server.reach('open');
    expect(server.more(), 'the reconnect asks the newest page once, not the floor again').toEqual([
      { kind: 'more', conversation: ORCHESTRATOR, before: '1', turns: MORE_TURNS },
      { kind: 'more', conversation: ORCHESTRATOR, before: null, turns: MORE_TURNS },
    ]);
    server.send(page([], '1'));
    const held = get(chat.value);
    expect(held.loaded, 'the newest answer is loaded').toBe(true);
    expect(held.turns, 'with nothing to draw').toEqual([]);
    expect(held.cursor, 'the ended floor stays ended').toBeNull();
    expect(held.reaskAt, 'no beat is armed').toBeNull();
    expect(server.more(), 'and no further ask goes out').toHaveLength(2);
    stop();
  });

  it('an empty seeded return asks one page, not two', () => {
    const server = fakeConnection(
      seededStore({
        header: { session_id: 's' },
        conversation: { turns: [], cursor: null },
      }),
    );
    const { stop } = startedChat(server, true);
    expect(server.more()).toHaveLength(1);
    expect(server.more()[0]).toMatchObject({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: null,
    });
    server.send(page([turn('t2', 'fresh')], null));
    expect(newestReads(server), 'the landing asks no second newest page').toBe(1);
    stop();

    const closed = fakeConnection(
      seededStore({
        header: { session_id: 's' },
        conversation: { turns: [], cursor: null },
      }),
    );
    closed.refuseAsks();
    const failed = new Chat(closed.connection, ORCHESTRATOR, true);
    const stopFailed = failed.start();
    expect(closed.more(), 'a closed socket takes no seed ask').toHaveLength(0);
    closed.allowAsks();
    closed.send(page([turn('t2', 'fresh')], null));
    expect(newestReads(closed), 'the failed seed ask leaves no newest-page read owed').toBe(0);
    stopFailed();
  });

  it('clears the evicted return debt when an empty page leaves no rows and no cursor', () => {
    const server = fakeConnection(seededStore(null, 'loading'));
    const { chat, stop } = startedChat(server, true);
    expect(server.more(), 'precondition: the loading seed asks nothing').toHaveLength(0);
    expect(chat.readOwed(), 'precondition: the evicted return owes a read').toBe(true);

    // An untracked page lands while the store is still loading: the answer
    // carries no rows and no cursor, so the return has nothing left to catch up.
    server.send(page([], null));
    expect(get(chat.value).loaded, 'the empty page loaded the window').toBe(true);
    expect(server.more(), 'no newest-page read follows an empty page with no floor').toEqual([]);
    expect(chat.readOwed(), 'and the evicted return debt is cleared').toBe(false);
    stop();
  });

  it('a refused store on an evicted return asks one recovery page', () => {
    const server = fakeConnection(seededStore(null, 'refused'));
    const { stop } = startedChat(server, true);
    expect(server.more()).toHaveLength(1);
    expect(server.more()[0]).toMatchObject({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: null,
    });
    server.send(page([turn('t1', 'recovered')], null));
    expect(newestReads(server), 'the recovery landing asks no second newest page').toBe(1);
    stop();

    const closed = fakeConnection(seededStore(null, 'refused'));
    closed.refuseAsks();
    const failed = new Chat(closed.connection, ORCHESTRATOR, true);
    const stopFailed = failed.start();
    expect(closed.more(), 'a closed socket takes no recovery ask').toHaveLength(0);
    closed.allowAsks();
    closed.send(page([turn('t1', 'recovered')], null));
    expect(newestReads(closed), 'the failed recovery ask leaves no newest-page read owed').toBe(0);
    stopFailed();
  });

  it('defers the evicted seed newest-page read through the fill or a hidden return', () => {
    const cases: Array<{
      name: string;
      run: (server: ReturnType<typeof fakeConnection>, chat: Chat, name: string) => void;
    }> = [
      {
        name: 'an evicted seed defers its newest-page read behind a fresh-fill ask',
        run: (server, _chat, name) => {
          expect(server.more()).toHaveLength(1);
          expect(server.more()[0], `${name}: the seed fill asks older first`).toMatchObject({
            kind: 'more',
            conversation: ORCHESTRATOR,
            before: 'c0',
          });
          server.send(page([turn('t0', 'older')], null));
          expect(server.more()).toHaveLength(2);
          expect(
            server.more()[1],
            `${name}: the newest-page read follows that landing`,
          ).toMatchObject({
            kind: 'more',
            conversation: ORCHESTRATOR,
            before: null,
          });
        },
      },
      {
        name: 'a newest-page read deferred while the seat is hidden waits for its return',
        run: (server, chat, name) => {
          chat.leaving();
          server.send(page([turn('t0', 'older')], null));
          expect(server.more(), `${name}: nothing is asked while unshown`).toHaveLength(1);
          expect(server.more()[0], `${name}: the seed fill asks older first`).toMatchObject({
            kind: 'more',
            conversation: ORCHESTRATOR,
            before: 'c0',
          });
          chat.showing();
          expect(server.more()).toHaveLength(2);
          expect(
            server.more()[1],
            `${name}: the return spends the deferred newest-page read`,
          ).toMatchObject({
            kind: 'more',
            conversation: ORCHESTRATOR,
            before: null,
          });
        },
      },
    ];

    for (const held of cases) {
      const server = fakeConnection(
        seededStore({
          header: { session_id: 's' },
          conversation: { turns: [turn('t1', 'old')], cursor: 'c0' },
        }),
      );
      const { chat, stop } = startedChat(server, true);
      held.run(server, chat, held.name);
      stop();
    }
  });

  it('a refused socket leaves the newest-page read to the reconnect', () => {
    const server = fakeConnection(
      seededStore({
        header: { session_id: 's' },
        conversation: { turns: [turn('t1', 'old')], cursor: null },
      }),
    );
    server.refuseAsks();
    const { stop } = startedChat(server, true);
    expect(server.more(), 'a closed socket takes no ask').toHaveLength(0);
    server.allowAsks();
    server.reach('open');
    expect(server.more()).toHaveLength(1);
    expect(server.more()[0]).toMatchObject({
      kind: 'more',
      conversation: ORCHESTRATOR,
      before: null,
    });
    stop();
  });

  it('a swap on an evicted return asks no page and the pushed record seeds it', () => {
    const server = fakeConnection(
      seededStore({
        header: { session_id: 's' },
        conversation: { turns: [turn('t1', 'old')], cursor: 'c0' },
      }),
    );
    const { chat, stop } = startedChat(server, true);
    expect(server.more()).toHaveLength(1);

    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } });
    expect(server.more().length, 'the swap asked a page').toBe(1);
    expect(newestReads(server), 'the swap asked a newest page').toBe(0);

    server.send(page([turn('t0', 'older')], null));
    server.send(catchUpOf('next', [turn('n1', 'fresh')], 'c1'));
    expect(words(chat), 'the pushed record did not seed').toContain('fresh');
    expect(newestReads(server), 'the pushed record asked a newest page').toBe(0);
    stop();
  });

  it('a newest read committed or deferred on an evicted return serves the newest-page read once', () => {
    const cases: Array<{
      name: string;
      hide: boolean;
      holds: string;
      once: string;
      after: string;
    }> = [
      {
        name: 'a newest read committed while the fresh-fill ask holds the slot serves the newest-page read once',
        hide: false,
        holds: 'the older fill holds the ask slot',
        once: 'the landing fires the follow-up newest read once',
        after: 'the landing asks no second newest-page read',
      },
      {
        name: 'a deferred return ask that asks newest on an evicted return spends the newest-page read once',
        hide: true,
        holds: 'the owed ask waits behind the older fill',
        once: 'the return asks newest once',
        after: 'no second newest read follows',
      },
    ];

    for (const held of cases) {
      const server = fakeConnection(
        seededStore({
          header: { session_id: 's' },
          conversation: { turns: [turn('t1', 'old')], cursor: 'c0' },
        }),
      );
      const { chat, stop } = startedChat(server, true);
      expect(server.more(), `${held.name}: the seed asks the older fill`).toHaveLength(1);

      if (held.hide) chat.leaving();
      server.send(rereadFrame());
      if (held.hide) chat.showing();
      expect(newestReads(server), `${held.name}: ${held.holds}`).toBe(0);

      server.send(page([turn('t0', 'older')], null));
      expect(newestReads(server), `${held.name}: ${held.once}`).toBe(1);

      server.send(page([turn('t2', 'newer')], null));
      expect(newestReads(server), `${held.name}: ${held.after}`).toBe(1);
      stop();
    }
  });

  it('a fresh snapshot carrying the newest page spends the newest-page read without a read', () => {
    const server = fakeConnection(seededStore(null, 'loading'));
    const { stop } = startedChat(server, true);

    server.send(record([turn('t1', 'one'), turn('t2', 'two')], 'c1'));
    expect(server.more(), 'the record page is the newest-page read').toHaveLength(0);
    stop();
  });

  it('a reconciled catch-up snapshot serves the evicted return without a newest read', () => {
    const server = fakeConnection(
      seededStore({
        header: { session_id: 's' },
        conversation: { turns: [turn('t1', 'old')], cursor: 'c0' },
      }),
    );
    const { chat, stop } = startedChat(server, true);
    expect(server.more()).toHaveLength(1);

    server.send(catchUp([turn('t1', 'old'), turn('t2', 'fresh')], 'c1'));
    expect(newestReads(server), 'the catch-up record serves the debt').toBe(0);
    expect(words(chat), 'the record page is drawn').toContain('fresh');

    server.send(page([turn('t3', 'later')], null));
    expect(newestReads(server), 'the landing asks no newest-page read').toBe(0);
    stop();
  });

  it('a stale snapshot ignored on an evicted return leaves the owed newest-page read to go out once', () => {
    const server = fakeConnection(
      seededStore({
        header: { session_id: 's' },
        conversation: {
          turns: [rowAt('t1', 'old', '2026-12-16T10:00:00.000Z')],
          cursor: 'c0',
        },
      }),
    );
    const { chat, stop } = startedChat(server, true);
    expect(server.more(), 'the older fill holds the ask slot').toHaveLength(1);

    // The stale snapshot arrives while the evicted return still owes its
    // newest-page read behind the fill ask; it is not taken.
    server.send(record([rowAt('tstale', 'stale', '2026-12-16T09:00:00.000Z')], 'c9'));
    expect(words(chat), 'the older snapshot is not taken').not.toContain('stale');

    // The fill lands and the owed newest-page read goes out once; its landing
    // asks no second one.
    server.send(page([rowAt('t0', 'older', '2026-12-16T08:00:00.000Z')], 'c0'));
    expect(newestReads(server), 'the owed newest-page read goes out once').toBe(1);
    expect(words(chat), 'the fill page landed').toContain('older');

    server.send(page([rowAt('t2', 'fresh', '2026-12-16T11:00:00.000Z')], null));
    expect(newestReads(server), 'the landing asks no second newest-page read').toBe(1);
    expect(words(chat), 'the newest page landed').toContain('fresh');
    stop();
  });

  it('ignores a stale snapshot when the conversation is loaded with no ask in flight', () => {
    const server = fakeConnection(
      seededStore({
        header: { session_id: 's' },
        conversation: {
          turns: [rowAt('t1', 'old', '2026-12-16T10:00:00.000Z')],
          cursor: null,
        },
      }),
    );
    const { chat, stop } = startedChat(server);
    expect(server.more(), 'the seed has no older page to ask').toHaveLength(0);

    server.send(record([rowAt('tstale', 'stale', '2026-12-16T09:00:00.000Z')], 'c9'));
    expect(words(chat), 'the older snapshot is not taken').not.toContain('stale');
    expect(server.more(), 'and no read is asked for it').toHaveLength(0);
    stop();
  });

  it('a socket close while the newest-page read is pending spends it once on reopen', () => {
    const server = fakeConnection(
      seededStore({
        header: { session_id: 's' },
        conversation: { turns: [turn('t1', 'old')], cursor: 'c0' },
      }),
    );
    const { stop } = startedChat(server, true);
    expect(server.more(), 'the older fill is the first ask').toHaveLength(1);
    expect(newestReads(server)).toBe(0);

    server.reach('closed');
    server.reach('open');
    expect(newestReads(server), 'the reconnect spends the owed newest-page read once').toBe(1);

    server.send(page([turn('t2', 'fresh')], null));
    expect(newestReads(server), 'the landing asks no second newest page').toBe(1);
    stop();

    const late = fakeConnection(
      seededStore({
        header: { session_id: 's' },
        conversation: { turns: [turn('t1', 'old')], cursor: 'c0' },
      }),
    );
    const lateChat = new Chat(late.connection, ORCHESTRATOR, true);
    const stopLate = lateChat.start();
    late.reach('closed');
    late.send(page([turn('t0', 'late')], null));
    expect(newestReads(late), 'a landing on the closed socket asks nothing').toBe(0);
    late.reach('open');
    expect(newestReads(late), 'the reconnect still spends one newest read').toBe(1);
    stopLate();
  });

  it('a refused newest-page read makes no timed re-ask and the landing asks no second newest page', () => {
    vi.useFakeTimers();
    try {
      const server = fakeConnection(
        seededStore({
          header: { session_id: 's' },
          conversation: { turns: [turn('t1', 'old')], cursor: null },
        }),
      );
      const { stop } = startedChat(server, true);
      expect(newestReads(server), 'the newest-page read is the one ask').toBe(1);

      server.refuse('more', 'the read failed', ORCHESTRATOR);
      expect(newestReads(server), 'the refusal asks nothing until its retry beat').toBe(1);

      vi.advanceTimersByTime(10_000);
      expect(newestReads(server), 'a refused read was asked again on a timer').toBe(1);

      server.send(page([turn('t2', 'fresh')], null));
      expect(newestReads(server), 'the landing asks no extra newest page').toBe(1);
      stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it('a refused fill leaves no newest-page read owed when a page lands before the retry', () => {
    vi.useFakeTimers();
    try {
      const server = fakeConnection(
        seededStore({
          header: { session_id: 's' },
          conversation: { turns: [turn('t1', 'old')], cursor: 'c0' },
        }),
      );
      const { stop } = startedChat(server, true);
      expect(server.more()).toHaveLength(1);
      expect(newestReads(server), 'the deferred newest-page read stays owed').toBe(0);

      server.refuse('more', 'the read failed', ORCHESTRATOR);
      server.send(page([turn('t0', 'older')], null));
      expect(newestReads(server), 'the landing does not spend a newest-page read').toBe(0);

      vi.advanceTimersByTime(2_000);
      expect(newestReads(server), 'the landing answered the refusal so no retry asks').toBe(0);
      stop();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe('a seat rebuilt with an eviction journal', () => {
  afterEach(() => {
    outputs.clear(subjectKey({ session: ORCHESTRATOR }));
    echoes.clearSeat(subjectKey({ session: ORCHESTRATOR }));
  });

  const key = subjectKey({ session: ORCHESTRATOR });

  const seeded = (): { stores: Stores; store: ReturnType<Stores['open']> } => {
    const stores = new Stores();
    const store = stores.open({ session: ORCHESTRATOR });
    store.set({
      header: { session_id: 's' },
      conversation: { turns: [turn('t1', 'seeded')], cursor: 'c0' },
    });
    return { stores, store };
  };

  /** The connection over `store` with an empty journal open on it. */
  const journalOver = (store: ReturnType<Stores['open']>): ReturnType<typeof fakeConnection> => {
    const server = fakeConnection(() => store);
    openJournal(server.connection, key);
    return server;
  };

  /** A fresh seeded store's connection, without a journal. */
  const connection = (): {
    server: ReturnType<typeof fakeConnection>;
    store: ReturnType<Stores['open']>;
  } => {
    const { store } = seeded();
    return { server: fakeConnection(() => store), store };
  };

  /** A fresh seeded store's connection with an empty journal open on it. */
  const journaled = (): {
    server: ReturnType<typeof fakeConnection>;
    store: ReturnType<Stores['open']>;
  } => {
    const { store } = seeded();
    return { server: journalOver(store), store };
  };

  it('replays the frames journaled while evicted after seeding, and drains once', () => {
    const { server } = journaled();
    journalUpdate(server.connection, {
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', text: 'queued words', source: 'you' },
    });
    journalUpdate(server.connection, {
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
    });
    journalUpdate(server.connection, {
      call_output: {
        key: ORCHESTRATOR,
        call_id: 'tu-1',
        output: { lines: ['the answer'] },
      },
    });
    journalUpdate(server.connection, {
      connection_failed: { key: ORCHESTRATOR, message: 'the process exited' },
    });
    journalUpdate(server.connection, {
      service_status: { severity: 'warning', message: 'Elevated error rates on the Anthropic API' },
    });
    journalUpdate(server.connection, {
      notice: { key: ORCHESTRATOR, severity: 'warning', text: NOT_SENT },
    });
    journalUpdate(server.connection, {
      notice: { key: ORCHESTRATOR, severity: 'warning', text: NOT_SENT },
    });
    journalUpdate(server.connection, {
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p2', text: 'still waiting', source: 'you' },
    });
    // Page-restorable chat rows are not journaled; the evicted-return read restores them.
    journalUpdate(server.connection, {
      chat_appended: { key: ORCHESTRATOR, msg: said('dropped while evicted') },
    });

    const { chat, stop } = startedChat(server, true);

    expect(words(chat), 'the seed page is drawn').toContain('seeded');
    expect(words(chat), 'the drained prompt row is drawn').toContain('queued words');
    // The still-queued prompt was re-armed by the replayed announcement: its
    // lifecycle drain draws the words from the waiting entry it rebuilt.
    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p2', state: 'sent', source: 'cli' },
    });
    expect(words(chat), 'the still-queued prompt is waiting again').toContain('still waiting');
    expect(words(chat), 'the connection failure line is drawn').toContain('the process exited');
    expect(words(chat), 'the service status line is drawn').toContain(
      'Elevated error rates on the Anthropic API',
    );
    expect(words(chat).split(NOT_SENT).length - 1, 'two identical refusal lines stay one row').toBe(
      1,
    );
    expect(words(chat), 'a chat frame the journal does not carry is not replayed').not.toContain(
      'dropped while evicted',
    );
    expect(outputs.of('tu-1'), 'the call output answer is posted').toEqual({
      kind: 'lines',
      lines: ['the answer'],
    });
    expect(server.more(), 'the evicted return still asks one page').toHaveLength(1);
    stop();

    const { chat: again, stop: stopAgain } = startedChat(server, true);
    expect(takeJournal(server.connection, key), 'the journal drained on the return').toEqual({
      frames: [],
      carry: undefined,
    });
    expect(words(again), 'a second start replays nothing new').not.toContain('queued words');
    expect(words(again), 'nor the failure line').not.toContain('the process exited');
    expect(words(again).split(NOT_SENT).length - 1, 'nor the refusal line').toBe(0);
    stopAgain();
  });

  it('replays a refusal journaled while evicted', () => {
    const { server } = journaled();
    journalRefusal(server.connection, key, NOT_SENT);
    journalRefusal(server.connection, key, NOT_SENT);

    const { chat, stop } = startedChat(server, true);

    expect(
      words(chat).split(NOT_SENT).length - 1,
      'the refusal line drew once on the returned conversation',
    ).toBe(1);
    stop();
  });

  it('replays journaled lines when the store is refused or replaced by a whole read', () => {
    const refused = fakeConnection(seededStore(null, 'refused'));
    openJournal(refused.connection, key);
    journalUpdate(refused.connection, {
      connection_failed: { key: ORCHESTRATOR, message: 'the process exited' },
    });
    const refusedChat = new Chat(refused.connection, ORCHESTRATOR, true);
    const stopRefused = refusedChat.start();
    expect(words(refusedChat), 'the journal waits for the seat to load').not.toContain(
      'the process exited',
    );
    refused.send(page([turn('t1', 'refused seed')], null));
    expect(words(refusedChat), 'the journal replays on the refused-store landing').toContain(
      'the process exited',
    );
    stopRefused();

    const { server, store } = journaled();
    journalUpdate(server.connection, {
      notice: { key: ORCHESTRATOR, severity: 'warning', text: 'journaled line' },
    });
    store.set({
      header: { session_id: 's' },
      conversation: { turns: [turn('t1', 'reconnected')], cursor: null },
    });
    const { chat, stop } = startedChat(server, true);
    expect(words(chat), 'the whole read seeded the page').toContain('reconnected');
    expect(words(chat), 'and the journal survived the store set').toContain('journaled line');
    stop();
  });

  it('replays the journal even when the store tail dropped its head', () => {
    const { store } = seeded();
    for (let at = 0; at < 600; at += 1) {
      store.push({ chat_appended: { key: ORCHESTRATOR, msg: said(`busy ${at}`) } });
    }
    expect(store.dropped(), 'precondition: the store dropped the head of its tail').toBeGreaterThan(
      0,
    );
    const server = journalOver(store);
    journalUpdate(server.connection, {
      notice: { key: ORCHESTRATOR, severity: 'warning', text: 'journaled line' },
    });

    const { chat, stop } = startedChat(server, true);
    expect(words(chat), 'the journal is not gated on the store dropped count').toContain(
      'journaled line',
    );
    stop();
  });

  it('evicts a seat, journals while it is away, and replays on the fresh return', () => {
    const { server } = connection();
    const held = conversationsFor(server.connection);
    const stopSpy = vi.fn();
    const fakeChat = {
      evictCarry: () => ({
        waiting: [],
        drained: [],
        plainDrawn: [],
        emptied: [],
        unturned: [],
        rows: [],
        released: [],
      }),
      evictPendingFrames: () => [],
    } as never;
    held.live.set(key, { connection: server.connection, chat: fakeChat, stop: stopSpy });
    held.kept.set(key, {} as never);
    trackShown(server.connection, key);
    for (let at = 0; at < 8; at += 1) {
      const other = subjectKey({
        session: { ...ORCHESTRATOR, label: `other-${at}` },
      });
      held.live.set(other, {
        connection: server.connection,
        chat: fakeChat,
        stop: vi.fn(),
      });
      held.kept.set(other, {} as never);
      trackShown(server.connection, other);
    }
    expect(held.evicted.has(key), 'precondition: the ninth seat evicted the first').toBe(true);
    expect(stopSpy, 'eviction stopped the Chat').toHaveBeenCalledOnce();

    journalUpdate(server.connection, {
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', text: 'queued while away', source: 'you' },
    });
    journalUpdate(server.connection, {
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
    });
    journalUpdate(server.connection, {
      call_output: { key: ORCHESTRATOR, call_id: 'tu-away', output: { lines: ['from away'] } },
    });
    journalRefusal(server.connection, key, NOT_SENT);

    expect(trackShown(server.connection, key), 'the return is an evicted return').toBe(true);
    const { chat, stop } = startedChat(server, true);
    expect(words(chat), 'the journaled prompt is drawn on the fresh return').toContain(
      'queued while away',
    );
    expect(words(chat).split(NOT_SENT).length - 1, 'and the refusal once').toBe(1);
    expect(outputs.of('tu-away'), 'and the call output posted').toEqual({
      kind: 'lines',
      lines: ['from away'],
    });
    stop();
  });

  it('settles a replayed prompt echo without arming the follow', () => {
    const { server } = journaled();
    echoes.post(key, 'mine-1', 'my words', true, echoes.mint());
    journalUpdate(server.connection, {
      prompt_queued: { key: ORCHESTRATOR, uuid: 'mine-1', text: 'my words', source: 'you' },
    });
    journalUpdate(server.connection, {
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'mine-1', state: 'sent', source: 'cli' },
    });

    const { chat, stop } = startedChat(server, true);

    expect(echoes.isPending(key, 'mine-1'), 'the replayed announcement took the echo').toBe(false);
    expect(
      get(chat.value).send_armed,
      'a replayed queued send does not arm the follow or a send',
    ).toBe(false);
    expect(words(chat), 'the replayed prompt drains into its row').toContain('my words');
    stop();
  });

  it('refuses a pending send on a replayed not_sent lifecycle', () => {
    const { server } = journaled();
    echoes.post(key, 'mine-2', 'refused words', false, echoes.mint());
    journalUpdate(server.connection, {
      prompt_lifecycle: {
        key: ORCHESTRATOR,
        uuid: 'mine-2',
        state: { not_sent: { reason: 'the CLI cancelled it before it ran' } },
        source: 'cli',
      },
    });

    const { stop } = startedChat(server, true);

    const held = echoes.of(key).find((row) => row.uuid === 'mine-2');
    expect(held?.state, 'the replayed refusal landed on the pending send').toBe('not_sent');
    expect(held?.reason).toBe('the CLI cancelled it before it ran');
    stop();
  });

  it('clears a pending echo on a replayed prompt_cancel_resolved', () => {
    const { server } = journaled();
    echoes.post(key, 'mine-3', 'cancelled words', false, echoes.mint());
    journalUpdate(server.connection, {
      prompt_cancel_resolved: { key: ORCHESTRATOR, uuid: 'mine-3', cancelled: true },
    });

    const { stop } = startedChat(server, true);

    expect(echoes.isPending(key, 'mine-3'), 'the replayed cancel took the pending echo').toBe(
      false,
    );
    stop();
  });

  it('consumes an evicted conversation old answer before the newest-page read lands', () => {
    const server = fakeConnection(
      seededStore({
        header: { session_id: 's' },
        conversation: { turns: [turn('t1', 'old')], cursor: null },
      }),
    );
    // The predecessor's ask is in flight when the conversation is evicted.
    const before = new Chat(server.connection, ORCHESTRATOR);
    const stopBefore = before.start();
    expect(before.refresh(), 'precondition: the evicted conversation left an ask').toBe(true);
    stopBefore();

    const { chat, stop } = startedChat(server, true);
    expect(server.more(), 'the return asks its own newest page').toHaveLength(2);
    expect(chat.readOwed(), 'precondition: the return read is in flight').toBe(true);

    server.send(page([turn('t0', 'from the old ask')], null));
    expect(words(chat), 'the old page was not merged as newest').not.toContain('from the old ask');
    expect(chat.readOwed(), 'the crossing answer left the return read in flight').toBe(true);

    server.send(page([turn('t2', 'the return read')], null));
    expect(words(chat), 'the newest-page read applies').toContain('the return read');
    expect(words(chat), 'the old page stays out').not.toContain('from the old ask');
    expect(chat.readOwed(), 'the newest-page answer cleared the ask').toBe(false);
    stop();
  });

  it('keeps the newest-page ask in flight when the evicted conversation old ask is refused', () => {
    const server = fakeConnection(
      seededStore({
        header: { session_id: 's' },
        conversation: { turns: [turn('t1', 'old')], cursor: null },
      }),
    );
    const before = new Chat(server.connection, ORCHESTRATOR);
    const stopBefore = before.start();
    expect(before.refresh(), 'precondition: the evicted conversation left an ask').toBe(true);
    stopBefore();

    const { chat, stop } = startedChat(server, true);
    expect(server.more(), 'the return asks its own newest page').toHaveLength(2);

    server.refuse('more', 'the conversation is gone', ORCHESTRATOR);
    expect(get(chat.value).refused, 'the crossing refusal did not land on the new ask').toBeNull();
    expect(chat.refresh(), 'the newest-page ask still holds the slot').toBe(false);

    server.send(page([turn('t2', 'the return read')], null));
    expect(words(chat), 'the newest-page read still lands').toContain('the return read');
    expect(chat.readOwed(), 'the newest-page answer cleared the ask').toBe(false);
    stop();
  });

  it('drains the journal on an empty-rows seed and draws its line on the landing', () => {
    const stores = new Stores();
    const store = stores.open({ session: ORCHESTRATOR });
    store.set({ header: { session_id: 's' }, conversation: { turns: [], cursor: null } });
    const server = fakeConnection(() => store);
    openJournal(server.connection, key);
    journalUpdate(server.connection, {
      notice: { key: ORCHESTRATOR, severity: 'warning', text: 'journaled line' },
    });

    const { chat, stop } = startedChat(server, true);
    expect(server.more(), 'the empty seed asks its newest page').toHaveLength(1);
    expect(words(chat), 'the journal waits for the landing').not.toContain('journaled line');
    expect(takeJournal(server.connection, key), 'the journal drained at start').toEqual({
      frames: [],
      carry: undefined,
    });

    server.send(page([], null));
    expect(words(chat), 'the journaled line draws on the landing').toContain('journaled line');
    stop();
  });

  it('drains the journal on a refused-store seed once the seat answers', () => {
    const server = fakeConnection(seededStore(null, 'refused'));
    openJournal(server.connection, key);
    journalUpdate(server.connection, {
      notice: { key: ORCHESTRATOR, severity: 'warning', text: 'journaled line' },
    });

    const { chat, stop } = startedChat(server, true);
    expect(server.more(), 'the refused seed asks its newest page').toHaveLength(1);
    expect(words(chat), 'the journal waits for the refusal load').not.toContain('journaled line');

    server.refuse('more', 'no session yet', ORCHESTRATOR);
    expect(words(chat), 'the refusal load applies the journal').toContain('journaled line');
    expect(takeJournal(server.connection, key), 'the journal drained once').toEqual({
      frames: [],
      carry: undefined,
    });
    stop();
  });

  it('buffers live frames behind journal frames while a missing store waits, then applies before the newest-page ask', () => {
    const server = fakeConnection(() => undefined);
    openJournal(server.connection, key);
    journalUpdate(server.connection, {
      notice: { key: ORCHESTRATOR, severity: 'warning', text: 'journaled line' },
    });

    const { chat, stop } = startedChat(server, true);
    expect(server.more(), 'no newest-page ask before the first load').toHaveLength(0);
    expect(words(chat), 'the journal waits for a landing').not.toContain('journaled line');

    server.update({
      notice: { key: ORCHESTRATOR, severity: 'warning', text: 'live while loading' },
    });
    expect(words(chat), 'the live frame waits too').not.toContain('live while loading');
    refused(ORCHESTRATOR);
    journalUpdate(server.connection, {
      notice: { key: ORCHESTRATOR, severity: 'warning', text: 'after start' },
    });
    expect(takeJournal(server.connection, key), 'no journal is open for the live seat').toEqual({
      frames: [],
      carry: undefined,
    });
    let atAsk = '';
    const more = server.connection.more.bind(server.connection);
    vi.spyOn(server.connection, 'more').mockImplementation((conversation, before, turns) => {
      atAsk = words(chat);
      return more(conversation, before, turns);
    });

    server.send(page([turn('t1', 'seeded')], null));
    const text = words(chat);
    expect(text, 'the page landed').toContain('seeded');
    expect(text, 'the journaled line drew').toContain('journaled line');
    expect(text, 'the buffered live frame drew').toContain('live while loading');
    expect(text, 'the buffered refusal drew').toContain(NOT_SENT);
    expect(text, 'the drained journal did not take later frames').not.toContain('after start');
    expect(text.indexOf('journaled line'), 'the journal frames stay ahead').toBeLessThan(
      text.indexOf('live while loading'),
    );
    expect(
      text.indexOf('live while loading'),
      'and arrival order keeps the refusal last',
    ).toBeLessThan(text.indexOf(NOT_SENT));
    expect(server.more(), 'the return asks its newest page after applying').toHaveLength(1);
    expect(server.more()[0]).toMatchObject({ before: null });
    expect(atAsk, 'the journal applied before the newest-page ask').toContain('journaled line');
    expect(atAsk, 'and the buffered frames with it').toContain('live while loading');
    stop();
  });

  it('buffers live frames behind journal frames while a loading store waits for its snapshot', () => {
    const server = fakeConnection(seededStore(null, 'loading'));
    openJournal(server.connection, key);
    journalUpdate(server.connection, {
      notice: { key: ORCHESTRATOR, severity: 'warning', text: 'journaled line' },
    });

    const { chat, stop } = startedChat(server, true);
    expect(takeJournal(server.connection, key), 'the journal drained at start').toEqual({
      frames: [],
      carry: undefined,
    });
    server.update({
      notice: { key: ORCHESTRATOR, severity: 'warning', text: 'live while loading' },
    });
    expect(words(chat), 'the journal waits for the snapshot').not.toContain('journaled line');

    server.send({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      data: {
        header: { session_id: 's' },
        conversation: { turns: [turn('t1', 'seeded')], cursor: null },
      },
    });
    const text = words(chat);
    expect(text, 'the snapshot page landed').toContain('seeded');
    expect(text, 'the journaled line drew').toContain('journaled line');
    expect(text, 'the buffered live frame drew').toContain('live while loading');
    expect(text.indexOf('journaled line')).toBeLessThan(text.indexOf('live while loading'));
    expect(server.more(), 'the snapshot page answers the return read').toHaveLength(0);
    stop();
  });

  it('releaseConversation empties the journal so a same-slot successor draws none of it', () => {
    const { server } = connection();
    openJournal(server.connection, key, {
      waiting: [{ uuid: 'dead', since: 1, text: 'dead wait', source: 'you', mine: true }],
      drained: [],
      plainDrawn: [],
      emptied: [],
      unturned: [],
      rows: [{ type: 'system', subtype: 'forge_notice', severity: 'warning', text: 'dead row' }],
      released: [],
    });
    journalUpdate(server.connection, {
      notice: { key: ORCHESTRATOR, severity: 'warning', text: 'dead frame' },
    });

    releaseConversation(server.connection, key);
    const { chat, stop } = startedChat(server, true);

    expect(words(chat), 'the successor seed is drawn').toContain('seeded');
    expect(words(chat), 'the dead frames are gone').not.toContain('dead frame');
    expect(words(chat), 'the dead carry is gone').not.toContain('dead row');
    expect(takeJournal(server.connection, key)).toEqual({ frames: [], carry: undefined });
    stop();
  });

  it('carries client-only rows and unresolved queue holds across an eviction', () => {
    vi.useFakeTimers({ toFake: ['Date'] });
    try {
      vi.setSystemTime(1_000_000);
      const stores = new Stores();
      const store = stores.open({ session: ORCHESTRATOR });
      store.set({
        header: { session_id: 's' },
        conversation: {
          turns: [
            turn('t1', 'seeded'),
            { key: 't-queued', messages: [forgedUnder('queued words', 'mine-queued')] },
          ],
          cursor: 'c0',
        },
      });
      const server = fakeConnection(() => store);
      const held = conversationsFor(server.connection);

      const victim = new Chat(server.connection, ORCHESTRATOR);
      const stopVictim = victim.start();
      expect(words(victim), 'precondition: the held Chat seeded').toContain('seeded');
      held.live.set(key, { connection: server.connection, chat: victim, stop: stopVictim });
      held.kept.set(key, {} as never);
      trackShown(server.connection, key);
      victim.leaving();

      // While the seat is held and unshown, a client-only row and the reader's
      // own queued prompt fold into its conversation.
      server.update({ service_status: { severity: 'warning', message: 'careful words' } });
      echoes.post(key, 'mine-queued', 'queued words', true, echoes.mint());
      server.update({
        prompt_queued: {
          key: ORCHESTRATOR,
          uuid: 'mine-queued',
          text: 'queued words',
          source: 'you',
        },
      });
      expect(words(victim), 'precondition: the queued prompt row is held back').not.toContain(
        'queued words',
      );
      // A prompt resolved before the eviction draws its row and is not carried.
      server.update({
        prompt_queued: {
          key: ORCHESTRATOR,
          uuid: 'old-resolved',
          text: 'old words',
          source: 'you',
        },
      });
      server.update({
        prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'old-resolved', state: 'sent', source: 'cli' },
      });
      expect(words(victim), 'precondition: the resolved prompt drew before eviction').toContain(
        'old words',
      );
      expect(words(victim), 'precondition: the service status drew before eviction').toContain(
        'careful words',
      );
      const carried = victim.evictCarry();
      expect(carried.waiting, 'the unresolved queue hold is snapshotted').toEqual([
        {
          uuid: 'mine-queued',
          since: 1_000_000,
          text: 'queued words',
          source: 'you',
          mine: true,
        },
      ]);
      expect(carried.drained, 'the retracted forged row is snapshotted').toEqual([
        { uuid: 'mine-queued', message: forgedUnder('queued words', 'mine-queued') },
      ]);

      const fakeChat = {
        evictCarry: () => ({
          waiting: [],
          drained: [],
          plainDrawn: [],
          emptied: [],
          unturned: [],
          rows: [],
          released: [],
        }),
        evictPendingFrames: () => [],
      } as never;
      for (let at = 0; at < 8; at += 1) {
        const other = subjectKey({
          session: { ...ORCHESTRATOR, label: `carry-other-${at}` },
        });
        held.live.set(other, {
          connection: server.connection,
          chat: fakeChat,
          stop: vi.fn(),
        });
        held.kept.set(other, {} as never);
        trackShown(server.connection, other);
      }
      expect(held.evicted.has(key), 'precondition: the ninth seat evicted the held Chat').toBe(
        true,
      );

      expect(trackShown(server.connection, key), 'the return is an evicted return').toBe(true);
      const { chat, stop } = startedChat(server, true);
      expect(words(chat), 'the seed is drawn').toContain('seeded');
      expect(words(chat), 'the carried service status draws on return').toContain('careful words');
      expect(words(chat), 'the resolved prompt is not re-synthesized').not.toContain('old words');
      expect(words(chat), 'the queued prompt waits in the pile, not the rows').not.toContain(
        'queued words',
      );
      expect(get(chat.value).send_armed, 'the carried hold arms nothing on return').toBe(false);

      // A later live lifecycle drains the carried hold with its original wait
      // and words, and arms the follow for the reader's own send.
      vi.setSystemTime(1_005_000);
      server.update({
        prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'mine-queued', state: 'sent', source: 'cli' },
      });
      expect(
        words(chat).split('queued words').length - 1,
        'the live drain draws the carried words once',
      ).toBe(1);
      expect(words(chat), 'the wait is measured from the carried hold').toContain('queued 0:05');
      expect(get(chat.value).send_armed, 'the reader own live drain arms the follow').toBe(true);
      stop();
    } finally {
      vi.useRealTimers();
    }
  });

  it('drops journaled queue holds and carry holds on connected while keeping the rest', () => {
    const { server } = connection();
    openJournal(server.connection, key, {
      waiting: [
        { uuid: 'carried-wait', since: 1, text: 'carried waiting', source: 'you', mine: true },
      ],
      drained: [
        {
          uuid: 'carried-drained',
          message: {
            type: 'system',
            subtype: 'forge_notice',
            severity: 'warning',
            text: 'carried drained row',
          },
        },
      ],
      plainDrawn: [],
      emptied: [],
      unturned: [],
      rows: [{ type: 'system', subtype: 'forge_notice', severity: 'warning', text: 'carried row' }],
      released: [],
    });
    journalUpdate(server.connection, {
      service_status: { severity: 'warning', message: 'service kept' },
    });
    journalUpdate(server.connection, {
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p1', text: 'queued while evicted', source: 'you' },
    });
    journalUpdate(server.connection, { connected: { key: ORCHESTRATOR, session_id: 'next' } });

    const { chat, stop } = startedChat(server, true);
    const text = words(chat);
    expect(text, 'the service status survived the connected update').toContain('service kept');
    expect(text, 'the carried client row survived').toContain('carried row');
    expect(text, 'the released drained row draws on return').toContain('carried drained row');
    expect(
      text.split('carried drained row').length - 1,
      'the released drained row draws once',
    ).toBe(1);
    expect(text, 'the dropped queued prompt does not draw').not.toContain('queued while evicted');
    expect(text, 'the cleared carried wait does not draw').not.toContain('carried waiting');

    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p1', state: 'sent', source: 'cli' },
    });
    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'carried-wait', state: 'sent', source: 'cli' },
    });
    const after = words(chat);
    expect(after, 'the dropped prompt has no hold to drain').not.toContain('queued while evicted');
    expect(after, 'the cleared carry hold has nothing to drain').not.toContain('carried waiting');
    stop();
  });

  it('draws a connected-released prompt row once against a seed carrying it and does not re-carry it client-only', () => {
    const prompt = forgedUnder('prompt words', 'p-connected');
    const stores = new Stores();
    const store = stores.open({ session: ORCHESTRATOR });
    store.set({
      header: { session_id: 's' },
      conversation: { turns: [{ key: 't-connected', messages: [prompt] }], cursor: null },
    });
    const server = fakeConnection(() => store);
    openJournal(server.connection, key, {
      waiting: [],
      drained: [{ uuid: 'p-connected', message: prompt }],
      plainDrawn: [],
      emptied: [],
      unturned: [],
      rows: [],
      released: [],
    });
    journalUpdate(server.connection, { connected: { key: ORCHESTRATOR, session_id: 'next' } });

    const { chat, stop } = startedChat(server, true);
    const text = words(chat);
    expect(
      text.split('prompt words').length - 1,
      'the released prompt draws once against the seed carrying it',
    ).toBe(1);
    expect(
      chat.evictCarry().rows,
      'the page-restorable prompt row is not re-carried client-only',
    ).toEqual([]);
    stop();
  });

  it('adopts a connected-released prompt row through the normal append path when the seed lacks it', () => {
    const prompt = forgedUnder('released prompt words', 'p-released');
    const server = fakeConnection(() => seeded().store);
    openJournal(server.connection, key, {
      waiting: [],
      drained: [{ uuid: 'p-released', message: prompt }],
      plainDrawn: [],
      emptied: [],
      unturned: [],
      rows: [],
      released: [],
    });
    journalUpdate(server.connection, { connected: { key: ORCHESTRATOR, session_id: 'next' } });

    const { chat, stop } = startedChat(server, true);
    const text = words(chat);
    expect(text, 'the released prompt row draws on return').toContain('released prompt words');
    expect(text.split('released prompt words').length - 1, 'and draws once').toBe(1);
    expect(
      chat.evictCarry().rows,
      'the page-restorable prompt row is not marked client-only',
    ).toEqual([]);
    stop();
  });

  it('arms the follow when a live drain settles a replayed own queue hold', () => {
    const { server } = journaled();
    echoes.post(key, 'mine-4', 'my queued words', true, echoes.mint());
    journalUpdate(server.connection, {
      prompt_queued: { key: ORCHESTRATOR, uuid: 'mine-4', text: 'my queued words', source: 'you' },
    });

    const { chat, stop } = startedChat(server, true);
    expect(echoes.isPending(key, 'mine-4'), 'the replayed announcement took the echo').toBe(false);
    expect(get(chat.value).send_armed, 'the replayed queue hold arms nothing by itself').toBe(
      false,
    );
    expect(words(chat), 'the held words are not drawn while waiting').not.toContain(
      'my queued words',
    );

    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'mine-4', state: 'sent', source: 'cli' },
    });
    expect(words(chat), 'the live drain draws the replayed hold').toContain('my queued words');
    expect(get(chat.value).send_armed, 'the reader own live drain arms the follow').toBe(true);
    stop();
  });

  /** One fake held seat with an empty carry, to fill the working set. */
  const filler = (connection: Connection, label: string): void => {
    const held = conversationsFor(connection);
    const other = subjectKey({ session: { ...ORCHESTRATOR, label } });
    held.live.set(other, {
      connection,
      chat: {
        evictCarry: () => ({
          waiting: [],
          drained: [],
          plainDrawn: [],
          emptied: [],
          unturned: [],
          rows: [],
          released: [],
        }),
        evictPendingFrames: () => [],
      } as never,
      stop: vi.fn(),
    });
    held.kept.set(other, {} as never);
    trackShown(connection, other);
  };

  /** Hold a started Chat and evict it by showing eight other seats. */
  const evict = (
    server: ReturnType<typeof fakeConnection>,
    chat: Chat,
    stop: () => void,
    tag: string,
  ): void => {
    const held = conversationsFor(server.connection);
    held.live.set(key, { connection: server.connection, chat, stop });
    held.kept.set(key, {} as never);
    trackShown(server.connection, key);
    chat.leaving();
    for (let at = 0; at < 8; at += 1) filler(server.connection, `${tag}-${at}`);
    expect(held.evicted.has(key), 'precondition: the seat was evicted').toBe(true);
  };

  /** Show the seat again and start the fresh Chat a return builds. */
  const returnTo = (
    server: ReturnType<typeof fakeConnection>,
  ): { chat: Chat; stop: () => void } => {
    expect(trackShown(server.connection, key), 'the return is an evicted return').toBe(true);
    const { chat, stop } = startedChat(server, true);
    const held = conversationsFor(server.connection);
    held.live.set(key, { connection: server.connection, chat, stop });
    held.kept.set(key, {} as never);
    return { chat, stop };
  };

  it('caps the pending replay at the journal cap on live, refusal and repair pushes', () => {
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    try {
      // Live updates while the pending replay waits for a load.
      const live = fakeConnection(seededStore(null, 'loading'));
      openJournal(live.connection, key);
      journalUpdate(live.connection, {
        notice: { key: ORCHESTRATOR, severity: 'warning', text: 'journaled first' },
      });
      const liveChat = new Chat(live.connection, ORCHESTRATOR, true);
      const stopLive = liveChat.start();
      const over = 3;
      // The journal frame plus JOURNAL_CAP - 1 live frames fill the buffer.
      for (let at = 0; at < JOURNAL_CAP - 1 + over; at += 1) {
        live.update({
          notice: { key: ORCHESTRATOR, severity: 'warning', text: `pending-${at}-frame` },
        });
      }
      expect(journalOverflows(live.connection), 'every dropped frame was counted').toBe(over);
      expect(warned, 'the overflow was reported once for the episode').toHaveBeenCalledTimes(1);
      live.send(record([turn('t1', 'seeded')]));
      const liveText = words(liveChat);
      expect(liveText, 'the seed landed').toContain('seeded');
      expect(
        get(liveChat.value).turns[0]?.messages.length,
        'the replayed buffer held at most JOURNAL_CAP frames',
      ).toBe(JOURNAL_CAP + 1);
      expect(liveText, 'the journal frame was the oldest and was dropped').not.toContain(
        'journaled first',
      );
      expect(liveText, 'the oldest live frames were dropped').not.toContain('pending-0-frame');
      expect(liveText, 'nor the next oldest').not.toContain('pending-1-frame');
      expect(liveText, 'the newest frame stays').toContain(
        `pending-${JOURNAL_CAP - 2 + over}-frame`,
      );
      stopLive();

      // A refusal notice pushed onto a full buffer drops the oldest frame.
      const refusedServer = fakeConnection(seededStore(null, 'loading'));
      const refusedFrames: SessionUpdate[] = Array.from({ length: JOURNAL_CAP }, (_, at) => ({
        notice: { key: ORCHESTRATOR, severity: 'warning', text: `handed-${at}-frame` },
      }));
      openJournal(refusedServer.connection, key, undefined, refusedFrames);
      const refusedChat = new Chat(refusedServer.connection, ORCHESTRATOR, true);
      const stopRefused = refusedChat.start();
      refused(ORCHESTRATOR);
      expect(
        journalOverflows(refusedServer.connection),
        'the refusal push dropped the oldest frame',
      ).toBe(1);
      refusedServer.send(record([turn('t1', 'seeded')]));
      const refusedText = words(refusedChat);
      expect(refusedText, 'the oldest handed frame was dropped').not.toContain('handed-0-frame');
      expect(refusedText, 'the refusal notice stayed as the newest').toContain(NOT_SENT);
      expect(refusedText, 'the next frame stayed').toContain('handed-1-frame');
      stopRefused();

      // A seat_frames repair pushed onto a full buffer drops the oldest frame.
      const repairServer = fakeConnection(seededStore(null, 'loading'));
      const repairFrames: SessionUpdate[] = Array.from({ length: JOURNAL_CAP }, (_, at) => ({
        notice: { key: ORCHESTRATOR, severity: 'warning', text: `handed-${at}-frame` },
      }));
      openJournal(repairServer.connection, key, undefined, repairFrames);
      const repairChat = new Chat(repairServer.connection, ORCHESTRATOR, true);
      const stopRepair = repairChat.start();
      repairServer.send({
        kind: 'seat_frames',
        slot: ORCHESTRATOR,
        epoch: null,
        ask: 0,
        frames: [
          {
            seq: 1,
            update: { chat_appended: { key: ORCHESTRATOR, msg: said('repaired newest') } },
          },
        ],
      });
      expect(
        journalOverflows(repairServer.connection),
        'the repair push dropped the oldest frame',
      ).toBe(1);
      repairServer.send(record([turn('t1', 'seeded')]));
      const repairText = words(repairChat);
      expect(repairText, 'the oldest handed frame was dropped').not.toContain('handed-0-frame');
      expect(repairText, 'the repair stayed as the newest').toContain('repaired newest');
      stopRepair();
      expect(warned, 'each episode reported its overflow once').toHaveBeenCalledTimes(3);
    } finally {
      warned.mockRestore();
    }
  });

  it('buffers a seat_frames repair behind journal frames and skips a row the seed carries', () => {
    const server = fakeConnection(seededStore(null, 'loading'));
    openJournal(server.connection, key);
    journalUpdate(server.connection, {
      notice: { key: ORCHESTRATOR, severity: 'warning', text: 'journaled first' },
    });

    const { chat, stop } = startedChat(server, true);
    server.send({
      kind: 'seat_frames',
      slot: ORCHESTRATOR,
      epoch: null,
      ask: 0,
      frames: [
        {
          seq: 1,
          update: {
            chat_appended: {
              key: ORCHESTRATOR,
              msg: {
                type: 'user',
                uuid: 'u-already seeded',
                message: { role: 'user', content: [{ type: 'text', text: 'already seeded' }] },
              },
            },
          },
        },
        {
          seq: 2,
          update: { chat_appended: { key: ORCHESTRATOR, msg: said('repaired middle') } },
        },
      ],
    });
    expect(words(chat), 'the repair waits for the first load').not.toContain('repaired middle');

    server.send(record([turn('t1', 'already seeded')]));
    const text = words(chat);
    expect(text, 'the journal frame drew').toContain('journaled first');
    expect(text, 'the repair frame the seed does not carry drew').toContain('repaired middle');
    expect(text.indexOf('journaled first'), 'journal frames stay ahead of repairs').toBeLessThan(
      text.indexOf('repaired middle'),
    );
    expect(
      text.split('"u-already seeded"').length - 1,
      'a repair frame the seed already carries is not drawn twice',
    ).toBe(1);
    stop();
  });

  it('keeps journal frames and carry across a second eviction before the first load', () => {
    const server = fakeConnection(() => undefined);
    openJournal(server.connection, key, {
      waiting: [
        { uuid: 'carried-wait', since: 1, text: 'carried waiting', source: 'you', mine: true },
      ],
      drained: [],
      plainDrawn: [],
      emptied: [],
      unturned: [],
      rows: [
        {
          type: 'system',
          subtype: 'forge_notice',
          severity: 'warning',
          text: 'carried row',
        },
      ],
      released: [],
    });
    journalUpdate(server.connection, {
      notice: { key: ORCHESTRATOR, severity: 'warning', text: 'journaled first' },
    });

    const { chat: first, stop: stopFirst } = startedChat(server, true);
    server.update({
      notice: { key: ORCHESTRATOR, severity: 'warning', text: 'live before load' },
    });
    expect(words(first), 'nothing draws before the first load').not.toContain('journaled first');

    evict(server, first, stopFirst, 'second');

    const again = returnTo(server);
    expect(server.more(), 'the store is still missing').toHaveLength(0);
    server.send(page([turn('t1', 'seeded')], null));
    const text = words(again.chat);
    expect(text, 'the seed landed').toContain('seeded');
    expect(text, 'the carry survived the second eviction').toContain('carried row');
    expect(text, 'the original journal frame survived').toContain('journaled first');
    expect(text, 'the live frame buffered before eviction survived').toContain('live before load');
    expect(
      text.indexOf('carried row'),
      'the carry applies before the replayed frames',
    ).toBeLessThan(text.indexOf('journaled first'));
    expect(text.indexOf('journaled first'), 'the frames replay in arrival order').toBeLessThan(
      text.indexOf('live before load'),
    );

    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'carried-wait', state: 'sent', source: 'cli' },
    });
    expect(words(again.chat), 'the carried hold drains once').toContain('carried waiting');
    again.stop();
  });

  it('carries a drained forged row across an eviction and draws it at the drain', () => {
    vi.useFakeTimers({ toFake: ['Date'] });
    vi.setSystemTime(1_000_000);
    const { server } = connection();
    const victim = new Chat(server.connection, ORCHESTRATOR);
    const stopVictim = victim.start();

    server.update({
      prompt_queued: {
        key: ORCHESTRATOR,
        uuid: 'p-drained',
        text: 'announced words',
        source: 'you',
      },
    });
    server.update({
      chat_appended: { key: ORCHESTRATOR, msg: forgedUnder('forged words', 'p-drained') },
    });
    expect(words(victim), 'precondition: the forged row is held for the drain').not.toContain(
      'forged words',
    );
    const carried = victim.evictCarry();
    expect(carried.waiting, 'the wait is carried').toEqual([
      {
        uuid: 'p-drained',
        since: 1_000_000,
        text: 'announced words',
        source: 'you',
        mine: false,
      },
    ]);
    expect(carried.drained, 'the forged row is carried').toEqual([
      { uuid: 'p-drained', message: forgedUnder('forged words', 'p-drained') },
    ]);

    evict(server, victim, stopVictim, 'drained');
    const again = returnTo(server);
    expect(words(again.chat), 'the seed does not carry the forged row').not.toContain(
      'forged words',
    );

    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p-drained', state: 'sent', source: 'cli' },
    });
    const text = words(again.chat);
    expect(text.split('forged words').length - 1, 'the carried forged row draws once').toBe(1);
    expect(
      text,
      'the drain drew the carried row rather than rebuilding words from the announcement',
    ).not.toContain('announced words');
    again.stop();
  });

  it('carries a plainly drawn prompt id so the late forged frame is dropped on return', () => {
    const { server } = connection();
    const victim = new Chat(server.connection, ORCHESTRATOR);
    const stopVictim = victim.start();

    server.update({
      prompt_queued: { key: ORCHESTRATOR, uuid: 'p-plain', text: 'plain words', source: 'you' },
    });
    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p-plain', state: 'sent', source: 'cli' },
    });
    expect(words(victim), 'precondition: the drain drew the words plainly').toContain(
      'plain words',
    );
    expect(victim.evictCarry().plainDrawn, 'the drawn id is carried').toEqual(['p-plain']);

    evict(server, victim, stopVictim, 'plain');
    const again = returnTo(server);
    expect(words(again.chat), 'the seed does not carry the plainly drawn row').not.toContain(
      'plain words',
    );

    server.update({
      chat_appended: { key: ORCHESTRATOR, msg: forgedUnder('plain words', 'p-plain') },
    });
    expect(
      words(again.chat),
      'the late forged frame is dropped by the carried plain-drawn id',
    ).not.toContain('plain words');
    again.stop();
  });

  it('carries an unturned frame across an eviction and rides the next turn', () => {
    const server = fakeConnection(() => undefined);
    const victim = new Chat(server.connection, ORCHESTRATOR);
    const stopVictim = victim.start();
    server.send(page([], null));
    const waitingFrame = result('tu-unturned');
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: waitingFrame } });
    expect(words(victim), 'precondition: no turn to join').not.toContain('tu-unturned');
    expect(victim.evictCarry().unturned, 'the unturned frame is carried').toEqual([waitingFrame]);

    evict(server, victim, stopVictim, 'unturned');
    const again = returnTo(server);
    server.send(page([turn('t1', 'seeded')], null));
    expect(words(again.chat), 'the unturned frame waits for a turn').not.toContain('tu-unturned');

    server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed('next words') } });
    const opened = get(again.chat.value).turns.at(-1);
    const held = JSON.stringify(opened?.messages);
    expect(held, 'the unturned frame rode the next turn').toContain('tu-unturned');
    expect(held, 'ahead of the row that opened it').toContain('next words');
    expect(held.indexOf('tu-unturned'), 'in arrival order').toBeLessThan(
      held.indexOf('next words'),
    );
    again.stop();
  });

  it('carries an emptied turn across an eviction and refills it at the drain', () => {
    const stores = new Stores();
    const store = stores.open({ session: ORCHESTRATOR });
    store.set({
      header: { session_id: 's' },
      conversation: {
        turns: [
          turn('t1', 'seeded'),
          { key: 't-queued', messages: [forgedUnder('forged words', 'p-emptied')] },
        ],
        cursor: 'c0',
      },
    });
    const server = fakeConnection(() => store);
    const victim = new Chat(server.connection, ORCHESTRATOR);
    const stopVictim = victim.start();

    server.update({
      prompt_queued: {
        key: ORCHESTRATOR,
        uuid: 'p-emptied',
        text: 'announced words',
        source: 'you',
      },
    });
    expect(words(victim), 'precondition: the pull retracted the seeded row').not.toContain(
      'forged words',
    );
    expect(victim.evictCarry().emptied, 'the emptied turn is carried').toEqual([
      { uuid: 'p-emptied', key: 't-queued' },
    ]);

    evict(server, victim, stopVictim, 'emptied');
    const again = returnTo(server);
    expect(words(again.chat), 'the return pulls the seed copy back into the hold').not.toContain(
      'forged words',
    );

    server.update({
      prompt_lifecycle: { key: ORCHESTRATOR, uuid: 'p-emptied', state: 'sent', source: 'cli' },
    });
    const text = words(again.chat);
    expect(text.split('forged words').length - 1, 'the carried row draws once').toBe(1);
    expect(text, 'the drained row is the forged one').not.toContain('announced words');
    const filled = get(again.chat.value).turns.at(-1);
    expect(filled?.key, 'the drain refills the emptied turn').toBe('t-queued');
    expect(filled?.held ?? false, 'and the hold is over').toBe(false);
    again.stop();
  });

  it('drops carried client-only rows when the occupant is replaced', () => {
    const server = fakeConnection(() => seeded().store);
    const { chat, stop } = startedChat(server);
    server.update({ service_status: { severity: 'warning', message: 'old occupant row' } });
    expect(words(chat), 'precondition: the client row drew').toContain('old occupant row');

    server.update({ session_replaced: { key: ORCHESTRATOR, session_id: 'next' } });

    expect(chat.evictCarry().rows, 'the old occupant rows are not carried').toEqual([]);
    stop();
  });

  it('does not carry a client-only row a trim dropped', () => {
    const { server, chat, stop } = startedChat();
    server.send(page([turn('t0', 'first'), turn('t1', 'second')], null));
    server.update({ service_status: { severity: 'warning', message: 'trimmed client row' } });
    expect(words(chat), 'precondition: the client row joined the newest turn').toContain(
      'trimmed client row',
    );
    const heavy = `heavy ${'x'.repeat(5 << 20)}`;
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed(heavy) } });
    server.update({ chat_appended: { key: ORCHESTRATOR, msg: typed(`${heavy} again`) } });
    expect(get(chat.value).bytes, 'precondition: over the window').toBeGreaterThan(
      HISTORY_WINDOW_BYTES,
    );

    chat.trim();

    expect(
      get(chat.value).turns.map((row) => row.key),
      'precondition: the turn holding the client row was trimmed',
    ).not.toContain('t1');
    expect(words(chat), 'the client row is gone with its turn').not.toContain('trimmed client row');
    expect(chat.evictCarry().rows, 'a trimmed client row is not carried').toEqual([]);
    stop();
  });

  it('prunes a carried-row ref when a landing replaces its row object', () => {
    const cases: Array<{
      name: string;
      text: string;
      uuid: string;
      draw: string;
      send: (server: ReturnType<typeof fakeConnection>) => void;
    }> = [
      {
        name: 'prunes a carried-row ref when a page landing replaces its row object',
        text: 'carried row',
        uuid: 'u-carried-client',
        draw: 'the page copy draws once',
        send: (server) =>
          server.send(
            page(
              [
                {
                  key: 't-client',
                  messages: [forgedUnder('carried row', 'u-carried-client')],
                },
              ],
              null,
            ),
          ),
      },
      {
        name: 'prunes a carried-row ref when a settled delta replaces its row object',
        text: 'delta row',
        uuid: 'u-delta-client',
        draw: 'the delta copy draws once',
        send: (server) =>
          server.send(
            settledTurns([
              {
                key: null,
                messages: [forgedUnder('delta row', 'u-delta-client')],
              },
            ]),
          ),
      },
    ];

    for (const held of cases) {
      const server = fakeConnection(() => seeded().store);
      openJournal(server.connection, key, {
        waiting: [],
        drained: [],
        plainDrawn: [],
        emptied: [],
        unturned: [],
        rows: [forgedUnder(held.text, held.uuid)],
        released: [],
      });
      const { chat, stop } = startedChat(server, true);
      expect(words(chat), `${held.name}: precondition: the carried row drew`).toContain(held.text);
      expect(
        chat.evictCarry().rows,
        `${held.name}: precondition: the carried row is client-only`,
      ).toHaveLength(1);

      held.send(server);
      expect(words(chat), `${held.name}: ${held.draw}`).toContain(held.text);
      expect(
        chat.evictCarry().rows,
        `${held.name}: the replaced row object is pruned from the carried refs`,
      ).toEqual([]);
      stop();
    }
  });

  it('keeps one carried ref when the same client row object is carried twice', () => {
    const row = {
      type: 'system',
      subtype: 'forge_notice',
      severity: 'warning',
      text: 'same row',
    };
    const server = fakeConnection(() => seeded().store);
    openJournal(server.connection, key, {
      waiting: [],
      drained: [],
      plainDrawn: [],
      emptied: [],
      unturned: [],
      rows: [row, row],
      released: [],
    });
    const { chat, stop } = startedChat(server, true);
    expect(chat.evictCarry().rows, 'the duplicate ref is not carried twice').toHaveLength(1);
    stop();
  });

  it('caps carried client rows at the journal cap when evicting', () => {
    const server = fakeConnection(() => seeded().store);
    const victim = new Chat(server.connection, ORCHESTRATOR);
    const stopVictim = victim.start();
    for (let at = 0; at < JOURNAL_CAP + 1; at += 1) {
      server.update({
        review_activity_notice: {
          key: ORCHESTRATOR,
          branch: 'feat',
          waiting: 1,
          message: `row-${at}`,
        },
      });
    }
    evict(server, victim, stopVictim, 'cap');
    const carried = takeJournal(server.connection, key).carry;
    expect(carried?.rows).toHaveLength(JOURNAL_CAP);
    const texts = carried?.rows.map((row) => JSON.stringify(row)) ?? [];
    expect(texts[0], 'the oldest client row was dropped at the cap').toContain('row-1');
    expect(texts.at(-1), 'the newest client row stays').toContain(`row-${JOURNAL_CAP}`);
  });

  const clientRowSources: Array<{
    name: string;
    send: (server: ReturnType<typeof fakeConnection>) => void;
    expected: string;
  }> = [
    {
      name: 'connection_failed',
      send: (server) =>
        server.update({
          connection_failed: { key: ORCHESTRATOR, message: 'the process exited' },
        }),
      expected: 'Connection failed: the process exited',
    },
    {
      name: 'review_activity_notice',
      send: (server) =>
        server.update({
          review_activity_notice: {
            key: ORCHESTRATOR,
            branch: 'feat',
            waiting: 1,
            message: 'review tally line',
          },
        }),
      expected: 'review tally line',
    },
    {
      name: 'set_mode_failed',
      send: (server) =>
        server.update({
          set_mode_failed: { key: ORCHESTRATOR, mode: 'plan', message: 'mode not permitted' },
        }),
      expected: 'plan was refused: mode not permitted',
    },
    {
      name: 'set_model_failed',
      send: (server) =>
        server.update({
          set_model_failed: {
            key: ORCHESTRATOR,
            model: 'sonnet',
            message: 'model not available',
          },
        }),
      expected: 'sonnet was refused: model not available',
    },
    {
      name: 'refusal',
      send: () => refused(ORCHESTRATOR),
      expected: NOT_SENT,
    },
    {
      name: 'id-less notice',
      send: (server) =>
        server.update({
          notice: { key: ORCHESTRATOR, severity: 'warning', text: 'idless line' },
        }),
      expected: 'idless line',
    },
    {
      name: 'plan_limit turn_error',
      send: (server) =>
        server.update({
          turn_error: {
            key: ORCHESTRATOR,
            class: 'plan_limit',
            message: 'Usage limit reached',
            terminal_reason: null,
          },
        }),
      expected: 'Turn blocked by account or plan limits: Usage limit reached',
    },
    {
      name: 'service_status',
      send: (server) =>
        server.update({ service_status: { severity: 'warning', message: 'status line' } }),
      expected: 'status line',
    },
  ];

  for (const source of clientRowSources) {
    it(`carries a ${source.name} row across an eviction and draws it once`, () => {
      const { server } = connection();
      const victim = new Chat(server.connection, ORCHESTRATOR);
      const stopVictim = victim.start();
      source.send(server);
      expect(words(victim), `precondition: ${source.name} drew on the held Chat`).toContain(
        source.expected,
      );

      evict(server, victim, stopVictim, `client-${source.name}`);
      const again = returnTo(server);
      const text = words(again.chat);
      expect(text, `${source.name} draws on the return`).toContain(source.expected);
      expect(
        text.split(source.expected).length - 1,
        `${source.name} draws once on the return`,
      ).toBe(1);
      again.stop();
    });
  }
});
