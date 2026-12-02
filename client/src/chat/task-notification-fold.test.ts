// A foreground call that outlives the CLI's task threshold opens a task, and
// its `task_notification` carries the call's own description as the summary.
// The call row already draws that description and is already settled by the
// task fact, so the notice is the same words twice while the call's row is
// still in the run (#3088).
import { describe, expect, it } from 'vitest';

import { fold, type Unit, type WorkRow } from './units';

/** One assistant frame carrying a single Bash call. */
const call = (id: string, description: string, command = 'sleep 4; echo slow'): unknown => ({
  type: 'assistant',
  uuid: `a-${id}`,
  message: {
    id: `m-${id}`,
    role: 'assistant',
    model: 'claude-opus-5',
    content: [{ type: 'tool_use', id, name: 'Bash', input: { command, description } }],
  },
});

/** One assistant frame carrying several calls, as a message calling twice does. */
const calls = (list: { id: string; description: string }[]): unknown => ({
  type: 'assistant',
  uuid: `a-${list.map((one) => one.id).join('-')}`,
  message: {
    id: `m-${list.map((one) => one.id).join('-')}`,
    role: 'assistant',
    model: 'claude-opus-5',
    content: list.map((one) => ({
      type: 'tool_use',
      id: one.id,
      name: 'Bash',
      input: { command: 'sleep 4; echo slow', description: one.description },
    })),
  },
});

/** One assistant frame carrying prose, which draws a row of its own. */
const said = (text: string): unknown => ({
  type: 'assistant',
  uuid: `t-${text}`,
  message: {
    id: 'm-text',
    role: 'assistant',
    model: 'claude-opus-5',
    content: [{ type: 'text', text }],
  },
});

/** The CLI's `task_started` for a foreground call. */
const started = (id: string, description: string): unknown => ({
  type: 'system',
  subtype: 'task_started',
  task_id: `task-${id}`,
  tool_use_id: id,
  description,
  is_backgrounded: false,
});

/** The CLI's `task_notification` for the same call. */
const notified = (
  id: string,
  summary: string,
  status = 'completed',
  extra: Record<string, unknown> = {},
): unknown => ({
  type: 'system',
  subtype: 'task_notification',
  task_id: `task-${id}`,
  tool_use_id: id,
  status,
  output_file: '',
  summary,
  ...extra,
});

/** The call's own result, which the fold draws on the call's row. */
const answered = (id: string): unknown => ({
  type: 'user',
  uuid: `r-${id}`,
  message: {
    role: 'user',
    content: [{ type: 'tool_result', tool_use_id: id, content: 'done', is_error: false }],
  },
});

const rowsOf = (units: Unit[]): WorkRow[] =>
  units.flatMap((unit) => (unit.kind === 'leaves' ? unit.rows : []));

const callsOf = (units: Unit[]): Extract<WorkRow, { tag: 'call' }>[] =>
  rowsOf(units).filter((row): row is Extract<WorkRow, { tag: 'call' }> => row.tag === 'call');

const noticesOf = (units: Unit[]): string[] =>
  units.flatMap((unit) => (unit.kind === 'notice' ? [unit.notice.text] : []));

describe('a foreground call ending with its task notification', () => {
  it('draws one row whose own status says it finished', () => {
    const units = fold([
      call('t1', 'Slow probe'),
      started('t1', 'Slow probe'),
      notified('t1', 'Slow probe'),
    ]);
    const calls = callsOf(units);
    expect(calls.map((row) => row.leaf.title)).toEqual(['Slow probe']);
    expect(calls[0]?.leaf.status).toBe('completed');
    expect(noticesOf(units)).toEqual([]);
  });

  it('keeps the notice once the run has flushed past the call', () => {
    const units = fold([
      call('t1', 'Slow probe'),
      said('Working on the rest'),
      notified('t1', 'Slow probe'),
    ]);
    expect(noticesOf(units)).toEqual(['Slow probe']);
    expect(callsOf(units)).toHaveLength(1);
  });

  it('draws no notice for a failed ending that repeats the call title', () => {
    // The ending's status is not what decides whether its words are news: a
    // failed foreground call's summary is still the call's own description,
    // and the call row already draws it - the repro was a Bash call exiting 1
    // whose title landed twice.
    const units = fold([
      call('t1', 'Preview the release without publishing'),
      started('t1', 'Preview the release without publishing'),
      notified('t1', 'Preview the release without publishing', 'failed'),
    ]);
    expect(noticesOf(units)).toEqual([]);
    expect(callsOf(units)[0]?.leaf.status).toBe('failed');
  });

  it('keeps a failed ending whose words are the failure reason', () => {
    // The control: a reason the row does not say is the news the notice is
    // for, so the gate is the words rather than the ending's status.
    const units = fold([
      call('t1', 'Watch CI'),
      started('t1', 'Watch CI'),
      notified('t1', 'Background command "Watch CI" failed with exit code 1', 'failed'),
    ]);
    expect(noticesOf(units)).toEqual(['Background command "Watch CI" failed with exit code 1']);
    expect(callsOf(units)[0]?.leaf.status).toBe('failed');
  });

  it('keeps a summary the call row does not already say', () => {
    const units = fold([
      call('t1', 'Watch CI'),
      notified('t1', 'Background command "Watch CI" completed (exit code 0)'),
    ]);
    expect(noticesOf(units)).toEqual(['Background command "Watch CI" completed (exit code 0)']);
  });

  it('matches the call by id, not by the shared description', () => {
    // Two calls in one run share a description; the ending names the FIRST
    // while the second is the run's newest row. The first call's own row is
    // in the run and already says the words, so no notice draws - position
    // in the run is not what decides.
    const first = fold([call('t1', 'probe'), call('t2', 'probe'), notified('t1', 'probe')]);
    expect(noticesOf(first)).toEqual([]);
    expect(callsOf(first).map((row) => row.leaf.id)).toEqual(['t1', 't2']);

    // The ending names the newest call: its own row carries the words.
    const second = fold([call('t1', 'probe'), call('t2', 'probe'), notified('t2', 'probe')]);
    expect(noticesOf(second)).toEqual([]);
    expect(callsOf(second).map((row) => row.leaf.id)).toEqual(['t1', 't2']);
  });

  it('draws no notice when two calls in one message carry different names', () => {
    // The shape the report shows: one assistant message calling twice, the
    // ending naming the first. The second call's row is the run's newest, so
    // a tail check misses the first and draws its words a second time.
    const units = fold([
      calls([
        { id: 't1', description: 'Get PR head SHAs' },
        { id: 't2', description: 'Get mergeability' },
      ]),
      notified('t1', 'Get PR head SHAs'),
    ]);
    expect(noticesOf(units)).toEqual([]);
    expect(callsOf(units).map((row) => row.leaf.title)).toEqual([
      'Get PR head SHAs',
      'Get mergeability',
    ]);
  });

  it("keeps an ending whose summary is another call's title", () => {
    // The ending names the second call but says the first call's words: the
    // row the id names does not carry them, so the notice draws. A match on
    // any row's title rather than the named row would swallow it.
    const units = fold([
      calls([
        { id: 't1', description: 'Get PR head SHAs' },
        { id: 't2', description: 'Get mergeability' },
      ]),
      notified('t2', 'Get PR head SHAs'),
    ]);
    expect(noticesOf(units)).toEqual(['Get PR head SHAs']);
    expect(callsOf(units).map((row) => row.leaf.title)).toEqual([
      'Get PR head SHAs',
      'Get mergeability',
    ]);
  });

  it('suppresses a repeated id that names the second call, not the first', () => {
    // An engine can repeat a tool_use id. The ending carries the second
    // call's title, and that call's own row is in the run, so the notice is
    // the same words twice. A find on the id alone answers with the first
    // row, whose title differs, and draws the notice again.
    const units = fold([
      calls([
        { id: 't1', description: 'First probe' },
        { id: 't1', description: 'Second probe' },
      ]),
      notified('t1', 'Second probe'),
    ]);
    expect(noticesOf(units)).toEqual([]);
    expect(callsOf(units).map((row) => row.leaf.title)).toEqual(['First probe', 'Second probe']);
  });

  it('suppresses a repeated id that names the first call, not the newest', () => {
    // The ending names the earlier of two calls sharing an id, while the
    // later same-id row is the run's newest. A findLast on the id alone
    // answers with the newer row, whose title differs, and draws the notice
    // again even though the first row already says the words.
    const units = fold([
      calls([
        { id: 't1', description: 'First probe' },
        { id: 't1', description: 'Second probe' },
      ]),
      notified('t1', 'First probe'),
    ]);
    expect(noticesOf(units)).toEqual([]);
    expect(callsOf(units).map((row) => row.leaf.title)).toEqual(['First probe', 'Second probe']);
  });

  it('keeps a repeated id ending whose summary matches no call title', () => {
    const units = fold([
      calls([
        { id: 't1', description: 'First probe' },
        { id: 't1', description: 'Second probe' },
      ]),
      notified('t1', 'Something neither row says'),
    ]);
    expect(noticesOf(units)).toEqual(['Something neither row says']);
    expect(callsOf(units).map((row) => row.leaf.title)).toEqual(['First probe', 'Second probe']);
  });

  it('keeps a quick call at one row, with no task frames at all', () => {
    const units = fold([call('t1', 'Quick probe', 'echo quick'), answered('t1')]);
    const calls = callsOf(units);
    expect(calls.map((row) => row.leaf.title)).toEqual(['Quick probe']);
    expect(calls[0]?.leaf.status).toBe('completed');
    expect(noticesOf(units)).toEqual([]);
  });

  it('draws one row when the page carries the same call without task frames', () => {
    const live = fold([
      call('t1', 'Slow probe'),
      started('t1', 'Slow probe'),
      notified('t1', 'Slow probe'),
    ]);
    const page = fold([call('t1', 'Slow probe'), answered('t1')]);
    expect(noticesOf(live)).toEqual([]);
    expect(noticesOf(page)).toEqual([]);
    expect(callsOf(live)).toHaveLength(1);
    expect(callsOf(page)).toHaveLength(1);
  });
});
