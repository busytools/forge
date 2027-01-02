// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { get } from 'svelte/store';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { echoes } from '../chat/echoes.svelte';
import { boxKey } from '../composer/box.svelte';
import { boardWire, homeWire } from '../dev/fixture.data';
import { currentRoute } from '../routes';
import type { Connection } from '../socket';
import { violationsOf } from '../testing/axe';
import type { BoardWire } from '../wire/board';
import type { BoardRow, Task } from '../wire/home';
import type { SessionSlot } from '../wire/types';
import Board from './Board.svelte';
import Frames from './testing/Frames.svelte';

const ORG = 'TestOrg';
const PROJECT = 'proj';
const SEAT: SessionSlot = { org: ORG, project: PROJECT, label: 'orchestrator' };
const THREAD: SessionSlot = { org: ORG, project: PROJECT, label: 'w-1' };
const PROMPT =
  'I want to discuss this row: the open portfolio ask (row t-ask). Read the row and start the conversation.';
const CLOSED = 'the socket is closed, so the agent was not notified';

let app: Record<string, unknown> | null = null;

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
  echoes.clearSeat(boxKey(SEAT));
  echoes.clearSeat(boxKey(THREAD));
});

beforeEach(() => {
  currentRoute.set({ name: 'home' });
  history.replaceState(null, '', '/');
});

function task(id: string, owner: SessionSlot): Task {
  return {
    id,
    project_name: PROJECT,
    subject: 'the open portfolio ask',
    active_form: null,
    detail: null,
    status: 'waiting',
    kind: 'finite',
    owner,
    parent: null,
    waiting_on: {
      kind: 'user',
      detail: null,
      on: [],
      verification: false,
      since: { secs_since_epoch: 0, nanos_since_epoch: 0 },
    },
    request: { kind: 'decision', question: 'Which listing budget applies?', options: ['F', 'E'] },
    estimate: null,
    cadence: null,
    rank: null,
    verify: null,
    links: [],
    evidence: null,
    version: 0,
    archived_at: null,
    created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
    updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
  };
}

function row(ask: Task, live: boolean): BoardRow {
  return {
    task: ask,
    worked_secs: 0,
    updated_secs_ago: 60,
    owner_live: live,
    wait_secs: 60,
    marks: { ready: false, in_review: false, overdue: false, stale: false, to_close: false },
    rollup: null,
    parent_subject: null,
    blocks: [],
    history: [],
    history_total: 0,
  };
}

function boardWith(rows: BoardRow[]): BoardWire {
  const first = boardWire.projects[0];
  if (first === undefined) throw new Error('the fixture holds no project');
  return { ...boardWire, projects: [{ ...first, rows, rows_total: rows.length }] };
}

function connectionOf(
  dispatch: (command: unknown, at?: SessionSlot) => Promise<unknown>,
): Connection {
  return { dispatch, store: () => undefined } as unknown as Connection;
}

function mountBoard(rows: BoardRow[], connection: Connection | null): void {
  app = mount(Board, {
    target: document.body,
    props: {
      wire: homeWire,
      board: { wire: boardWith(rows), refused: null },
      org: ORG,
      project: PROJECT,
      initialMode: 'window' as const,
      onact: () => {},
      connection,
      dictation: false,
    },
  });
  flushSync();
}

function discussLink(): HTMLAnchorElement | null {
  const found = [...document.querySelectorAll<HTMLAnchorElement>('a')].find(
    (link) => link.textContent?.trim() === 'discuss',
  );
  return found ?? null;
}

function press(link: Element, init: MouseEventInit = {}): MouseEvent {
  const event = new MouseEvent('click', { bubbles: true, cancelable: true, button: 0, ...init });
  link.dispatchEvent(event);
  flushSync();
  return event;
}

/** A connection whose dispatches are recorded, with the seat each addressed. */
function recording(
  answer: (command: unknown, at?: SessionSlot) => Promise<unknown> = () => Promise.resolve(null),
): { sent: Array<{ command: unknown; at: SessionSlot | undefined }>; connection: Connection } {
  const sent: Array<{ command: unknown; at: SessionSlot | undefined }> = [];
  const connection = connectionOf((command, at) => {
    const crossing = answer(command, at);
    sent.push({ command, at });
    return crossing;
  });
  return { sent, connection };
}

/** The refusal line drawn on a card, or null when none is. */
function refusalOn(id: string): string | null {
  return (
    document.querySelector(`.w-need[data-id="${id}"] .w-foot p.w-hold[role=status]`)?.textContent ??
    null
  );
}

/** A rejected crossing carrying the value given, Error or not. */
function rejected(why: Error): () => Promise<never> {
  return () => Promise.reject(why);
}

describe('the board discuss door', () => {
  it('sends the owner seat a prompt naming the row and opens it', async () => {
    const { sent, connection } = recording();
    mountBoard([row(task('t-ask', SEAT), true)], connection);
    const link = discussLink();
    expect(link, 'a live-seat card draws the discuss door').not.toBeNull();
    if (link === null) return;
    expect(link.getAttribute('href')).toBe('/session/TestOrg/proj/orchestrator');
    const event = press(link);
    expect(event.defaultPrevented, 'the press navigates in place').toBe(true);
    expect(sent).toHaveLength(1);
    expect(sent[0]?.at, 'the board press names no click seat').toBeUndefined();
    const command = sent[0]?.command as { prompt_under?: Record<string, unknown> };
    const under = command.prompt_under;
    expect(under, 'the press sends the composer path command').toBeDefined();
    if (under === undefined) return;
    expect(under['key']).toEqual(SEAT);
    expect(under['text']).toBe(PROMPT);
    expect(under['source']).toBe('you');
    expect(under['attachments']).toEqual([]);
    expect(typeof under['uuid']).toBe('string');
    expect(String(under['uuid']).length).toBeGreaterThan(0);
    expect(typeof under['dispatch_id']).toBe('number');
    const pending = echoes.of(boxKey(SEAT));
    expect(pending, 'the send draws as the person own pending row').toHaveLength(1);
    expect(pending[0]?.uuid).toBe(under['uuid']);
    expect(pending[0]?.words).toBe(PROMPT);
    expect(pending[0]?.state).toBe('sending');
    expect(pending[0]?.running, 'posted as one a running turn may answer').toBe(true);
    await Promise.resolve();
    expect(
      echoes.of(boxKey(SEAT))[0]?.acceptedAt,
      'acceptance lands on the crossing',
    ).not.toBeNull();
    expect(get(currentRoute)).toEqual({ name: 'session', slot: SEAT });
    expect(await violationsOf(document.body.innerHTML), 'the card passes axe').toEqual([]);
  });

  it('sends a thread-owned row to that thread seat', () => {
    const { sent, connection } = recording();
    mountBoard([row(task('t-thread', THREAD), true)], connection);
    const link = discussLink();
    expect(link?.getAttribute('href')).toBe('/session/TestOrg/proj/w-1');
    if (link === null) return;
    press(link);
    const under = (sent[0]?.command as { prompt_under?: { key?: SessionSlot } } | undefined)
      ?.prompt_under;
    expect(under?.key).toEqual(THREAD);
    expect(sent[0]?.at, 'the board press names no click seat').toBeUndefined();
    expect(get(currentRoute)).toEqual({ name: 'session', slot: THREAD });
  });

  it('keeps a refused row awaiting retry when the board discusses in that seat', () => {
    const { sent, connection } = recording();
    mountBoard([row(task('t-ask', SEAT), true)], connection);
    const link = discussLink();
    if (link === null) throw new Error('no discuss door drawn');
    echoes.post(boxKey(SEAT), 'kept', 'words that did not go', false, echoes.mint());
    echoes.refuse(boxKey(SEAT), 'kept', 'the socket closed');
    press(link);
    const pending = echoes.of(boxKey(SEAT));
    expect(
      pending.find((held) => held.uuid === 'kept')?.state,
      'the refused row awaits the reader in the seat',
    ).toBe('not_sent');
    expect(
      pending.some((held) => held.uuid !== 'kept' && held.state === 'sending'),
      'the discuss send draws beside it',
    ).toBe(true);
    expect(sent).toHaveLength(1);
  });

  it('leaves a modified click to the browser and sends nothing', () => {
    const { sent, connection } = recording();
    mountBoard([row(task('t-ask', SEAT), true)], connection);
    const link = discussLink();
    if (link === null) throw new Error('no discuss door drawn');
    const event = press(link, { metaKey: true });
    expect(sent, 'a modifier click only opens the seat').toHaveLength(0);
    expect(event.defaultPrevented).toBe(false);
    for (const init of [{ ctrlKey: true }, { shiftKey: true }, { altKey: true }, { button: 2 }]) {
      const other = press(link, init);
      expect(sent, `a ${JSON.stringify(init)} click sends nothing`).toHaveLength(0);
      expect(other.defaultPrevented).toBe(false);
    }
    expect(echoes.of(boxKey(SEAT))).toHaveLength(0);
    expect(get(currentRoute)).toEqual({ name: 'home' });
  });

  it('stays on the board and says the agent was not notified on a closed socket', () => {
    const { connection } = recording(() => {
      throw new Error('the socket is not open');
    });
    mountBoard([row(task('t-ask', SEAT), true)], connection);
    const link = discussLink();
    if (link === null) throw new Error('no discuss door drawn');
    const event = press(link);
    expect(event.defaultPrevented).toBe(true);
    expect(get(currentRoute)).toEqual({ name: 'home' });
    expect(refusalOn('t-ask')).toBe(CLOSED);
    expect(document.querySelector('.b-said'), 'no page-level line').toBeNull();
    expect(echoes.of(boxKey(SEAT))).toHaveLength(0);
  });

  it('draws no discuss door for a row whose owner has no live seat', () => {
    const { connection } = recording();
    mountBoard([row(task('t-dead', SEAT), false)], connection);
    expect(discussLink(), 'a dead-owner card hides the discuss door').toBeNull();
    expect(document.body.textContent).toContain('open the row');
  });

  it('stays on the board and says the agent was not notified with no connection', () => {
    mountBoard([row(task('t-ask', SEAT), true)], null);
    const link = discussLink();
    if (link === null) throw new Error('no discuss door drawn');
    const event = press(link);
    expect(event.defaultPrevented).toBe(true);
    expect(get(currentRoute)).toEqual({ name: 'home' });
    expect(refusalOn('t-ask')).toBe(CLOSED);
    expect(document.querySelector('.b-said'), 'no page-level line').toBeNull();
    expect(echoes.of(boxKey(SEAT))).toHaveLength(0);
  });

  it('clears the refusal line when a later press succeeds', () => {
    let fail = true;
    const { sent, connection } = recording(() => {
      if (fail) {
        fail = false;
        throw new Error('the socket is not open');
      }
      return Promise.resolve(null);
    });
    mountBoard([row(task('t-ask', SEAT), true)], connection);
    const link = discussLink();
    if (link === null) throw new Error('no discuss door drawn');
    press(link);
    expect(refusalOn('t-ask')).toBe(CLOSED);
    expect(get(currentRoute)).toEqual({ name: 'home' });

    press(link);
    expect(refusalOn('t-ask'), 'the line is gone after the later press succeeds').toBeNull();
    expect(get(currentRoute)).toEqual({ name: 'session', slot: SEAT });
    expect(sent).toHaveLength(1);
  });

  it('draws the refusal on the pressed card only', () => {
    const { connection } = recording(() => {
      throw new Error('the socket is not open');
    });
    mountBoard([row(task('t-ask', SEAT), true), row(task('t-other', SEAT), true)], connection);
    const link = document.querySelector<HTMLAnchorElement>(
      '.w-need[data-id="t-ask"] a.w-foot-link',
    );
    expect(link?.textContent?.trim(), 'the pressed card draws its discuss door').toBe('discuss');
    if (link === null) return;
    press(link);
    expect(refusalOn('t-ask')).toBe(CLOSED);
    expect(refusalOn('t-other'), 'the other card stays quiet').toBeNull();
  });

  it('takes the refusal with the door when the owner seat goes away', () => {
    const { connection } = recording(() => {
      throw new Error('the socket is not open');
    });
    const frame = mount(Frames, {
      target: document.body,
      props: {
        initial: { home: homeWire, board: boardWith([row(task('t-ask', SEAT), true)]) },
        mode: 'window' as const,
        onact: () => {},
        connection,
      },
    }) as unknown as { set: (next: { home: typeof homeWire; board: BoardWire }) => void };
    flushSync();
    app = frame;
    const link = discussLink();
    if (link === null) throw new Error('no discuss door drawn');
    press(link);
    expect(refusalOn('t-ask')).toBe(CLOSED);

    frame.set({
      home: homeWire,
      board: boardWith([row(task('t-ask', SEAT), false)]),
    });
    flushSync();
    expect(refusalOn('t-ask'), 'the line went with the door').toBeNull();
    expect(discussLink(), 'the door went with the live seat').toBeNull();

    frame.set({
      home: homeWire,
      board: boardWith([row(task('t-ask', SEAT), true)]),
    });
    flushSync();
    expect(discussLink(), 'the door is back with the live seat').not.toBeNull();
    expect(refusalOn('t-ask'), 'the old refusal does not return').toBeNull();
  });

  it('sends a fresh uuid and dispatch id on every press', () => {
    const { sent, connection } = recording();
    mountBoard([row(task('t-ask', SEAT), true)], connection);
    const link = discussLink();
    if (link === null) throw new Error('no discuss door drawn');
    press(link);
    press(link);
    expect(sent).toHaveLength(2);
    const under = (at: number): Record<string, unknown> | undefined =>
      (sent[at]?.command as { prompt_under?: Record<string, unknown> } | undefined)?.prompt_under;
    expect(under(0)?.['uuid'], 'each press mints its own prompt id').not.toBe(under(1)?.['uuid']);
    expect(under(0)?.['dispatch_id'], 'and its own dispatch id').not.toBe(
      under(1)?.['dispatch_id'],
    );
  });

  const rejectionCases: Array<{ why: Error | string; reason: string }> = [
    {
      why: new Error('the socket is open but the frame did not go'),
      reason: 'the socket is open but the frame did not go',
    },
    { why: 'refused', reason: 'refused' },
  ];

  it.each(rejectionCases)(
    'refuses the pending row with the reason the crossing rejects with: $reason',
    async ({ why, reason }) => {
      // The narrow cast meets the lint rule that asks Promise rejections to
      // carry an Error while the string case still rejects without one.
      const { sent, connection } = recording(rejected(why as Error));
      mountBoard([row(task('t-ask', SEAT), true)], connection);
      const link = discussLink();
      if (link === null) throw new Error('no discuss door drawn');
      press(link);
      await Promise.resolve();
      const under = (sent[0]?.command as { prompt_under?: { uuid?: string } } | undefined)
        ?.prompt_under;
      const pending = echoes.of(boxKey(SEAT)).find((entry) => entry.uuid === under?.uuid);
      expect(pending?.state, 'the rejected crossing refuses the row').toBe('not_sent');
      expect(pending?.reason, 'with the rejection reason').toBe(reason);
      expect(pending?.acceptedAt, 'nothing was accepted').toBeNull();
      expect(get(currentRoute), 'the press still opens the seat').toEqual({
        name: 'session',
        slot: SEAT,
      });
    },
  );
});
