import { describe, expect, it, vi } from 'vitest';

import {
  JOURNAL_CAP,
  clearJournal,
  journalOverflows,
  journalRefusal,
  journalUpdate,
  openJournal,
  takeJournal,
} from './eviction-journal';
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

    expect(takeJournal(connection, KEY)).toEqual(frames);
    expect(takeJournal(connection, OTHER_KEY)).toEqual([]);
  });

  it('does not open a journal for a seat that has none', () => {
    const connection = {};
    journalUpdate(connection, queued('p1'));
    journalUpdate(connection, { service_status: { severity: 'warning', message: 'slow' } });
    journalRefusal(connection, KEY, 'not sent');

    expect(takeJournal(connection, KEY)).toEqual([]);
  });

  it('gives a keyless service status to every open journal', () => {
    const connection = {};
    openJournal(connection, KEY);
    openJournal(connection, OTHER_KEY);
    const status = service('elevated errors');

    journalUpdate(connection, status);

    expect(takeJournal(connection, KEY)).toEqual([status]);
    expect(takeJournal(connection, OTHER_KEY)).toEqual([status]);
  });

  it('coalesces call output to the newest frame for the same call', () => {
    const connection = {};
    openJournal(connection, KEY);
    journalUpdate(connection, queued('p1'));
    journalUpdate(connection, callOutput('c1', 'first'));
    journalUpdate(connection, notice('between'));
    journalUpdate(connection, callOutput('c2', 'other call'));
    journalUpdate(connection, callOutput('c1', 'newest'));

    expect(takeJournal(connection, KEY)).toEqual([
      queued('p1'),
      notice('between'),
      callOutput('c2', 'other call'),
      callOutput('c1', 'newest'),
    ]);
  });

  it('empties a seat journal on an occupant replacement and keeps it open', () => {
    const connection = {};
    openJournal(connection, KEY);
    openJournal(connection, OTHER_KEY);
    journalUpdate(connection, queued('old'));
    journalUpdate(connection, notice('old occupant'));
    const other: SessionUpdate = {
      prompt_queued: { key: OTHER, uuid: 'other', text: 'words', source: 'you' },
    };
    journalUpdate(connection, other);

    journalUpdate(connection, { connected: { key: SEAT, session_id: 'new' } });
    journalUpdate(connection, queued('new'));

    expect(takeJournal(connection, KEY), 'the old occupant frames went and the new stayed').toEqual(
      [queued('new')],
    );
    expect(takeJournal(connection, OTHER_KEY), 'another seat is untouched').toEqual([other]);
  });

  it('resets a seat journal on every replacement variant', () => {
    for (const name of ['spawning', 'connected', 'session_replaced']) {
      const connection = {};
      openJournal(connection, KEY);
      journalUpdate(connection, queued('old'));
      journalUpdate(connection, { [name]: { key: SEAT, session_id: 'next' } });
      expect(takeJournal(connection, KEY), `${name} reset the journal`).toEqual([]);
    }
  });

  it('appends a refusal only to an open journal', () => {
    const connection = {};
    openJournal(connection, KEY);
    openJournal(connection, OTHER_KEY);

    journalRefusal(connection, KEY, 'Not sent - the connection is down.');

    expect(takeJournal(connection, KEY)).toEqual([
      { notice: { severity: 'warning', text: 'Not sent - the connection is down.' } },
    ]);
    expect(takeJournal(connection, OTHER_KEY)).toEqual([]);
  });

  it('keeps the newest frames at the cap and surfaces the overflow', () => {
    const connection = {};
    openJournal(connection, KEY);
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const over = 3;

    for (let at = 0; at < JOURNAL_CAP + over; at += 1) {
      journalUpdate(connection, notice(`line ${at}`));
    }

    const frames = takeJournal(connection, KEY);
    expect(frames).toHaveLength(JOURNAL_CAP);
    expect(frames[0], 'the oldest frames were dropped').toEqual(notice(`line ${over}`));
    expect(frames.at(-1), 'the newest frame stays').toEqual(
      notice(`line ${JOURNAL_CAP + over - 1}`),
    );
    expect(journalOverflows(connection), 'the overflow was counted').toBe(over);
    expect(warned, 'the overflow was reported').toHaveBeenCalled();
    warned.mockRestore();
  });

  it('drains a journal once and returns a copy', () => {
    const connection = {};
    openJournal(connection, KEY);
    journalUpdate(connection, queued('p1'));

    const taken = takeJournal(connection, KEY);
    taken.push(notice('injected'));
    expect(takeJournal(connection, KEY), 'the journal drained once').toEqual([]);
  });

  it('opens a fresh empty journal when the seat is evicted again', () => {
    const connection = {};
    openJournal(connection, KEY);
    journalUpdate(connection, queued('p1'));
    expect(takeJournal(connection, KEY)).toEqual([queued('p1')]);

    openJournal(connection, KEY);
    journalUpdate(connection, queued('p2'));
    expect(takeJournal(connection, KEY)).toEqual([queued('p2')]);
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

    expect(takeJournal(connection, KEY)).toEqual([]);
    expect(takeJournal(connection, OTHER_KEY)).toEqual([
      { prompt_queued: { key: OTHER, uuid: 'p2', text: 'x', source: 'you' } },
    ]);
  });

  it('isolates one connection from another', () => {
    const one = {};
    const two = {};
    openJournal(one, KEY);
    openJournal(two, KEY);
    journalUpdate(one, notice('from one'));
    journalUpdate(two, notice('from two'));

    expect(takeJournal(one, KEY)).toEqual([notice('from one')]);
    expect(takeJournal(two, KEY)).toEqual([notice('from two')]);
    expect(journalOverflows(one)).toBe(0);
  });
});
