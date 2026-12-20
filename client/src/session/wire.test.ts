import { describe, expect, it } from 'vitest';

import {
  backgroundTaskFrom,
  diffFrom,
  type DiffRecord,
  gitFrom,
  patchRecord,
  reviewThreadFrom,
  reviewsFrom,
  sessionFrom,
} from './wire';

/**
 * `diffFrom` over a fixture the diff cases expect to parse. The null path has
 * its own pin: an absent or null diff must stay null rather than becoming an
 * empty diff a page would draw as a clean tree.
 */
function diffOrThrow(value: unknown): DiffRecord {
  const held = diffFrom(value);
  if (held === null) throw new Error('the fixture parses to a diff record');
  return held;
}

describe('the background-task registry parse', () => {
  it('drops a row missing its id, its kind or its words rather than drawing it blank', () => {
    // The plausible regression is a forgiving parse (`?? ''`), which draws a
    // row a reader cannot act on and whose absence nothing else would report.
    expect(backgroundTaskFrom({ task_type: 'local_bash', description: 'x' }), 'no id').toEqual([]);
    expect(backgroundTaskFrom({ task_id: 't', description: 'x' }), 'no kind').toEqual([]);
    expect(backgroundTaskFrom({ task_id: 't', task_type: 'local_bash' }), 'no words').toEqual([]);
    expect(
      backgroundTaskFrom({ task_id: 't', task_type: 'local_bash', description: 'x' }),
      'a full row parses, with no command',
    ).toEqual([
      {
        task_id: 't',
        is_backgrounded: true,
        task_type: 'local_bash',
        description: 'x',
        command: null,
        tool_use_id: null,
      },
    ]);
  });

  it('reads only an explicit false as a foreground hold', () => {
    // A server older than the field states nothing, and its registry rows are
    // backgrounded: reading the absent value as foreground would relabel every
    // backgrounded call on a skew.
    expect(
      backgroundTaskFrom({ task_id: 't', task_type: 'local_bash', description: 'x' })[0]
        ?.is_backgrounded,
      'an absent flag is a backgrounded row',
    ).toBe(true);
    expect(
      backgroundTaskFrom({
        task_id: 't',
        is_backgrounded: false,
        task_type: 'local_bash',
        description: 'x',
      })[0]?.is_backgrounded,
      'an explicit false is a foreground hold',
    ).toBe(false);
  });
});

describe('a git record a server never sent', () => {
  /**
   * The fold's absent case: an older server states no git at all, and the row
   * must read as nothing to state rather than as a failure. The only pin of
   * this branch went with the floor fixture, and it matters more now - a
   * server on another protocol connects and is folded rather than refused.
   */
  it('reads an absent git record as nothing to state', () => {
    expect(gitFrom(undefined), 'no git at all').toEqual({
      defaultBranch: null,
      worktree: null,
      base: null,
      baseError: null,
      ahead: null,
    });
  });
});

describe('the reviews parse', () => {
  it('reads the fixture shape: both halves read, each with its own outcome', () => {
    // The plausible regression is wiring the two halves to each other's key,
    // or collapsing them into one - which would make a corrupt reviews row
    // start failing a threads-only reader, the thing the server keeps apart.
    const held = reviewsFrom({
      threads: { outcome: 'read', value: [] },
      reviews: { outcome: 'read', value: [] },
    });
    expect(held, 'both halves read').toEqual({
      threads: { outcome: 'read', value: [] },
      reviews: { outcome: 'read', value: [] },
    });
  });

  it('keeps one half failing while the other reads', () => {
    const held = reviewsFrom({
      threads: { outcome: 'failed', value: 'decode error' },
      reviews: { outcome: 'read', value: [] },
    });
    expect(held.threads, 'the failing half keeps its reason').toEqual({
      outcome: 'failed',
      value: 'decode error',
    });
    expect(held.reviews, 'the other half is untouched by it').toEqual({
      outcome: 'read',
      value: [],
    });
  });

  it('keeps an outcome, a status, a side and an author it cannot name', () => {
    // The no-drop rule at the boundary: a core ahead of this build answers
    // with a word this parse does not know, and folding it into `failed` (or
    // into a neighbouring state) would draw a confident untruth.
    const held = reviewsFrom({
      threads: { outcome: 'reticulating', value: null },
      reviews: { outcome: 'read', value: [] },
    });
    expect(held.threads, 'an unnamed outcome is kept as itself').toEqual({
      outcome: 'unknown',
      value: 'reticulating',
    });

    const thread = reviewThreadFrom({
      id: 't1',
      anchor: {
        path: 'a.rs',
        side: 'Both',
        line: 3,
        content_hash: '1',
        context: ['x', 7],
        base_ref: 'main',
      },
      comments: [{ author: { Robot: { id: 3 } }, text: 'hm', at: '2026-01-01T00:00:00Z' }],
      status: 'Pondered',
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    });
    expect(thread.status, 'an unnamed state is kept').toEqual({ unknown: 'Pondered' });
    expect(thread.anchor.side, 'an unnamed side is kept').toEqual({ unknown: 'Both' });
    expect(thread.comments[0]?.author, 'an unnamed author keeps its raw shape').toEqual({
      kind: 'unknown',
      raw: { Robot: { id: 3 } },
    });
    expect(thread.anchor.context, 'a non-string context entry is not a line').toEqual(['x']);
  });

  it('keeps the hybrid HTML anchor and leaves an absent one undefined', () => {
    const html = {
      key: 'pricing-model',
      quote: 'The model bills per seat.',
      prefix: '',
      suffix: '',
      occurrence: 1,
      label: 'Pricing · p',
      path: 'article#pricing > p:nth-of-type(2)',
    };
    const withHtml = reviewThreadFrom({
      id: 't1',
      anchor: {
        path: '/proj/docs/spec.html',
        side: 'New',
        line: 2,
        content_hash: '42',
        context: ['The model bills per seat.'],
        base_ref: 'doc:/proj/docs/spec.html',
        html,
      },
      comments: [{ author: 'User', text: 'hm', at: '2026-01-01T00:00:00Z' }],
      status: 'Open',
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    });
    expect(withHtml.anchor.html, 'the HTML anchor crosses the wire whole').toEqual(html);

    const without = reviewThreadFrom({
      id: 't2',
      anchor: {
        path: 'a.rs',
        side: 'New',
        line: 1,
        content_hash: '1',
        context: [],
        base_ref: 'main',
      },
      comments: [{ author: 'User', text: 'hm', at: '2026-01-01T00:00:00Z' }],
      status: 'Open',
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    });
    expect(without.anchor.html, 'a markdown anchor carries none').toBeUndefined();
  });

  it('drops a malformed HTML anchor so the thread reads as having none', () => {
    const baseAnchor = {
      path: '/proj/docs/spec.html',
      side: 'New',
      line: 2,
      content_hash: '42',
      context: ['The model bills per seat.'],
      base_ref: 'doc:/proj/docs/spec.html',
    };
    const threadWith = (html: unknown): ReturnType<typeof reviewThreadFrom> =>
      reviewThreadFrom({
        id: 't1',
        anchor: { ...baseAnchor, html },
        comments: [{ author: 'User', text: 'hm', at: '2026-01-01T00:00:00Z' }],
        status: 'Open',
        created_at: '2026-01-01T00:00:00Z',
        updated_at: '2026-01-01T00:00:00Z',
      });

    const missingQuote = {
      key: 'k',
      prefix: '',
      suffix: '',
      occurrence: 1,
      label: 'Pricing · p',
      path: 'p:nth-of-type(1)',
    };
    const wrongOccurrence = {
      ...missingQuote,
      quote: 'The model bills per seat.',
      occurrence: '1',
    };
    expect(threadWith(missingQuote).anchor.html, 'missing quote').toBeUndefined();
    expect(threadWith(wrongOccurrence).anchor.html, 'wrong occurrence type').toBeUndefined();
    const valid = {
      ...missingQuote,
      quote: 'The model bills per seat.',
      occurrence: 1,
    };
    expect(threadWith(valid).anchor.html, 'the valid anchor parses').toEqual(valid);
    expect(
      threadWith({ ...valid, occurrence: 0xffffffff }).anchor.html,
      'the u32 ceiling crosses',
    ).toEqual({ ...valid, occurrence: 0xffffffff });
    for (const [label, occurrence] of [
      ['fractional', 1.5],
      ['negative', -1],
      ['past u32', 0x1_0000_0000],
      ['not finite', Number.NaN],
    ] as const) {
      expect(threadWith({ ...valid, occurrence }).anchor.html, label).toBeUndefined();
    }
  });

  it('reads an absent review_id as a turn filed in no round', () => {
    // The serde default: a turn stored before membership moved onto it has no
    // key, and it must read as unfiled rather than as a malformed turn.
    const thread = reviewThreadFrom({
      id: 't1',
      anchor: {
        path: 'a.rs',
        side: 'New',
        line: 1,
        content_hash: '1',
        context: [],
        base_ref: 'main',
      },
      comments: [{ author: 'User', text: 'hm', at: '2026-01-01T00:00:00Z' }],
      status: 'Open',
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    });
    expect(thread.comments[0]?.review_id, 'no review_id key').toBeNull();
    expect(thread.comments[0]?.author, 'the reviewer reads as the user').toEqual({ kind: 'user' });
    expect(thread.status, "and the state reads in this build's spelling").toBe('open');
  });

  it('reads the landing beside the thread: placed, moved, or outdated why', () => {
    // The plausible regression is dropping `resolution` (it sits beside the
    // thread's own fields, flattened, and reads like a foreign key) - which
    // would leave every all-changes thread unplaceable and silently parked.
    const base = {
      id: 't1',
      anchor: {
        path: 'a.rs',
        side: 'New',
        line: 1,
        content_hash: '1',
        context: [],
        base_ref: 'main',
      },
      comments: [],
      status: 'Open',
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
      commit: null,
    };
    expect(
      reviewThreadFrom({ ...base, resolution: { state: 'placed', line: 9, moved_from: 4 } })
        .resolution,
      'a moved landing keeps both numbers',
    ).toEqual({ state: 'placed', line: 9, moved_from: 4 });
    expect(
      reviewThreadFrom({ ...base, resolution: { state: 'placed', line: 9, moved_from: null } })
        .resolution,
      'an in-place one has no origin to report',
    ).toEqual({ state: 'placed', line: 9, moved_from: null });
    expect(
      reviewThreadFrom({
        ...base,
        resolution: { state: 'outdated', reason: { ambiguous: { matches: 3 } } },
      }).resolution,
      'an ambiguous reason keeps its count',
    ).toEqual({ state: 'outdated', reason: { ambiguous: { matches: 3 } } });
    expect(
      reviewThreadFrom({
        ...base,
        resolution: { state: 'outdated', reason: 'gone' },
      }).resolution,
    ).toEqual({ state: 'outdated', reason: 'gone' });
    expect(
      reviewThreadFrom({ ...base, resolution: null }).resolution,
      'a commit-scoped thread carries none',
    ).toBeNull();
    expect(
      reviewThreadFrom({ ...base, resolution: { state: 'vibing' } }).resolution,
      'and a shape this build cannot name is kept rather than guessed',
    ).toEqual({ state: 'unknown', raw: 'vibing' });
  });

  it('reads the server window as the thread excerpt, absent as none', () => {
    // A review thread anchored against the diff's default branch and placed in
    // a branch hunk carries the lines around its anchor as the server read
    // them; an unplaced or commit-scoped one, or one placed outside the hunks
    // by the whole-file read, has no window and must read as none rather than
    // as an invented one.
    const base = {
      id: 't1',
      anchor: {
        path: 'a.rs',
        side: 'New',
        line: 1,
        content_hash: '1',
        context: ['captured'],
        base_ref: 'main',
      },
      comments: [],
      status: 'Open',
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
      commit: null,
    };
    expect(
      reviewThreadFrom({ ...base, excerpt: ['one', 'two', 7] }).excerpt,
      'string lines cross, and a non-string entry is not a line',
    ).toEqual(['one', 'two']);
    expect(reviewThreadFrom(base).excerpt, 'an absent excerpt is none').toBeNull();
    expect(
      reviewThreadFrom({ ...base, excerpt: null }).excerpt,
      'and an explicit null is none too',
    ).toBeNull();
  });
});

describe('the diff parse', () => {
  it('reads the layers, the hunks and the lines, keeping every state named', () => {
    const diff = diffOrThrow({
      worktree: {
        populated: [
          {
            path: 'a.rs',
            old_path: null,
            status: 'modified',
            binary: false,
            submodule: false,
            truncated: false,
            hunks: [
              {
                old_start: 1,
                old_count: 2,
                new_start: 1,
                new_count: 3,
                lines: [
                  { kind: 'context', text: 'one', old_line: 1, new_line: 1 },
                  { kind: 'added', text: 'two', old_line: null, new_line: 2 },
                  { kind: 'removed', text: 'gone', old_line: 2, new_line: null },
                ],
              },
            ],
          },
        ],
      },
      branch_ahead: 'clean',
      truncated: true,
    });
    expect(diff.branchAhead, 'a clean layer is nothing to draw').toEqual({ state: 'clean' });
    expect(diff.truncated).toBe(true);
    expect(diff.worktree.state).toBe('populated');
    if (diff.worktree.state !== 'populated') return;
    const file = diff.worktree.files[0];
    expect(file?.status).toBe('modified');
    expect(file?.hunks[0]?.lines[1], 'an added line has no old number').toEqual({
      kind: 'added',
      text: 'two',
      oldLine: null,
      newLine: 2,
    });
    expect(file?.hunks[0]?.lines[2]?.oldLine, 'a removed line has no new one').toBe(2);
  });

  it('reads a null or absent diff as no diff at all', () => {
    // An ordinary seat read carries no diff: the review page asks for its own
    // read, and a null must stay null rather than becoming an empty diff the
    // page would draw as a clean tree.
    expect(diffFrom(null), 'an explicit null').toBeNull();
    expect(diffFrom(undefined), 'an absent key').toBeNull();
  });

  it('reads a record with a null diff as holding none', () => {
    expect(sessionFrom({ diff: null }).diff).toBeNull();
  });

  it('keeps the held diff when a seat patch lands', () => {
    // `diff` is not a patch field: a review-scoped read answers it, and a
    // patch carrying one must not overwrite the diff the page drew.
    const held = sessionFrom({
      diff: { worktree: 'clean', branch_ahead: { populated: [] }, base: 'local' },
    });
    expect(held.diff, 'precondition: the read carries a diff').not.toBeNull();
    const reviews = {
      threads: { outcome: 'read', value: [] },
      reviews: { outcome: 'read', value: [] },
    };
    expect(patchRecord(held, { reviews })?.diff, 'a reviews patch keeps the held diff').toEqual(
      held.diff,
    );
    expect(
      patchRecord(held, { diff: { branch_ahead: 'clean' }, reviews })?.diff,
      'and a patch carrying diff cannot replace it',
    ).toEqual(held.diff);
  });

  it('names a state it cannot read rather than drawing an empty tree', () => {
    // The plausible regression is folding an unnamed layer state into
    // `clean`: an empty changes list and an unread scan draw the same
    // "nothing here" and mean opposite things.
    expect(diffOrThrow({ worktree: 'scan_failed', branch_ahead: 'sulking' }).worktree).toEqual({
      state: 'scan_failed',
    });
    expect(
      diffOrThrow({ worktree: 'sulking', branch_ahead: 'clean' }).worktree,
      'and a state this build cannot name is kept as itself',
    ).toEqual({ state: 'unknown', raw: 'sulking' });
    expect(diffOrThrow({}).worktree, 'an absent layer is named, not invented clean').toEqual({
      state: 'unknown',
      raw: 'absent',
    });
  });

  it('reads the base state, and names a lag with its count', () => {
    // **These are the server's own spellings**, pinned there by
    // `the_base_states_wire_spellings` in forge-primitives: serde's external
    // tagging nests a struct variant under its name, so `behind` arrives as
    // `{"behind": {"behind": 3}}`. A flat read answered unknown, which drew
    // no caveat at all - exactly the silence the reviewer reported.
    const drawn = (base: unknown): unknown =>
      diffOrThrow({ branch_ahead: { populated: [] }, base }).base;
    expect(drawn('current')).toEqual({ state: 'current' });
    expect(drawn('local')).toEqual({ state: 'local' });
    expect(drawn('unverified')).toEqual({ state: 'unverified' });
    expect(drawn({ behind: { behind: 3 } })).toEqual({ state: 'behind', behind: 3 });
    expect(diffOrThrow({}).base, 'an absent base claims nothing').toBeNull();
    expect(drawn('lagging'), 'and an unnamed state is kept as itself').toEqual({
      state: 'unknown',
      raw: 'lagging',
    });
  });

  /**
   * **A base the read could not refresh carries why**, so the page names the
   * cause rather than only that the check did not happen. It rides beside the
   * state it left and is never invented for a layer with nothing to describe.
   */
  it("reads the base fetch's failure words, absent as none", () => {
    const drawn = (record: unknown): unknown => diffOrThrow(record).baseError;
    expect(
      drawn({ branch_ahead: { populated: [] }, base: 'unverified', base_error: 'fatal: nope' }),
      "git's words cross as they were",
    ).toBe('fatal: nope');
    expect(
      drawn({ branch_ahead: { populated: [] }, base: 'unverified' }),
      'an absent failure is none, not an empty string',
    ).toBeNull();
    expect(
      drawn({ branch_ahead: 'clean', base_error: 'fatal: nope' }),
      'a layer with nothing to describe carries no failure',
    ).toBeNull();
  });

  /**
   * **The seat row's own base measurement** is what a page compares against
   * its read's: absent means an older server that never measured one, which
   * is not a state a page may read as `unknown`.
   */
  it("reads the seat row's base measurement, absent as none", () => {
    expect(gitFrom({}).base, 'an older server measured nothing').toBeNull();
    expect(gitFrom({ base: null }).base).toBeNull();
    expect(gitFrom({ base: 'current' }).base).toEqual({ state: 'current' });
    expect(gitFrom({ base: { behind: { behind: 2 } } }).base).toEqual({
      state: 'behind',
      behind: 2,
    });
  });

  /**
   * **An absent base over a drawn branch layer is an unread base, not a fresh
   * one.** A client newer than its server gets a v14 record with no `base` at
   * all; reading that as nothing drew the same silence as "the base is fine",
   * which is the one claim nobody checked.
   */
  it('reads an absent base over a drawn branch layer as unknown', () => {
    const skew = diffOrThrow({ branch_ahead: { populated: [] } });
    expect(skew.base?.state, 'the older server never checked, so the page says so').toBe('unknown');
    expect(
      diffOrThrow({ branch_ahead: 'clean' }).base,
      'a layer with nothing to describe carries no base claim',
    ).toBeNull();
  });
});

/**
 * **The header's engine is the server's own word.** The rail draws it beside
 * the build stamps, so it must read what the launch resolved rather than a
 * client's guess: a value no session has reported is nothing, not the
 * built-in engine.
 */
describe("the seat's header engine", () => {
  it('carries the engine the server names, and nothing before one lands', () => {
    expect(sessionFrom({ header: { engine: 'cli' } }).header.engine).toBe('cli');
    expect(sessionFrom({ header: { engine: 'forge' } }).header.engine).toBe('forge');
    expect(
      sessionFrom({ header: { engine: null } }).header.engine,
      'a seat nothing has started names no engine',
    ).toBeNull();
    expect(
      sessionFrom({ header: {} }).header.engine,
      'and a core older than the field names none either',
    ).toBeNull();
    expect(
      sessionFrom({ header: { engine: 'some-future-engine' } }).header.engine,
      'a value this build does not know is drawn as itself, not dropped',
    ).toBe('some-future-engine');
  });
});

/**
 * **The ending a page that attached late draws.** The live frame speaks once,
 * so the seat read carries the last prompt that left without being sent; a
 * page loading or switching seats after a cancel draws the same line from
 * here. A read with none starts with none.
 */
describe("the seat's queue ending", () => {
  it('reads the reason and the sender the ending line draws', () => {
    const record = sessionFrom({
      state: {
        queue_ended: {
          text: 'cancelled words',
          reason: 'the CLI cancelled it before it ran',
          source: 'you',
        },
      },
    });
    expect(record.queue_ended).toEqual({
      text: 'cancelled words',
      state: 'not_sent',
      reason: 'the CLI cancelled it before it ran',
      source: 'you',
    });
    expect(
      sessionFrom({ state: {} }).queue_ended,
      'a read that cannot speak leaves the live observation standing',
    ).toBeUndefined();
    expect(
      sessionFrom({ state: { queue_ended: null } }).queue_ended,
      'an explicit null is the server saying the seat has none',
    ).toBeNull();
    expect(
      sessionFrom({ state: { queue_ended: { text: 'no reason' } } }).queue_ended,
      'a present value that is not an ending is the server saying none',
    ).toBeNull();
  });
});

/**
 * The seat's resumable sessions travel on the record, and this decode is the
 * one link a fixture carrying `[]` cannot see: a wrong key or a dropped line
 * leaves the live composer offering nothing, with the popover's empty-list
 * rule as the only trace.
 */
describe("the seat's resumable sessions", () => {
  it('carries each row the core sent, in its order', () => {
    const record = sessionFrom({
      resume_sessions: [
        { session_id: '7f3a92e0-1c2b', summary: 'the resume picker' },
        { session_id: 'c40d18aa-2b3c', summary: 'the auth timeout fix' },
      ],
    });

    expect(record.resume_sessions, 'the rows cross the record decode').toEqual([
      { session_id: '7f3a92e0-1c2b', summary: 'the resume picker' },
      { session_id: 'c40d18aa-2b3c', summary: 'the auth timeout fix' },
    ]);
    expect(sessionFrom({}).resume_sessions, 'and a record without them states none').toBeNull();
  });
});
