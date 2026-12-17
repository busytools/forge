import { describe, expect, it, vi } from 'vitest';

import {
  JOURNAL_CAP,
  clearJournal,
  journalRefusal,
  journalUpdate,
  openJournal,
  takeJournal,
  type EvictedCarry,
} from './eviction-journal';
import { journalOverflows } from './eviction-journal.testing';
import { subjectKey, type SessionUpdate } from './protocol';
import type { SessionSlot } from './wire/types';

const SEAT: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'one' };
const OTHER: SessionSlot = { ...SEAT, label: 'two' };
const KEY = subjectKey({ session: SEAT });
const OTHER_KEY = subjectKey({ session: OTHER });

const queued = (uuid: string, text = 'words'): SessionUpdate => ({
  prompt_queued: { key: SEAT, uuid, text, source: 'you' },
});
const service = (message = 'slow'): SessionUpdate => ({
  service_status: { severity: 'warning', message },
});
const callOutput = (callId: string, line: string): SessionUpdate => ({
  call_output: { key: SEAT, call_id: callId, output: { lines: [line] } },
});
const notice = (text: string): SessionUpdate => ({
  notice: { key: SEAT, severity: 'warning', text },
});
const row = (text: string): unknown => ({
  type: 'system',
  subtype: 'forge_notice',
  severity: 'warning',
  text,
});

const emptyTaken = { frames: [], carry: undefined };

describe('the per-connection eviction journal', () => {
  it('journals slotted live-only frames for an open seat only', () => {
    const connection = {};
    openJournal(connection, KEY);

    const frames: SessionUpdate[] = [
      queued('p1'),
      { prompt_lifecycle: { key: SEAT, uuid: 'p1', state: 'sent', source: 'cli' } },
      { prompt_cancel_resolved: { key: SEAT, uuid: 'p2', cancelled: true } },
      callOutput('c1', 'out'),
      { connection_failed: { key: SEAT, message: 'exited' } },
      service('slow'),
      { turn_error: { key: SEAT, class: 'plan_limit', message: 'limit' } },
      notice('line'),
      { review_activity_notice: { key: SEAT, branch: 'feat', waiting: 1 } },
      { set_mode_failed: { key: SEAT, mode: 'plan', message: 'no' } },
      { set_model_failed: { key: SEAT, model: 'm', message: 'no' } },
    ];
    for (const frame of frames) journalUpdate(connection, frame);
    // A frame for a seat without an open journal is not kept, and neither is
    // a page-restorable one for a seat whose journal is open.
    journalUpdate(connection, {
      prompt_queued: { key: OTHER, uuid: 'p3', text: 'x', source: 'you' },
    });
    journalUpdate(connection, {
      chat_appended: { key: SEAT, msg: { type: 'assistant', uuid: 'a-1' } },
    });
    journalUpdate(connection, { file_index_changed: { key: SEAT, index: {} } });

    expect(takeJournal(connection, KEY)).toEqual({ frames, carry: undefined });
    expect(takeJournal(connection, OTHER_KEY)).toEqual(emptyTaken);
  });

  it('does not open a journal for a seat that has none', () => {
    const connection = {};
    journalUpdate(connection, queued('p1'));
    journalUpdate(connection, { service_status: { severity: 'warning', message: 'slow' } });
    journalRefusal(connection, KEY, 'not sent');

    expect(takeJournal(connection, KEY)).toEqual(emptyTaken);
  });

  it('gives a keyless service status to every open journal', () => {
    const connection = {};
    openJournal(connection, KEY);
    openJournal(connection, OTHER_KEY);
    const status = service('elevated errors');

    journalUpdate(connection, status);

    expect(takeJournal(connection, KEY)).toEqual({ frames: [status], carry: undefined });
    expect(takeJournal(connection, OTHER_KEY)).toEqual({ frames: [status], carry: undefined });
  });

  it('coalesces call output to the newest frame for the same call', () => {
    const connection = {};
    openJournal(connection, KEY);
    journalUpdate(connection, queued('p1'));
    journalUpdate(connection, callOutput('c1', 'first'));
    journalUpdate(connection, notice('between'));
    journalUpdate(connection, callOutput('c2', 'other call'));
    journalUpdate(connection, callOutput('c1', 'newest'));

    expect(takeJournal(connection, KEY)).toEqual({
      frames: [
        queued('p1'),
        notice('between'),
        callOutput('c2', 'other call'),
        callOutput('c1', 'newest'),
      ],
      carry: undefined,
    });
  });

  it('drops pending queue holds on connected, moves drained rows into released, and keeps the rest', () => {
    const connection = {};
    const carry: EvictedCarry = {
      waiting: [{ uuid: 'old', since: 1, text: 'old words', source: 'you', mine: true }],
      drained: [{ uuid: 'old', message: row('old drained') }],
      plainDrawn: ['old'],
      emptied: [{ uuid: 'old', key: 't-old' }],
      unturned: [row('waiting frame')],
      rows: [row('client row')],
      released: [],
    };
    openJournal(connection, KEY, carry);
    openJournal(connection, OTHER_KEY);
    journalUpdate(connection, queued('old'));
    journalUpdate(connection, {
      prompt_lifecycle: { key: SEAT, uuid: 'old', state: 'sent', source: 'cli' },
    });
    journalUpdate(connection, {
      prompt_cancel_resolved: { key: SEAT, uuid: 'old', cancelled: true },
    });
    journalUpdate(connection, notice('kept notice'));
    journalUpdate(connection, callOutput('c1', 'out'));
    const other: SessionUpdate = {
      prompt_queued: { key: OTHER, uuid: 'other', text: 'words', source: 'you' },
    };
    journalUpdate(connection, other);

    journalUpdate(connection, { connected: { key: SEAT, session_id: 'next' } });

    expect(takeJournal(connection, KEY)).toEqual({
      frames: [notice('kept notice'), callOutput('c1', 'out')],
      carry: {
        ...carry,
        waiting: [],
        drained: [],
        emptied: [],
        plainDrawn: [],
        released: [row('old drained')],
      },
    });
    expect(takeJournal(connection, OTHER_KEY), 'another seat is untouched').toEqual({
      frames: [other],
      carry: undefined,
    });
  });

  it('bounds connected-released drained rows at the cap', () => {
    const connection = {};
    const rows = Array.from({ length: JOURNAL_CAP }, (_, at) => row(`row ${at}`));
    const drained = Array.from({ length: JOURNAL_CAP + 2 }, (_, at) => ({
      uuid: `d${at}`,
      message: row(`drained ${at}`),
    }));
    const carry: EvictedCarry = {
      waiting: [],
      drained,
      plainDrawn: [],
      emptied: [],
      unturned: [],
      rows,
      released: [],
    };
    openJournal(connection, KEY, carry);

    journalUpdate(connection, { connected: { key: SEAT, session_id: 'next' } });

    const taken = takeJournal(connection, KEY);
    expect(taken.carry?.rows, 'client-only rows stay in rows').toEqual(rows);
    expect(taken.carry?.released).toHaveLength(JOURNAL_CAP);
    expect(taken.carry?.released[0], 'the oldest released row was dropped').toEqual(
      row('drained 2'),
    );
    expect(taken.carry?.released.at(-1), 'the newest released row stays').toEqual(
      row(`drained ${JOURNAL_CAP + 1}`),
    );
  });

  it('leaves the journal alone on spawning', () => {
    const connection = {};
    openJournal(connection, KEY);
    journalUpdate(connection, queued('old'));
    journalUpdate(connection, notice('kept'));

    journalUpdate(connection, { spawning: { key: SEAT, session_id: 'next' } });

    expect(takeJournal(connection, KEY)).toEqual({
      frames: [queued('old'), notice('kept')],
      carry: undefined,
    });
  });

  it('resets a seat journal on session_replaced and keeps it open', () => {
    const connection = {};
    const carry: EvictedCarry = {
      waiting: [],
      drained: [],
      plainDrawn: [],
      emptied: [],
      unturned: [],
      rows: [row('old client row')],
      released: [],
    };
    openJournal(connection, KEY, carry);
    openJournal(connection, OTHER_KEY);
    journalUpdate(connection, queued('old'));
    journalUpdate(connection, notice('old occupant'));
    const other: SessionUpdate = {
      prompt_queued: { key: OTHER, uuid: 'other', text: 'words', source: 'you' },
    };
    journalUpdate(connection, other);

    journalUpdate(connection, { session_replaced: { key: SEAT, session_id: 'next' } });
    journalUpdate(connection, queued('new'));

    expect(takeJournal(connection, KEY), 'the old occupant frames and carry went').toEqual({
      frames: [queued('new')],
      carry: undefined,
    });
    expect(takeJournal(connection, OTHER_KEY), 'another seat is untouched').toEqual({
      frames: [other],
      carry: undefined,
    });
  });

  it('appends a refusal only to an open journal', () => {
    const connection = {};
    openJournal(connection, KEY);
    openJournal(connection, OTHER_KEY);

    journalRefusal(connection, KEY, 'Not sent - the connection is down.');

    expect(takeJournal(connection, KEY)).toEqual({
      frames: [{ notice: { severity: 'warning', text: 'Not sent - the connection is down.' } }],
      carry: undefined,
    });
    expect(takeJournal(connection, OTHER_KEY)).toEqual(emptyTaken);
  });

  it('keeps the newest frames at the cap and reports the overflow once per episode', () => {
    const connection = {};
    openJournal(connection, KEY);
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const over = 3;

    for (let at = 0; at < JOURNAL_CAP + over; at += 1) {
      journalUpdate(connection, notice(`line ${at}`));
    }

    const taken = takeJournal(connection, KEY);
    expect(taken.frames).toHaveLength(JOURNAL_CAP);
    expect(taken.frames[0], 'the oldest frames were dropped').toEqual(notice(`line ${over}`));
    expect(taken.frames.at(-1), 'the newest frame stays').toEqual(
      notice(`line ${JOURNAL_CAP + over - 1}`),
    );
    expect(journalOverflows(connection), 'every dropped frame was counted').toBe(over);
    expect(warned, 'the overflow was reported once for the episode').toHaveBeenCalledTimes(1);

    openJournal(connection, KEY);
    for (let at = 0; at < JOURNAL_CAP + 2; at += 1) {
      journalUpdate(connection, notice(`again ${at}`));
    }
    expect(journalOverflows(connection), 'the second episode counts its own drops').toBe(over + 2);
    expect(warned, 'a fresh journal episode reports its overflow once').toHaveBeenCalledTimes(2);
    warned.mockRestore();
  });

  it('drains a journal once and returns a copy', () => {
    const connection = {};
    openJournal(connection, KEY);
    journalUpdate(connection, queued('p1'));

    const taken = takeJournal(connection, KEY);
    taken.frames.push(notice('injected'));
    expect(takeJournal(connection, KEY), 'the journal drained once').toEqual(emptyTaken);
  });

  it('carries the eviction snapshot across the drain and resets it on a fresh open', () => {
    const connection = {};
    const carry: EvictedCarry = {
      waiting: [{ uuid: 'p1', since: 5, text: 'queued words', source: 'you', mine: true }],
      drained: [{ uuid: 'p1', message: row('forged') }],
      plainDrawn: ['p2'],
      emptied: [{ uuid: 'p3', key: 't1' }],
      unturned: [row('no turn yet')],
      rows: [row('client row')],
      released: [],
    };
    openJournal(connection, KEY, carry);

    expect(takeJournal(connection, KEY), 'the carry crosses with the journal').toEqual({
      frames: [],
      carry,
    });

    openJournal(connection, KEY);
    expect(takeJournal(connection, KEY), 'a fresh open without a carry resets it').toEqual(
      emptyTaken,
    );
  });

  it('opens a fresh empty journal when the seat is evicted again', () => {
    const connection = {};
    openJournal(connection, KEY);
    journalUpdate(connection, queued('p1'));
    expect(takeJournal(connection, KEY)).toEqual({ frames: [queued('p1')], carry: undefined });

    openJournal(connection, KEY);
    journalUpdate(connection, queued('p2'));
    expect(takeJournal(connection, KEY)).toEqual({ frames: [queued('p2')], carry: undefined });
  });

  it('truncates frames handed to a fresh journal to the newest cap', () => {
    const connection = {};
    const frames = Array.from({ length: JOURNAL_CAP + 3 }, (_, at) => notice(`handed ${at}`));
    openJournal(connection, KEY, undefined, frames);

    const taken = takeJournal(connection, KEY);
    expect(taken.frames).toHaveLength(JOURNAL_CAP);
    expect(taken.frames[0], 'the oldest handed frames were dropped').toEqual(notice('handed 3'));
    expect(taken.frames.at(-1), 'the newest stays').toEqual(notice(`handed ${JOURNAL_CAP + 2}`));
  });

  it('drops a journal on clear and leaves the other seats alone', () => {
    const connection = {};
    openJournal(connection, KEY);
    openJournal(connection, OTHER_KEY);
    journalUpdate(connection, queued('p1'));
    journalUpdate(connection, {
      prompt_queued: { key: OTHER, uuid: 'p2', text: 'x', source: 'you' },
    });

    clearJournal(connection, KEY);

    expect(takeJournal(connection, KEY)).toEqual(emptyTaken);
    expect(takeJournal(connection, OTHER_KEY)).toEqual({
      frames: [{ prompt_queued: { key: OTHER, uuid: 'p2', text: 'x', source: 'you' } }],
      carry: undefined,
    });
  });

  it('isolates one connection from another', () => {
    const one = {};
    const two = {};
    openJournal(one, KEY);
    openJournal(two, KEY);
    journalUpdate(one, notice('from one'));
    journalUpdate(two, notice('from two'));

    expect(takeJournal(one, KEY)).toEqual({ frames: [notice('from one')], carry: undefined });
    expect(takeJournal(two, KEY)).toEqual({ frames: [notice('from two')], carry: undefined });
    expect(journalOverflows(one)).toBe(0);
  });
});
