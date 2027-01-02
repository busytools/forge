import { describe, expect, it } from 'vitest';

import { bashDiffFigure } from './bash-diff';
import { familyOf } from './families';
import { runningMs } from './report';
import {
  carriedValue,
  fold,
  heldFacts,
  pageFactsOf,
  taskLine,
  turnFold,
  type HookLeaf,
  type HookRun,
  type InboundLeaf,
  type Notice,
  type NudgeLeaf,
  type PageFacts,
  type ProcedureLeaf,
  type PeerCard,
  type ThoughtLeaf,
  type Unit,
  type WorkRow,
} from './units';

/** An assistant frame carrying `content`. */
const said = (content: unknown[], extra: Record<string, unknown> = {}): unknown => ({
  type: 'assistant',
  uuid: 'a1',
  message: { id: 'm1', role: 'assistant', model: 'claude-opus-5', content },
  ...extra,
});

/** A user frame: where prompts, tool results and deliveries all arrive. */
const heard = (content: unknown[], extra: Record<string, unknown> = {}): unknown => ({
  type: 'user',
  uuid: 'u1',
  message: { role: 'user', content },
  ...extra,
});

const text = (value: string): unknown => ({ type: 'text', text: value });

const use = (id: string, name: string, input: unknown = {}): unknown => ({
  type: 'tool_use',
  id,
  name,
  input,
});

const result = (id: string, value = 'ok'): unknown => ({
  type: 'tool_result',
  tool_use_id: id,
  content: value,
  is_error: false,
});

/** One assistant frame carrying a single call, numbered so two never share an id. */
const call = (family: string, n = 0): unknown =>
  said([
    use(
      `toolu_${family}_${n}`,
      { read: 'Read', search: 'Grep', bash: 'Bash', edit: 'Edit' }[family] ?? family,
      { file_path: 'src/lib.rs', command: 'just check' },
    ),
  ]);

/** The kinds a fold produced, in order. */
const kinds = (units: Unit[]): string[] => units.map((unit) => unit.kind);

/** The rows of the one work unit, or none for every other kind of unit. */
const rowsOf = (unit: Unit | undefined): WorkRow[] => (unit?.kind === 'leaves' ? unit.rows : []);

/** The call rows of a unit, in the order they arrived. */
const callsOf = (unit: Unit | undefined): Extract<WorkRow, { tag: 'call' }>[] =>
  rowsOf(unit).filter((row): row is Extract<WorkRow, { tag: 'call' }> => row.tag === 'call');

/** What a call row's body says, joined into one line. */
const outputOf = (call: Extract<WorkRow, { tag: 'call' }>): string =>
  call.leaf.body.map((piece) => (piece.kind === 'text' ? piece.text : '')).join('');

/** The peer cards of a unit, in the order they arrived. */
const cardsOf = (unit: Unit | undefined): PeerCard[] =>
  rowsOf(unit).flatMap((row) => (row.tag === 'card' ? [row.card] : []));

/** The thought rows of a unit, in the order they arrived. */
const thoughtsOf = (unit: Unit | undefined): ThoughtLeaf[] =>
  rowsOf(unit).flatMap((row) => (row.tag === 'thought' ? [row] : []));

/** The inbound rows of a unit, in the order they arrived. */
const inboundsOf = (unit: Unit | undefined): InboundLeaf[] =>
  rowsOf(unit).flatMap((row) => (row.tag === 'inbound' ? [row] : []));

/** The nudge rows of a unit, in the order they arrived. */
const nudgesOf = (unit: Unit | undefined): NudgeLeaf[] =>
  rowsOf(unit).flatMap((row) => (row.tag === 'nudge' ? [row] : []));

/** The handoff procedure rows of a unit, in the order they arrived. */
const proceduresOf = (unit: Unit | undefined): ProcedureLeaf[] =>
  rowsOf(unit).flatMap((row) => (row.tag === 'procedure' ? [row] : []));

/** The words of every notice a fold drew, in the order they arrived. */
const noticesOf = (units: Unit[]): string[] =>
  units.flatMap((unit) => (unit.kind === 'notice' ? [unit.notice.text] : []));

/** The notice rows of a fold, in the order they arrived. */
const noticeRows = (units: Unit[]): Notice[] =>
  units.flatMap((unit) => (unit.kind === 'notice' ? [unit.notice] : []));

/** A task ending as the CLI delivers it: the envelope's own XML, in a user row. */
const ending = (call: string, summary: string, status = 'completed'): unknown =>
  heard([
    text(
      `<task-notification>\n<tool-use-id>${call}</tool-use-id>\n<status>${status}</status>\n` +
        `<summary>${summary}</summary>\n</task-notification>`,
    ),
  ]);

/**
 * A sub-agent's report, as both carriers hold it.
 *
 * **The live frame's `summary` IS the sub-agent's final text.** The 2.1.280
 * captures record a Task's ending carrying its final answer verbatim (a
 * command's output, quoted in full). The transcript puts the same text in
 * `<result>`, beside a generated `<summary>` label ("Agent X finished") -
 * measured on session 286e7797, where a captured report and its
 * notification's `<result>` were byte-identical at 16,359 characters.
 * Either can be pages of headings, tables and fences, so both carriers carry
 * a body rather than a line.
 *
 * **The issue named thinking blocks, and the captured text is the ending's
 * result.** #3206 cited a `thinking` block, but that block only quotes the
 * report; the wall is the task ending's text drawn as a plain notice, and a
 * thinking block already draws folded (pinned in Thought.test.ts).
 */
const a_report = (): string =>
  '## Findings\n\n| # | Severity | Defect |\n|---|---|---|\n' +
  '| 1 | Important | a window never exercised |\n\n### What I checked\n\n' +
  '- every commit\n- the seam files\n\n## Verdict\n\nFix before merge.';

/** The live carrier's frame: `system/task_notification`, the report as its summary. */
const a_completion = (
  call: string,
  summary: string,
  status = 'completed',
): Record<string, unknown> => ({
  type: 'system',
  subtype: 'task_notification',
  task_id: 't_report',
  tool_use_id: call,
  status,
  output_file: '',
  summary,
  uuid: 'n_report',
  session_id: 's_report',
});

/** The hook runs a fold drew, in the order they arrived, grouped or not. */
const runsOf = (units: Unit[]): HookLeaf[] =>
  units.flatMap((unit) =>
    rowsOf(unit).flatMap((row) =>
      row.tag === 'hook' ? [row] : row.tag === 'hookgroup' ? row.runs : [],
    ),
  );

/** The first hook run a fold drew, or null when it drew none. */
const runOf = (units: Unit[]): HookRun | null => runsOf(units)[0]?.run ?? null;

/**
 * A `stop_hook_summary` frame carrying `count` hook rows and keyed by `uuid`:
 * the batch a turn's settled stop hooks report. The two wire names are the
 * message's own renames (`hookCount`, `hookInfos`), which is what the fold
 * reads.
 *
 * **Silent by default**, which is the shape the real per-stop batches carry
 * (issue #3054: every one of the reported seat's 23 frames had
 * `hasOutput: false`, no errors and no additional context). A test that wants
 * the full row overrides `carrying`.
 */
const stopHook = (
  count: number,
  uuid = 'uuid_7',
  carrying: Partial<{
    hookErrors: string[];
    hookAdditionalContext: string[];
    hasOutput: boolean;
    preventedContinuation: boolean;
  }> = {},
): unknown => ({
  session_id: 'session_0',
  type: 'system',
  subtype: 'stop_hook_summary',
  hookCount: count,
  hookInfos: Array.from({ length: count }, (_, n) => ({
    command: n === 0 ? 'echo fixture-stop-hook-ok' : `echo fixture-stop-hook-${n}`,
    durationMs: 3 + n,
  })),
  hookErrors: [],
  hookAdditionalContext: [],
  preventedContinuation: false,
  stopReason: '',
  hasOutput: false,
  level: 'suggestion',
  toolUseID: '00afa158-9a64-4fae-9c85-4866c0399894',
  uuid,
  ...carrying,
});

/**
 * One hook's run, as the CLI's own capture sends it: a start, two progress
 * frames whose output is cumulative, and the response that settles it.
 *
 * **Every name here is the wire's own**, taken off the wire rather than off
 * `Message`'s Rust fields - the fold reads JSON with no type link to the
 * crate, so a serde rename stops matching with nothing to compile against.
 */
const hookFrames = (): unknown[] => [
  {
    type: 'system',
    subtype: 'hook_started',
    hook_id: '976fd1c5-cc6a-4c3b-9e80-91d52aeb00c7',
    hook_name: 'SessionStart:startup',
    hook_event: 'SessionStart',
    uuid: '47e5b877-93aa-4b3f-a44b-a993cefeb201',
    session_id: '41e36bf9-8391-44c4-95fe-6167881d7f73',
  },
  {
    type: 'system',
    subtype: 'hook_progress',
    hook_id: '976fd1c5-cc6a-4c3b-9e80-91d52aeb00c7',
    hook_name: 'SessionStart:startup',
    hook_event: 'SessionStart',
    stdout: 'capture-line-1\n',
    stderr: '',
    output: 'capture-line-1\n',
    uuid: 'f33f2f94-cf92-4f3d-a322-997470671dd5',
    session_id: '41e36bf9-8391-44c4-95fe-6167881d7f73',
  },
  {
    type: 'system',
    subtype: 'hook_progress',
    hook_id: '976fd1c5-cc6a-4c3b-9e80-91d52aeb00c7',
    hook_name: 'SessionStart:startup',
    hook_event: 'SessionStart',
    stdout: 'capture-line-1\ncapture-line-2\n',
    stderr: '',
    output: 'capture-line-1\ncapture-line-2\n',
    uuid: '45d4e988-4458-470d-a4d8-30d11dee6fd7',
    session_id: '41e36bf9-8391-44c4-95fe-6167881d7f73',
  },
  {
    type: 'system',
    subtype: 'hook_response',
    hook_id: '976fd1c5-cc6a-4c3b-9e80-91d52aeb00c7',
    hook_name: 'SessionStart:startup',
    hook_event: 'SessionStart',
    output: '<redacted-hook-body>',
    stdout: '<redacted-hook-body>',
    stderr: '',
    exit_code: 0,
    outcome: 'success',
    uuid: '1814e038-fc4b-449e-a5ff-b35952baa418',
    session_id: '41e36bf9-8391-44c4-95fe-6167881d7f73',
  },
];

/**
 * One session start's burst of hooks: a start and the response that settles
 * it, per run, the first `voiced` of them carrying output and the rest silent.
 *
 * Eleven runs is what a fresh session opened on (the maintainer, 2026-10-24: eleven
 * separate rows at the top of a fresh session, several of them empty), and a
 * transcript on this machine carries the nine-silent-plus-one shape the tail of
 * this fixture copies - `output` kept as a field and empty.
 */
const startupFrames = (count: number, voiced = 2): unknown[] =>
  Array.from({ length: count }, (_, n) => {
    const id = `start-${n}`;
    const run = {
      type: 'system',
      hook_id: id,
      hook_name: 'SessionStart:startup',
      hook_event: 'SessionStart',
    };
    return [
      { ...run, subtype: 'hook_started', uuid: `u-start-${n}` },
      {
        ...run,
        subtype: 'hook_response',
        output: n < voiced ? `hook ${n} said something\n` : '',
        exit_code: 0,
        outcome: 'success',
        uuid: `u-end-${n}`,
      },
    ];
  }).flat();

describe('one turn folded into the units a view draws', () => {
  it('folds consecutive calls into one list', () => {
    // The rule the mockup was built on and the one a reader gets wrong first:
    // a run of calls between two prompts is ONE unit, not one row each - and
    // the rows inside it keep their arrival order.
    const units = fold([call('read', 0), call('search', 1), call('read', 2)]);

    expect(units).toHaveLength(1);
    const [group] = units;
    expect(group?.kind).toBe('leaves');
    // Arrival order, not grouped: the read, the search, then the read again.
    expect(callsOf(group).map((call) => familyOf(call.leaf.name))).toEqual([
      'read',
      'search',
      'read',
    ]);
  });

  it('draws the rows in arrival order, and the same order on a re-read', () => {
    // The rows never reorder, and the order derives from the call sequence, so
    // a page reopened from the transcript draws what the live one drew.
    const frames = [call('read', 0), call('search', 1), call('bash', 2), call('search', 3)];
    const order = (units: Unit[]): string[] =>
      callsOf(units[0]).map((call) => familyOf(call.leaf.name));

    expect(order(fold(frames)), 'every row keeps its arrival place').toEqual([
      'read',
      'search',
      'bash',
      'search',
    ]);
    expect(order(fold(structuredClone(frames))), 'and a re-read derives the same').toEqual(
      order(fold(frames)),
    );
  });

  it('keys each call by the fold own name, which no repeated id can collide on', () => {
    // The view keys the rows by this, and the wire's tool_use id is what
    // names a call - but the wire does not always give one, and an engine
    // behind the CLI can REPEAT one across calls. A duplicate key stops the
    // whole turn drawing at mount (Svelte's keyed each rejects it; measured on
    // the backend seat, whose turn carried one id four times). So every
    // call takes the frame and block it arrived in beside its id - that pair
    // cannot repeat - and the view lists by that.
    const idLess = (uuid: string): unknown =>
      said([{ type: 'tool_use', name: 'Bash', input: { command: 'just check' } }], { uuid });
    const units = fold([
      idLess('a1'),
      idLess('a2'),
      said([use('toolu_01', 'Bash', { command: 'just check' })], { uuid: 'a3' }),
      said([use('toolu_01', 'Bash', { command: 'just check' })], { uuid: 'a4' }),
    ]);

    const calls = callsOf(units[0]);

    expect(
      calls.map((call) => call.key),
      'id-less calls take their frames, and a repeated id takes the frame beside it',
    ).toEqual(['a1#0', 'a2#0', 'c-toolu_01#a3#0', 'c-toolu_01#a4#0']);
  });

  it('answers every call with its own result when an id repeats', () => {
    // **The id is the wire's pairing key, and an engine can reuse it.** Each
    // call is followed by its own result; a fold that kept only the last one
    // per id drew the newest output on every earlier row.
    const units = fold([
      said([use('call_0_x', 'Bash', { command: 'first' })], { uuid: 'a1' }),
      heard([{ type: 'tool_result', tool_use_id: 'call_0_x', content: 'first out' }], {
        uuid: 'u1',
      }),
      said([use('call_0_x', 'Bash', { command: 'second' })], { uuid: 'a2' }),
      heard([{ type: 'tool_result', tool_use_id: 'call_0_x', content: 'second out' }], {
        uuid: 'u2',
      }),
    ]);

    const calls = callsOf(units[0]);
    const outputs = calls.map(outputOf);

    expect(
      calls.map((call) => call.key),
      'two rows, two keys',
    ).toEqual(['c-call_0_x#a1#0', 'c-call_0_x#a2#0']);
    expect(outputs[0], 'the first call keeps its own output').toContain('first out');
    expect(outputs[0], 'and not the later one').not.toContain('second out');
    expect(outputs[1], 'the second call keeps its own output').toContain('second out');
  });

  it('leaves a result-less call unanswered when a later call shares its id', () => {
    // **What the pairing exists for.** The first call never came back; the
    // second, under the same id, did. Handing results out per id in order
    // would answer the first call with the second's output; pairing each
    // result with the call before it leaves the first row without one.
    const units = fold([
      said([use('call_0_x', 'Bash', { command: 'first' })], { uuid: 'a1' }),
      said([use('call_0_x', 'Bash', { command: 'second' })], { uuid: 'a2' }),
      heard([{ type: 'tool_result', tool_use_id: 'call_0_x', content: 'second out' }], {
        uuid: 'u2',
      }),
    ]);

    const outputs = callsOf(units[0]).map(outputOf);
    expect(outputs, 'both calls drew').toHaveLength(2);
    expect(outputs[0], 'the first took no answer').not.toContain('second out');
    expect(outputs[1], 'the second keeps its own').toContain('second out');
  });

  it('titles a failed forge call by its subject, never by the tool', () => {
    // **An MCP tool's own error is plain text**: `is_error` with no
    // `<tool_use_error>` envelope, which is the shape the CLI wraps only its
    // own refusals in. A row that titled itself from the tool would read
    // `forge: slack__list`, and one that looked only for the envelope would
    // draw no reason at all.
    const refused = (name: string, input: unknown, reason: string): unknown[] => [
      said([use('toolu_f', name, input)]),
      heard([{ type: 'tool_result', tool_use_id: 'toolu_f', content: reason, is_error: true }], {
        uuid: 'u-result',
      }),
    ];

    const units = fold(
      refused(
        'slack__list',
        {},
        'no Slack workspace is bound to Granite/core-v1; add [orgs.slack] workspace = "<label>" to the org, or [orgs.projects.slack] workspace = "<label>" to the project in forge.toml',
      ),
    );

    const [call] = callsOf(units[0]);
    expect(call?.leaf.title, 'the family own noun, not the tool').toBe('conversations');
    expect(
      call?.leaf.body.map((piece) => (piece.kind === 'text' ? piece.text : '')).join(''),
      'and the reason is there for the row and the body',
    ).toContain('no Slack workspace is bound to Granite/core-v1');
  });

  it('titles a successful forge call by the card own subject, not the family own noun', () => {
    // The SUCCESS arm of the title chain: a card that parses wins over the
    // failure fallback and over the tool name, so a reorder that dropped the
    // card's own title would silently title every successful update `tasks`.
    const record = JSON.stringify({
      id: 't-1',
      project: 'forge',
      subject: 'Sweep the stale worktrees',
      status: 'in_progress',
      owner: 'orchestrator',
      estimate: null,
      detail: null,
      artifact: null,
      active_form: null,
      created_at: '2026-10-06T00:12:00Z',
      updated_at: '2026-10-06T09:30:00Z',
    });

    // A forge tool's result arrives as BLOCKS, not as a bare string - the
    // shape the wire carries for the MCP tools and not the one the built-ins
    // use, which is why `parsedText` reads blocks.
    const units = fold([
      said([use('toolu_ok', 'tasks__update', { id: 't-1', status: 'in_progress' })]),
      heard(
        [
          {
            type: 'tool_result',
            tool_use_id: 'toolu_ok',
            content: [{ type: 'text', text: record }],
            is_error: false,
          },
        ],
        { uuid: 'u-ok' },
      ),
    ]);

    expect(callsOf(units[0])[0]?.leaf.title, 'the record own subject').toBe(
      'Sweep the stale worktrees',
    );
  });

  it('folds a mutation into the run as its own family', () => {
    const units = fold([call('read', 0), call('edit', 1), call('read', 2)]);

    expect(units, 'the mutation does not break the run').toHaveLength(1);
    const [group] = units;
    // The mutation sits between the reads, in arrival order.
    expect(callsOf(group).map((call) => familyOf(call.leaf.name))).toEqual([
      'read',
      'edit',
      'read',
    ]);
  });

  it('splits the run on the calls the mockup draws alone', () => {
    // An answered question is a cutter: while it waits it draws nothing here -
    // the dock is its row - and the card that splits the run is the record of
    // the answer. A peer message is NOT one, which has a test of its own.
    const question = [
      said([
        use('toolu_q', 'AskUserQuestion', {
          questions: [{ question: 'Which one?', options: [{ label: 'a' }] }],
        }),
      ]),
      heard([result('toolu_q', 'answered')], {
        tool_use_result: { answers: { 'Which one?': 'a' } },
      }),
    ];

    const units = fold([call('read', 0), ...question, call('read', 1)]);
    expect(units, 'the run splits around a call drawn on its own').toHaveLength(3);
    expect(kinds(units)[1], 'and that call is the unit in the middle').toBe('question');
  });

  it('keeps two questions that share a call id apart, each on its own answer', () => {
    // **The id is the wire's pairing key, and an engine can reuse it.** Two
    // questions under one id are two cards with two distinct keys, and each
    // reads ITS OWN record: answers handed out per id in order would paint the
    // first card with the second's pick.
    const asked = (uuid: string, question: string, pick: string): unknown[] => [
      said(
        [
          use('call_0_q', 'AskUserQuestion', {
            questions: [
              {
                question,
                options: [{ label: pick }],
              },
            ],
          }),
        ],
        {
          uuid,
        },
      ),
      heard([result('call_0_q', 'answered')], {
        uuid: `r-${uuid}`,
        tool_use_result: { answers: { [question]: pick } },
      }),
    ];

    const units = fold([...asked('a1', 'First?', 'a'), ...asked('a2', 'Second?', 'b')]);
    const questions = units.filter(
      (unit): unit is Extract<Unit, { kind: 'question' }> => unit.kind === 'question',
    );

    expect(questions, 'both questions drew').toHaveLength(2);
    expect(
      questions.map((unit) => unit.key),
      'and each carries its own occurrence',
    ).toEqual(['q-call_0_q#a1#0', 'q-call_0_q#a2#0']);
    expect(
      questions.map((unit) => unit.asked[0]?.picked_labels),
      'each card reads its own record',
    ).toEqual([['a'], ['b']]);
  });

  it('leaves the first card unanswered when only the second call has its record', () => {
    // **The record half of the pairing.** The first question never came back;
    // the second, under the same id, did. A record handed out per id would put
    // the second question's pick on the first card; the fold pairs each
    // record with the call before it.
    const asked = (uuid: string, question: string): unknown =>
      said(
        [
          use('call_0_q', 'AskUserQuestion', {
            questions: [{ question, options: [{ label: 'b' }] }],
          }),
        ],
        { uuid },
      );
    const answered = heard([result('call_0_q', 'answered')], {
      uuid: 'r2',
      tool_use_result: { answers: { 'Second?': 'b' } },
    });

    // The turn has ended, which is what draws the unanswered card rather than
    // leaving it to the dock.
    const units = fold(
      [asked('a1', 'First?'), asked('a2', 'Second?'), answered],
      null,
      false,
      true,
    );
    const questions = units.filter(
      (unit): unit is Extract<Unit, { kind: 'question' }> => unit.kind === 'question',
    );

    expect(questions, 'both cards drew').toHaveLength(2);
    expect(questions[0]?.asked[0]?.state, 'the first was never answered').toBe('unanswered');
    expect(questions[0]?.asked[0]?.picked_labels, 'and carries no pick of its own').toEqual([]);
    expect(questions[1]?.asked[0]?.state, 'the second keeps its answer').toBe('answered');
    expect(questions[1]?.asked[0]?.picked_labels, 'which is its own').toEqual(['b']);
  });

  it('draws a capped question as its own row, opening on the omission', () => {
    // The served page caps a frame's structured record, and a question's
    // answers live in it: the card has no answers to read, so the row draws as
    // a leaf - titled by the question it asked, wearing the question glyph,
    // and opening on the size the page left out (#2374).
    const question = [
      said([
        use('toolu_q', 'AskUserQuestion', {
          questions: [{ question: 'Which one?', options: [{ label: 'a' }] }],
        }),
      ]),
      heard([result('toolu_q', 'answered')], {
        tool_use_result: { omitted: true, bytes: 5_200_000 },
      }),
    ];

    const units = fold(question);
    expect(kinds(units), 'the row still draws').toEqual(['leaves']);
    const [row] = callsOf(units[0]);
    expect(row?.leaf.title, 'titled by the question it asked').toBe('Which one?');
    expect(row?.leaf.row, 'and wearing the question glyph').toEqual({
      kind: 'family',
      family: 'question',
    });
    expect(row?.leaf.body, 'opening on the size the page left out').toContainEqual({
      kind: 'omitted',
      bytes: 5_200_000,
    });
  });

  it('keeps a peer message from closing the calls around it, as rows of one list', () => {
    // A message is a row, not a separator: the call below it joins the list
    // the call above it opened, and every row keeps its arrival place.
    const peer = [said([use('toolu_p', 'agents__send_message', { project: 'x', message: 'hi' })])];

    const units = fold([call('read', 0), ...peer, call('read', 1)]);

    expect(units, 'one unit rather than three').toHaveLength(1);
    const [group] = units;
    expect(
      group?.kind === 'leaves' ? group.rows.map((row) => row.tag) : [],
      'the message arrived between the calls and draws between them',
    ).toEqual(['call', 'card', 'call']);
    expect(callsOf(group).length, 'and both calls drew').toBe(2);
    expect(cardsOf(group).length).toBe(1);
  });

  it('reads the legacy mcp__forge__ spelling on replay for peer cards and vault facts', () => {
    const units = fold([
      said([
        use('toolu_legacy_send', 'mcp__forge__agents__send_message', {
          project: 'x',
          label: 'reviewer',
          message: 'hi',
        }),
      ]),
    ]);
    const [card] = cardsOf(units[0]);
    expect(card?.row, 'a replayed send still draws its card').toBe('sent');
    expect(card?.peer, 'named by its target').toBe('x/reviewer');

    const retired = fold([
      said([
        // replay-only: peers__tell_agent
        use('toolu_legacy_tell', 'mcp__forge__peers__tell_agent', {
          target: 'reviewer',
          message: 'hi',
        }),
      ]),
    ]);
    expect(cardsOf(retired[0])[0]?.row, 'a retired legacy send still cards').toBe('sent');

    const facts = pageFactsOf([
      { messages: [said([use('c-legacy-vault', 'mcp__forge__vault__batch', { actions: [] })])] },
    ]);
    expect(facts.vaultCalls.has('c-legacy-vault'), 'a replayed vault call is collected').toBe(true);
  });

  it('does not card a tool named after an Object.prototype member', () => {
    // The message-tool lookup is keyed by the name `forgeToolName` strips a
    // legacy prefix to, so a plain object literal answered `constructor` with
    // the inherited `Object` function - which is not a message tool, and the
    // guard let it through to draw a peer card for a call that sends nothing.
    const units = fold([said([use('toolu_proto', 'mcp__forge__constructor', { label: 'x' })])]);

    expect(cardsOf(units[0]), 'no peer card is drawn for a prototype key').toEqual([]);
    const calls = callsOf(units[0]);
    expect(calls, 'the call draws as its own plain tool row').toHaveLength(1);
    expect(calls[0]?.leaf.name).toBe('mcp__forge__constructor');
  });

  it('draws what the model thought, which the wire carries and nothing drew', () => {
    // The body is on the wire - `ContentBlock::Thinking { thinking, signature }`
    // in primitives, and a real transcript holds one - and this fold had no arm
    // for it, so the block fell through and the words were dropped. An empty
    // thinking draws nothing, the way the view this client replaced skipped
    // one.
    const thought = said([{ type: 'thinking', thinking: 'the model wondered', signature: 'sig' }]);
    const empty = said([{ type: 'thinking', thinking: '', signature: 'sig' }]);

    const units = fold([thought]);
    expect(kinds(units), 'the thinking is a row rather than a drop').toEqual(['leaves']);
    expect(thoughtsOf(units[0])[0]?.text, 'words and all').toBe('the model wondered');
    expect(thoughtsOf(units[0])[0]?.key, 'keyed by the frame and block they came from').toBe(
      'a1#0',
    );
    expect(kinds(fold([empty])), 'and an empty one is not a row').toEqual([]);
  });

  /**
   * The compaction boundary, which the CLI sends and this fold dropped.
   *
   * A recorded boundary is a `system` frame of its own subtype, and the system
   * arm read `thinking_tokens` and `stop_hook_summary` and fell off the end for
   * everything else - so the frame that says where the conversation was cut
   * drew nothing, which is a frame dropped rather than a shape chosen.
   */
  it('draws the compaction boundary, which the wire sends and nothing drew', () => {
    const boundary = {
      type: 'system',
      subtype: 'compact_boundary',
      uuid: 'cb-1',
      session_id: 's1',
      compact_metadata: { trigger: 'auto', pre_tokens: 68_031, post_tokens: 9_149 },
    };

    const units = fold([boundary]);

    expect(kinds(units), 'the boundary is a row rather than a drop').toEqual(['compaction']);
    const [row] = units;
    expect(row?.kind === 'compaction' ? row.trigger : null, 'the trigger rides it').toBe('auto');
    expect(
      row?.kind === 'compaction' ? row.preTokens : null,
      'with the count read before the cut',
    ).toBe(68_031);
    expect(
      row?.kind === 'compaction' ? row.postTokens : null,
      'and the one carried after it, which is the third fact the wire carries',
    ).toBe(9_149);
  });

  it("hangs a skill's body on the call that loaded it, not on a row of its own", () => {
    // The call that loaded it already has its row; the body follows as a user
    // frame, and attaching it there is what makes that row open onto the
    // skill - a second row beside it says the same thing twice.
    const load = (skill: string): unknown => said([use(`toolu_${skill}`, 'Skill', { skill })]);
    const body = heard([
      text(
        'Base directory for this skill: /Users/you/.claude/skills/unslop\n\n# Unslop\n\nEdit text.',
      ),
    ]);
    const cached = heard([
      text(
        'Base directory for this skill: /Users/you/.claude/plugins/cache/ui-ux-pro-max-skill/ui-ux-pro-max/2.13.0\n\n# Ux\n\nDo it.',
      ),
    ]);

    const units = fold([load('unslop'), body]);
    expect(kinds(units), 'the call unit alone, no second row').toEqual(['leaves']);
    const [group] = units;
    const held = callsOf(group).map((call) => call.leaf);
    expect(held, 'one call drew').toHaveLength(1);
    expect(held[0]?.skill, "carrying the skill's own words").toBe('# Unslop\n\nEdit text.');

    const [plugin] = fold([load('ui-ux-pro-max:ui-ux-pro-max'), cached]);
    expect(
      plugin?.kind === 'leaves' ? callsOf(plugin)[0]?.leaf.skill : null,
      'and a plugin skill matches though the two spellings differ',
    ).toBe('# Ux\n\nDo it.');
  });

  it('hangs a body the CLI marked synthetic on its call, without the plumbing line', () => {
    // **The mark, not the text** (#1543): a launched skill's body can arrive
    // with neither the plumbing line nor a matching heading - the timesheet
    // fill's did - and the one signal every injected body carries is the
    // synthetic mark. It rides the call that loaded the skill, by position,
    // and never draws as the reader's own turn.
    const load = said([use('toolu_fill', 'Skill', { skill: 'timesheet-fill' })]);
    // Neither recognizer's shape: no plumbing line, and no heading either -
    // the fresh case drew as a turn precisely because both missed it.
    const body = heard([text('You are filling a timesheet. Ask for the week first.')], {
      isSynthetic: true,
    });

    const units = fold([load, body]);
    expect(kinds(units), 'the call unit alone, no turn of the reader').toEqual(['leaves']);
    const [group] = units;
    const held = callsOf(group).map((call) => call.leaf);
    expect(held[0]?.skill, 'the call opens onto the body the mark claims').toContain(
      'You are filling a timesheet',
    );
  });

  it('hangs a slash-command expansion on the Skill call that launched it', () => {
    // **The expansion carrier** (the maintainer, 2026-11-04): `/board-chores` drew its
    // body as the reader's own turn, raw backticks and all. It carries
    // neither of the marks the fold knew - no plumbing line, no heading - and
    // the live wire spells its mark `isMeta` where the read path re-synthesizes
    // the same frame as `isSynthetic`. Its first sentence names the command it
    // is, and that is what pairs it with the call still waiting for a body.
    const load = said([use('toolu_chores', 'Skill', { skill: 'board-chores' })]);
    const launch = heard([result('toolu_chores', 'Launching skill: board-chores')]);
    const body = heard(
      [
        text(
          'The user has invoked `/board-chores`: one pass over the board that ACTS.\n\n## Step 0\n\nRead the board once.',
        ),
      ],
      { isMeta: true },
    );

    const units = fold([load, launch, body]);
    expect(kinds(units), 'the call unit alone, no turn of the reader').toEqual(['leaves']);
    const [group] = units;
    const held = callsOf(group).map((call) => call.leaf);
    expect(held, 'one call drew').toHaveLength(1);
    expect(held[0]?.skill, 'the call opens onto the expanded command').toContain(
      'one pass over the board that ACTS',
    );

    // With no call to ride, the expansion still draws as itself - a row that
    // names the command - never as words the reader typed.
    const alone = heard([text('The user has invoked `/board-chores`: one pass, unclaimed.')], {
      isMeta: true,
    });
    const [orphan] = fold([alone]);
    expect(orphan?.kind, 'an unclaimed expansion names the command').toBe('skill');
  });

  it('claims nothing for a frame the CLI did not mark', () => {
    // The mark is half the claim: expansion-shaped words the reader typed wear
    // none, so they stay the reader's own. A marked frame that is not an
    // expansion is no command either; it reaches the positional fallback on
    // both spellings, which keeps a live row and its reload the same.
    const load = said([use('toolu_alpha', 'Skill', { skill: 'alpha-skill' })]);
    const continuation = heard([text('Continue from where you left off.')]);

    const units = fold([load, continuation]);
    const [group] = units;
    expect(
      callsOf(group).map((call) => call.leaf.skill),
      'an unmarked frame unlike a command leaves the call waiting',
    ).toEqual([null]);
    expect(kinds(units), 'and draws as itself').toEqual(['leaves', 'user']);

    const typed = heard([text('The user has invoked `/alpha-skill`: over to you.')]);
    expect(
      kinds(fold([said([use('toolu_beta', 'Skill', { skill: 'alpha-skill' })]), typed])),
      'expansion-shaped words the reader typed stay theirs',
    ).toEqual(['leaves', 'user']);
  });

  it('keeps a command expansion off a call whose name it merely contains', () => {
    // `namesSkill` is deliberately loose to serve headings and paths; a
    // command names itself, so `/audit-claude` must not ride an `audit` call
    // that merely contains its name.
    const load = said([use('toolu_audit', 'Skill', { skill: 'audit' })]);
    const body = heard([text('The user has invoked `/audit-claude`: the repo-wide sweep.')], {
      isMeta: true,
    });

    const units = fold([load, body]);
    const [group] = units;
    expect(
      callsOf(group).map((call) => call.leaf.skill),
      'the audit call keeps waiting',
    ).toEqual([null]);
    expect(kinds(units), 'and the expansion draws as its own named row').toEqual([
      'leaves',
      'skill',
    ]);
    const row = units[1];
    expect(row?.kind === 'skill' ? row.name : null, 'named after the command').toBe('audit-claude');
  });

  it('pairs a replayed expansion by name when two skill calls are waiting', () => {
    // **The read path's spelling**: a reloaded conversation re-synthesizes
    // this carrier as `isSynthetic`, never `isMeta`, and the name is what must
    // pick the call - with two waiting, a positional claim rides the first and
    // leaves the second empty. A single-call version is vacuous: the #1543
    // positional fallback catches it whether or not the expansion carries its
    // own name.
    const load = said([
      use('toolu_alpha', 'Skill', { skill: 'alpha-skill' }),
      use('toolu_beta', 'Skill', { skill: 'beta-skill' }),
    ]);
    const replayed = heard([text('The user has invoked `/beta-skill`: the second one.')], {
      isSynthetic: true,
    });

    const units = fold([load, replayed]);
    expect(kinds(units), 'the call unit alone, no turn of the reader').toEqual(['leaves']);
    const [group] = units;
    const held = callsOf(group).map((call) => call.leaf.skill);
    expect(held[0], 'the first call keeps waiting').toBeNull();
    expect(held[1], 'the replay pairs with the call it names').toContain('the second one');
  });

  it('draws an unclaimed marked body as a notice, never as the reader', () => {
    // Both spellings of the mark are one fact: the live wire says `isMeta`, a
    // re-synthesized transcript row says `isSynthetic`, and reading one
    // renders the same frame two ways after a reload.
    const replay = heard([text('An injected line with no call behind it.')], { isSynthetic: true });
    const live = heard([text('An injected line with no call behind it.')], { isMeta: true });

    expect(kinds(fold([replay])), "a synthetic frame drew as the reader's own").toEqual(['notice']);
    expect(kinds(fold([live])), "a marked frame drew as the reader's own").toEqual(['notice']);
  });

  it('leaves a stamped heading with no matching call off a call that is waiting', () => {
    // Only the nameless marked body pairs by position; a named frame that
    // matches no waiting call must never ride one that happens to be waiting.
    const load = said([use('toolu_alpha', 'Skill', { skill: 'alpha-skill' })]);
    const heading = heard([text('# Beta Report\n\nBeta body words.')], { isSynthetic: true });

    const units = fold([load, heading]);
    const [group] = units;
    const held = callsOf(group).map((call) => call.leaf);
    expect(held[0]?.skill, 'the waiting call keeps waiting').toBeNull();
    expect(kinds(units), 'and the heading falls through as an ordinary frame').toEqual([
      'leaves',
      'user',
    ]);
  });

  it('claims nothing for a whitespace-only stamped frame', () => {
    const load = said([use('toolu_alpha', 'Skill', { skill: 'alpha-skill' })]);
    const blank = heard([text('   \n\t  ')], { isSynthetic: true });

    const units = fold([load, blank]);
    const [group] = units;
    const held = callsOf(group).map((call) => call.leaf);
    expect(held[0]?.skill, 'a whitespace-only stamped frame claims nothing').toBeNull();
  });

  it('takes the mark as the harness talking, and an unmarked frame as the reader', () => {
    const plain = heard([text('the reader typed this')]);
    const stamped = heard([text('a line nobody typed, and no family claims it')], {
      isSynthetic: true,
    });

    expect(kinds(fold([plain])), 'an ordinary frame still draws as the reader').toEqual(['user']);
    expect(kinds(fold([stamped])), "a stamped frame drew as the reader's own").toEqual(['notice']);
  });

  it('draws nothing for the local-command family, by decision', () => {
    // The reader's typing in the LAUNCH terminal arrives as plumbing, and the
    // view this client replaced filtered the same heads. The maintainer's ruling,
    // 2026-10-03: ignored deliberately, which is why this test pins the
    // silence.
    const ignored = [
      '<local-command-caveat>Caveat: The messages below were generated by the user while running local commands.</local-command-caveat>',
      '<command-name>/clear</command-name>\n            <command-message>clear</command-message>\n            <command-args></command-args>',
      '<command-message>handoff</command-message>\n<command-name>/handoff</command-name>',
      '<local-command-stdout>Set model to `gpt-5.6-luna`</local-command-stdout>',
    ];

    for (const held of ignored) {
      expect(kinds(fold([heard([text(held)])])), `nothing draws for ${held.slice(0, 24)}`).toEqual(
        [],
      );
    }
    // The control: ordinary words still draw as the reader's own turn.
    expect(kinds(fold([heard([text('a real prompt')])]))).toEqual(['user']);
  });

  it('draws a background task end as its summary line, never the XML', () => {
    // The CLI delivers a task's end as a user frame nobody typed - the
    // `<task-notification>` envelope - so it draws as an info line of its
    // own: not the raw XML, and not the reader's own turn (#1680, the maintainer's
    // shape: the summary line alone).
    const envelope = heard([
      text(
        '<task-notification>\n<task-id>bsybtnmwj</task-id>\n<tool-use-id>call_01a1</tool-use-id>\n<output-file>/tmp/x.output</output-file>\n<status>completed</status>\n<summary>Background command "Run both gates" completed (exit code 0)</summary>\n</task-notification>',
      ),
    ]);

    const units = fold([envelope]);
    expect(kinds(units), 'not a turn the reader took').toEqual(['notice']);
    const [row] = units;
    expect(row?.kind === 'notice' ? row.notice.severity : '', 'informational').toBe('info');
    expect(
      row?.kind === 'notice' ? row.notice.text : '',
      'the summary line alone, no envelope around it',
    ).toBe('Background command "Run both gates" completed (exit code 0)');

    // No summary parsed, no claim: the frame draws as itself, the rule-25
    // default rather than a silent drop.
    const bare = heard([text('<task-notification><task-id>t</task-id></task-notification>')]);
    expect(kinds(fold([bare])), 'a summary-less envelope is not claimed').toEqual(['user']);
  });

  it('draws the invisible-output nudge as the page own line, never the bracket', () => {
    // The harness asks the MODEL to continue after a response with no visible
    // output - a marked frame nobody typed - and the view this client replaced
    // drew the raw bracket; the page draws its own line (#1858).
    const nudge = heard(
      [
        text(
          '[Your previous response had no visible output. Please continue and produce a user-visible response.]',
        ),
      ],
      { isSynthetic: true },
    );
    const units = fold([nudge]);

    expect(kinds(units), 'not a turn the reader took').toEqual(['notice']);
    const [row] = units;
    expect(
      row?.kind === 'notice' ? row.notice.text : '',
      'the page own words, not the raw bracket',
    ).toBe('no visible output - the harness asked the agent to continue');

    // A bracket this does not recognize falls through: with the stamp it
    // draws as the raw marked line, the shape it had before.
    const odd = heard([text('[Some other bracketed sentence entirely.]')], { isSynthetic: true });
    const [held] = fold([odd]);
    expect(
      held?.kind === 'notice' ? held.notice.text : '',
      'an unknown bracket draws as itself',
    ).toContain('[Some other bracketed sentence entirely.]');
  });

  it("hangs the harness's image note on the call that read the picture", () => {
    // The image rides the Read call's own result; the note arrives right after
    // as a user frame. On that call's row it is the picture's caption; as the
    // reader's turn it wears an attribution nobody earned.
    const read = said([use('toolu_shot', 'Read', { file_path: '/Users/you/shot.png' })]);
    const picture = heard([
      {
        type: 'tool_result',
        tool_use_id: 'toolu_shot',
        content: [
          { type: 'image', source: { type: 'base64', media_type: 'image/png', data: 'AAAA' } },
        ],
      },
    ]);
    // Stamped as synthetic, the way the wire carries it - the mark is why a
    // reader of the fold has to claim it HERE, before the mark's own branch.
    const note = heard(
      [
        text(
          '[Image: original 2782x1034, displayed at 2000x743. Multiply coordinates by 1.39 to map to original image.]',
        ),
      ],
      { isSynthetic: true },
    );

    const units = fold([read, picture, note]);
    const [group] = units;
    const held = group?.kind === 'leaves' ? callsOf(group)[0]?.leaf : undefined;

    expect(held?.image, 'the picture is on the call that read it').toEqual({
      mime: 'image/png',
      data: 'AAAA',
    });
    expect(held?.imageNote, "and the harness's line is its caption").toContain(
      'original 2782x1034',
    );
    expect(kinds(units), 'nothing of the reader draws here').toEqual(['leaves']);

    // A note with no picture behind it still draws, as a line of its own -
    // stamped like the rest, so the claim order is what the mark branch sees.
    const orphan = fold([
      heard(
        [
          text(
            '[Image: original 100x100, displayed at 100x100. Multiply coordinates by 1.00 to map to original image.]',
          ),
        ],
        { isSynthetic: true },
      ),
    ]);
    expect(kinds(orphan), 'a note nothing holds draws a notice').toEqual(['notice']);

    // **A boundary between the result and the note settles the call first.**
    // A drawn row flushes the call out of `pending`, so when anything draws
    // between the two the note arrives after the row already exists; the
    // picture still owes the caption, and a note drawn on its own would put
    // the harness's spelling in the reader's voice.
    const settled = fold([read, picture, said([text('reading the shot now')]), note]);
    const drawn = settled.find((unit) => unit.kind === 'leaves');
    const caption = drawn?.kind === 'leaves' ? callsOf(drawn)[0]?.leaf.imageNote : null;
    expect(caption, 'a settled call still takes its caption').toContain('original 2782x1034');
    expect(kinds(settled), 'and the note draws no line of its own').not.toContain('notice');
  });

  it("keeps two pictures' captions with their own calls", () => {
    // One turn reads two pictures, their results land in one frame, and the
    // notes arrive in the order the pictures were read. A scan that took the
    // nearest owed picture instead of the first would swap the captions.
    const reads = said([
      use('toolu_first', 'Read', { file_path: '/Users/you/first.png' }),
      use('toolu_second', 'Read', { file_path: '/Users/you/second.png' }),
    ]);
    const pictures = heard([
      {
        type: 'tool_result',
        tool_use_id: 'toolu_first',
        content: [
          { type: 'image', source: { type: 'base64', media_type: 'image/png', data: 'AAAA' } },
        ],
      },
      {
        type: 'tool_result',
        tool_use_id: 'toolu_second',
        content: [
          { type: 'image', source: { type: 'base64', media_type: 'image/png', data: 'BBBB' } },
        ],
      },
    ]);
    const firstNote = heard(
      [
        text(
          '[Image: original 100x100, displayed at 100x100. Multiply coordinates by 1.00 to map to original image.]',
        ),
      ],
      { isSynthetic: true },
    );
    const secondNote = heard(
      [
        text(
          '[Image: original 200x200, displayed at 200x200. Multiply coordinates by 2.00 to map to original image.]',
        ),
      ],
      { isSynthetic: true },
    );

    const units = fold([reads, pictures, firstNote, secondNote]);
    const calls = units.flatMap((unit) => callsOf(unit));
    expect(calls, 'both pictures hang on their own call').toHaveLength(2);
    expect(calls[0]?.leaf.imageNote, 'the first note stays on the first picture').toContain(
      'original 100x100',
    );
    expect(calls[1]?.leaf.imageNote, 'the second note stays on the second').toContain(
      'original 200x200',
    );
  });

  it("hangs a tool-invoked skill's titled body on its call as well", () => {
    // The other carrier: when the Skill tool loads one, the body IS the
    // skill's markdown, opening on `# Review Loop` with no plumbing line -
    // named by that heading, which is a different spelling of the call's
    // `review-loop` and has to match it all the same.
    const load = said([use('toolu_pr', 'Skill', { skill: 'review-loop' })]);
    const body = heard([
      text('# Review Loop\n\nReview a change with parallel specialist reviewers.'),
    ]);

    const units = fold([load, body]);
    expect(kinds(units), 'nothing draws as the reader').toEqual(['leaves']);
    const [group] = units;
    const held = group?.kind === 'leaves' ? callsOf(group)[0]?.leaf : undefined;
    expect(held?.skill, "the call's row opens onto the skill").toContain('# Review Loop');
  });

  it('draws an unclaimed skill body as its own row rather than as the reader own turn', () => {
    // The CLI injects a skill's body as a user frame and nobody typed it; the
    // row is built from the frame's own first line, which is the only marker
    // the wire carries, and that line is dropped from the body.
    const skills = heard([
      text(
        'Base directory for this skill: /Users/you/.claude/skills/unslop\n\n# Unslop\n\nEdit text.',
      ),
    ]);
    const plugin = heard([
      text(
        'Base directory for this skill: /Users/you/.claude/plugins/cache/ui-ux-pro-max-skill/ui-ux-pro-max/2.13.0\n\n# Ux\n\nDo it.',
      ),
    ]);

    const units = fold([skills]);
    expect(kinds(units), 'a row of its own').toEqual(['skill']);
    const [row] = units;
    expect(row?.kind === 'skill' ? row.name : null, 'named off the path').toBe('unslop');
    expect(row?.kind === 'skill' ? row.body : '', 'the body without the plumbing line').toBe(
      '# Unslop\n\nEdit text.',
    );
    const [cached] = fold([plugin]);
    expect(
      cached?.kind === 'skill' ? cached.name : null,
      'and a versioned plugin path names the skill above the version',
    ).toBe('ui-ux-pro-max');
  });

  it('hangs the continuation prompt on the compaction row rather than the reader', () => {
    // The prompt is a user frame nobody typed, right after the boundary. Drawn
    // as the reader's it wore an attribution, and the compaction row opened
    // onto only the counts - the summary is the one account of what was cut.
    const boundary = {
      type: 'system',
      subtype: 'compact_boundary',
      uuid: 'cb-1',
      compact_metadata: { trigger: 'auto', pre_tokens: 68_031, post_tokens: 9_149 },
    };
    // Stamped as synthetic, the way the wire carries it: the continuation is
    // claimed by its own recognizer, so the mark must not reach it first.
    const summary = heard(
      [
        text(
          'This session is being continued from a previous conversation that ran out of context. And so on.',
        ),
      ],
      { isSynthetic: true },
    );

    const units = fold([boundary, summary]);
    expect(kinds(units), 'one row, not a turn beside it').toEqual(['compaction']);
    const [row] = units;
    expect(row?.kind === 'compaction' ? row.summary : null, 'the prompt rides the row').toContain(
      'This session is being continued',
    );
    expect(row?.kind === 'compaction' ? row.preTokens : null, 'with its facts kept').toBe(68_031);
  });

  it('draws a continuation prompt with no boundary as the compaction it is', () => {
    // The cut happened whether or not its frame reached this fold; the row
    // carries what it has, and the summary is what it has.
    const summary = heard(
      [
        text(
          'This session is being continued from a previous conversation that ran out of context. More.',
        ),
      ],
      { isSynthetic: true },
    );

    const units = fold([summary]);
    expect(kinds(units)).toEqual(['compaction']);
    const [row] = units;
    expect(row?.kind === 'compaction' ? row.trigger : 'x', 'no facts to draw').toBeNull();
    expect(row?.kind === 'compaction' ? row.summary : null).toContain('continued');
  });

  it('draws a boundary that carries no metadata, saying only that it happened', () => {
    // The bare shape comes from drift: a rename of the outer key (`compact
    // _metadata` on the wire, `compactMetadata` on disk) drops the frame to the
    // CLI's generic bucket with no metadata anywhere in it. The row is the
    // compaction itself, so it draws without its facts.
    const [row] = fold([{ type: 'system', subtype: 'compact_boundary', uuid: 'cb-2' }]);

    expect(row?.kind, 'the boundary still draws').toBe('compaction');
    expect(row?.kind === 'compaction' ? row.trigger : 'x').toBeNull();
    expect(row?.kind === 'compaction' ? row.preTokens : 0).toBeNull();
    expect(row?.kind === 'compaction' ? row.postTokens : 0).toBeNull();
  });

  it('keeps a run whole across a thinking row, and draws the thought where it landed', () => {
    // A thinking block is commentary ON the work rather than a separator
    // between pieces of it: the view this client replaced had no thinking
    // variant at all, so its run could not break on one. The regression was
    // measured on a real turn:
    // drawing each thought as its own unit split one run of 24 calls into
    // twelve groups, where the same turn drew four. As a row it draws where it
    // arrived - between the two calls.
    const units = fold([
      call('read', 0),
      said([{ type: 'thinking', thinking: 'about the file', signature: 's' }]),
      call('read', 1),
    ]);

    expect(units, 'one unit, not a row beside it').toHaveLength(1);
    expect(kinds(units)).toEqual(['leaves']);
    const [group] = units;
    expect(
      group?.kind === 'leaves' ? group.rows.map((row) => row.tag) : [],
      'the thought sits where it arrived, between the calls',
    ).toEqual(['call', 'thought', 'call']);
    expect(thoughtsOf(group)[0]?.text, 'the words still draw').toBe('about the file');
    expect(callsOf(group).length, 'one run, not two').toBe(2);
  });

  it('keeps a message batch whole across a thinking row', () => {
    // The class list calls a run of peer messages a tool run, so the same rule
    // holds: a thought between two messages is commentary, not a separator. The
    // round measured thirteen of ninety-four real turns changing by exactly
    // this unit when the batch split.
    const tell = (n: number): unknown =>
      said([
        use(`toolu_tell_${n}`, 'agents__send_message', {
          project: 'x',
          message: `m${n}`,
        }),
      ]);

    const units = fold([
      tell(1),
      said([{ type: 'thinking', thinking: 'between the messages', signature: 's' }]),
      tell(2),
    ]);

    expect(kinds(units), 'the thought is a row, not a unit of its own').toEqual(['leaves']);
    expect(units, 'one batch, not two').toHaveLength(1);
    const [group] = units;
    expect(group?.key, 'named by the first message, which is data the turn cannot move').toBe(
      'p-toolu_tell_1#a1#0',
    );
    const cards = cardsOf(group);
    expect(cards, 'with both messages in it').toHaveLength(2);
    expect(thoughtsOf(group), 'and the words still draw').toHaveLength(1);
  });

  it('names a batch by its first card even when the wire gave the card no id', () => {
    // A card with no id in the data takes the frame and block it arrived in -
    // position, but one that cannot move - rather than keying its batch by an
    // empty string, where two such batches in one turn would collide. Three
    // sources build a card: a call, a header, and a queued prompt's envelope.
    const call = said([
      {
        type: 'tool_use',
        name: 'agents__send_message',
        input: { project: 'x', message: 'm' },
      },
    ]);
    const envelope = heard([text("[Question id= from agent 'x' (org 'y')]\n\npicking it up")]);
    const queued = heard([
      {
        type: 'queued_command',
        prompt: "[Question id= from agent 'x' (org 'y')]\n\npicking it up",
      },
    ]);

    const fromCall = fold([call]);
    const fromEnvelope = fold([envelope]);
    const fromQueued = fold([queued]);

    expect(fromCall[0]?.key, 'the call card takes the frame and block').toBe('p-a1#0');
    expect(fromEnvelope[0]?.key, 'and so does a header with no id after the marker').toBe('p-u1#0');
    expect(fromQueued[0]?.key, 'and so does a queued prompt carrying one').toBe('p-u1#0');
  });

  it("draws the harness skill reminder as a line of its own, not the reader's turn", () => {
    // The CLI tells the MODEL that a skill was already loaded; nobody typed it.
    // The frame reaches the wire stamped, and the view this client replaced
    // drew every stamped user frame as an info row on both paths, live and
    // resume - so this is parity, not the client's own shape, and rule 25 is
    // why it draws at all.
    const reminder = heard([
      text(
        'Skill /unslop was loaded earlier (see the invoked-skills reminder above); this is a NEW invocation - follow those instructions now, including any setup steps.',
      ),
    ]);
    const units = fold([reminder]);

    expect(kinds(units), 'not a turn the reader took').toEqual(['notice']);
    expect(
      units[0]?.kind === 'notice' ? units[0].notice.severity : '',
      'informational, not a warning',
    ).toBe('info');
    expect(
      units[0]?.kind === 'notice' ? units[0].notice.text : '',
      'and the words survive',
    ).toContain('was loaded earlier');
  });

  it("draws the core's own line about a command, at the severity it carries", () => {
    const line = (severity: unknown): unknown => ({
      type: 'system',
      subtype: 'forge_notice',
      severity,
      text: 'Usage: /resume <session_id>',
    });

    const refused = fold([line('error')]);
    expect(kinds(refused)).toEqual(['notice']);
    expect(refused[0]?.kind === 'notice' ? refused[0].notice.severity : '').toBe('error');
    expect(refused[0]?.kind === 'notice' ? refused[0].notice.text : '').toContain('Usage: /resume');

    // The third level: a line this PAGE authors may carry it (the rate-limit
    // explainer), where the wire's own NoticeSeverity has only two.
    const warned = fold([line('warning')]);
    expect(warned[0]?.kind === 'notice' ? warned[0].notice.severity : '').toBe('warning');

    // A severity word this page does not know is not a failure: the line is
    // still drawn, and it says so quietly rather than shouting.
    const unknown = fold([line('catastrophe')]);
    expect(unknown[0]?.kind === 'notice' ? unknown[0].notice.severity : '').toBe('info');
  });

  it('draws a running turn row from the frames the turn already carries', () => {
    // While a turn runs, the frames carry usage on EVERY assistant message -
    // measured per call on a real session (`197i 1995o 638592r 0w`) and on a
    // saved page's own frames - so the running figures are a fold that never
    // read them, not a wire that never sent them. `live` is the caller's fact
    // and cannot be inferred from the frames: the server's saved page carries
    // no result frame either (the page fixture is 231 assistant and 130 user
    // rows, no result), so "no result" also means "read from disk".
    const spoke = (at: number): unknown => ({
      type: 'assistant',
      uuid: `a${at}`,
      timestamp: `2026-10-01T0${at}:00:00Z`,
      message: {
        id: `m${at}`,
        role: 'assistant',
        model: 'claude-opus-5',
        content: [{ type: 'text', text: 'working' }],
        usage: {
          input_tokens: 100 * at,
          output_tokens: 10 * at,
          cache_read_input_tokens: 1000 * at,
          cache_creation_input_tokens: 0,
        },
      },
    });
    const counter = { type: 'system', subtype: 'thinking_tokens', estimated_tokens_delta: 40 };
    const frames = [spoke(1), counter, spoke(2)];

    const running = fold(frames, null, true);
    const reports = running.filter((unit) => unit.kind === 'report');
    expect(reports, 'one row, and it is the running one').toHaveLength(1);
    const info = reports[0]?.kind === 'report' ? reports[0].info : null;
    expect(info?.running, 'marked running rather than settled').toBe(true);
    expect(info?.input_tokens, 'the input side sums across messages').toBe(300);
    expect(info?.output_tokens, 'and the down count arrives the same way').toBe(30);
    expect(info?.cache_read_tokens, 'so do the cache figures').toBe(3000);
    expect(info?.thinking_tokens, 'the deltas the fold already sums').toBe(40);
    expect(info?.duration_ms, 'the span the stamps already measure').toBe(3_600_000);
    expect(info?.session_cost_usd, 'the cumulative cost is settle-only').toBeNull();

    // The control: read as a page, the same frames carry no row at all.
    expect(
      fold(frames, null).filter((unit) => unit.kind === 'report'),
      'a page draws no running row',
    ).toHaveLength(0);

    // And a live turn whose result has landed draws only the settled row.
    const result = {
      type: 'result',
      uuid: 'r1',
      is_error: false,
      subtype: 'success',
      duration_ms: 1000,
      usage: { input_tokens: 1, output_tokens: 2 },
    };
    const settled = fold([spoke(1), result], null, true);
    const settledReports = settled.filter((unit) => unit.kind === 'report');
    expect(settledReports, 'the settled row, not a running one beside it').toHaveLength(1);
    expect(settledReports[0]?.kind === 'report' ? settledReports[0].info.running : true).toBe(
      false,
    );
  });

  it('anchors a running turn on the row that opened it, not on the first assistant', () => {
    // **A regression pin on the FOLD's end of the anchor.** The server stamps
    // the rows a page is answered with - the prompt row carries the turn's
    // start, the counter frames a thinking turn is full of carry none of their
    // own, and the assistant frame the CLI stamped says when IT was written -
    // and the fold has to read its clock from the first row that carries a
    // stamp. Re-anchored on the assistant row, a page loaded mid-turn would
    // read the time since the thinking ended rather than the turn's age.
    const prompt = heard([{ type: 'text', text: 'go' }], {
      timestamp: '2026-10-15T05:18:05.217Z',
    });
    const counter = {
      type: 'system',
      subtype: 'thinking_tokens',
      estimated_tokens: 40,
      estimated_tokens_delta: 40,
      uuid: 't1',
    };
    const spoke = said([{ type: 'text', text: 'working' }], {
      timestamp: '2026-10-15T05:19:05.544Z',
    });

    const reports = fold([prompt, counter, spoke], null, true).filter(
      (unit) => unit.kind === 'report',
    );
    const info = reports[0]?.kind === 'report' ? reports[0].info : null;
    expect(info?.running, 'the turn is the running one').toBe(true);
    expect(info?.duration_ms, 'the span the two stamps measure').toBe(60_327);
    expect(info?.ended_at_utc, 'and the last stamp is where the wait starts').toBe(
      '2026-10-15T05:19:05.544Z',
    );

    // The reading 2m26s into the turn: the wait since the last stamp plus that
    // span is `now - the turn's own start`. Anchored on the assistant row
    // instead it would read 85.7s - and a turn still thinking carries no
    // assistant row at all, so the same fold would sit at 0.0s.
    const now = Date.parse('2026-10-15T05:20:31.217Z');
    expect(info && runningMs(info, now), 'the turn is 2m26s old').toBe(146_000);
    expect(
      info && runningMs(info, Date.parse('2026-10-15T05:19:35.217Z')),
      'and it counts from the prompt on any now',
    ).toBe(90_000);

    const thinking = fold([prompt, counter], null, true).filter((unit) => unit.kind === 'report');
    const ahead = thinking[0]?.kind === 'report' ? thinking[0].info : null;
    expect(
      ahead && runningMs(ahead, now),
      'a turn that has only thought so far reads its true age, not 0.0s',
    ).toBe(146_000);
  });

  it('counts a message once when the CLI repeats it once per content block', () => {
    // One API call is several assistant frames - one per content block - and
    // every one of them carries the whole call's usage block. A capture that
    // repeats a message shows it: 26 of the 49 shipped captures repeat one,
    // and `monitor_stream` has 7 frames over 5 messages. The view
    // this client replaced keyed by message id so a repeat overwrote, which is
    // the count this fold has to match.
    const block = (id: string, part: number, tokens: number): unknown => ({
      type: 'assistant',
      uuid: `a${id}-${part}`,
      timestamp: '2026-10-01T01:00:00Z',
      message: {
        id,
        role: 'assistant',
        model: 'claude-opus-5',
        content: [{ type: 'text', text: 'working' }],
        usage: {
          input_tokens: tokens,
          output_tokens: tokens / 10,
          cache_read_input_tokens: tokens * 10,
          cache_creation_input_tokens: 0,
        },
      },
    });

    // `m1` drew three times, `m2` once: two calls, not four frames.
    const frames = [
      block('m1', 0, 100),
      block('m1', 1, 100),
      block('m1', 2, 100),
      block('m2', 0, 200),
    ];
    const running = fold(frames, null, true).filter((unit) => unit.kind === 'report');
    const info = running[0]?.kind === 'report' ? running[0].info : null;

    expect(info?.input_tokens, 'the two calls, not the four frames that drew them').toBe(300);
    expect(info?.output_tokens, 'and the down count reads off the same calls').toBe(30);
    expect(info?.cache_read_tokens, 'so do the cache figures').toBe(3000);
  });

  it('breaks the run on anything that is not a call', () => {
    const units = fold([call('read', 0), said([text('here it is')]), call('bash', 1)]);

    expect(kinds(units)).toEqual(['leaves', 'text', 'leaves']);
  });

  it('draws a monitor call as the plain call row it is', () => {
    // The inspector that owned monitors is gone from this view, and a skipped
    // row is a style nobody knows is missing: a call the session made draws
    // where it made it (rule 25), as the plain call row any other tool gets.
    // The strip's monitors segment stays the watcher's live surface.
    const monitor = said([use('toolu_m', 'Monitor', { description: 'watch', command: 'tail -f' })]);
    const units = fold([call('read', 0), monitor, call('read', 1)]);

    expect(kinds(units), 'one run, nothing broken by the monitor').toEqual(['leaves']);
    expect(
      callsOf(units[0]).map((row) => row.leaf.name),
      'all three calls drew, the monitor among them',
    ).toEqual(['Read', 'Monitor', 'Read']);
  });

  it('draws nothing for a dispatched agent, and the same frames without one are the chat', () => {
    // A sub-agent's frames are the inspector's: drawn here they duplicate the
    // subagents section inside every turn that used one.
    //
    // **The wire marks them with `parent_tool_use_id`, which is the branch
    // that fires in production** - the field carries the dispatch's own
    // tool-use id, and null for the session's own frames. The control rides in
    // the same test: the same frames without it ARE the conversation, so a
    // fold that dropped everything could not pass.
    const prose = said([text('the second one failed')]);
    const child = said([text('the second one failed')], { parent_tool_use_id: 'toolu_dispatch' });

    expect(fold([child]), 'a dispatched frame draws nothing').toHaveLength(0);
    expect(fold([prose]), 'and the same frame is the conversation on its own').toHaveLength(1);
  });

  it('folds a turn of a dispatched agent only to zero units', () => {
    // The probe's turn 1 from the 12:25 IST incident: a turn the server fold
    // opened at a background sub-agent's own task_notification, where every
    // frame is either the agent's (top-level parent_tool_use_id) or a
    // lifecycle tick the chat draws nothing for. The column's zero-row guard
    // reads this answer, so it has to stay empty.
    const child = 'call-d74bf265-5fec-4a71-ae75-b1dc45e05123';
    const turn = [
      {
        type: 'system',
        subtype: 'task_notification',
        task_id: 't-in',
        status: 'completed',
        output_file: '',
        summary: 'done',
        uuid: 'n-in',
        session_id: 's',
        tool_use_id: 'call-a1a5905e-c544-43cd-b7ae-945c074e5504',
        parent_tool_use_id: child,
      },
      heard([text('continue')], { uuid: 'u-in', parent_tool_use_id: child }),
      said([text('still checking')], { uuid: 'a-in', parent_tool_use_id: child }),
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
        subtype: 'task_started',
        task_id: 't-in',
        tool_use_id: 'call-next',
        parent_tool_use_id: child,
        uuid: 's-in',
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
    expect(fold(turn, null, false, true), 'the sub-agent turn folds to no rows').toHaveLength(0);
  });

  it('keeps a dispatched call out of the session group', () => {
    const dispatched = said([use('toolu_child', 'Grep', { pattern: 'x' })], {
      parent_tool_use_id: 'toolu_dispatch',
    });
    const units = fold([call('read', 0), dispatched, call('read', 1)]);

    expect(units).toHaveLength(1);
    const [group] = units;
    expect(
      callsOf(group).map((call) => familyOf(call.leaf.name)),
      'the dispatched grep is out, both reads are in',
    ).toEqual(['read', 'read']);
  });

  it("reads an empty parent id as the session's own frame", () => {
    // The view this client replaced read the same field with the same guard: a
    // frame carrying an empty id is not a dispatch, and the wire does send
    // them.
    const blank = said([text("the session's own line")], { parent_tool_use_id: '' });

    expect(fold([blank])).toHaveLength(1);
  });

  it('draws peer traffic as cards in the one list, a lone message included', () => {
    // The strings are the producers' own, from `forge-workspace`'s
    // `peers.rs` `to_prose`: a test using a shape nothing writes is what let three
    // envelopes draw as the reader's own turn with the suite green.
    //
    // **And a lone message draws on its own**, where the view this client
    // replaced held a group back until it held two.
    const one = heard([
      text("[Message id=t-1 from agent 'steward' (org 'Busytools')]\n\nIT IMPORTED"),
    ]);
    const two = heard([
      text("[Message id=t-2 from agent 'planner' (org 'Busytools')]\n\npicking it up"),
    ]);

    expect(kinds(fold([one])), 'a lone message draws its own row').toEqual(['leaves']);
    expect(kinds(fold([one, two]))).toEqual(['leaves']);
    const [group] = fold([one, two]);
    expect(cardsOf(group).length, 'both cards drew').toBe(2);
  });

  it('reads a recorded question and reply as the one message row they became', () => {
    // A transcript recorded before the verbs were folded holds `Question` and
    // `Reply` headers, and reopening it replays them through this same fold.
    // Both trailers end with a clause inside the bracket - a question names the
    // tool to answer with, a reply says what it answers - so a matcher anchored
    // on the org clause's `)]` never fires and the envelope draws as the
    // reader's own turn: the orange panel with a raw header on screen.
    const question = heard([
      text(
        // replay-only: agents__tell
        "[Question id=q-1 from agent 'steward' (org 'Busytools') - reply with agents__tell in_reply_to=q-1]\n\nis the cron issue filed?",
      ),
    ]);
    const reply = heard([
      text(
        "[Reply id=t-2 from agent 'planner' (org 'Busytools') to your earlier ask]\n\ntaking the render half",
      ),
    ]);
    const message = heard([text("[Message id=m-3 from agent 'steward' (org 'Busytools')]\n\nFYI")]);

    const [group] = fold([question, reply, message]);
    const cards = cardsOf(group);

    expect(cards.length, 'every card draws in the one list').toBe(3);
    expect(cards.map((card) => card.row)).toEqual(['arrived', 'arrived', 'arrived']);
    expect(cards[0]?.body).toBe('is the cron issue filed?');
    expect(cards[0]?.peer).toBe('steward');
  });

  it('keeps every card in arrival order however the messages interleave', () => {
    // One list for every envelope kind: the direction and the verb are the
    // row's business, and each card keeps its arrival place.
    const message = (id: string, body: string): unknown =>
      heard([text(`[Message id=${id} from agent 'steward' (org 'Busytools')]\n\n${body}`)]);

    const [group] = fold([message('m-1', 'one'), message('m-2', 'two'), message('m-3', 'three')]);
    const cards = cardsOf(group);

    expect(
      cards.map((card) => card.body),
      'in the order they arrived',
    ).toEqual(['one', 'two', 'three']);
  });

  it('carries the id the message arrived with, which is what names its group', () => {
    // A handle whose uniqueness is not guaranteed is what has thrown twice in
    // this shape, and the wire's own id is the one field that separates two
    // messages from one sender.
    const arrived = heard([
      text("[Message id=m-9c1 from agent 'forge/steward' (org 'Busytools')]\n\nhi"),
    ]);
    const sent = said([
      {
        type: 'tool_use',
        id: 'toolu_01Bg',
        name: 'agents__send_message',
        input: { project: 'forge', label: 'steward', message: 'hi' },
      },
    ]);
    const cardOf = (units: Unit[]): { id?: string } | undefined => cardsOf(units[0])[0];

    expect(cardOf(fold([arrived]))?.id, 'an envelope is named by its own id').toBe('m-9c1');
    expect(cardOf(fold([sent]))?.id, 'and a call by the id the wire gave it').toBe('toolu_01Bg');
  });

  it("settles each send's card from what it came back with", () => {
    // The card's own mark is what says how it went: a send that failed draws
    // the failure mark and one still out draws the ring.
    const ask = (id: string): unknown =>
      said([
        {
          type: 'tool_use',
          id,
          name: 'agents__send_message',
          input: { project: 'forge', label: 'steward', message: 'is it filed?' },
        },
      ]);
    const answer = (id: string, failed: boolean): unknown =>
      heard([
        {
          type: 'tool_result',
          tool_use_id: id,
          content: failed ? 'the seat has no session' : 'yes',
          is_error: failed,
        },
      ]);
    const status = (units: Unit[]): string | null => cardsOf(units[0])[0]?.status ?? null;

    expect(status(fold([ask('toolu_a'), answer('toolu_a', false)])), 'a send that landed').toBe(
      'completed',
    );
    expect(status(fold([ask('toolu_b'), answer('toolu_b', true)])), 'one that did not').toBe(
      'failed',
    );
    expect(status(fold([ask('toolu_c')])), 'and one still out').toBe('in_progress');
  });

  it('marks the counterparty by class, and tags the org only when it is not the reader own', () => {
    // The reader is `forge/chat-kinds`: `forge/steward` is a thread in this
    // project, a bare name is another project's own agent, and the org tag is
    // the case the project name cannot settle - the same name under another
    // org. All three are the producer's own spellings.
    const here = heard([
      text("[Message id=t-1 from agent 'forge/steward' (org 'Busytools')]\n\nin this project"),
    ]);
    const other = heard([
      text("[Message id=t-2 from agent 'gateway-backend' (org 'Busytools')]\n\nanother project"),
    ]);
    const away = heard([
      text("[Message id=t-3 from agent 'gateway-backend' (org 'Gateway')]\n\nanother org"),
    ]);
    const self = { org: 'Busytools', project: 'forge', label: 'chat-kinds' };

    const [group] = fold([here, other, away], self);
    const cards = cardsOf(group) ?? [];

    expect(
      cards.map((card) => card.peer),
      'every row names the seat it is about',
    ).toEqual(['forge/steward', 'gateway-backend', 'gateway-backend']);
    expect(
      cards.map((card) => card.org),
      'and tags the org only where it is not the reader own',
    ).toEqual([null, null, 'Gateway']);
  });

  it('draws an external delivery as a row of its own kind, not as a turn of the reader', () => {
    // A Gotify body sits ONE newline after the bracket: a title line, then the
    // message. A cron wrapper lands its prompt after `]\n\n`. Each delivery
    // joins the work as a row, the way a family's calls do.
    const gotify = heard([text("[Gotify - app 'ci', priority 9]\nbuild failed\nrun 412")]);
    const cron = heard([text('[Cron]\n\nthe morning sweep')]);

    const units = fold([gotify, cron]);
    expect(kinds(units), 'both deliveries join one list').toEqual(['leaves']);
    const rows = inboundsOf(units[0]);
    expect(
      rows.map((row) => row.kind),
      'each row of its own kind, in arrival order',
    ).toEqual(['gotify', 'cron']);
    expect(rows[0]?.elevated, 'priority 9 is elevated').toBe(true);
    expect(rows[0]?.title, 'the app and its priority').toBe('ci \u{b7} priority 9');
    expect(rows[0]?.body, 'the whole of what arrived, title line first').toBe(
      'build failed\nrun 412',
    );
    expect(rows[1]?.title, "a cron fire leads with its prompt's first line").toBe(
      'the morning sweep',
    );
    expect(rows[1]?.body, 'no leading blank line').toBe('the morning sweep');
    expect(rows[1]?.elevated, 'a cron fire is not elevated').toBe(false);
  });

  it('draws the voice note as a delivery, not as the reader turn', () => {
    // The note is forge telling the agent the reader is listening. It is a
    // message for the agent and information for the reader, so it takes the
    // delivery row every other forge-sourced envelope takes.
    const note = heard([
      text(
        "[Voice]\n\nThe user is listening to this seat.\n\nSpeak what they should hear as you would say it in a live conversation: send each message's substance through voice__say as well as writing it in the chat, keeping the spoken form simpler and shorter so it lands by ear. A reply that is only written is one they will not hear. When the stop note arrives, you may stop speaking.",
      ),
    ]);
    const rows = inboundsOf(fold([note])[0]);

    expect(
      rows.map((row) => row.kind),
      'a voice note is its own delivery kind',
    ).toEqual(['voice']);
    expect(rows[0]?.title, 'titled by the note first line').toBe(
      'The user is listening to this seat.',
    );
    expect(rows[0]?.body, 'the whole note stays the body').toBe(
      "The user is listening to this seat.\n\nSpeak what they should hear as you would say it in a live conversation: send each message's substance through voice__say as well as writing it in the chat, keeping the spoken form simpler and shorter so it lands by ear. A reply that is only written is one they will not hear. When the stop note arrives, you may stop speaking.",
    );
    expect(rows[0]?.elevated, 'a note is not elevated').toBe(false);
  });

  it('draws a cron row from the block the row carries', () => {
    // The read serves a fired prompt's raw prose with the dispatch's block on
    // the row, and the live frame carries the same field - so both paths draw
    // the schedule from the row, and the client keeps no pairing of its own.
    const fired = heard([text('summarise overnight CI')], {
      uuid: 'p-77aa',
      cron: { cron_id: 'c1', description: 'Morning summary' },
    });
    const rows = inboundsOf(fold([fired])[0]);
    expect(
      rows.map((row) => row.kind),
      'the row is a delivery, not a turn',
    ).toEqual(['cron']);
    expect(rows[0]?.title, 'the schedule, not the prompt').toBe('Morning summary');
    expect(rows[0]?.body, 'and the whole prompt stays the body').toBe('summarise overnight CI');

    // A schedule registered with no description keeps the fallback: the block
    // names nothing, and a row titled with nothing is worse than the prompt it
    // is already showing.
    const bare = heard([text('rotate the logs')], {
      uuid: 'p-3377',
      cron: { cron_id: 'c2' },
    });
    expect(inboundsOf(fold([bare])[0])[0]?.title, 'an empty description is not a name').toBe(
      'rotate the logs',
    );
  });

  it('draws an absorbed cron fire from its queued row', () => {
    // The CLI persists a prompt it pressed into a running turn as a
    // `queued_command` row under its own id; `source_uuid` carries the prompt
    // forge sent, and the server attaches the block to that row. The reloaded
    // row must draw the cron row the live frame drew.
    const absorbed = heard(
      [
        {
          type: 'queued_command',
          prompt: 'summarise overnight CI',
          commandMode: 'prompt',
          source_uuid: 'p-4c1f',
        },
      ],
      { uuid: 'cli-own-id', cron: { cron_id: 'c1', description: 'Morning summary' } },
    );
    const rows = inboundsOf(fold([absorbed])[0]);
    expect(
      rows.map((row) => row.kind),
      'the queued carrier draws a cron row',
    ).toEqual(['cron']);
    expect(rows[0]?.title, 'titled by the schedule').toBe('Morning summary');
    expect(rows[0]?.body, 'and the queued words stay the body').toBe('summarise overnight CI');

    // A queued row no schedule produced stays the reader's own turn.
    const own = heard([{ type: 'queued_command', prompt: 'and this one', commandMode: 'prompt' }]);
    expect(inboundsOf(fold([own])[0]), 'no block, no cron row').toEqual([]);
  });

  it('draws a row with no block as the reader turn it is', () => {
    // The control for the test above: the same words without the field are
    // nobody's delivery, so no cron row claims them - and the turn still draws.
    const plain = heard([text('summarise overnight CI')]);
    const units = fold([plain]);
    expect(kinds(units), "the reader's own row draws as theirs").toEqual(['user']);
    expect(inboundsOf(units[0]), 'and is not claimed as a cron row').toEqual([]);
  });

  it('reads a Slack id the way the server reads one', () => {
    // The server's heuristic is an uppercase initial and nothing but uppercase
    // or digits after it - no length floor and no letter restriction - so a
    // client that tightened it would print an author where the view this
    // client replaced dropped the clause, or drop one where it prints.
    const line = (author: string): unknown =>
      heard([
        text(`[Slack - workspace 'Busytools', general] id C1 ts 1.2\n${author}: the gate is green`),
      ]);

    const named = inboundsOf(fold([line('steward')])[0])[0];
    expect(named?.title, 'a name is printed in the row title').toContain('steward');

    for (const id of ['U9', 'B09ABC123', 'C0C0T5E6RM1', 'DEPLOYS']) {
      const held = inboundsOf(fold([line(id)])[0])[0];
      expect(held?.title, `${id} is an id, not a name`).not.toContain(id);
    }
  });

  it('draws a Slack bundle as its rows, bare channel and all', () => {
    // The producer writes the conversation LABEL, not a `#`-prefixed channel -
    // `granite-staging-alerts`, `general` - so a matcher requiring `#` puts
    // every Slack message in the chat as the person's own words.
    const one = heard([
      text(
        "[Slack - workspace 'Busytools', granite-staging-alerts] id C1 ts 1.2\nsteward: the gate is green",
      ),
    ]);
    const bundle = heard([
      text(
        "[Slack - workspace 'Busytools', general] id C1 ts 1.2 (2 messages)\nsteward: first\nplanner: second",
      ),
    ]);

    const units = fold([one, bundle]);
    expect(kinds(units)).toEqual(['leaves']);
    const rows = inboundsOf(units[0]);
    expect(
      rows.map((row) => row.kind),
      'both deliveries are slack rows',
    ).toEqual(['slack', 'slack']);
    expect(rows).toHaveLength(2);
    expect(rows[0]?.title, 'the bare channel label rides the title').toContain(
      'granite-staging-alerts',
    );
    expect(rows[0]?.title).toContain('steward');
    expect(rows[0]?.body).toBe('the gate is green');
  });

  it("carries a late block's age in its row title", () => {
    // The age sits past the bracket, next to the member count; a row that
    // reads only the header would draw a week-old block as a fresh ask.
    const single = heard([
      text(
        "[Slack - workspace 'Busytools', general] id C1 ts 1.2, 3h old\nsteward: the gate is green",
      ),
    ]);
    const bundle = heard([
      text(
        "[Slack - workspace 'Busytools', general] id C1 ts 1.2, 8d old (2 messages)\nsteward: first\nplanner: second",
      ),
    ]);
    const fresh = heard([
      text("[Slack - workspace 'Busytools', general] id C1 ts 1.2\nsteward: the gate is green"),
    ]);

    const rows = inboundsOf(fold([single, bundle, fresh])[0]);
    expect(rows[0]?.title, 'a single late message carries its age').toBe(
      'Busytools \u{b7} general \u{b7} steward \u{b7} 3h old',
    );
    expect(rows[1]?.title, 'a late bundle carries its age').toBe(
      'Busytools \u{b7} general \u{b7} 8d old',
    );
    expect(rows[2]?.title, 'a fresh block carries no age').toBe(
      'Busytools \u{b7} general \u{b7} steward',
    );
  });

  it('draws a failed delivery as the outgoing row it belongs to, and a failed spawn as a warning', () => {
    const delivery = heard([
      text("[Message to agent 'companies' (org 'Busytools') failed to deliver: channel closed]"),
    ]);
    const spawn = heard([text("[Thread 'planner' spawn failed id=w-1: ENOENT]")]);

    const units = fold([delivery, spawn]);
    expect(kinds(units), 'the failure joins the list; the spawn is a notice').toEqual([
      'leaves',
      'notice',
    ]);
    const card = cardsOf(units[0])[0];
    expect(card?.row, 'the delivery keeps the outgoing row, warn-toned').toBe('failed');
    expect(card?.peer).toBe('companies');
    expect(card?.status).toBe('failed');
    expect(card?.body, 'the words carry what went wrong').toContain('channel closed');
    expect(units[1]?.kind === 'notice' ? units[1].notice.severity : null).toBe('warning');
    expect(units[1]?.kind === 'notice' ? units[1].notice.text : '').toContain('ENOENT');
  });

  it('still draws the pre-rename Worker prefix stored transcripts carry', () => {
    // Old transcripts are read as they were written, so the notice must not
    // vanish when the stored prefix is the one the server used before the
    // seat rename.
    const stored = fold([heard([text("[Worker 'planner' spawn failed id=w-1: ENOENT]")])]);
    expect(stored[0]?.kind, 'the stored spawn failure still draws as a notice').toBe('notice');
    expect(stored[0]?.kind === 'notice' ? stored[0].notice.text : '').toContain('ENOENT');
  });

  it('names only the seat being read as this session, and every other row by what it is', () => {
    // **The fold is where this is decided, and the label is half the address.**
    // A thread reading `agents__list` sees its own project's orchestrator, its
    // own row and its siblings - and comparing on org and project alone would
    // call all of them `this session`. Only the seat the page draws names
    // itself; its project's own agent says whose agent it is, another project
    // says that, and a thread carries the phrase of its charter with its own
    // activity.
    const listed = [
      {
        label: 'orchestrator',
        project: 'forge',
        path: '/tmp/forge',
        status: 'running',
        slot: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
      },
      {
        label: 'reviewer',
        project: 'forge',
        charter: 'review the diff',
        status: 'Running',
        activity: 'Idle',
        slot: { org: 'Busytools', project: 'forge', label: 'reviewer' },
      },
      {
        label: 'client-dev',
        project: 'forge',
        charter:
          'Hold the client loop for this stretch of work, from the fold through to the page.\nMore.',
        status: 'Running',
        activity: 'Running',
        slot: { org: 'Busytools', project: 'forge', label: 'client-dev' },
      },
      {
        label: 'orchestrator',
        project: 'companies',
        path: '/tmp/companies',
        status: 'sleeping',
        slot: { org: 'Busytools', project: 'companies', label: 'orchestrator' },
      },
    ];
    const call = said([{ type: 'tool_use', id: 'toolu_list', name: 'agents__list', input: {} }]);
    const answer = heard([
      {
        type: 'tool_result',
        tool_use_id: 'toolu_list',
        content: JSON.stringify(listed),
        is_error: false,
      },
    ]);

    const [group] = fold([call, answer], {
      org: 'Busytools',
      project: 'forge',
      label: 'reviewer',
    });
    const seats = cardsOf(group)[0]?.seats ?? [];

    expect(
      seats.map((seat) => seat.label),
      'every row drew',
    ).toEqual(['orchestrator', 'reviewer', 'client-dev', 'orchestrator']);
    expect(
      seats.map((seat) => seat.what),
      "the reader's own seat alone names itself",
    ).toEqual([
      "the project's own agent",
      'this session',
      'Hold the client loop for this stretch of work, from the fold\u{2026}',
      'another project',
    ]);
    expect(
      seats.map((seat) => seat.liveness),
      'a thread carries its activity, lowercased; an agent carries none',
    ).toEqual(['', 'idle', 'running', '']);

    // **The same four rows read by an ORCHESTRATOR**, which is what pins both
    // halves of the comparison. The reader's label is `orchestrator` here, so
    // a comparison on the label alone would call `companies`' agent the seat
    // being read; and its project's threads share the org and project, so a
    // comparison on those alone would call all three of them that.
    const [asOrchestrator] = fold([call, answer], {
      org: 'Busytools',
      project: 'forge',
      label: 'orchestrator',
    });
    const orchestratorSeats = cardsOf(asOrchestrator)[0]?.seats ?? [];

    expect(
      orchestratorSeats[3]?.what,
      "a row sharing the reader's label but not its project is another project, so the label alone is not the seat",
    ).toBe('another project');
    expect(
      orchestratorSeats.slice(1, 3).map((seat) => seat.what),
      "and the reader's project's threads are not the seat either, so org and project alone are not it",
    ).toEqual([
      'review the diff',
      'Hold the client loop for this stretch of work, from the fold\u{2026}',
    ]);
  });

  it('draws a compact thread row with no phrase when the result carries no charter', () => {
    // The default agents__list row carries no charter, so a thread row from
    // a new call has no phrase to show; its label and activity still say
    // what it is and what it is doing. Older transcripts carry `charter` and
    // keep drawing the phrase in the test above.
    const listed = [
      {
        label: 'orchestrator',
        project: 'forge',
        path: '/tmp/forge',
        status: 'running',
        slot: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
      },
      {
        label: 'reviewer',
        project: 'forge',
        status: 'Running',
        activity: 'Idle',
        slot: { org: 'Busytools', project: 'forge', label: 'reviewer' },
      },
    ];
    const call = said([{ type: 'tool_use', id: 'toolu_list', name: 'agents__list', input: {} }]);
    const answer = heard([
      {
        type: 'tool_result',
        tool_use_id: 'toolu_list',
        content: JSON.stringify(listed),
        is_error: false,
      },
    ]);
    const [group] = fold([call, answer], {
      org: 'Busytools',
      project: 'forge',
      label: 'orchestrator',
    });
    const seats = cardsOf(group)[0]?.seats ?? [];
    expect(seats.map((seat) => seat.label)).toEqual(['orchestrator', 'reviewer']);
    expect(seats[1]?.what, 'a compact row has no charter phrase').toBe('');
    expect(seats[1]?.liveness, 'its activity still draws').toBe('idle');
  });

  it('shows the refusal a failed send came back with, not the message that was sent', () => {
    // The row's words read `failed to deliver: <reason>`, so the reason has to
    // be the refusal: a send that never reached anybody drawn with the sender's
    // own text under it says the message arrived.
    const call = said([
      {
        type: 'tool_use',
        id: 'toolu_x',
        name: 'agents__send_message',
        input: { org: 'Gateway', project: 'companies', message: 'picking it up' },
      },
    ]);
    const refused = heard([
      {
        type: 'tool_result',
        tool_use_id: 'toolu_x',
        content: "no project 'companies' is configured under org 'Gateway'",
        is_error: true,
      },
    ]);

    const [group] = fold([call, refused]);
    const card = cardsOf(group)[0];

    expect(card?.row, 'the send draws its failure row').toBe('failed');
    expect(card?.body, 'with the refusal under it').toContain(
      "no project 'companies' is configured",
    );
    expect(card?.body, 'and not the words that were sent').not.toContain('picking it up');

    // A refusal that carried no words leaves the tail off rather than falling
    // back to the message: the row says `failed to deliver:` and nothing else,
    // where the sender's own text under it would read as the reason.
    const wordless = fold([
      said([
        {
          type: 'tool_use',
          id: 'toolu_y',
          name: 'agents__send_message',
          input: { org: 'Gateway', project: 'companies', message: 'picking it up' },
        },
      ]),
      heard([{ type: 'tool_result', tool_use_id: 'toolu_y', content: '', is_error: true }]),
    ]);
    expect(cardsOf(wordless[0])[0]?.body, 'a wordless refusal adds nothing').toBe('');
  });

  it('reads the reason out of the CLI envelope a wrapped refusal arrives in', () => {
    // **The MCP shape wraps the refusal** in the CLI's own envelope, and with
    // only text pieces read the card drew `failed to deliver:` and nothing
    // else - the reason reached the page nowhere, which is the drop rule 25
    // forbids. The fold reads the envelope off failed results, so the card's
    // body has to read the piece that comes out of it.
    const [group] = fold([
      said([
        {
          type: 'tool_use',
          id: 'toolu_z',
          name: 'agents__send_message',
          input: { org: 'Gateway', project: 'companies', message: 'picking it up' },
        },
      ]),
      heard([
        {
          type: 'tool_result',
          tool_use_id: 'toolu_z',
          content:
            "<tool_use_error>no project 'companies' is configured under org 'Gateway'</tool_use_error>",
          is_error: true,
        },
      ]),
    ]);
    const card = cardsOf(group)[0];

    expect(card?.row, 'the send draws its failure row').toBe('failed');
    expect(card?.body, 'the reason crosses the envelope').toContain(
      "no project 'companies' is configured",
    );
    expect(card?.body, 'and the tags do not').not.toContain('tool_use_error');
  });

  it('keys two failures from one seat apart, which the fold does by frame and block', () => {
    // **Two notices from one seat in a turn are ordinary**: a bucket of parked
    // messages is acked one notice per message, and a resumed transcript
    // replays them. A card that named itself by its sender would give both one
    // key, and Svelte refuses a duplicate key at mount - so the failure card
    // carries no id of its own and the fold names it by where it arrived.
    const failed = (uuid: string, line: string): unknown => heard([text(line)], { uuid });
    const header = "[Message to agent 'companies' (org 'Busytools') failed to deliver: ";

    const [group] = fold([
      failed('u1', `${header}channel closed]`),
      failed('u2', `${header}target session connection lost]`),
    ]);
    const cards = cardsOf(group) ?? [];

    expect(cards.length, 'both notices drew').toBe(2);
    expect(
      cards.map((card) => card.id),
      'each named by the frame it arrived in, not by the seat that sent it',
    ).toEqual(['u1#0', 'u2#0']);
  });

  it('reads a recorded failure header as the same failed row', () => {
    // A transcript recorded before the verbs were folded holds the `Ask …`
    // header; reopening it draws the failure it always drew.
    const recorded = heard([
      text("[Ask id=q-1 to agent 'companies' (org 'Busytools') failed to deliver: channel closed]"),
    ]);

    const [group] = fold([recorded]);
    const card = cardsOf(group)[0];
    expect(card?.row).toBe('failed');
    expect(card?.peer).toBe('companies');
    expect(card?.body).toContain('channel closed');
  });

  it('draws a question the assistant asked, with what was answered', () => {
    const asked = said([
      use('toolu_q', 'AskUserQuestion', {
        questions: [
          {
            question: 'Which colour do you prefer?',
            options: [{ label: 'Red' }, { label: 'Blue' }],
          },
        ],
      }),
    ]);
    const answered = heard([result('toolu_q', 'answered')], {
      tool_use_result: { answers: { 'Which colour do you prefer?': 'Blue' } },
    });

    const units = fold([asked, answered]);
    expect(kinds(units)).toEqual(['question']);
    const [card] = units;
    const pairs = card?.kind === 'question' ? card.asked : [];
    expect(pairs[0]?.question).toBe('Which colour do you prefer?');
    expect(pairs[0]?.picked_labels).toEqual(['Blue']);
  });

  it('reads a joined multi-select answer as its picks, not as typing', () => {
    // The wire joins a multi-select answer into ONE string ("Dev client,
    // App"); tested whole it matched no label, and the card drew the
    // reader's picks as if they had been typed.
    const asked = said([
      use('toolu_q', 'AskUserQuestion', {
        questions: [
          {
            question: 'Which windows?',
            options: [{ label: 'Dev client' }, { label: 'App' }, { label: 'TUI' }],
          },
        ],
      }),
    ]);
    const answered = heard([result('toolu_q', 'answered')], {
      tool_use_result: { answers: { 'Which windows?': 'Dev client, App' } },
    });

    const units = fold([asked, answered]);
    const [card] = units;
    const pairs = card?.kind === 'question' ? card.asked : [];
    expect(pairs[0]?.picked_labels).toEqual(['Dev client', 'App']);
    expect(pairs[0]?.typed_note, 'and nothing was read as typed').toBeNull();
  });

  it('answers with what was typed, not the escape row it was typed through', () => {
    // The bug this pins: the annotation holds the reader's own words, and a
    // selected value that is not one of the question's own labels is the escape
    // row's label - so reading values first drew "you typed: Tell the agent
    // something else" where the words should have been.
    const asked = said([
      use('toolu_q', 'AskUserQuestion', {
        questions: [{ question: 'Which colour?', options: [{ label: 'Red' }, { label: 'Blue' }] }],
      }),
    ]);
    const answered = heard([result('toolu_q', 'answered')], {
      tool_use_result: {
        answers: { 'Which colour?': ['Tell the agent something else'] },
        annotations: { 'Which colour?': { notes: 'a teal, not listed' } },
      },
    });

    const units = fold([asked, answered]);
    const [card] = units;
    const pairs = card?.kind === 'question' ? card.asked : [];
    expect(pairs[0]?.typed_note, 'the escape row landed where the words go').toBe(
      'a teal, not listed',
    );
    expect(pairs[0]?.picked_labels, 'and nothing was picked').toEqual([]);
  });

  it('draws no row at all while the dock holds the question', () => {
    // The dock is the question's row while it waits, so anything drawn here
    // repeats the prompt: the card did, and the call leaf did too. The
    // question becomes a row the moment an answer lands, which the answer's
    // own frame brings.
    const asked = said([
      use('toolu_q', 'AskUserQuestion', {
        questions: [{ question: 'Which colour?', options: [{ label: 'Red' }] }],
      }),
    ]);

    expect(fold([asked]), 'a waiting question draws nothing at all').toEqual([]);
  });

  it("keeps a settled turn's answered question answered", () => {
    // A real settled turn folds with its close flag set - the same flag the
    // unanswered card keys on - so the answers must still win over it.
    const asked = said([
      use('toolu_q', 'AskUserQuestion', {
        questions: [{ question: 'Which colour?', options: [{ label: 'Red' }] }],
      }),
    ]);
    const answered = heard([result('toolu_q', 'answered')], {
      tool_use_result: { answers: { 'Which colour?': 'Red' } },
    });

    const [card] = fold([asked, answered], null, false, true);
    expect(card?.kind, 'a card, not a leaf').toBe('question');
    const pairs = card?.kind === 'question' ? card.asked : [];
    expect(pairs[0]?.state, 'answered wins over the closed turn').toBe('answered');
    expect(pairs[0]?.picked_labels, 'and the pick still draws').toEqual(['Red']);
  });

  it('draws the card for a question the reader dismissed, once its result lands', () => {
    // The pinned capture's own dismissal (`ask_user_question.jsonl`): the
    // result carries the questions and an EMPTY answers map. The dock has
    // nothing left to show, so the card is the question's only row for the
    // rest of the turn.
    const question = {
      question: 'Which colour do you prefer?',
      header: 'Colour',
      multiSelect: false,
      options: [
        { label: 'Red', description: 'Warm, bold, high-energy.' },
        { label: 'Blue', description: 'Cool, calm, classic.' },
        { label: 'Green', description: 'Natural, fresh, balanced.' },
      ],
    };
    const asked = said([use('toolu_q', 'AskUserQuestion', { questions: [question] })]);
    const dismissed = heard([result('toolu_q', 'The user did not answer the questions.')], {
      tool_use_result: { questions: [question], answers: {} },
    });

    const units = fold([asked, dismissed]);
    expect(kinds(units), 'the card, with no call row beside it').toEqual(['question']);
    const card = units[0];
    const pairs = card?.kind === 'question' ? card.asked : [];
    expect(pairs[0]?.question, 'the question it asked').toBe('Which colour do you prefer?');
    expect(pairs[0]?.state, 'marked unanswered').toBe('unanswered');
  });

  it("keeps the call row when the result is an error, so the failure's words draw", () => {
    // An errored result carries no answer record, and its words are the whole
    // reason the row exists: a card would mark it unanswered and drop them.
    const asked = said([
      use('toolu_q', 'AskUserQuestion', {
        questions: [{ question: 'Which colour?', options: [{ label: 'Red' }] }],
      }),
    ]);
    const failed = heard([
      {
        type: 'tool_result',
        tool_use_id: 'toolu_q',
        content: 'the question tool failed',
        is_error: true,
      },
    ]);

    const units = fold([asked, failed]);
    expect(kinds(units), 'the call row draws').toEqual(['leaves']);
    expect(callsOf(units[0])[0]?.leaf.body, "the failure's own words").toContainEqual({
      kind: 'text',
      text: 'the question tool failed',
    });
  });

  it('draws a silent batch where its frame fired, counting it', () => {
    // Issue #3054: every stop drew the same three silent Stop hooks, so one
    // row per batch filled the main view. The batch still draws - as the
    // turn's chip, which counts it and holds it whole (rule 25) - and it stops
    // costing a work row. **Issue #3092: the chip keeps the stop's own place**
    // rather than landing at the fold's end, so the call that arrived after
    // the stop draws below it.
    const units = fold([call('read', 0), stopHook(3), call('read', 1)]);
    const rows = units.flatMap(rowsOf);
    expect(
      rows.map((row) => row.tag),
      'no work row for the silent batch; the chip sits where the stop fired',
    ).toEqual(['call', 'hookfoot', 'call']);
    const foot = rows[1];
    expect(foot?.tag === 'hookfoot' ? foot.actions : null, 'the chip counts every hook').toBe(3);
    expect(
      foot?.tag === 'hookfoot' ? foot.batches.map((batch) => batch.infos.length) : null,
      'and every hook the count names is behind it',
    ).toEqual([3]);
    expect(
      foot?.tag === 'hookfoot' ? foot.batches[0]?.infos : [],
      'with the per-hook rows the disclosure draws',
    ).toEqual([
      { command: 'echo fixture-stop-hook-ok', durationMs: 3 },
      { command: 'echo fixture-stop-hook-1', durationMs: 4 },
      { command: 'echo fixture-stop-hook-2', durationMs: 5 },
    ]);
    expect(fold([stopHook(0)]), 'a frame reporting none draws nothing').toHaveLength(0);
  });

  it('groups every silent batch into one foot chip, in arrival order', () => {
    // One chip however many stops the turn ran, named by the first batch so
    // the row does not move as later ones land.
    const rows = rowsOf(fold([stopHook(1, 'uuid_7'), stopHook(2, 'uuid_8')])[0]);
    expect(rows.map((row) => row.tag)).toEqual(['hookfoot']);
    const foot = rows[0];
    expect(foot?.tag === 'hookfoot' ? foot.key : null).toBe('uuid_7#hookbatch#hookfoot');
    expect(foot?.tag === 'hookfoot' ? foot.actions : null, 'the counts are summed').toBe(3);
    expect(
      foot?.tag === 'hookfoot' ? foot.batches.map((batch) => batch.key) : null,
      'each batch keeps the key of the frame it arrived on',
    ).toEqual(['uuid_7#hookbatch', 'uuid_8#hookbatch']);
  });

  it('keeps a batch that carries anything as its own row, where it fired', () => {
    // The other half of #3054's rule: output, an error, additional context or
    // a prevented continuation is information the reader is owed without
    // opening anything, so that batch keeps the full disclosure row.
    for (const carrying of [
      { hookErrors: ['boom'] },
      { hasOutput: true },
      { hookAdditionalContext: ['read this'] },
      { preventedContinuation: true },
    ]) {
      const rows = rowsOf(
        fold([call('read', 0), stopHook(2, 'uuid_7', carrying), call('read', 1)])[0],
      );
      expect(
        rows.map((row) => row.tag),
        JSON.stringify(carrying),
      ).toEqual(['call', 'hookbatch', 'call']);
    }
  });

  it('carries only the silent batches into the chip when both kinds ran', () => {
    const rows = fold([stopHook(1, 'uuid_7'), stopHook(2, 'uuid_8', { hasOutput: true })]).flatMap(
      rowsOf,
    );
    expect(rows.map((row) => row.tag)).toEqual(['hookfoot', 'hookbatch']);
    expect(
      rows[0]?.tag === 'hookfoot' ? rows[0].batches.map((batch) => batch.key) : null,
      'the carrying batch is its own row, stays out of the chip, and draws after the chip it fired behind',
    ).toEqual(['uuid_7#hookbatch']);
  });

  it('counts a batch that carried no hook rows, behind the foot', () => {
    // A real shape on the wire: `hookCount` above zero with empty
    // `hookInfos`/`hookErrors`, carried by forge's own page fixture
    // (`crates/forge-server/src/transport/wire.rs`, the hook summary row in
    // `every_kind_a_turn_holds_reaches_a_page_stamped`). A fold that gated the
    // chip on its INFOS would drop the batch silently, so the count alone has
    // to draw it.
    const counted: Record<string, unknown> = {
      type: 'system',
      subtype: 'stop_hook_summary',
      hookCount: 1,
      hookInfos: [],
      hookErrors: [],
      hasOutput: false,
      uuid: 'uuid_8',
    };

    const rows = rowsOf(fold([counted])[0]);
    expect(
      rows.map((row) => row.tag),
      'one chip, from the count alone',
    ).toEqual(['hookfoot']);
    expect(rows[0]?.tag === 'hookfoot' ? rows[0].actions : null).toBe(1);
    expect(rows[0]?.tag === 'hookfoot' ? rows[0].batches[0]?.infos : null).toEqual([]);
  });

  it('reads the errors a failed hook summary carries', () => {
    // The captured row from a session transcript, where the ralph-wiggum
    // plugin's directory was gone: one hook, one error. The wire's own keys,
    // with the transcript's bookkeeping (parentUuid, cwd, version and the
    // like) dropped and its `sessionId` spelled `session_id`, the name this
    // feed carries. The errors do not pair with the hook rows in the corpus -
    // most failing rows hold fewer errors than infos - so a fixture built to
    // look paired would hide the fact that decides the shape. The em-dash is
    // the captured string's own, escaped for the source gate.
    const error =
      'Failed to run: Plugin directory does not exist: /Users/you/.claude/plugins/cache/claude-code-plugins/ralph-wiggum/1.0.0 (ralph-wiggum@claude-code-plugins \u{2014} run /plugin to reinstall)';
    const failed: Record<string, unknown> = {
      session_id: '3dc2afa8-fdd1-40ff-bc7d-ffaace19246a',
      type: 'system',
      subtype: 'stop_hook_summary',
      hookCount: 1,
      hookInfos: [{ command: '${CLAUDE_PLUGIN_ROOT}/hooks/stop-hook.sh', durationMs: 0 }],
      hookErrors: [error],
      hookAdditionalContext: [],
      preventedContinuation: false,
      stopReason: '',
      hasOutput: true,
      level: 'suggestion',
      toolUseID: '8bdfbd8a-a578-441d-97ff-4d8a2923e1e7',
      uuid: '225cae5c-f638-4b31-afb2-700b8303dc16',
    };

    const units = fold([failed]);
    const batch = rowsOf(units[0])[0];
    expect(
      batch?.tag === 'hookbatch' ? batch.errors : [],
      'the error the captured row carries, as its own list beside the infos',
    ).toEqual([error]);

    const clean = fold([{ ...failed, hookErrors: [] }]);
    const cleanBatch = rowsOf(clean[0])[0];
    expect(
      cleanBatch?.tag === 'hookbatch' ? cleanBatch.errors : null,
      'and a summary that carries none reads as none',
    ).toEqual([]);
  });

  it('draws no ending row when the page holds the dispatch it names', () => {
    // The maintainer's one-row rule: the sub-agent's own row is the finish row. The
    // ending is what that row already carries, the way a tool_result is what
    // its call's row carries - so it draws nothing of its own. The turn holds
    // the work the completion woke, as a real page's does.
    const dispatched = said([
      use('toolu_task_1', 'Task', { description: 'Review PR', subagent_type: 'Explore' }),
    ]);
    const finished = ending('toolu_task_1', 'Agent "Review PR" finished');
    const worked = said([text('picking the review up')]);
    const finishedTurn = { messages: [finished, worked] };
    const turns = [{ messages: [dispatched] }, finishedTurn];
    expect(
      noticesOf(fold(finishedTurn.messages, null, false, false, pageFactsOf(turns))),
      'the dispatch row is the finish row',
    ).toEqual([]);

    // The control: the same ending with no dispatch on the page still draws,
    // because then the notice is the only row the fact has (rule 25).
    const alone = [finishedTurn];
    expect(noticesOf(fold(finishedTurn.messages, null, false, false, pageFactsOf(alone)))).toEqual([
      'Agent "Review PR" finished',
    ]);
  });

  it('re-folds a turn when the page loses the dispatch its ending names', () => {
    // **The memo compares the dispatch set by value**, and this is the case
    // that needs it: the same ending, the same frames, a page that no longer
    // holds the dispatch it names. Answered from the stale fold, the notice
    // would stay suppressed on a page whose call row is gone - a completion
    // the page never draws, which is rule 25's opposite.
    const dispatched = said([
      use('toolu_task_3', 'Task', { description: 'Review', subagent_type: 'Explore' }),
    ]);
    const finished = ending('toolu_task_3', 'Agent "Review" finished');
    const worked = said([text('picking the review up')]);
    const finishedTurn = { messages: [finished, worked] };
    const withDispatch = pageFactsOf([{ messages: [dispatched] }, finishedTurn]);
    expect(
      noticesOf(turnFold(finishedTurn, null, false, false, withDispatch)),
      'suppressed while the page holds the dispatch',
    ).toEqual([]);

    // The same head frame and the same messages, on a page that lost it.
    const without = { messages: finishedTurn.messages };
    expect(
      noticesOf(turnFold(without, null, false, false, pageFactsOf([without]))),
      'and drawn once the page no longer holds the call',
    ).toEqual(['Agent "Review" finished']);
  });

  it('keeps the ending as a marker when a late page brings the dispatch', () => {
    // **The dispatch set can GROW under a held turn.** An older page landing
    // brings the dispatch a notice was drawn without, and the suppression
    // then takes the only line the turn had - a turn that draws nothing is
    // the list's 24px blank band. The ending stays as that turn's marker.
    const finished = ending('toolu_task_5', 'Agent "Review PR" finished');
    const finishedTurn = { messages: [finished] };
    const alone = [finishedTurn];
    expect(
      noticesOf(fold(finishedTurn.messages, null, false, false, pageFactsOf(alone))),
      'drawn while the page holds no dispatch',
    ).toEqual(['Agent "Review PR" finished']);

    const dispatched = said([
      use('toolu_task_5', 'Task', { description: 'Review PR', subagent_type: 'Explore' }),
    ]);
    const gained = pageFactsOf([{ messages: [dispatched] }, finishedTurn]);
    expect(gained.dispatches.has('toolu_task_5'), 'precondition: the dispatch arrived').toBe(true);
    expect(
      noticesOf(fold(finishedTurn.messages, null, false, false, gained)),
      'and the turn is never left blank',
    ).toEqual(['Agent "Review PR" finished']);
  });

  it('keeps a background command ending, whose call is no dispatch', () => {
    // A backgrounded Bash finishes the same way, but its row is a command's,
    // not an agent's - and the ending carries the exit the command's row does
    // not state, so it keeps its own row.
    const watching = said([
      use('toolu_bash_1', 'Bash', { command: 'watch ci', run_in_background: true }),
    ]);
    const finished = ending('toolu_bash_1', 'Background command "Watch CI" completed (exit 0)');
    const finishedTurn = { messages: [finished] };
    const turns = [{ messages: [watching] }, finishedTurn];
    expect(noticesOf(fold(finishedTurn.messages, null, false, false, pageFactsOf(turns)))).toEqual([
      'Background command "Watch CI" completed (exit 0)',
    ]);
  });

  it('draws no ending row for a queued carrier naming a held dispatch', () => {
    // The other carrier reads the same fields through the same parser, so the
    // one-row rule holds whichever way the CLI delivered the ending.
    const dispatched = said([
      use('toolu_task_2', 'Task', { description: 'Review PR', subagent_type: 'Explore' }),
    ]);
    const finished = heard([
      {
        type: 'queued_command',
        commandMode: 'task-notification',
        prompt:
          '<task-notification>\n<tool-use-id>toolu_task_2</tool-use-id>\n' +
          '<status>completed</status>\n<summary>Agent "Review PR" finished</summary>\n' +
          '</task-notification>',
      },
    ]);
    // The turn holds the work the completion woke, as a real page's does; a
    // turn holding only the ending keeps it as its marker (below).
    const worked = said([text('picking the review up')]);
    const finishedTurn = { messages: [finished, worked] };
    const turns = [{ messages: [dispatched] }, finishedTurn];
    expect(
      noticesOf(fold(finishedTurn.messages, null, false, false, pageFactsOf(turns))),
      'the dispatch row is the finish row here too',
    ).toEqual([]);

    const alone = [finishedTurn];
    expect(noticesOf(fold(finishedTurn.messages, null, false, false, pageFactsOf(alone)))).toEqual([
      'Agent "Review PR" finished',
    ]);
  });

  /**
   * **A sub-agent's ending is its report, and the row keeps it whole.**
   * #3206: the live frame's summary is the sub-agent's final text, so a judge
   * or verifier ending drew 16KB of headings, tables and fences as one plain
   * notice - a wall of raw markdown mid-conversation. The row is one line
   * naming the agent with the report rendered as markdown behind the fold; a
   * one-line ending keeps the plain notice it always was.
   */
  it('folds a completion whose summary is a report into one body-carrying row', () => {
    const units = fold([a_completion('toolu_judge', a_report())], null, false, false);
    const rows = noticeRows(units);

    expect(rows.length, 'one row, not a wall').toBe(1);
    expect(rows[0]?.body, 'the report is the row body, nothing dropped').toBe(a_report());
    // Neither a label nor a held dispatch proves this ending is a sub-agent's,
    // so the fold must not claim one finished: the line is the report's own
    // bounded preview. The card the agents strip reads names the agent at
    // render time, where the record knows it (Notice.svelte).
    expect(rows[0]?.text, 'no unproven claim about an agent').not.toBe('Agent finished');
    expect(rows[0]?.text.length, 'a bounded preview').toBeLessThanOrEqual(401);
    expect(rows[0]?.label, 'and no label is carried').toBeNull();
    expect(rows[0]?.status, 'the status word is carried for the chip').toBe('completed');
    expect(rows[0]?.agent, 'the dispatch id is carried for the card join').toBe('toolu_judge');
    expect(rows[0]?.multiline, 'not the raw pre-line carrier').toBeUndefined();
  });

  it('keeps a one-line completion a plain notice', () => {
    const units = fold(
      [a_completion('toolu_bash', 'Background command "Watch CI" completed (exit 0)')],
      null,
      false,
      false,
    );
    const rows = noticeRows(units);

    expect(rows[0]?.text, 'the line the row always drew').toBe(
      'Background command "Watch CI" completed (exit 0)',
    );
    expect(rows[0]?.body, 'and no body to open').toBeUndefined();
  });

  /**
   * **Only a sub-agent's ending names an agent.** The fold keys the folded
   * shape on the text (a break or past 400 characters), not on the task's
   * kind, so a long background command's summary fell into the agent row and
   * claimed "Agent finished" for a command. The line must be the command's own
   * bounded preview, on either carrier, with the whole summary behind the fold.
   */
  it('folds a long background-command summary without claiming an agent', () => {
    const long = `Background command "${'watch the gate '.repeat(30)}" completed (exit code 0)`;
    expect(long.length, 'precondition: a folded summary').toBeGreaterThan(400);

    const live = noticeRows(fold([a_completion('toolu_bg_long', long)], null, false, false));
    expect(live.length, 'one folded row').toBe(1);
    expect(live[0]?.body, 'the whole summary is the body').toBe(long);
    expect(live[0]?.text, 'not an agent line').not.toBe('Agent finished');
    expect(live[0]?.text, 'the command names itself').toMatch(/^Background command /);
    expect(live[0]?.text.length, 'bounded, with an ellipsis').toBeLessThanOrEqual(401);
    expect(live[0]?.text, 'and marked as cut').toMatch(/\u{2026}$/u);

    const read = noticeRows(
      fold(
        [
          heard([
            text(
              `<task-notification>\n<tool-use-id>toolu_bg_read</tool-use-id>\n` +
                `<status>completed</status>\n<summary>${long}</summary>\n</task-notification>`,
            ),
          ]),
        ],
        null,
        false,
        false,
      ),
    );
    expect(read[0]?.body, 'the read carrier keeps the whole summary too').toBe(long);
    expect(read[0]?.text, 'and claims no agent either').not.toBe('Agent finished');
  });

  /** The envelope the read carrier persists: a short label, the report in `<result>`. */
  const noticeXml = (call: string, result: string, status = 'completed'): string =>
    `<task-notification>\n<tool-use-id>${call}</tool-use-id>\n` +
    `<status>${status}</status>\n<summary>Agent "Judge" finished</summary>\n` +
    `<result>${result}</result>\n</task-notification>`;

  /**
   * **The read path holds the same report, on both carriers and their held
   * dispatch markers.** The transcript persists the ending as a short
   * `<summary>` and the sub-agent's text in `<result>`; a fold reading only the
   * summary dropped the report on every reload, so the live wall and the
   * reloaded drop were two faces of one frame. Both read carriers suppress the
   * ending while the page holds the dispatch and draw it back as the turn's
   * marker when the turn would otherwise be blank; the marker carries the
   * `<result>`, not the short label, or a reloaded blank turn drops the report
   * (rule 25).
   */
  it('folds a completion report across both carriers and their held-dispatch markers', () => {
    const report = a_report();
    const onRead = (xml: string): unknown => heard([text(xml)]);
    const onQueued = (xml: string): unknown =>
      heard([
        {
          type: 'queued_command',
          commandMode: 'task-notification',
          prompt: xml,
        },
      ]);
    const carriers = [
      {
        name: 'reads a completion report from the transcript result',
        frame: onRead,
        call: 'toolu_judge_2',
        reportMessage: 'the report rides the transcript carrier too',
        lineMessage: 'the row line is the generated label',
        labelMessage: 'and the label is carried',
        agent: 'toolu_judge_2',
      },
      {
        name: 'folds a completion report on the queued carrier as well',
        frame: onQueued,
        call: 'toolu_judge_3',
        reportMessage: 'the same report, on the carrier a page read hoists to',
        lineMessage: 'the row line is the generated label here too',
        labelMessage: 'and the label is carried',
        agent: null,
      },
    ];
    for (const { name, frame, call, reportMessage, lineMessage, labelMessage, agent } of carriers) {
      const rows = noticeRows(fold([frame(noticeXml(call, report))], null, false, false));
      expect(rows.length, `${name}: one row`).toBe(1);
      expect(rows[0]?.body, `${name}: ${reportMessage}`).toBe(report);
      expect(rows[0]?.text, `${name}: ${lineMessage}`).toBe('Agent "Judge" finished');
      expect(rows[0]?.label, `${name}: ${labelMessage}`).toBe('Agent "Judge" finished');
      if (agent !== null) {
        expect(rows[0]?.agent, `${name}: with the dispatch id for the card join`).toBe(agent);
      }
    }
    const markers = [
      {
        name: 'folds the read carrier marker a held dispatch leaves',
        call: 'toolu_task_10',
        frame: onRead,
        reportMessage: 'and the marker keeps the report',
        labelMessage: 'with the transcript label the marker would drop',
      },
      {
        name: 'folds the queued carrier marker a held dispatch leaves',
        call: 'toolu_task_11',
        frame: onQueued,
        reportMessage: 'and the marker keeps the report here too',
        labelMessage: 'with its label as well',
      },
    ];
    for (const { name, call, frame, reportMessage, labelMessage } of markers) {
      const dispatched = said([use(call, 'Task', { description: 'Judge' })]);
      const finishedTurn = {
        messages: [frame(noticeXml(call, report))],
      };
      const turns = [{ messages: [dispatched] }, finishedTurn];
      const rows = noticeRows(fold(finishedTurn.messages, null, false, false, pageFactsOf(turns)));
      expect(rows.length, `${name}: the turn keeps its marker`).toBe(1);
      expect(rows[0]?.body, `${name}: ${reportMessage}`).toBe(report);
      expect(rows[0]?.label, `${name}: ${labelMessage}`).toBe('Agent "Judge" finished');
    }
  });

  /**
   * **A report that quotes the envelope's own closing tag stays whole.** The
   * `<result>` field closes on the LAST closing tag, not the first one the
   * report happens to mention.
   */
  it('keeps a report that quotes the closing result tag whole', () => {
    const quoted = `${a_report()}\n\nThe envelope's field closes at \`</result>\` and the rest stays.`;
    const finished = heard([text(noticeXml('toolu_quote', quoted))]);
    const rows = noticeRows(fold([finished], null, false, false));

    expect(rows[0]?.body, 'the quoted tag did not truncate the field').toBe(quoted);
  });

  /** A body by length alone: the bound is exact, so both its edges are pinned. */
  it('folds a single line past 400 characters and keeps 400 plain', () => {
    const under = 'x'.repeat(400);
    const over = 'x'.repeat(401);
    const plain = noticeRows(fold([a_completion('toolu_400', under)], null, false, false));
    expect(plain[0]?.body, '400 characters is a line').toBeUndefined();
    const folded = noticeRows(fold([a_completion('toolu_401', over)], null, false, false));
    expect(folded[0]?.body, '401 is a body').toBe(over);
  });

  /**
   * **The level follows the ending's status, on every carrier.** The live
   * frame, the transcript's `<status>`, the queued carrier and a blank turn's
   * marker all read the same word the same way.
   */
  it('draws each ending status under its own level, on every carrier', () => {
    const live = (status: string): string =>
      noticeRows(fold([a_completion(`toolu_${status}`, a_report(), status)], null, false, false))[0]
        ?.severity ?? '';
    expect(live('failed'), 'a failure is an error').toBe('error');
    expect(live('killed'), 'a kill is an error').toBe('error');
    expect(live('error'), 'the error word is an error').toBe('error');
    expect(live('stopped'), 'a stop is a warning').toBe('warning');
    expect(live('completed'), 'a clean ending is information').toBe('info');

    // The transcript carrier reads the same `<status>` field.
    const read = (status: string): string =>
      noticeRows(
        fold(
          [heard([text(noticeXml(`toolu_read_${status}`, a_report(), status))])],
          null,
          false,
          false,
        ),
      )[0]?.severity ?? '';
    expect(read('failed'), 'the transcript failure is an error').toBe('error');
    expect(read('stopped'), 'and its stop a warning').toBe('warning');

    // The queued carrier reads it too.
    const queued = noticeRows(
      fold(
        [
          heard([
            {
              type: 'queued_command',
              commandMode: 'task-notification',
              prompt: noticeXml('toolu_queued_fail', a_report(), 'failed'),
            },
          ]),
        ],
        null,
        false,
        false,
      ),
    )[0]?.severity;
    expect(queued, 'the queued carrier maps the level').toBe('error');

    // And a blank turn's marker, rebuilt from the suppressed ending.
    const dispatched = said([use('toolu_marker_fail', 'Task', { description: 'Judge' })]);
    const finishedTurn = {
      messages: [heard([text(noticeXml('toolu_marker_fail', a_report(), 'failed'))])],
    };
    const turns = [{ messages: [dispatched] }, finishedTurn];
    const marker = noticeRows(
      fold(finishedTurn.messages, null, false, false, pageFactsOf(turns)),
    )[0];
    expect(marker?.severity, 'the marker keeps the failure level').toBe('error');
    expect(marker?.label, 'and its label').toBe('Agent "Judge" finished');
  });

  /**
   * **A held dispatch's own call note is one line.** The live frame's summary
   * is the report, and the call row's tail drew it as a pre-wrap wall when a
   * dispatch and its ending shared a turn; the transcript's twin is the short
   * label. Both are bounded to their leading words now, and the report itself
   * keeps its own folded row.
   */
  it("bounds a held dispatch ending's call note to one line", () => {
    const dispatched = said([use('toolu_task_12', 'Task', { description: 'Judge' })]);
    // The launch carries `is_backgrounded`; the ending alone does not, and a
    // call without the launch is not a backgrounded row.
    const started: Record<string, unknown> = {
      type: 'system',
      subtype: 'task_started',
      tool_use_id: 'toolu_task_12',
      task_id: 't12',
      is_backgrounded: true,
      uuid: 'ts-12',
    };
    const finished = a_completion('toolu_task_12', a_report());
    const turn = { messages: [dispatched, started, finished] };
    const units = fold(turn.messages, null, false, false, pageFactsOf([turn]));
    const held = callsOf(units[0]).find((row) => row.leaf.id === 'toolu_task_12');

    expect(held, 'the dispatch call row drew').toBeDefined();
    const note = held?.leaf.note?.text ?? '';
    expect(note, 'the note says something').not.toBe('');
    expect(note, 'with no line break').not.toContain('\n');
    expect(note.length, 'and one line of words').toBeLessThanOrEqual(200);
    expect(noticeRows(units), 'the held ending draws no notice beside it').toEqual([]);
  });

  /**
   * **The marker a held dispatch leaves folds too.** When the page holds the
   * dispatch, its row is the finish row and the ending draws nothing beside
   * it - unless the turn would otherwise be blank, where the ending comes
   * back as the turn's marker. That marker carried the same pages-long
   * summary, so it is the same folded row, never the wall again.
   */
  it('folds the marker a held dispatch leaves in a turn of its own', () => {
    const dispatched = said([
      use('toolu_task_9', 'Task', { description: 'Judge', subagent_type: 'Explore' }),
    ]);
    const finishedTurn = { messages: [a_completion('toolu_task_9', a_report())] };
    const turns = [{ messages: [dispatched] }, finishedTurn];
    const rows = noticeRows(fold(finishedTurn.messages, null, false, false, pageFactsOf(turns)));

    expect(rows.length, 'the turn keeps its marker').toBe(1);
    expect(rows[0]?.body, 'and the marker is the folded report').toBe(a_report());
    // The dispatch proves an agent finished, but neither a label nor a card
    // names it: this is the only place the fold's own bare-fallback wording
    // is produced and asserted - the Notice suites feed the literal rather
    // than derive it.
    expect(rows[0]?.text, 'the bare agent line').toBe('Agent finished');
  });

  it("draws a hook's own row, carrying what the frames that reported it sent", () => {
    const units = fold(hookFrames());

    expect(kinds(units), 'one row for the run, rather than one for each frame').toEqual(['leaves']);
    const run = runOf(units);
    expect(run?.name, 'the hook the CLI matched, under its own name').toBe('SessionStart:startup');
    expect(run?.body, 'with the output it settled on').toBe('<redacted-hook-body>');
    // The response SUPERSEDES what the progress frames had printed rather than
    // being appended to it: the frames' output is cumulative, so a fold that
    // joined them would draw the same lines twice.
    expect(run?.body, 'and not the interim output the response repeats').not.toContain(
      'capture-line-2',
    );
    expect(run?.event, 'and the event said once, not twice').toBeNull();
  });

  it('draws a hook that has not settled as running, and settles that same row', () => {
    const frames = hookFrames();
    const running = fold(frames.slice(0, 3));

    expect(kinds(running), 'the row is drawn while the hook still runs').toEqual(['leaves']);
    expect(runOf(running)?.body, 'with the output it has printed so far').toContain(
      'capture-line-2',
    );
    expect(runOf(running)?.settled, 'and stays unsettled until its response lands').toBe(false);

    const settled = fold(frames);
    expect(settled, 'the response settles that row rather than opening a second').toHaveLength(1);
    expect(runOf(settled)?.settled, 'which is what the response marks').toBe(true);
  });

  it('marks a hook that exited non-zero', () => {
    const [started, , , response] = hookFrames();
    const failed = fold([
      started,
      { ...(response as Record<string, unknown>), exit_code: 2, outcome: 'error' },
    ]);

    expect(runOf(failed)?.failed, 'the mark a failure the CLI reported draws').toBe(true);
    // The control the mark needs: the same frames without the failure draw a
    // line, so a fold that marked every hook would not read as one that marks
    // the failed ones.
    expect(
      runOf(fold(hookFrames()))?.failed,
      'and a hook that exited clean stays a line rather than a failure',
    ).toBe(false);
  });

  it('marks a cancelled run failed, which reports no exit code at all', () => {
    // A timed-out hook never finishes, so it exits nowhere: the outcome is the
    // only carrier that says it did not succeed, and a rule reading only the
    // exit code drew it as a clean line.
    const [started] = hookFrames();
    const run = started as { hook_id: string };
    const cancelled = fold([
      started,
      {
        type: 'system',
        subtype: 'hook_response',
        hook_id: run.hook_id,
        hook_name: 'SessionStart:startup',
        hook_event: 'SessionStart',
        outcome: 'cancelled',
        uuid: 'u-cancelled',
      },
    ]);
    expect(runOf(cancelled)?.failed, 'the outcome marks the run').toBe(true);

    // The control: the same frame with the success outcome and no code is not
    // a failure, so a fold that marked every codeless run would show.
    const clean = fold([
      started,
      {
        type: 'system',
        subtype: 'hook_response',
        hook_id: run.hook_id,
        hook_name: 'SessionStart:startup',
        hook_event: 'SessionStart',
        outcome: 'success',
        uuid: 'u-clean',
      },
    ]);
    expect(runOf(clean)?.failed, 'a codeless success stays a line').toBe(false);
  });

  it('draws a live run whose only words are on stderr', () => {
    // The live frame carries the raw streams beside the combined output, and
    // a hook that failed to start prints on stderr alone.
    const [started] = hookFrames();
    const run = started as { hook_id: string };
    const failed = fold([
      started,
      {
        type: 'system',
        subtype: 'hook_response',
        hook_id: run.hook_id,
        hook_name: 'SessionStart:startup',
        hook_event: 'SessionStart',
        stdout: '',
        stderr: 'Failed with non-blocking status code',
        outcome: 'error',
        uuid: 'u-live-stderr',
      },
    ]);
    expect(runOf(failed)?.body).toBe('Failed with non-blocking status code');
  });

  it('says which event a hook ran for when its name does not already say it', () => {
    // Every captured run names its hook `<Event>:<matcher>`, so the event rides
    // the line inside the name. This is the guard for a name that carries none:
    // a row that could not say what kind of hook ran would be drawing less than
    // the frame sent.
    const [started] = hookFrames();
    const renamed = fold([{ ...(started as Record<string, unknown>), hook_name: 'notify.sh' }]);

    expect(runOf(renamed)?.name, 'the name the frame sent').toBe('notify.sh');
    expect(runOf(renamed)?.event, 'and the event beside it').toBe('SessionStart');
  });

  it("draws a session start's hooks as one row, opened onto the hooks it carried", () => {
    // Eleven rows at the head of a fresh session, several of them empty, is
    // what a reader met before this fold (the maintainer, 2026-10-24); the run is one
    // firing of the event, so it draws as one row carrying every hook.
    const units = fold(startupFrames(11));

    expect(kinds(units), 'one stretch, as before').toEqual(['leaves']);
    const rows = rowsOf(units[0]);
    expect(
      rows.map((row) => row.tag),
      'one row for the whole start rather than one per hook',
    ).toEqual(['hookgroup']);

    const group = rows[0];
    if (group?.tag !== 'hookgroup') throw new Error('the start drew no group row');
    expect(group.event, 'the event the row is named for').toBe('SessionStart');
    expect(
      group.runs.map((run) => run.run.name),
      'every hook the start carried stays reachable inside the row',
    ).toEqual(Array.from({ length: 11 }, () => 'SessionStart:startup'));
    expect(
      group.runs.filter((run) => run.run.body !== null && run.run.body !== ''),
      'with the output the hooks sent',
    ).toHaveLength(2);
  });

  it('keeps a hook outside a session start on its own row', () => {
    // The control the grouping needs: a PostToolUse hook is one run of its own,
    // not something a later start absorbs or a group collects.
    const [started, response] = hookFrames();
    const editRun = { hook_name: 'PostToolUse:Edit', hook_event: 'PostToolUse' };
    const units = fold([
      { ...(started as Record<string, unknown>), ...editRun },
      { ...(response as Record<string, unknown>), ...editRun },
    ]);

    expect(
      rowsOf(units[0]).map((row) => row.tag),
      'a run of its own',
    ).toEqual(['hook']);
  });

  it('opens a second row for a second start', () => {
    // A resumed session fires the event again, and the two firings are two
    // rows: one row per start, not one row for every start the page holds.
    const first = startupFrames(2);
    const second = startupFrames(2).map((frame) => {
      const held = frame as Record<string, unknown>;
      return {
        ...held,
        hook_id: `again-${String(held['hook_id'])}`,
        uuid: `again-${String(held['uuid'])}`,
      };
    });
    const units = fold([...first, call('read', 0), ...second]);

    expect(
      rowsOf(units[0]).map((row) => row.tag),
      'a group either side of the call that separated the two starts',
    ).toEqual(['hookgroup', 'call', 'hookgroup']);
  });

  it('settles each call with the result that answers it', () => {
    const units = fold([
      call('read', 0),
      heard([result('toolu_read_0', 'output')]),
      call('read', 1),
      heard([{ type: 'tool_result', tool_use_id: 'toolu_read_1', content: 'no', is_error: true }]),
    ]);

    const calls = callsOf(units[0]).map((call) => call.leaf);
    expect(calls.map((leaf) => leaf.status)).toEqual(['completed', 'failed']);
  });

  it('draws a prompt that landed mid-turn as a turn of the reader', () => {
    // What the transcript read hoists out of an `attachment` row
    // (`{"type":"attachment","attachment":{"type":"queued_command","prompt":…,
    // "commandMode":"prompt"}}`): the shape a mid-turn prompt reaches this
    // page as, since the CLI never echoes one on stream-json.
    const queued = heard([
      {
        type: 'queued_command',
        prompt:
          'The orchestrator charter.md, does it get included as part of the Rust binary itself?',
        commandMode: 'prompt',
      },
    ]);

    const units = fold([queued]);
    expect(kinds(units)).toEqual(['user']);
    expect(units[0]?.kind === 'user' ? units[0].text : '').toBe(
      'The orchestrator charter.md, does it get included as part of the Rust binary itself?',
    );

    // A prompt that carried attachments beside its words draws its words, and
    // the image and document as the attachment rows a typed turn draws.
    const multi = fold([
      heard([
        {
          type: 'queued_command',
          commandMode: 'prompt',
          prompt: [
            { type: 'text', text: 'What is wrong with this layout?' },
            { type: 'image', source: { media_type: 'image/png' } },
            { type: 'document', source: { media_type: 'application/pdf' } },
          ],
        },
      ]),
    ]);
    expect(multi[0]?.kind === 'user' ? multi[0].text : '').toBe('What is wrong with this layout?');
    expect(multi[0]?.kind === 'user' ? multi[0].files : []).toEqual([
      { kind: 'image', mime: 'image/png', bytes: null, data: null },
      { kind: 'document', mime: 'application/pdf', bytes: null, data: null },
    ]);
  });

  it('draws an image-only queued prompt as its attachment row, with no words', () => {
    // The empty-text branch: nothing was typed beside the file, so the row is
    // the attachment alone. The payload is what states the size.
    const only = fold([
      heard([
        {
          type: 'queued_command',
          commandMode: 'prompt',
          prompt: [
            {
              type: 'image',
              source: { type: 'base64', media_type: 'image/png', data: 'AAAA' },
            },
          ],
        },
      ]),
    ]);

    expect(only[0]?.kind).toBe('user');
    expect(only[0]?.kind === 'user' ? only[0].text : 'x').toBe('');
    expect(
      only[0]?.kind === 'user' ? only[0].files : [],
      'four base64 characters carry three bytes',
    ).toEqual([{ kind: 'image', mime: 'image/png', bytes: 3, data: 'AAAA' }]);
  });

  it('draws a queued peer envelope as the peer card it is', () => {
    // 4,345 of this machine's queued prompts open with the envelope's own
    // bracket: a queued prompt is often somebody else's words arriving, and
    // drawn as the reader's own turn it is an accent bubble attributed to
    // them. The header is the producer's, from `forge-workspace`'s `peers.rs`.
    const queued = heard([
      {
        type: 'queued_command',
        commandMode: 'prompt',
        prompt:
          "[Message id=t-a399a7fb from agent 'orchestrator' (org 'Personal')]\n\nProceed with the shape as described.",
      },
    ]);

    const units = fold([queued]);
    expect(kinds(units), 'not a turn of the reader').toEqual(['leaves']);
    const first = units[0];
    expect(cardsOf(first)[0]?.peer).toBe('orchestrator');
  });

  it('draws the completion notice the harness sends, in the queued carrier too', () => {
    // The harness's background-completion report is not something a person
    // said, and it wakes a turn on its own - so with a summary it draws as an
    // info line of its own (the same line the text envelope draws, #1680),
    // never as the reader's turn and never as nothing: a turn woken by one
    // must not read as prompted by nothing. The view this client replaced
    // dropped the kind outright; the client's own standard governs (rule 24's
    // freeze clause).
    // **Two signals, each pinned alone**: across this machine's transcripts
    // (13,366 queued blocks at the last count), 3,872 carry the mode, 3,872
    // open with the tag, and none disagrees - so a row carrying both could
    // not tell a two-signal guard from a one-signal one.
    const envelope =
      '<task-notification>\n<task-id>t1</task-id>\n<status>completed</status>\n' +
      '<summary>Background command "Run both gates" completed (exit code 0)</summary>\n</task-notification>';
    const byTag = heard([{ type: 'queued_command', commandMode: 'prompt', prompt: envelope }]);
    // The mode case carries NO tag, or it would pin the tag's clause twice
    // and leave the mode's own unpinned.
    const byMode = heard([
      {
        type: 'queued_command',
        commandMode: 'task-notification',
        prompt:
          'A command ended.\n<summary>Background command "Run both gates" completed (exit code 0)</summary>',
      },
    ]);

    const tagUnits = fold([byTag]);
    expect(kinds(tagUnits), 'the tag alone draws the line').toEqual(['notice']);
    const [tagRow] = tagUnits;
    expect(tagRow?.kind === 'notice' ? tagRow.notice.severity : '', 'informational').toBe('info');
    expect(tagRow?.kind === 'notice' ? tagRow.notice.text : '', 'the summary it carries').toBe(
      'Background command "Run both gates" completed (exit code 0)',
    );

    const modeUnits = fold([byMode]);
    expect(kinds(modeUnits), 'and so does the mode alone, tag or no tag').toEqual(['notice']);
    const [modeRow] = modeUnits;
    expect(modeRow?.kind === 'notice' ? modeRow.notice.severity : '', 'informational').toBe('info');
    expect(modeRow?.kind === 'notice' ? modeRow.notice.text : '', 'the same summary').toBe(
      'Background command "Run both gates" completed (exit code 0)',
    );

    // No summary in the envelope: it draws as itself, the same rule-25
    // default the text carrier keeps rather than a silent drop.
    const bare = heard([
      { type: 'queued_command', commandMode: 'task-notification', prompt: 'Task bj5g0t2kq done' },
    ]);
    expect(kinds(fold([bare])), 'a summary-less completion is not claimed').toEqual(['user']);

    // An EMPTY summary is absent too, the text carrier's own reading - a
    // present-but-empty tag must not draw a blank line.
    const empty = heard([
      {
        type: 'queued_command',
        commandMode: 'task-notification',
        prompt:
          '<task-notification>\n<task-id>t2</task-id>\n<status>completed</status>\n<summary></summary>\n</task-notification>',
      },
    ]);
    expect(kinds(fold([empty])), 'an empty summary is not a line').toEqual(['user']);
  });

  it('reads the image in a tool result the way the wire nests it', () => {
    // A result whose content is one image block, the shape this machine's own
    // transcripts carry: both the mime and the bytes sit under `source`, so
    // read off the block itself a tool's image draws with no mime at all.
    const drew = said([use('toolu_img', 'Read', { file_path: 'shot.png' })]);
    const answered = heard([
      {
        type: 'tool_result',
        tool_use_id: 'toolu_img',
        content: [
          { type: 'image', source: { type: 'base64', media_type: 'image/png', data: 'AAAA' } },
        ],
      },
    ]);

    const [group] = fold([drew, answered]);
    const leaf = callsOf(group)[0]?.leaf;
    expect(leaf?.body, 'the image, under the name the wire gives it').toEqual([
      { kind: 'image', mime: 'image/png', uri: null },
    ]);
  });

  it('gives an attachment to the first turn of the frame, and not to both', () => {
    // The wire puts the file between two turns of words, and the file belongs
    // to the turn the frame opened: a second turn carrying it again draws the
    // same attachment twice under one message.
    const twice = heard([
      { type: 'text', text: 'first' },
      { type: 'image', source: { type: 'base64', media_type: 'image/png', data: 'AAAA' } },
      { type: 'text', text: 'second' },
    ]);

    const units = fold([twice]);
    expect(kinds(units)).toEqual(['user', 'user']);
    expect(
      units[0]?.kind === 'user' ? units[0].files.length : 0,
      'the turn the file came with carries it',
    ).toBe(1);
    expect(units[1]?.kind === 'user' ? units[1].files : [], 'and the next one does not').toEqual(
      [],
    );
  });

  it('states no size for an attachment the wire gave as a url', () => {
    // A source the wire sends as a link carries no payload, so there is no
    // size to state - and the row draws the name it has rather than a dash.
    const linked = fold([
      heard([
        {
          type: 'image',
          source: { type: 'url', media_type: 'image/png', url: 'https://example.test/a.png' },
        },
      ]),
    ]);

    expect(linked[0]?.kind === 'user' ? linked[0].files : []).toEqual([
      { kind: 'image', mime: 'image/png', bytes: null, data: null },
    ]);
  });

  it('states the size a read turn measured for an attachment', () => {
    // A turn read off the transcript carries no payload - the page draws no
    // bytes - and the read path records the size it measured instead, under
    // forge's own name. The row a read turn draws states the size the live
    // one does.
    const read = fold([
      heard([
        {
          type: 'image',
          source: { type: 'base64', media_type: 'image/png' },
          forge_bytes: 180207,
        },
      ]),
    ]);

    expect(
      read[0]?.kind === 'user' ? read[0].files : [],
      'the row states the size the read path measured for it',
    ).toEqual([{ kind: 'image', mime: 'image/png', bytes: 180207, data: null }]);
  });

  it('draws what a user turn attached', () => {
    // A user turn's attachment as the wire sends it (a one-pixel PNG with the
    // turn's words): it has no inbound route, so this is the shape it reaches
    // the page as.
    const attached = heard([
      { type: 'text', text: 'Reply with the single word DONE.' },
      {
        type: 'image',
        source: {
          type: 'base64',
          media_type: 'image/png',
          data: 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=',
        },
      },
    ]);

    const [unit] = fold([attached]);
    expect(unit?.kind).toBe('user');
    expect(unit?.kind === 'user' ? unit.text : '').toBe('Reply with the single word DONE.');
    expect(unit?.kind === 'user' ? unit.files : []).toEqual([
      // 92 characters of base64 carry 68 bytes, and the row says the bytes.
      {
        kind: 'image',
        mime: 'image/png',
        bytes: 68,
        data: 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=',
      },
    ]);

    // A document, with no words beside it: the same arm, and a turn of the
    // reader's own rather than a row dropped. **Its payload is not kept**: a
    // document's row draws its name, and nothing opens onto its bytes - so
    // even a block that carried one leaves `data` null. The fixture carries a
    // placeholder (`<redacted>`) where the payload was, so `bytes: 7` below is
    // that placeholder's computed length, not a real document size.
    const pdf = fold([
      heard([
        {
          type: 'document',
          source: { type: 'base64', media_type: 'application/pdf', data: '<redacted>' },
        },
      ]),
    ]);
    expect(kinds(pdf), 'a document with no words is a turn of its own').toEqual(['user']);
    expect(
      pdf[0]?.kind === 'user' ? pdf[0].files : [],
      'a document keeps its name and drops its payload',
    ).toEqual([{ kind: 'document', mime: 'application/pdf', bytes: 7, data: null }]);
  });

  it('draws the fatal error the CLI sends, and finalizes the call it left open', () => {
    // No baseline at 2.1.280 carries a `{"type":"error"}` frame, so the shape
    // here is the one the decoder's own dispatch and `forge-sdk`'s decode test
    // both carry - `{"type":"error","error":<string>}` - and the string is the
    // representative one the mockup draws, not a capture. Only the words
    // inside it are unverified.
    const running = said([
      { type: 'tool_use', id: 'toolu_01GhIjKl', name: 'Bash', input: { command: 'git pull' } },
    ]);
    const fatal = {
      type: 'error',
      error: 'socket connection closed unexpectedly while reading stream-json',
    };

    const [group, notice] = fold([running, fatal]);
    const call = callsOf(group)[0]?.leaf;
    expect(call?.status, 'the turn is over, so the call it held is not still out').toBe('failed');
    expect(notice?.kind === 'notice' ? notice.notice.severity : null).toBe('error');
    expect(notice?.kind === 'notice' ? notice.notice.text : '').toBe(
      'socket connection closed unexpectedly while reading stream-json',
    );

    // The guard drops both of these, and each for its own reason: one carries a
    // blank string and one carries no string at all. Both are still the end of
    // the turn, so the call draws failed either way.
    for (const [said, why] of [
      [{ type: 'error', error: '   ' }, 'a blank string'],
      [{ type: 'error', error: null }, 'a value that is not a string'],
    ] as const) {
      const units = fold([running, said]);
      expect(kinds(units), `no notice for ${why}`).toEqual(['leaves']);
      const held = callsOf(units[0])[0]?.leaf;
      expect(held?.status, `and the turn still ended: ${why}`).toBe('failed');
    }

    // A dispatched agent's failure is not this turn's: its frames are the
    // SUBAGENTS surface's, and the drawing loop skips them, so a pre-pass that
    // read one would finalize a call the page never drew a row for.
    const child = { ...fatal, parent_tool_use_id: 'toolu_dispatch' };
    const units = fold([running, child]);
    const held = callsOf(units[0])[0]?.leaf;
    expect(held?.status, 'a sub-agent failing says nothing about this turn').toBe('pending');
    expect(kinds(units), 'and draws no failure line here').toEqual(['leaves']);
  });

  it('sweeps only the calls that were open when the turn failed', () => {
    // The live path accumulates every frame since the last page into ONE turn,
    // so a sweep that took the whole turn would mark calls the CLI opened
    // AFTERWARDS as failed while they are still running: interrupt a turn,
    // prompt again, and the new turn's first call draws red until its own
    // result lands.
    const before = said([
      { type: 'tool_use', id: 'toolu_before', name: 'Bash', input: { command: 'just check' } },
    ]);
    const ended = { type: 'result', is_error: true, subtype: 'error_during_execution' };
    const after = said([
      { type: 'tool_use', id: 'toolu_after', name: 'Read', input: { file_path: 'a.rs' } },
    ]);

    const units = fold([before, ended, after]);
    const calls = units.flatMap((unit) => callsOf(unit)).map((call) => call.leaf);

    expect(calls.map((leaf) => leaf.id)).toEqual(['toolu_before', 'toolu_after']);
    expect(calls[0]?.status, 'the call the turn ended on is abandoned').toBe('failed');
    expect(calls[1]?.status, 'and the one it started afterwards is still out').toBe('pending');
  });

  /**
   * #1836: a restart kills the CLI mid-call, the resumed history keeps the
   * call's `tool_use` with no result and no failing frame, and a fold that
   * reads only boundaries leaves the row spinning forever. The view this
   * client replaced settled exactly these failed on its resume, and the
   * caller's `ended` says the same: this turn's history is closed, so its
   * unanswered call is never coming back.
   */
  it('settles the call a closed turn never answered, backgrounded or not', () => {
    const load = said([use('tu_never', 'Skill', { skill: 'slow-skill' })]);

    const [live] = fold([load]);
    expect(
      callsOf(live).map((call) => call.leaf.status),
      'a turn still being written waits for the answer',
    ).toEqual(['pending']);

    const [settled] = fold([load], null, false, true);
    expect(
      callsOf(settled).map((call) => call.leaf.status),
      'the turn ended without an answer: the call draws failed, not spinning',
    ).toEqual(['failed']);

    // A backgrounded call whose launch never landed is the same spinner one
    // call type over: the view this client replaced cleared its background
    // roster before the resume's sweep, so an input-keyed exemption would
    // leave it standing.
    const launched = said([
      {
        type: 'tool_use',
        id: 'tu_bg',
        name: 'Bash',
        input: { command: 'sleep 30', run_in_background: true },
      },
    ]);
    const [bg] = fold([launched], null, false, true);
    expect(
      callsOf(bg).map((call) => call.leaf.status),
      'a launch with no task frames fails with the turn',
    ).toEqual(['failed']);

    // What DOES hold one open is the task's own fact: a start the wire
    // carried exempts the call, input or no input.
    const started = {
      type: 'system',
      subtype: 'task_started',
      task_id: 'bj5g0t2kq',
      tool_use_id: 'tu_bg',
      is_backgrounded: true,
    };
    const [held] = fold([launched, started], null, false, true);
    expect(
      callsOf(held).map((call) => call.leaf.status),
      'a live task holds its call open past the turn',
    ).toEqual(['in_progress']);
  });

  /**
   * The FRAME-BUILT carrier is the other half of the settle: frames arrive on
   * a live page, whose `live` stays true for good there (#1486), so `ended`
   * never fires for it - the RESULT frame inside the fold is what closes the
   * turn, and a call the frames never answered before it settles failed.
   */
  it('settles an unanswered call when the fold own frames carried the end', () => {
    const load = said([use('tu_frame', 'Skill', { skill: 'slow-skill' })]);
    const ended = { type: 'result', is_error: false, subtype: 'success' };

    const [framed] = fold([load, ended], null, true, false);
    expect(
      callsOf(framed).map((call) => call.leaf.status),
      'the result frame closed the turn: the call before it draws failed',
    ).toEqual(['failed']);

    const [open] = fold([load], null, true, false);
    expect(
      callsOf(open).map((call) => call.leaf.status),
      'and with no end in the frames it still waits',
    ).toEqual(['pending']);
  });

  it('sweeps the calls of every failure in the turn, not only the first', () => {
    // Two failing turns in one fold - which the live path reaches when no page
    // lands between them - settle BOTH turns' calls. First-wins sweeps the
    // first and leaves the second's calls pending, so the roll-up says work is
    // still going, which is the complaint #1323 is filed about, drawn again.
    const first = said([
      { type: 'tool_use', id: 'toolu_a', name: 'Bash', input: { command: 'just check' } },
    ]);
    const failed = { type: 'result', is_error: true, subtype: 'error_during_execution' };
    const second = said([
      { type: 'tool_use', id: 'toolu_b', name: 'Bash', input: { command: 'just check' } },
    ]);

    const units = fold([first, failed, second, failed]);
    const calls = units.flatMap((unit) => callsOf(unit)).map((call) => call.leaf);

    expect(
      calls.map((leaf) => leaf.status),
      'both turns abandoned their calls',
    ).toEqual(['failed', 'failed']);
  });

  it('says a failed turn failed, and finalizes the call it left open', () => {
    // The result frame carries every field the turn's verdict rides on - its
    // subtype, `is_error`, its clock, its `terminal_reason` and its errors -
    // and a usage block with figures this row has to draw. Its prompt carries
    // no tool call either: the calls here are what an interrupt catches, which
    // is the shape an interrupt shows.
    //
    // **And an answered call rides beside the open one**, because that is the
    // ordinary interrupt: a turn that finished three calls and was killed in
    // the fourth. A fold that failed every call in a failed turn would paint
    // all four red, and only this second call can tell it from the right one.
    const answered = said([
      { type: 'tool_use', id: 'toolu_01AbCdEf', name: 'Read', input: { file_path: 'a.rs' } },
    ]);
    const itsResult = heard([
      { type: 'tool_result', tool_use_id: 'toolu_01AbCdEf', content: 'ok', is_error: false },
    ]);
    const running = said([
      { type: 'tool_use', id: 'toolu_01GhIjKl', name: 'Bash', input: { command: 'just check' } },
    ]);
    const interrupted = heard([text('[Request interrupted by user]')]);
    const ended = {
      type: 'result',
      is_error: true,
      subtype: 'error_during_execution',
      errors: ['[ede_diagnostic] result_type=user last_content_type=n/a stop_reason=null'],
      terminal_reason: 'aborted_streaming',
      duration_ms: 801,
      duration_api_ms: 0,
      usage: { input_tokens: 4200, output_tokens: 1100 },
    };

    const units = fold([answered, itsResult, running, interrupted, ended]);
    const [group, , report, notice] = units;
    const calls = callsOf(group).map((call) => call.leaf);
    expect(
      calls.map((leaf) => leaf.status),
      'only the call left open failed',
    ).toEqual(['completed', 'failed']);
    expect(report?.kind, 'the report row still reports what the turn spent').toBe('report');
    expect(report?.kind === 'report' ? report.info.failed : null, 'and marks it failed').toBe(true);
    expect(notice?.kind === 'notice' ? notice.notice.severity : null).toBe('error');
    // **The diagnostic joins to one line** (Ved, 2026-12-04): the head and
    // the error with a separator between them, its interior whitespace
    // collapsed, so the notice's one-line title carries no newline.
    expect(notice?.kind === 'notice' ? notice.notice.text : '').toBe(
      'Turn failed: error_during_execution \u{b7} aborted_streaming - ' +
        '[ede_diagnostic] result_type=user last_content_type=n/a stop_reason=null',
    );
  });

  /**
   * **The live task line is trimmed inside itself** (the maintainer,
   * 2026-12-04): the live path draws `taskLine`'s note into a pre-wrap body
   * while the read carrier's own fields trim, so an untrimmed summary drew
   * edge newlines on one path and none on the other. A summary of whitespace
   * alone is no note at all.
   */
  it('trims the live task line inside itself', () => {
    expect(taskLine('\nBackground command "Watch" completed\n', 'stopped')?.text).toBe(
      'Background command "Watch" completed \u{b7} stopped',
    );
    expect(taskLine('\n A background command completed \n', null)?.text).toBe(
      'A background command completed',
    );
    expect(taskLine(' \n ', 'completed')).toBeNull();
  });

  /**
   * **One tone rule, and one bound.** Red and amber are the readings the
   * ending row's glyph shares; a clean completion is green on this tail only
   * (the ending reads it as the info circle). The tail's cut is
   * `previewText`'s - it marks the cut and never lets a long report draw as
   * one unbounded line.
   */
  it('bounds a long task note, with the red and amber the ending shares', () => {
    expect(taskLine('done', 'completed')?.tone, 'clean is green').toBe('sum');
    expect(taskLine('stop', 'stopped')?.tone, 'a stop is amber').toBe('warn');
    expect(taskLine('bad', 'failed')?.tone, 'a failure is red').toBe('fail');
    expect(taskLine('odd', 'mystery')?.tone, 'an unknown word has no tone').toBeNull();
    // The tail is plain text: its inline marks are taken off, the words stay.
    expect(taskLine('**Verdict:** `x`', 'completed')?.text).toBe('Verdict: x \u{b7} completed');

    const long = `${'word '.repeat(60)}tail`;
    const note = taskLine(long, 'completed')?.text ?? '';
    expect(note, 'the cut is marked').toContain('\u{2026}');
    expect(note, 'and the words stop at the bound').not.toContain('tail');
    expect(note.length, 'on one line').toBeLessThanOrEqual(200);
  });

  /**
   * **The fatal error's string is one line** (the maintainer, 2026-12-04): a
   * provider body serialised into the frame's `error` may carry newlines, and
   * the notice title draws one line - the whitespace runs collapse and the
   * edges trim before the push, so no empty line box rides the row. The
   * guards alone resolve identically under the old expression on a one-line
   * fixture, which is why this one carries the newlines the collapse is for.
   */
  it('collapses a fatal error string to one line', () => {
    const fatal = { type: 'error', uuid: 'e1', error: '\nline one\n  line two  \n' };
    const [, notice] = fold([said([text('A turn.')]), fatal]);
    expect(notice?.kind === 'notice' ? notice.notice.text : '', 'one line, edges trimmed').toBe(
      'line one line two',
    );
  });

  /**
   * **An empty head with errors is not a dangling separator** (the
   * maintainer, 2026-12-04): the parts filter empty before the join, so
   * 'Turn failed. - boom' reads 'Turn failed: boom', and the default head
   * stands only when nothing at all is left. **A whitespace-only head is no
   * head**: `part !== ''` passed '   ' through and drew 'Turn failed:' with
   * five spaces before the dash, where `trim()` filters it.
   */
  it('joins a failure with no head and no dangling separator', () => {
    const ended = (uuid: string, errors?: string[]): unknown => ({
      type: 'result',
      uuid,
      is_error: true,
      ...(errors === undefined ? {} : { errors }),
      duration_ms: 1,
      duration_api_ms: 1,
      usage: {},
    });
    const [, , withError] = fold([said([text('A turn.')]), ended('r1', ['boom'])]);
    expect(withError?.kind === 'notice' ? withError.notice.text : '').toBe('Turn failed: boom');
    const [, , bare] = fold([said([text('A turn.')]), ended('r2')]);
    expect(bare?.kind === 'notice' ? bare.notice.text : '', 'the default head alone').toBe(
      'Turn failed.',
    );
    const spaced = {
      type: 'result',
      uuid: 'r3',
      is_error: true,
      subtype: '   ',
      errors: ['boom'],
      duration_ms: 1,
      duration_api_ms: 1,
      usage: {},
    };
    const [, , withSpaced] = fold([said([text('A turn.')]), spaced]);
    expect(
      withSpaced?.kind === 'notice' ? withSpaced.notice.text : '',
      'a whitespace-only head draws no separator',
    ).toBe('Turn failed: boom');
  });

  it('draws a turn that hit its cap without repeating the reason it gives', () => {
    // exit_plan_mode.jsonl's own ending: the subtype already says `max_turns`.
    const capped = {
      type: 'result',
      is_error: true,
      subtype: 'error_max_turns',
      errors: ['Reached maximum number of turns (3)'],
      terminal_reason: 'max_turns',
      duration_ms: 1_084_000,
    };

    const [, report, notice] = fold([said([text('Nine calls in, the cap lands.')]), capped]);
    expect(report?.kind).toBe('report');
    expect(notice?.kind === 'notice' ? notice.notice.text : '').toBe(
      'Turn failed: error_max_turns - Reached maximum number of turns (3)',
    );
  });

  it('ends a backgrounded call on the update alone, on the call it belongs to', () => {
    // **The update alone ends the call.** On the wire a `task_notification`
    // shares its `task_id` with the `task_updated` before it and carries the
    // `tool_use_id` named by the earlier `task_started`, so a fold that
    // resolved endings only from the notification would pass the
    // notification-only tests here - and a task ending on a bare update would
    // draw as running forever. The update carries only `task_id`, so it
    // resolves the call through the owner that `task_started` recorded for it.
    const launch = said([
      {
        type: 'tool_use',
        id: 'toolu_01Bg',
        name: 'Bash',
        input: { command: 'sleep 30', run_in_background: true },
      },
    ]);
    const started = {
      type: 'system',
      subtype: 'task_started',
      task_id: 'bj5g0t2kq',
      tool_use_id: 'toolu_01Bg',
      is_backgrounded: true,
    };
    const ended = {
      type: 'system',
      subtype: 'task_updated',
      task_id: 'bj5g0t2kq',
      patch: { status: 'completed' },
    };

    const [group] = fold([launch, started, ended]);
    const calls = callsOf(group).map((call) => call.leaf);
    expect(calls, 'one call, patched rather than joined by a second row').toHaveLength(1);
    expect(calls[0]?.id, 'and the call the launch opened').toBe('toolu_01Bg');
    expect(calls[0]?.status, 'the update alone is the ending').toBe('completed');

    // A word the page does not know leaves the call where it was rather than
    // guessing: `completed` is the guess that would look right and be wrong.
    const odd = fold([
      launch,
      started,
      { type: 'system', subtype: 'task_updated', task_id: 'bj5g0t2kq', patch: { status: '?' } },
    ]);
    const held = callsOf(odd[0]).map((call) => call.leaf);
    expect(held[0]?.status, 'an unknown word changes nothing').toBe('in_progress');

    // And an update whose own `task_started` was never seen is dropped rather
    // than guessed at: `task_updated` names only the task, so the wrong call
    // would be worse than none - which is the call the view this client
    // replaced made on the same frame. The control rides beside it: the same
    // frames WITH the start do end the call, so a fold that dropped every
    // update could not pass.
    const orphan = fold([
      launch,
      {
        type: 'system',
        subtype: 'task_updated',
        task_id: 'bj5g0t2kq',
        patch: { status: 'killed' },
      },
    ]);
    const alone = callsOf(orphan[0]).map((call) => call.leaf);
    expect(alone[0]?.status, 'an unplaced update leaves the call where it was').toBe('pending');
  });

  it('ends a backgrounded call from the notice a transcript carries instead', () => {
    // **The page read's only ending.** A transcript holds no task frames at
    // all - zero across every one on this machine - and persists the ending as
    // a `<task-notification>` text block instead, so a page that read only the
    // frames would draw the call as finished at launch every time it re-reads.
    // The block's own fields are the frame's: id, status and summary.
    const launch = said([
      {
        type: 'tool_use',
        id: 'toolu_01ED98Nzdco6KEJMBXvs1EKN',
        name: 'Bash',
        input: { command: 'sleep 30', run_in_background: true },
      },
    ]);
    const notice = heard([
      {
        type: 'queued_command',
        commandMode: 'task-notification',
        prompt:
          '<task-notification>\n<task-id>banr9rj33</task-id>\n' +
          '<tool-use-id>toolu_01ED98Nzdco6KEJMBXvs1EKN</tool-use-id>\n' +
          '<status>stopped</status>\n<summary>Watch the docs workflow run</summary>\n</task-notification>',
      },
    ]);

    const [group] = fold([launch, notice]);
    const calls = callsOf(group).map((call) => call.leaf);
    expect(calls[0]?.status, 'a stopped task draws as the kill it is').toBe('killed');
    // **A stop is amber, not red**, the same level its ending row takes; the
    // tail and the row read one rule.
    expect(calls[0]?.note, 'and carries what the notice said').toEqual({
      text: 'Watch the docs workflow run \u{b7} stopped',
      tone: 'warn',
    });

    // The tone follows the same word the status does: an unknown one gets no
    // tone at all, because red is a claim and so is green.
    const unknown = fold([
      launch,
      heard([
        {
          type: 'queued_command',
          commandMode: 'task-notification',
          prompt:
            '<task-notification>\n<tool-use-id>toolu_01ED98Nzdco6KEJMBXvs1EKN</tool-use-id>\n' +
            '<status>halfway</status>\n<summary>Watch the docs workflow run</summary>\n</task-notification>',
        },
      ]),
    ]);
    const odd = callsOf(unknown[0]).map((call) => call.leaf);
    expect(odd[0]?.note?.tone, 'a word it does not know is not a failure').toBeNull();
  });

  it('draws a task ending once, though a page carries it twice', () => {
    // **The page's own two carriers of one ending.** A turn a page serves adds
    // a forged copy of the ending to the turn holding the call it ends, so a
    // fold that reads one turn at a time still sees the call finish; the copy
    // carries no id, because the CLI's row owns one. Drawn too, one ending is
    // two rows - and every later page repeating the turn appends the forged
    // copy again (#2496).
    const launch = said([
      { type: 'tool_use', id: 'toolu_01TMh27', name: 'Agent', input: { description: 'Review' } },
    ]);
    const envelope =
      '<task-notification>\n<tool-use-id>toolu_01TMh27</tool-use-id>\n<status>completed</status>\n' +
      '<summary>Agent "Review" finished</summary>\n</task-notification>';
    const forged = {
      type: 'user',
      message: {
        role: 'user',
        content: [{ type: 'queued_command', commandMode: 'task-notification', prompt: envelope }],
      },
    };
    const carrier = heard([
      {
        type: 'queued_command',
        commandMode: 'task-notification',
        prompt: envelope,
        source_uuid: 'source-1',
      },
    ]);

    const page = fold([launch, forged, carrier]);
    expect(
      kinds(page).filter((kind) => kind === 'notice'),
      'the one ending draws one row',
    ).toEqual(['notice']);
    const calls = callsOf(page[0]).map((call) => call.leaf);
    expect(calls[0]?.status, 'and the forged copy still ends the call it belongs to').toBe(
      'completed',
    );

    // The control: the CLI's own row, the copy with an id, draws the line.
    expect(kinds(fold([carrier])), 'the row the CLI wrote draws').toEqual(['notice']);

    // No summary parsed: the forged copy still draws nothing, of ANY shape,
    // and the CLI's row keeps the rule-25 raw row beside it.
    const bare =
      '<task-notification>\n<tool-use-id>toolu_01TMh27</tool-use-id>\n<status>completed</status>\n' +
      '</task-notification>';
    const bareForged = {
      type: 'user',
      message: {
        role: 'user',
        content: [{ type: 'queued_command', commandMode: 'task-notification', prompt: bare }],
      },
    };
    const bareCarrier = heard([
      {
        type: 'queued_command',
        commandMode: 'task-notification',
        prompt: bare,
        source_uuid: 'source-2',
      },
    ]);
    expect(
      kinds(fold([launch, bareForged, bareCarrier])).filter((kind) => kind !== 'leaves'),
      'the summary-less ending draws once',
    ).toEqual(['user']);
  });

  it('draws no ending line for a failed ending that its call row already says', () => {
    // The read carriers keep the live arm's claim (#3088): a failed foreground
    // call's summary is still the call's own description, so a reload holding
    // the call row must not draw the title again. Both carriers of the
    // envelope answer the same way.
    const launch = said([
      use('toolu_fail1', 'Bash', {
        command: 'release.sh --dry-run',
        description: 'Preview the release without publishing',
      }),
    ]);
    const summary = 'Preview the release without publishing';
    const carried = heard([
      {
        type: 'queued_command',
        commandMode: 'task-notification',
        prompt:
          '<task-notification>\n<tool-use-id>toolu_fail1</tool-use-id>\n' +
          `<status>failed</status>\n<summary>${summary}</summary>\n</task-notification>`,
        source_uuid: 'source-1',
      },
    ]);
    expect(
      noticesOf(fold([launch, ending('toolu_fail1', summary, 'failed')])),
      'the text carrier draws no line the call row already carries',
    ).toEqual([]);
    expect(
      noticesOf(fold([launch, carried])),
      'and the queued carrier answers the same way',
    ).toEqual([]);
    expect(
      noticesOf(fold([launch, ending('toolu_fail1', summary, 'completed')])),
      'the same words under a completed ending draw no line either',
    ).toEqual([]);

    // The control: the failure's reason is words the row does not say.
    const reason = `Background command "${summary}" failed with exit code 1`;
    expect(
      noticesOf(fold([launch, ending('toolu_fail1', reason, 'failed')])),
      'the reason still draws',
    ).toEqual([reason]);
  });

  it('keeps the status a notice with no word for it does not state', () => {
    // The other arm of the same rule, and the only shape that reaches it: a
    // notice carrying a call id and no `<status>`. Every status-less notice on
    // this machine lacks the id and is dropped before here, so this is what
    // keeps the arm reachable - and what it must not do is walk the call back
    // to running, which the task frames have already said ended.
    const launch = said([
      {
        type: 'tool_use',
        id: 'toolu_01St',
        name: 'Bash',
        input: { command: 'sleep 30', run_in_background: true },
      },
    ]);
    const started = {
      type: 'system',
      subtype: 'task_started',
      task_id: 'bj5g0t2kq',
      tool_use_id: 'toolu_01St',
      is_backgrounded: true,
    };
    const killed = {
      type: 'system',
      subtype: 'task_updated',
      task_id: 'bj5g0t2kq',
      patch: { status: 'killed' },
    };
    const wordless = heard([
      {
        type: 'queued_command',
        commandMode: 'task-notification',
        prompt:
          '<task-notification>\n<tool-use-id>toolu_01St</tool-use-id>\n' +
          '<summary>Run slow counting loop</summary>\n</task-notification>',
      },
    ]);

    const units = fold([launch, started, killed, wordless]);
    const calls = units.flatMap((unit) => callsOf(unit)).map((call) => call.leaf);

    expect(calls[0]?.status, 'the notice keeps the status the frames set').toBe('killed');
  });

  it('draws a nudge as a work row live and reloaded alike', () => {
    // The chase's own words, under the id the machinery minted for them: the
    // live dispatch carries it as the frame's `uuid`, and the page's copy
    // carries it as the queued block's `source_uuid` - one prompt, so one row
    // by the same recognizer either way.
    const words = 'task board: thread w-1 holds no row - feed it or despawn it.';
    const id = 'forge_nudge_7_1a2b3c4d';

    const live = fold([heard([text(words)], { uuid: id })]);
    expect(kinds(live), "a nudge is work, not the reader's own turn").toEqual(['leaves']);
    expect(nudgesOf(live[0]).map((row) => row.text)).toEqual([words]);

    const reloaded = fold([
      heard([{ type: 'queued_command', commandMode: 'prompt', prompt: words, source_uuid: id }], {
        uuid: 'c9351772-2ce7-4c28-88e1-6fcad33c0905',
      }),
    ]);
    expect(
      nudgesOf(reloaded[0]).map((row) => row.text),
      'the reloaded row draws like the live one',
    ).toEqual(nudgesOf(live[0]).map((row) => row.text));

    // **One transform per row.** The live arm strips escapes, and the read
    // arm runs the same one: a producer that starts stamping a sequence onto
    // the machinery's words must not split the two carriers into two
    // drawings.
    const escaped = '\u{1b}[2Ktask board: thread w-1 holds no row - feed it or despawn it.';
    const escapedLive = fold([heard([text(escaped)], { uuid: id })]);
    const escapedRead = fold([
      heard([{ type: 'queued_command', commandMode: 'prompt', prompt: escaped, source_uuid: id }], {
        uuid: 'c9351772-2ce7-4c28-88e1-6fcad33c0905',
      }),
    ]);
    expect(
      nudgesOf(escapedLive[0]).map((row) => row.text),
      'the live arm strips',
    ).toEqual([words]);
    expect(
      nudgesOf(escapedRead[0]).map((row) => row.text),
      'and the read arm strips',
    ).toEqual([words]);

    // The reader's own send keeps its row: the id's prefix is what tells the
    // two apart, so a plain prompt id is still the reader's words.
    const typed = fold([heard([text(words)], { uuid: 'forge_prompt_8_5e6f7a8b' })]);
    expect(kinds(typed), "a typed prompt is still the reader's row").toEqual(['user']);
  });

  /**
   * **The handoff's procedure is the turn's opening row, not a nudge.**
   * Forge mints its prompt under the machinery's prefix with a segment of its
   * own, so it is still nobody's typed words - and it draws as the procedure,
   * carrying the whole text the handing-over session was given.
   */
  it('draws the handoff procedure as its own row, live and reloaded alike', () => {
    const ordinary = 'task board: thread w-1 holds no row - feed it or despawn it.';
    const procedure = 'A handoff is starting for this session: run the skill, then exit.';
    const id = 'forge_nudge_handoff_4_1a2b3c4d';

    const live = fold([heard([text(procedure)], { uuid: id })]);
    expect(kinds(live), "the procedure is work, not the reader's own turn").toEqual(['leaves']);
    expect(
      proceduresOf(live[0]).map((row) => row.text),
      'the whole procedure is kept',
    ).toEqual([procedure]);
    expect(nudgesOf(live[0]), 'and it is not an ordinary nudge').toEqual([]);

    const reloaded = fold([
      heard(
        [{ type: 'queued_command', commandMode: 'prompt', prompt: procedure, source_uuid: id }],
        { uuid: 'c9351772-2ce7-4c28-88e1-6fcad33c0905' },
      ),
    ]);
    expect(
      proceduresOf(reloaded[0]).map((row) => row.text),
      'the read draws it the same',
    ).toEqual([procedure]);

    const nudge = fold([heard([text(ordinary)], { uuid: 'forge_nudge_7_1a2b3c4d' })]);
    expect(
      nudgesOf(nudge[0]).map((row) => row.text),
      'a plain nudge keeps its own row',
    ).toEqual([ordinary]);
    expect(proceduresOf(nudge[0]), 'and is not the procedure').toEqual([]);
  });

  it('opens the successor brief and leaves the judgment prompt folded', () => {
    // **The brief is the successor's first row and the only carrier of the
    // handoff**; it opens on arrival rather than asking the reader to unfold
    // the one row the new chat exists to show. The judgment prompt in the
    // session handing over stays folded like any other procedure.
    const brief = 'HANDOFF - a -> b\n\nPART 1: GROUND TRUTH\nseat: TestOrg/send-row/orchestrator';
    const live = fold([heard([text(brief)], { uuid: 'forge_nudge_5_1a2b3c4d' })]);
    expect(
      proceduresOf(live[0]).map((row) => row.open),
      'the brief opens itself',
    ).toEqual([true]);

    const judgment = 'A handoff is starting for this session: run the skill.';
    const before = fold([heard([text(judgment)], { uuid: 'forge_nudge_handoff_7_feedface' })]);
    expect(proceduresOf(before[0])[0]?.open, 'the judgment prompt stays folded').not.toBe(true);
  });

  it('draws the handoff brief by the queued carrier as it does by the text one', () => {
    // **Both carriers draw the brief as the handoff procedure.** A brief the
    // CLI recorded as a queued attachment while a turn ran (or one written
    // under the machinery's short prefix before the procedure's own) is the
    // same opening row as the live text frame: the procedure, printed open.
    // The reader guard holds on both - a prompt the reader typed carries a
    // forge_prompt_ or plain id and stays their own row (the text side of the
    // guard is pinned in the seam test below). The ordinary nudge's queued
    // carrier is pinned in the seam test above.
    const brief = 'HANDOFF - old -> new\n\nPART 1: GROUND TRUTH\nseat: x';
    const judgment = 'A handoff is starting for this session: run the handoff skill.';

    const queued = (prompt: string, sourceUuid: string): Unit[] =>
      fold([
        heard(
          [{ type: 'queued_command', commandMode: 'prompt', prompt, source_uuid: sourceUuid }],
          {
            uuid: 'c9351772-2ce7-4c28-88e1-6fcad33c0905',
          },
        ),
      ]);

    const current = queued(brief, 'forge_nudge_handoff_4_1a2b3c4d');
    expect(kinds(current), "the queued brief is work, not the reader's own turn").toEqual([
      'leaves',
    ]);
    expect(
      proceduresOf(current[0]).map((row) => row.text),
      'and draws as the handoff procedure',
    ).toEqual([brief]);
    expect(
      proceduresOf(current[0]).map((row) => row.open),
      'the current-id queued brief prints open',
    ).toEqual([true]);
    expect(
      nudgesOf(current[0]),
      'the current-id queued brief never draws an ordinary nudge row',
    ).toEqual([]);

    const legacy = queued(brief, 'forge_nudge_510_05f79150');
    expect(kinds(legacy), 'the legacy id brief is work too').toEqual(['leaves']);
    expect(
      proceduresOf(legacy[0]).map((row) => row.text),
      'and draws the whole brief as the procedure',
    ).toEqual([brief]);
    expect(
      proceduresOf(legacy[0]).map((row) => row.open),
      'the legacy-id queued brief prints open',
    ).toEqual([true]);
    expect(
      nudgesOf(legacy[0]),
      'the legacy-id queued brief never draws an ordinary nudge row',
    ).toEqual([]);

    const live = fold([heard([text(brief)], { uuid: 'forge_nudge_handoff_4_1a2b3c4d' })]);
    expect(
      proceduresOf(live[0]).map((row) => row.open),
      'the text carrier opens the same brief',
    ).toEqual([true]);

    const typed = queued(brief, 'forge_prompt_13_99aa88bb');
    expect(kinds(typed), "a reader's queued prompt keeps their own row").toEqual(['user']);
    expect(proceduresOf(typed[0]), 'and draws no procedure').toEqual([]);

    const folded = queued(judgment, 'forge_nudge_handoff_7_feedface');
    expect(
      proceduresOf(folded[0]).map((row) => row.text),
      'the queued judgment prompt is the procedure',
    ).toEqual([judgment]);
    expect(proceduresOf(folded[0])[0]?.open, 'and stays folded').not.toBe(true);

    // **The queued arm classifies on the stripped words.** A producer that
    // stamps a sequence onto the brief's words must still draw the procedure,
    // open, under no nudge row - the transform runs before the classifier,
    // not only on the text it draws.
    const escaped = queued(
      '\u{1b}[2KHANDOFF - old -> new\n\nPART 1: GROUND TRUTH\nseat: x',
      'forge_nudge_510_05f79150',
    );
    expect(kinds(escaped), 'the escaped queued brief is work').toEqual(['leaves']);
    expect(
      proceduresOf(escaped[0]).map((row) => row.text),
      'the queued arm draws the stripped brief as the procedure',
    ).toEqual([brief]);
    expect(
      proceduresOf(escaped[0]).map((row) => row.open),
      'and prints it open',
    ).toEqual([true]);
    expect(nudgesOf(escaped[0]), 'with no nudge row').toEqual([]);
  });

  it('draws no line for a task the wire did not say outlives its turn', () => {
    // A foreground call's own result is already on the row, and a dispatched
    // agent's report is the row's own body: the harness's summary under either
    // one repeats what the row already says - the subagent's report twice, and
    // a foreground command's own title. Both shapes come from the wire.
    const launch = said([
      {
        type: 'tool_use',
        id: 'toolu_01Fg',
        name: 'Bash',
        input: { command: 'sleep 1 && echo fg' },
      },
    ]);
    const started = {
      type: 'system',
      subtype: 'task_started',
      task_id: 'bf0y4w5hl',
      tool_use_id: 'toolu_01Fg',
      is_backgrounded: false,
    };
    const notified = {
      type: 'system',
      subtype: 'task_notification',
      task_id: 'bf0y4w5hl',
      tool_use_id: 'toolu_01Fg',
      status: 'completed',
      summary: 'Sleep 65 seconds then echo a marker',
    };

    const units = fold([launch, started, notified]);
    const calls = units.flatMap((unit) => callsOf(unit)).map((call) => call.leaf);

    // The absent field is its own case, and the corpus carries it: a
    // `local_workflow` task's `task_started` names no `is_backgrounded` at all,
    // and its notification carries a summary - read as anything but "not said
    // to be backgrounded", that workflow draws the duplicate line the case
    // above exists to remove.
    const unstated = fold([launch, { ...started, is_backgrounded: undefined }, notified]);
    const silent = unstated.flatMap((unit) => callsOf(unit)).map((call) => call.leaf);
    expect(silent[0]?.note, 'a task that does not say is not treated as backgrounded').toBeNull();

    expect(calls[0]?.status, 'the ending still settles the call').toBe('completed');
    expect(calls[0]?.note, 'and the row is not given a line it already says').toBeNull();
  });

  it('keeps two tasks in flight apart whatever order their endings arrive in', () => {
    // A backgrounded bash while a backgrounded agent runs is ordinary, and the
    // endings arrive in the order the tasks finish rather than the order they
    // started. The map from a task to its call is what keeps each ending with
    // its own row; a fold keyed on the call that started last hands every
    // ending to that one.
    const first = said([
      {
        type: 'tool_use',
        id: 'toolu_01',
        name: 'Bash',
        input: { command: 'sleep 30', run_in_background: true },
      },
    ]);
    const second = said([
      {
        type: 'tool_use',
        id: 'toolu_02',
        name: 'Bash',
        input: { command: 'sleep 60', run_in_background: true },
      },
    ]);
    const started = (task: string, call: string): unknown => ({
      type: 'system',
      subtype: 'task_started',
      task_id: task,
      tool_use_id: call,
      is_backgrounded: true,
    });
    const killedSecond = {
      type: 'system',
      subtype: 'task_updated',
      task_id: 'task-b',
      patch: { status: 'killed' },
    };
    const finishedFirst = {
      type: 'system',
      subtype: 'task_notification',
      task_id: 'task-a',
      tool_use_id: 'toolu_01',
      status: 'completed',
      summary: 'the first one finished',
    };

    const units = fold([
      first,
      started('task-a', 'toolu_01'),
      second,
      started('task-b', 'toolu_02'),
      killedSecond,
      finishedFirst,
    ]);
    const calls = units.flatMap((unit) => callsOf(unit)).map((call) => call.leaf);
    expect(calls.map((leaf) => [leaf.id, leaf.status])).toEqual([
      ['toolu_01', 'completed'],
      ['toolu_02', 'killed'],
    ]);

    // An update naming a task this turn never saw started is dropped even with
    // a live sibling beside it: the wrong call would be worse than none.
    const orphan = fold([
      first,
      started('task-a', 'toolu_01'),
      second,
      started('task-b', 'toolu_02'),
      {
        type: 'system',
        subtype: 'task_updated',
        task_id: 'task-gone',
        patch: { status: 'killed' },
      },
    ]);
    const held = orphan.flatMap((unit) => callsOf(unit)).map((call) => call.leaf);
    expect(
      held.map((leaf) => leaf.status),
      'both are still out',
    ).toEqual(['in_progress', 'in_progress']);
  });

  it('keeps a finished call finished when a later update is unreadable', () => {
    // The regression the `null` return from `taskStatus` exists to prevent: an
    // update whose status word this page does not know must leave the call
    // where it was, and walking a completed call back to running is the guess
    // that would look most right.
    const launch = said([
      {
        type: 'tool_use',
        id: 'toolu_01Bg',
        name: 'Bash',
        input: { command: 'sleep 30', run_in_background: true },
      },
    ]);
    const started = {
      type: 'system',
      subtype: 'task_started',
      task_id: 'bj5g0t2kq',
      tool_use_id: 'toolu_01Bg',
      is_backgrounded: true,
    };
    const finished = {
      type: 'system',
      subtype: 'task_updated',
      task_id: 'bj5g0t2kq',
      patch: { status: 'completed' },
    };
    const unreadable = {
      type: 'system',
      subtype: 'task_updated',
      task_id: 'bj5g0t2kq',
      patch: { status: 'half-done' },
    };

    const units = fold([launch, started, finished, unreadable]);
    const calls = units.flatMap((unit) => callsOf(unit)).map((call) => call.leaf);

    expect(calls[0]?.status, 'the call stays where the readable frame put it').toBe('completed');
  });

  it('leaves a backgrounded call running after the result that started it', () => {
    // The launch and its result as the wire has them. The result is a clean
    // one that says the command STARTED, so a fold with no task frames draws a
    // running command as a finished one.
    const launch = said([
      {
        type: 'tool_use',
        id: 'toolu_012ygCheCDa6s8YmU5JxxVp2',
        name: 'Bash',
        input: {
          command: 'sleep 1 && echo forge-bash-bg-ok',
          description: 'Echo test string after brief sleep',
          run_in_background: true,
        },
      },
    ]);
    const started = {
      type: 'system',
      subtype: 'task_started',
      task_id: 'bj5g0t2kq',
      tool_use_id: 'toolu_012ygCheCDa6s8YmU5JxxVp2',
      description: 'Echo test string after brief sleep',
      is_backgrounded: true,
      task_type: 'local_bash',
      uuid: '30b960f6-c50d-4594-bd15-2fddf70ee88e',
    };
    const launched = heard([
      {
        type: 'tool_result',
        tool_use_id: 'toolu_012ygCheCDa6s8YmU5JxxVp2',
        content: 'Command running in background with ID: bj5g0t2kq.',
        is_error: false,
      },
    ]);

    const [group] = fold([launch, launched, started]);
    const call = callsOf(group)[0]?.leaf;
    expect(call?.status, 'the launch result is not the end of a backgrounded call').toBe(
      'in_progress',
    );
  });

  it('settles a backgrounded call on the frame that ends it, with what that frame said', () => {
    const launch = said([
      {
        type: 'tool_use',
        id: 'toolu_012ygCheCDa6s8YmU5JxxVp2',
        name: 'Bash',
        input: { command: 'sleep 1 && echo forge-bash-bg-ok', run_in_background: true },
      },
    ]);
    const launched = heard([
      {
        type: 'tool_result',
        tool_use_id: 'toolu_012ygCheCDa6s8YmU5JxxVp2',
        content: 'Command running in background with ID: bj5g0t2kq.',
      },
    ]);
    const started = {
      type: 'system',
      subtype: 'task_started',
      task_id: 'bj5g0t2kq',
      tool_use_id: 'toolu_012ygCheCDa6s8YmU5JxxVp2',
      // The capture's own field, and the one that makes the note worth a line.
      is_backgrounded: true,
    };
    const ended = {
      type: 'system',
      subtype: 'task_updated',
      task_id: 'bj5g0t2kq',
      patch: { status: 'completed', end_time: 1790162965845 },
    };
    const notified = {
      type: 'system',
      subtype: 'task_notification',
      task_id: 'bj5g0t2kq',
      tool_use_id: 'toolu_012ygCheCDa6s8YmU5JxxVp2',
      status: 'completed',
      summary: 'Background command "Echo test string after brief sleep" completed (exit code 0)',
    };

    const first = fold([launch, launched, started, ended, notified]);
    const done = callsOf(first[0])[0]?.leaf;
    expect(done?.status).toBe('completed');
    expect(done?.note, 'the harness sentence, drawn as it wrote it').toEqual({
      text: 'Background command "Echo test string after brief sleep" completed (exit code 0)',
      tone: 'sum',
    });

    // The killed end, as stop_task.jsonl carries it: the patch says `killed`,
    // the notification says `stopped`, and a summary that says neither is the
    // one the status word is drawn beside.
    const killed = {
      type: 'system',
      subtype: 'task_updated',
      task_id: 'bj5g0t2kq',
      patch: { status: 'killed', end_time: 1790162923382 },
    };
    const stopped = {
      type: 'system',
      subtype: 'task_notification',
      task_id: 'bj5g0t2kq',
      tool_use_id: 'toolu_012ygCheCDa6s8YmU5JxxVp2',
      status: 'stopped',
      summary: 'Run slow counting loop',
    };

    const second = fold([launch, launched, started, killed, stopped]);
    const dead = callsOf(second[0])[0]?.leaf;
    expect(dead?.status, 'a stopped task draws as the kill it is').toBe('killed');
    expect(dead?.note).toEqual({ text: 'Run slow counting loop \u{b7} stopped', tone: 'warn' });
  });

  it('settles a TaskStop stop from the page that holds its launch, turn or not', () => {
    // A prompt opens a turn, so the common shape is a job started in one prompt
    // and stopped in the next: the stop's turn holds no launch at all, and the
    // join is the PAGE's held turns (`pageFactsOf`), not the turn being folded.
    // Session 4b35ed0e is the same shape inside one prompt - the tool path
    // sends no task frame, so the launch result's sentence is the only link.
    const LAUNCH = 'call_33a76dda7de84b5698ade3cafe64ddce';
    const STOP = 'call_6bab1bdfaa0c4c7785c2774040aa92a5';
    const TASK = 'bwhz36mlt';
    const OTHER = 'call_0a1b2c3d4e5f60718293a4b5';
    const OTHER_TASK = 'bz9k1m2nq';
    const command = 'nice -n 10 just check-feature-configs > /tmp/gate.log 2>&1';
    /** A backgrounded Bash launch, and the result that opened its task. */
    const started = (call: string, text: string, task: string): unknown[] => [
      said([
        use(call, 'Bash', { command: text, description: 'Run the gate', run_in_background: true }),
      ]),
      heard([
        {
          type: 'tool_result',
          tool_use_id: call,
          is_error: false,
          content: `Command running in background with ID: ${task}. Output is being written to: /tmp/${task}.output.`,
        },
      ]),
    ];
    const asking = said([use(STOP, 'TaskStop', { task_id: TASK })]);
    const answered = (content: unknown): unknown =>
      heard([{ type: 'tool_result', tool_use_id: STOP, content }]);
    const stopped = answered(
      JSON.stringify({
        message: `Successfully stopped task: ${TASK} (${command})`,
        task_id: TASK,
        task_type: 'local_bash',
        command,
      }),
    );

    const first = [...started(LAUNCH, command, TASK), ...started(OTHER, 'sleep 60', OTHER_TASK)];
    const second = [asking, stopped];
    const holds = pageFactsOf([{ messages: first }, { messages: second }]);

    const [earlier] = fold(first, null, false, false, holds);
    const calls = callsOf(earlier).map((row) => row.leaf);
    expect(
      calls.map((leaf) => [leaf.id, leaf.status, leaf.stop]),
      'the stopped call is the one the stop named, and the other is untouched',
    ).toEqual([
      [LAUNCH, 'killed', TASK],
      [OTHER, 'completed', null],
    ]);
    expect(
      calls[0]?.backgrounded,
      'the row asks for no output through a task link the frames never sent',
    ).toBe(false);

    const [later] = fold(second, null, false, false, holds);
    expect(callsOf(later), 'the stop draws in its own turn, not as a row').toHaveLength(0);

    // The turn's fold is CARRIED between frames, so the page's stops must
    // invalidate that carry: folded before the stop landed and after it, the
    // same turn differs by the mark.
    const carried = { messages: first };
    const [before] = [turnFold(carried, null, false, false)];
    expect(callsOf(before[0])[0]?.leaf.status, 'a page with no stop marks nothing').toBe(
      'completed',
    );
    const [after] = [turnFold(carried, null, false, false, holds)];
    expect(callsOf(after[0])[0]?.leaf.status, 'and the stop re-folds the turn it marks').toBe(
      'killed',
    );
    // And a VALUE-EQUAL page is the same page: a fresh object carrying the same
    // stops is answered from the carry, not folded again. Identity comparison
    // would miss here, since the derive rebuilds the object per frame.
    const sameContent = {
      settled: new Map(holds.settled),
      drawn: new Set(holds.drawn),
      dispatches: new Set(holds.dispatches),
      vaultAskPending: false,
      vaultCalls: new Set<string>(),
    };
    const [again] = [turnFold(carried, null, false, false, sameContent)];
    expect(again, 'a value-equal stop page keeps the carry').toBe(after);

    // Rule 25: the same stop folded as its own page - no held launch - draws,
    // named with the task it stopped.
    const [alone] = fold(second);
    const stray = callsOf(alone);
    expect(stray, 'the stop draws when the page does not hold its call').toHaveLength(1);
    expect(stray[0]?.leaf.title, 'named with the task it stopped').toContain(TASK);

    // Frame order within a page is not what joins them: the stop ahead of its
    // launch settles the same call.
    const reversed = [asking, stopped, ...started(LAUNCH, command, TASK)];
    const [backwards] = fold(reversed, null, false, false, pageFactsOf([{ messages: reversed }]));
    const [held] = callsOf(backwards).map((row) => row.leaf);
    expect(
      [held?.id, held?.status, held?.stop],
      'the order they arrived in is not the link',
    ).toEqual([LAUNCH, 'killed', TASK]);

    // **A later result that merely QUOTES the sentence does not steal the
    // task.** The launch is in one turn; the next reads a log that printed the
    // same words, then stops the task. First-write-wins keeps the link with
    // the call that opened it.
    const READ = 'call_read_quote';
    const quoting = [
      said([use(READ, 'Read', { file_path: '/tmp/gate.log' })]),
      heard([
        {
          type: 'tool_result',
          tool_use_id: READ,
          content: `Command running in background with ID: ${TASK}.`,
        },
      ]),
    ];
    const quoted = pageFactsOf([{ messages: first }, { messages: [...quoting, ...second] }]);
    const [launchedTurn] = fold(first, null, false, false, quoted);
    const stoppedLaunch = callsOf(launchedTurn)
      .map((row) => row.leaf)
      .find((leaf) => leaf.id === LAUNCH);
    expect(
      [stoppedLaunch?.status, stoppedLaunch?.stop],
      'the call that launched it keeps the stop',
    ).toEqual(['killed', TASK]);
    const [quoteTurn] = fold([...quoting, ...second], null, false, false, quoted);
    expect(
      callsOf(quoteTurn).find((row) => row.leaf.id === READ)?.leaf.stop,
      'the quoting read carries no stop',
    ).toBeNull();

    // The result's content has two shapes on the wire, and both answer.
    const blocks = [
      asking,
      answered([{ type: 'text', text: `Successfully stopped task: ${TASK}` }]),
    ];
    const textBlocks = [...started(LAUNCH, command, TASK), ...blocks];
    const [asBlocks] = fold(
      textBlocks,
      null,
      false,
      false,
      pageFactsOf([{ messages: textBlocks }]),
    );
    expect(callsOf(asBlocks)[0]?.leaf.status, 'a text-block answer settles it too').toBe('killed');
  });

  it('draws a stop that ends nothing as its own row, and leaves the call alone', () => {
    // Three answers mean the stop did not end anything, and each draws its own
    // row rather than settling the call it names: the CLI's error envelope, a
    // clean answer about a task already finished, and a stop the turn never
    // answered.
    const LAUNCH = 'call_33a76dda7de84b5698ade3cafe64ddce';
    const STOP = 'call_6bab1bdfaa0c4c7785c2774040aa92a5';
    const TASK = 'bwhz36mlt';
    const launch = said([use(LAUNCH, 'Bash', { command: 'just check', run_in_background: true })]);
    const launched = heard([
      {
        type: 'tool_result',
        tool_use_id: LAUNCH,
        is_error: false,
        content: `Command running in background with ID: ${TASK}.`,
      },
    ]);
    const asking = said([use(STOP, 'TaskStop', { task_id: TASK })]);
    const arms: [string, unknown[]][] = [
      [
        'a refusal',
        [
          heard([
            {
              type: 'tool_result',
              tool_use_id: STOP,
              is_error: true,
              content: `<tool_use_error>No task found with ID: ${TASK}</tool_use_error>`,
            },
          ]),
        ],
      ],
      [
        'a task already finished',
        [
          heard([
            {
              type: 'tool_result',
              tool_use_id: STOP,
              content: JSON.stringify({
                message: `Task ${TASK} is already finished`,
                task_id: TASK,
              }),
            },
          ]),
        ],
      ],
      ['no answer at all', []],
    ];

    for (const [why, tail] of arms) {
      const frames = [launch, launched, asking, ...tail];
      const [group] = fold(frames, null, false, false, pageFactsOf([{ messages: frames }]));
      const calls = callsOf(group).map((row) => row.leaf);
      expect(calls, `${why}: the launch keeps its row and the stop draws its own`).toHaveLength(2);
      expect(calls[0]?.status, `${why}: nothing settled the launch`).toBe('completed');
      expect(calls[0]?.stop, `${why}: and it carries no stop`).toBeNull();
      expect(calls[1]?.title, `${why}: the stop row names the task`).toContain(TASK);
    }

    // The reason the refused stop gave rides its row.
    const [refused] = fold([launch, launched, asking, ...(arms[0]?.[1] ?? [])]);
    expect(callsOf(refused)[1]?.leaf.body, "the refusal is the row's own words").toContainEqual({
      kind: 'error',
      message: `No task found with ID: ${TASK}`,
      detail: '',
    });
  });

  it('does not let a quoting read take a task whose launch is out of the page', () => {
    // The real launch is paged out and a Read quotes its sentence. First write
    // wins alone would hand the task to the Read, paint it with a false stop
    // and drop the stop row; only a launching tool's answer may claim one.
    const READ = 'call_read_quote';
    const STOP = 'call_stop_quote';
    const TASK = 'bwhz36mlt';
    const frames = [
      said([use(READ, 'Read', { file_path: '/tmp/gate.log' })]),
      heard([
        {
          type: 'tool_result',
          tool_use_id: READ,
          content: `Command running in background with ID: ${TASK}.`,
        },
      ]),
      said([use(STOP, 'TaskStop', { task_id: TASK })]),
      heard([
        {
          type: 'tool_result',
          tool_use_id: STOP,
          content: JSON.stringify({ message: `Successfully stopped task: ${TASK}`, task_id: TASK }),
        },
      ]),
    ];

    const [group] = fold(frames, null, false, false, pageFactsOf([{ messages: frames }]));
    const calls = callsOf(group).map((row) => row.leaf);
    expect(calls, 'the read keeps its row and the stop draws its own').toHaveLength(2);
    expect(
      calls.find((leaf) => leaf.id === READ)?.stop,
      'the quoting read takes nothing',
    ).toBeNull();
    expect(calls.find((leaf) => leaf.id === STOP)?.title, 'the stop row names the task').toContain(
      TASK,
    );
  });

  it('draws a stop whose launch came from a dispatched agent, which the fold skips', () => {
    // A sub-agent's frames belong to the dispatch timeline and the fold skips
    // them whole. A parent's TaskStop of a task the sub-agent launched has no
    // row here to mark, so it must draw as its own row - the join reads the
    // same skip the drawing does, or the stop would vanish (rule 25).
    const TASK = 'b4f1ow726';
    const subLaunch = said(
      [
        use('toolu_sub_bg', 'Bash', {
          command: 'sleep 60',
          run_in_background: true,
        }),
      ],
      { parent_tool_use_id: 'toolu_dispatch' },
    );
    const subResult = heard(
      [
        {
          type: 'tool_result',
          tool_use_id: 'toolu_sub_bg',
          content: `Command running in background with ID: ${TASK}.`,
        },
      ],
      { parent_tool_use_id: 'toolu_dispatch' },
    );
    const asking = said([use('toolu_stop', 'TaskStop', { task_id: TASK })]);
    const stopped = heard([
      {
        type: 'tool_result',
        tool_use_id: 'toolu_stop',
        content: JSON.stringify({ message: `Successfully stopped task: ${TASK}`, task_id: TASK }),
      },
    ]);

    const frames = [subLaunch, subResult, asking, stopped];
    const [group] = fold(frames, null, false, false, pageFactsOf([{ messages: frames }]));
    const calls = callsOf(group);
    expect(calls, 'the sub-agent call is not folded here, so the stop draws').toHaveLength(1);
    expect(calls[0]?.leaf.title, 'named with the task it stopped').toContain(TASK);
    expect(calls[0]?.leaf.id, 'and the row is the stop itself').toBe('toolu_stop');
  });

  it('settles a stopped Monitor through the task_started link the frames carry', () => {
    // A Monitor's launch result does not carry the background-bash sentence,
    // and the CLI's own `task_started` names both the task and the call - the
    // fallback link, and the one a Monitor stop arrives through.
    const TASK = 'b4f1ow726';
    const launch = said([
      use('toolu_mon', 'Monitor', { command: 'sleep 60', description: 'watch the run' }),
    ]);
    const launched = heard([
      {
        type: 'tool_result',
        tool_use_id: 'toolu_mon',
        content: `Monitor started (task ${TASK}, expires in 1m).`,
      },
    ]);
    const started = {
      type: 'system',
      subtype: 'task_started',
      task_id: TASK,
      tool_use_id: 'toolu_mon',
      is_backgrounded: true,
    };
    const asking = said([use('toolu_stop', 'TaskStop', { task_id: TASK })]);
    const stopped = heard([
      {
        type: 'tool_result',
        tool_use_id: 'toolu_stop',
        content: JSON.stringify({ message: `Successfully stopped task: ${TASK}`, task_id: TASK }),
      },
    ]);

    const frames = [launch, launched, started, asking, stopped];
    const [group] = fold(frames, null, false, false, pageFactsOf([{ messages: frames }]));
    const [call] = callsOf(group).map((row) => row.leaf);
    expect([call?.id, call?.status, call?.stop], 'the stop draws on the Monitor').toEqual([
      'toolu_mon',
      'killed',
      TASK,
    ]);
    expect(
      call?.backgrounded,
      'the task_started fact survives the stop, so the output read still resolves',
    ).toBe(true);
  });

  it('reads a Monitor as the backgrounded call its own task_started says it is', () => {
    // The watched command and its task frames as the wire has them.
    // A Monitor's task reaches the wire as a `local_bash` flagged
    // `is_backgrounded: true`, and that flag is the whole gate on the row
    // asking for its output once it settles (Call.svelte) - a watched build is
    // the long output the read exists for, and a CLI that stopped setting the
    // flag would leave every Monitor row silent.
    const launch = said([
      {
        type: 'tool_use',
        id: 'toolu_01UCpUph7upKdPgdHR6evy3X',
        name: 'Monitor',
        input: {
          command: 'sleep 1 && echo monitor-line-1 && sleep 0.5 && echo monitor-line-2',
          description: 'forge-monitor-test',
          timeout_ms: 60000,
        },
      },
    ]);
    const launched = heard([
      {
        type: 'tool_result',
        tool_use_id: 'toolu_01UCpUph7upKdPgdHR6evy3X',
        content:
          'Monitor started (task b4f1ow726, expires in 1m unless the source ends first; ' +
          'you get one notice at expiry ...).',
      },
    ]);
    const started = {
      type: 'system',
      subtype: 'task_started',
      task_id: 'b4f1ow726',
      tool_use_id: 'toolu_01UCpUph7upKdPgdHR6evy3X',
      description: 'forge-monitor-test',
      is_backgrounded: true,
      task_type: 'local_bash',
    };
    const notified = {
      type: 'system',
      subtype: 'task_notification',
      task_id: 'b4f1ow726',
      tool_use_id: 'toolu_01UCpUph7upKdPgdHR6evy3X',
      status: 'completed',
      summary: 'Monitor "forge-monitor-test" stream ended',
    };

    const [group] = fold([launch, launched, started, notified]);
    const call = callsOf(group)[0]?.leaf;
    expect(call?.backgrounded, 'the flag the read-back gate rides').toBe(true);
    expect(call?.status, 'and the CLI ending the watch is what settles it').toBe('completed');
  });

  it('settles a foreground task from the turn, not from its own task frame', () => {
    // `task_started` arrives for every task the CLI runs, and the wire says
    // whether it outlives its turn. A foreground call does not, so its task
    // frame does not get to overrule the turn's verdict: a call the turn
    // abandoned draws failed, which is what the sweep is for. Letting the task
    // status win draws it running forever, which is the complaint the interrupt
    // issue is filed about, drawn again.
    const launch = said([
      { type: 'tool_use', id: 'toolu_fg', name: 'Bash', input: { command: 'just check' } },
    ]);
    const started = {
      type: 'system',
      subtype: 'task_started',
      task_id: 'bfg0001',
      tool_use_id: 'toolu_fg',
      is_backgrounded: false,
    };
    const ended = { type: 'result', is_error: true, subtype: 'error_during_execution' };

    const interrupted = fold([launch, started, ended]);
    const row = callsOf(interrupted[0])[0]?.leaf;
    expect(row?.status, 'an abandoned foreground call draws failed, not running').toBe('failed');

    // The flag-less shape the corpus carries (`workflow.jsonl`), whose task does
    // not say it outlives the turn either, and whose failing result still
    // settles the row.
    const unnamed = { ...started, is_backgrounded: undefined };
    const answered = heard([
      { type: 'tool_result', tool_use_id: 'toolu_fg', content: 'exit 1', is_error: true },
    ]);

    const settled = fold([launch, unnamed, answered]);
    const second = callsOf(settled[0])[0]?.leaf;
    expect(second?.status, 'and a failing result still settles it').toBe('failed');
  });

  it("reports the clock the turn's own last row carried", () => {
    // The result frame carries no instant, and a turn read from a transcript
    // has no result frame at all - so the only clock a settled row can report
    // is the one its own rows wrote. Without it the row's first fact is a
    // permanent dash.
    const at = (stamp: string, body: unknown): unknown => ({
      type: 'assistant',
      uuid: `a-${stamp}`,
      timestamp: stamp,
      message: { id: `m-${stamp}`, role: 'assistant', model: 'claude-opus-5', content: [body] },
    });

    const units = fold([
      at('2026-09-29T10:00:00.000Z', text('first')),
      at('2026-09-29T10:00:04.000Z', text('second')),
      {
        type: 'result',
        uuid: 'r1',
        duration_ms: 4000,
        duration_api_ms: 3000,
        usage: { input_tokens: 10, output_tokens: 2 },
      },
    ]);

    // The KINDS, rather than finding the report among them: this frame carries
    // no error, so a fold that drew the failure line for a turn that finished
    // would add a notice here and a search for the report would never see it.
    expect(kinds(units), 'no failure line for a turn that did not fail').toEqual([
      'text',
      'text',
      'report',
    ]);
    const report = units.find((unit) => unit.kind === 'report');
    expect(report?.kind === 'report' ? report.info.ended_at_utc : null).toBe(
      '2026-09-29T10:00:04.000Z',
    );
    expect(report?.kind === 'report' ? report.info.failed : null, 'and the row is not marked').toBe(
      false,
    );
  });

  it('sums the thinking deltas a turn carried', () => {
    // The wire sends the counter as a subtype of its own, and it restarts at
    // every thinking block - so a turn's estimate is the sum of the deltas,
    // and reading the absolute field understates any turn that thought twice.
    const thought = (delta: number): unknown => ({
      type: 'system',
      subtype: 'thinking_tokens',
      estimated_tokens_delta: delta,
      uuid: `think-${delta}`,
    });
    const result = {
      type: 'result',
      uuid: 'r1',
      duration_ms: 1000,
      duration_api_ms: 900,
      usage: { input_tokens: 10, output_tokens: 2 },
    };

    const units = fold([thought(161), thought(50), thought(299), result]);
    const report = units.find((unit) => unit.kind === 'report');
    expect(
      report?.kind === 'report' ? report.info.thinking_tokens : null,
      'every block the turn thought, not the last one',
    ).toBe(510);
  });

  it('draws a prompt as the turn the reader wrote, and a result as no turn at all', () => {
    const units = fold([
      heard([text('run the gate')]),
      call('bash', 0),
      heard([result('toolu_bash_0', 'all green')]),
    ]);

    expect(kinds(units)).toEqual(['user', 'leaves']);
    expect(units[0]?.kind === 'user' ? units[0].text : null).toBe('run the gate');
  });
});

describe('a value carried off a turn, as the turn grows', () => {
  /**
   * The carry is keyed on the frame that opened the turn and grows only where
   * the array did: answered off a turn replaced wholesale, it would report
   * frames that array does not hold.
   */
  it('extends a carry by appends and rebuilds it on anything else', () => {
    const ids = (turn: { messages: readonly unknown[] }): string[] => [
      ...carriedValue(
        turn,
        'test',
        () => new Set<string>(),
        (held, frame) => {
          const id = (frame as { uuid?: unknown } | null)?.uuid;
          if (typeof id === 'string') held.add(id);
        },
      ),
    ];
    const first = heard([text('one')]);
    const second = heard([text('two')], { uuid: 'u2' });
    const third = heard([text('three')], { uuid: 'u3' });
    const turn = { messages: [first] as readonly unknown[] };
    expect(ids(turn), 'built from the frames it has').toEqual(['u1']);
    turn.messages = [first, second];
    expect(ids(turn), 'and the frames it gained are folded in').toEqual(['u1', 'u2']);
    turn.messages = [first, second, third];
    expect(ids(turn), 'however many arrive').toEqual(['u1', 'u2', 'u3']);
    // The same opening frame and a different one after it: not the array this
    // carries, so the answer is read off the array itself.
    expect(ids({ messages: [first, third] }), 'a replacement is read afresh').toEqual(['u1', 'u3']);
    // And the shape a seam alone would wave through: as long as the array it
    // carries, opening alike, ending alike, different in between. Answered
    // off that array, a replacement's frames read as the ones they replaced -
    // which for the store's own reader is a row drawn twice, or dropped.
    const opened = heard([text('one')], { uuid: 'o1' });
    const tail = heard([text('three')], { uuid: 'o3' });
    const revised = heard([text('two, revised')], { uuid: 'u9' });
    expect(ids({ messages: [opened, second, tail] }), 'the array it carries').toEqual([
      'o1',
      'u2',
      'o3',
    ]);
    expect(
      ids({ messages: [opened, revised, tail] }),
      'a same-length array is answered off itself, seam or no',
    ).toEqual(['o1', 'u9', 'o3']);
  });

  /**
   * **A live page settles, and past the budget the coldest reader goes.** Nine
   * open dispatch rows plus the conversation's own three readers is the shape
   * the budget is sized for: a cap under it thrashes - each miss inserts at
   * the end and evicts the next reader, so every read re-folds the turn - and
   * that is the storm the cap exists to prevent.
   */
  it('carries every reader a live page holds, without a miss', () => {
    const turn = { messages: [heard([text('one')])] as readonly unknown[] };
    let seeds = 0;
    const seed = () => {
      seeds += 1;
      return new Set<string>();
    };
    const add = () => undefined;
    const kinds = [
      'uuid',
      'result',
      'dispatch',
      ...Array.from({ length: 9 }, (_, at) => `dispatch:row-${at}`),
    ];

    for (const kind of kinds) carriedValue(turn, kind, seed, add);
    seeds = 0;
    for (const kind of kinds) carriedValue(turn, kind, seed, add);
    expect(seeds, 'a live page is carried whole, every frame').toBe(0);
  });

  /**
   * **Past the budget, the reader read longest ago goes.** Recency is what a
   * hit refreshes, so a row that has closed cannot evict one being read every
   * frame; and the evicted reader is simply folded again when asked.
   */
  it('evicts the coldest reader past the bound, not the one just read', () => {
    const turn = { messages: [heard([text('one')])] as readonly unknown[] };
    const seed = () => new Set<string>();
    const add = () => undefined;
    const held = new Map<string, Set<string>>();
    for (let at = 0; at < 24; at += 1) {
      held.set(`reader-${at}`, carriedValue(turn, `reader-${at}`, seed, add));
    }
    // The first reader is read again, so the second is the coldest.
    expect(carriedValue(turn, 'reader-0', seed, add), 'still carried at the bound').toBe(
      held.get('reader-0'),
    );
    carriedValue(turn, 'reader-24', seed, add);
    expect(carriedValue(turn, 'reader-0', seed, add), 'the reader just read survives').toBe(
      held.get('reader-0'),
    );
    expect(carriedValue(turn, 'reader-1', seed, add), 'the coldest is evicted, not kept').not.toBe(
      held.get('reader-1'),
    );

    // **A miss refreshes recency too.** A reader whose turn array was replaced
    // is folded again while its kind is already held - and `set` alone would
    // leave it where the first array put it, so the very next insertion could
    // evict it: the thrash the budget exists to prevent, at a different seam.
    const head = heard([text('a')]);
    const swapped = { messages: [head, heard([text('x')])] as readonly unknown[] };
    const hot = carriedValue(swapped, 'hot', seed, add);
    // Fill to the bound, so the next insertion is the one that evicts.
    for (let at = 0; at < 23; at += 1) carriedValue(swapped, `filler-${at}`, seed, add);
    swapped.messages = [head, heard([text('y')])];
    const again = carriedValue(swapped, 'hot', seed, add);
    expect(again, 'the replaced array is folded again').not.toBe(hot);
    carriedValue(swapped, 'filler-23', seed, add);
    expect(carriedValue(swapped, 'hot', seed, add), 'the just-missed reader survives').toBe(again);
  });
});

describe("the CLI's retry line", () => {
  /** One `api_retry` frame, as the wire shapes it. */
  const retry = (fields: Record<string, unknown>): unknown => ({
    type: 'system',
    subtype: 'api_retry',
    attempt: 2,
    max_retries: 4,
    retry_delay_ms: 1500,
    error_status: 529,
    error: 'server_error',
    uuid: 'r-retry',
    ...fields,
  });

  const noticed = (units: Unit[]) => units.filter((unit) => unit.kind === 'notice');

  it('draws one warning line for a retry, with the attempt and the delay', () => {
    const units = fold([said([text('working')]), retry({})]);

    const notices = noticed(units);
    expect(notices, 'one line, not one per frame').toHaveLength(1);
    const notice = notices[0]?.kind === 'notice' ? notices[0].notice : null;
    expect(notice?.severity, 'a retry is a warning').toBe('warning');
    expect(notice?.text, "the terminal's own words, so the two views agree").toBe(
      'API retry after server_error HTTP 529',
    );
    expect(notice?.chip, 'which attempt of how many').toBe('attempt 2 / 4');
    expect(notice?.sub, 'and how long it waits').toBe('retrying in 1.5s');
  });

  it('rewrites its own line as the attempts advance, rather than stacking them', () => {
    // A storm is ONE row saying why, not fifty: a later frame replaces the
    // run's line, the way the view this client replaced drew a deduped turn
    // notice.
    const units = fold([
      retry({ attempt: 1, retry_delay_ms: 4200, error: 'rate_limit', error_status: 429 }),
      retry({ attempt: 2, retry_delay_ms: 8700, error: 'rate_limit', error_status: 429 }),
      retry({ attempt: 3, retry_delay_ms: 16200, error: 'rate_limit', error_status: 429 }),
    ]);

    const notices = noticed(units);
    expect(notices, 'one line for the whole run').toHaveLength(1);
    const notice = notices[0]?.kind === 'notice' ? notices[0].notice : null;
    expect(notice?.chip, 'carrying the latest attempt').toBe('attempt 3 / 4');
    expect(notice?.sub, 'and the latest delay').toBe('retrying in 16.2s');
  });

  it('names the unknown classification and omits a status the wire did not carry', () => {
    const units = fold([
      retry({ error: 'something_new', error_status: undefined, retry_delay_ms: 250 }),
    ]);

    const notice = noticed(units)[0];
    expect(
      notice?.kind === 'notice' ? notice.notice.text : null,
      'no HTTP where none arrived',
    ).toBe('API retry after connection error');
    expect(
      notice?.kind === 'notice' ? notice.notice.sub : null,
      'milliseconds read as themselves',
    ).toBe('retrying in 250ms');
  });
});

describe('the rate-limit windows', () => {
  /**
   * One `rate_limit_event` frame, as the wire shapes it. The reset sits long
   * past, so the countdown those words end on is "now" forever - the pins
   * below stay exact without a faked clock.
   */
  const windowed = (info: Record<string, unknown>): unknown => ({
    type: 'rate_limit_event',
    rate_limit_info: { resetsAt: 1_741_280_000, rateLimitType: 'five_hour', ...info },
    uuid: 'r-limit',
    session_id: 's-1',
  });

  const noticed = (units: Unit[]) => units.filter((unit) => unit.kind === 'notice');

  it("draws a window closing as a warning line, in the terminal's words", () => {
    const units = fold([windowed({ status: 'allowed_warning', utilization: 0.91 })]);

    const notices = noticed(units);
    expect(notices, 'one line for the window').toHaveLength(1);
    const notice = notices[0]?.kind === 'notice' ? notices[0].notice : null;
    expect(notice?.severity, 'a closing window is a warning').toBe('warning');
    expect(notice?.text, "the terminal's own words, so the two views agree").toBe(
      "Approaching rate limit, you've used 91% of your 5-hour rate limit. Resets in now at 16:53 UTC.",
    );
  });

  it('upgrades the same window to an error in place, rather than stacking', () => {
    // The key is the window, not the status: a window that escalates from
    // warning to rejected rewrites the line it already drew.
    const units = fold([
      windowed({ status: 'allowed_warning' }),
      windowed({ status: 'rejected', utilization: 0.99 }),
    ]);

    const notices = noticed(units);
    expect(notices, 'one line for the whole window').toHaveLength(1);
    const notice = notices[0]?.kind === 'notice' ? notices[0].notice : null;
    expect(notice?.severity, 'a rejected window is an error').toBe('error');
    expect(notice?.text).toBe(
      "Rate limit reached, you've used 99% of your 5-hour rate limit. Resets in now at 16:53 UTC.",
    );
  });

  it('keeps the loudest line when the same window walks back', () => {
    // The no-downgrade guard in the view this client replaced refused a lower
    // stage: a window that flips from rejected back to a warning keeps the
    // line it already drew, where a fresh warning would soften "Rate limit
    // reached" to "Approaching".
    const units = fold([
      windowed({ status: 'rejected', utilization: 0.99 }),
      windowed({ status: 'allowed_warning', utilization: 0.8 }),
    ]);

    const notices = noticed(units);
    expect(notices, 'one line for the whole window').toHaveLength(1);
    const notice = notices[0]?.kind === 'notice' ? notices[0].notice : null;
    expect(notice?.severity, 'the loudest stage holds').toBe('error');
    expect(notice?.text).toBe(
      "Rate limit reached, you've used 99% of your 5-hour rate limit. Resets in now at 16:53 UTC.",
    );
  });

  it('opens a fresh line when the window resets', () => {
    const units = fold([
      windowed({ status: 'rejected' }),
      windowed({ status: 'allowed_warning', resetsAt: 1_741_280_000 + 18_000 }),
    ]);

    expect(noticed(units), 'a new window is a new incident').toHaveLength(2);
  });

  it('draws nothing for a window that is allowed or unknown to this build', () => {
    // The view this client replaced routed both to no notice, and this fold
    // matches rather than inventing a line.
    const units = fold([
      said([text('working')]),
      windowed({ status: 'allowed' }),
      windowed({ status: 'something_new' }),
    ]);

    expect(noticed(units)).toHaveLength(0);
    expect(kinds(units)).toEqual(['text']);
  });
});

describe('a page seam that re-serves a result', () => {
  /**
   * **A result whose call is in another row draws nothing.**
   *
   * A page below the window's floor can re-serve the window's own oldest
   * result run into its tail - the server steps its seam past result rows so
   * a call and its answer stay in one page - and the copy stays invisible
   * because of THIS rule: the fold pairs a result to its call within the row
   * it folds, and one with no call to attach to is drawn nowhere. The seam
   * leans on it, so pin it: a fold change that drew an unpaired result would
   * surface the re-serve as a second row.
   */
  it('pairs a result with its call, and draws an unpaired result nowhere', () => {
    const [group] = fold([
      said([{ type: 'tool_use', id: 'tu_pair', name: 'Read', input: { file_path: '/x/read.rs' } }]),
      heard([result('tu_pair', 'the whole file, as the tool said it')]),
    ]);
    expect(
      callsOf(group).map((call) => call.leaf.id),
      'the call is the row the pair folds to',
    ).toEqual(['tu_pair']);
    expect(
      callsOf(group)[0]
        ?.leaf.body.map((piece) => (piece.kind === 'text' ? piece.text : ''))
        .join(''),
      'and the answer rides it',
    ).toContain('the whole file, as the tool said it');

    const stray = fold([heard([result('tu_elsewhere', 'answering a call in another row')])]);
    expect(kinds(stray), 'an unpaired result is drawn nowhere at all').toEqual([]);
  });

  it('draws the handoff brief the successor arrived by as its procedure row', () => {
    const brief = fold([
      heard([{ type: 'text', text: 'HANDOFF - old -> new\n\nPART 1: GROUND TRUTH\nseat: x' }], {
        uuid: 'forge_nudge_12_ab12cd34',
      }),
    ]);
    expect(kinds(brief), "the brief is work, not the reader's own turn").toEqual(['leaves']);
    expect(
      proceduresOf(brief[0]).map((row) => row.text),
      'and it draws as the handoff procedure',
    ).toEqual(['HANDOFF - old -> new\n\nPART 1: GROUND TRUTH\nseat: x']);
    const typed = fold([
      heard([{ type: 'text', text: 'HANDOFF - my own notes for the next session' }], {
        uuid: 'forge_prompt_13_99aa88bb',
      }),
    ]);
    expect(kinds(typed), 'a reader typing the same words keeps their own row').toEqual(['user']);
    const real = fold([heard([{ type: 'text', text: 'a real prompt' }])]);
    expect(kinds(real), "and a person's own words still draw").toEqual(['user']);
  });
});

/** The notice a unit draws, when it draws one. */
const noticeOf = (unit: Unit | undefined): Notice | null =>
  unit?.kind === 'notice' ? unit.notice : null;

/**
 * Frames the CLI sends that the fold had no row for.
 *
 * **Every row here is provisional** (the maintainer, 2026-10-26): the frame draws as
 * itself, carrying a mark naming what it is, with its fields listed under the
 * open - so the shape is visible and can be decided later rather than being
 * dropped in silence. Each test asserts the ROW: its mark, what it says, the
 * facts its body lists, and that the raw payload stays reachable.
 */
describe('the frames the fold had no row for', () => {
  it('draws an unknown top-level frame as a marked notice with its payload', () => {
    const units = fold([
      { type: 'widget_state', uuid: 'w1', widget: { name: 'counter', value: 7 } },
    ]);

    expect(kinds(units), 'the frame draws rather than vanishing').toEqual(['notice']);
    const notice = noticeOf(units[0]);
    expect(notice?.mark, 'the frame names itself, which is what marks it provisional').toBe(
      'widget_state',
    );
    expect(notice?.text, 'the row says what arrived').toContain('widget_state');
    expect(notice?.fields, "the open body lists the frame's own fields, flattened").toEqual([
      { label: 'widget.name', value: 'counter' },
      { label: 'widget.value', value: '7' },
    ]);
    expect(notice?.raw, 'and the frame itself stays reachable').toContain('"counter"');
  });

  it('draws a content block the fold does not know, and still draws no result block', () => {
    const units = fold([
      said([{ type: 'mystery_block', payload: { n: 1 } }]),
      // A result block is drawn on its call's row and must not become a
      // second line here: the arm that adds the notice is the loop's own
      // fallthrough, which a result also reaches.
      heard([result('toolu_elsewhere')]),
    ]);

    expect(kinds(units), 'the unknown block draws, the result does not').toEqual(['notice']);
    const notice = noticeOf(units[0]);
    expect(notice?.mark, 'the block names itself').toBe('mystery_block');
    expect(notice?.text, 'the row says what arrived').toContain('mystery_block');
    expect(notice?.fields, "the block's own fields are the body").toEqual([
      { label: 'payload.n', value: '1' },
    ]);
    expect(notice?.raw, 'and the block itself stays reachable').toContain('"payload"');
  });

  it('anchors a redacted_thinking block to the call it continues', () => {
    // OpenRouter's deferred-tools state rides a `redacted_thinking` block in
    // its own assistant message, immediately before the tool_use it
    // continues. The block is not reader content: it draws as a chip on that
    // call's row, never as a row of its own, and its payload stays behind the
    // row's raw control (rule 25).
    const data = 'openrouter-deferred-tools.eyJkZWZlcnJlZF9kZWx0YSI6ImQxLi4uIn0=';
    const units = fold([
      said([{ type: 'redacted_thinking', data }], { uuid: 'a1' }),
      said([use('toolu_after', 'Bash', { command: 'echo hi' })], { uuid: 'a2' }),
    ]);

    expect(kinds(units), 'the call is the only row the turn draws').toEqual(['leaves']);
    const [row] = callsOf(units[0]);
    expect(row?.leaf.providerState?.text, 'the call names the provider state it continues').toBe(
      'OpenRouter deferred-tools continuation state',
    );
    expect(row?.leaf.providerState?.raw, 'and the block itself stays reachable').toContain(
      'openrouter-deferred-tools.',
    );
  });

  it('anchors a redacted_thinking block without the envelope as redacted thinking', () => {
    const units = fold([
      said([{ type: 'redacted_thinking', data: 'Emw+abc' }], { uuid: 'a1' }),
      said([use('toolu_plain', 'Read', { file_path: 'src/lib.rs' })], { uuid: 'a2' }),
    ]);

    const [row] = callsOf(units[0]);
    expect(
      row?.leaf.providerState?.text,
      'the API block name, not a provider it did not name',
    ).toBe('redacted thinking');
    expect(row?.leaf.providerState?.raw).toContain('Emw+abc');
  });

  it('anchors a continuation block to a call drawn as a peer card', () => {
    // A peer message's call draws as a card, and the card is still the call
    // the block continues: the provider state rides there rather than
    // surfacing as a line of its own.
    const units = fold([
      said([{ type: 'redacted_thinking', data: 'openrouter-deferred-tools.abc' }], { uuid: 'a1' }),
      said([use('toolu_peer', 'agents__send_message', { project: 'x', message: 'hi' })], {
        uuid: 'a2',
      }),
    ]);

    const [card] = cardsOf(units[0]);
    expect(card?.providerState?.text).toBe('OpenRouter deferred-tools continuation state');
    expect(card?.providerState?.raw).toContain('openrouter-deferred-tools.');
  });

  it('does not let a block ride a call it does not continue across a question', () => {
    // A question's row is a card (or the dock), and the block before it has
    // no call to anchor to: it draws its line rather than surviving to the
    // next ordinary call, which it does not continue.
    const units = fold([
      said([{ type: 'redacted_thinking', data: 'Emw+abc' }], { uuid: 'a1' }),
      said([use('toolu_q', 'AskUserQuestion', { questions: [] })], { uuid: 'a2' }),
      said([use('toolu_later', 'Bash', { command: 'echo hi' })], { uuid: 'a3' }),
    ]);

    const later = callsOf(units[0]).find((row) => row.leaf.id === 'toolu_later');
    expect(later?.leaf.providerState, 'the later call does not wear it').toBeUndefined();
    expect(noticesOf(units), 'the block draws its own line').toContain('redacted thinking');
  });

  it('holds a block while the turn is live and draws it once in a settled read', () => {
    // The block arrives one frame before its call, so the live fold must not
    // draw it yet; a settled read of a turn that never closed (a crash) draws
    // exactly one marker row and keeps the payload.
    const frames = [said([{ type: 'redacted_thinking', data: 'Emw+abc' }])];
    expect(noticesOf(fold(frames, null, true)), 'live: held for the call').toEqual([]);
    const settled = fold(frames);
    expect(noticesOf(settled), 'settled: exactly one marker').toEqual(['redacted thinking']);
    const notice = noticeOf(settled[0]);
    expect(notice?.mark).toBe('redacted_thinking');
    expect(notice?.raw).toContain('Emw+abc');
  });

  it('draws a continuation block with no following call as one line in its turn', () => {
    // A turn that ends without a call to anchor to: one minimal line, in the
    // turn it arrived in, with the payload behind the open - never a drop and
    // never a row of the call's own.
    const units = fold([
      said([text('before')], { uuid: 'a1' }),
      said([{ type: 'redacted_thinking', data: 'Emw+abc' }], { uuid: 'a2' }),
      { type: 'result', uuid: 'r1', subtype: 'success', is_error: false },
    ]);

    expect(kinds(units), 'the text, the orphan line, the report').toEqual([
      'text',
      'notice',
      'report',
    ]);
    const notice = noticeOf(units[1]);
    expect(notice?.text).toBe('redacted thinking');
    expect(notice?.mark).toBe('redacted_thinking');
    expect(notice?.raw, 'and the block itself stays reachable').toContain('Emw+abc');
  });

  it('folds a permission denial onto the call row it refused, and draws no second row', () => {
    // A refusal is a `system/permission_denied` frame with no result of its
    // own, so the call row is where it draws: the frame's own subtype is the
    // row's chip, and its reason is the body where the result said nothing.
    // A notice under the call repeated what the call already said (#2764).
    const units = fold([
      said([use('toolu_denied', 'Bash', { command: 'echo $HOME' })]),
      {
        type: 'system',
        subtype: 'permission_denied',
        tool_name: 'Bash',
        tool_use_id: 'toolu_denied',
        decision_reason_type: 'other',
        decision_reason: 'Contains simple_expansion',
        message: 'Contains simple_expansion',
        uuid: 'pd1',
      },
      // The shape the issue was filed on: a denied result with no body of its
      // own, which is what the CLI sends with the refusal.
      heard([{ type: 'tool_result', tool_use_id: 'toolu_denied', content: '', is_error: true }], {
        uuid: 'u1',
      }),
    ]);

    expect(kinds(units), 'one refusal, one row').toEqual(['leaves']);
    const leaf = callsOf(units[0])[0]?.leaf;
    expect(leaf?.status, 'the refused call is settled, not left spinning').toBe('failed');
    expect(leaf?.denied?.mark, 'the call row carries the refusal').toBe('permission_denied');
    expect(leaf?.denied?.reason, "and the CLI's own reason").toBe('Contains simple_expansion');
    expect(
      leaf?.body.map((piece) => (piece.kind === 'text' ? piece.text : '')).join(''),
      'the row says why, there being no result text to say it',
    ).toContain('Contains simple_expansion');
  });

  it("draws a denied result's own output on the call row that carries the refusal", () => {
    // The refusal folds onto the call either way; what the result said still
    // draws exactly as it did, so a reader loses no word of it (#2764).
    const units = fold([
      said([use('toolu_denied', 'Bash', { command: 'echo $HOME' })]),
      {
        type: 'system',
        subtype: 'permission_denied',
        tool_name: 'Bash',
        tool_use_id: 'toolu_denied',
        decision_reason: 'Contains simple_expansion',
        message: 'Contains simple_expansion',
        uuid: 'pd1',
      },
      heard(
        [
          {
            type: 'tool_result',
            tool_use_id: 'toolu_denied',
            content: 'Denied by the user',
            is_error: true,
          },
        ],
        { uuid: 'u1' },
      ),
    ]);

    expect(kinds(units), 'the denial still adds no row of its own').toEqual(['leaves']);
    const leaf = callsOf(units[0])[0]?.leaf;
    expect(
      leaf?.body.map((piece) => (piece.kind === 'text' ? piece.text : '')).join(''),
      "the result's own words still draw",
    ).toContain('Denied by the user');
    expect(leaf?.denied?.mark, 'and the refusal rides the same row').toBe('permission_denied');
  });

  it("keeps a refused mutation's diff and says the CLI's reason under it", () => {
    // A mutation's body is drawn from the call's own input, so it is never
    // empty: a reason read only off an empty body would leave a refused Edit
    // saying `permission_denied` and never why (#2764).
    const units = fold([
      said([
        use('toolu_denied_edit', 'Edit', {
          file_path: 'src/lib.rs',
          old_string: 'let a = 1;',
          new_string: 'let a = 2;',
        }),
      ]),
      {
        type: 'system',
        subtype: 'permission_denied',
        tool_name: 'Edit',
        tool_use_id: 'toolu_denied_edit',
        decision_reason: 'Contains simple_expansion',
        message: 'Contains simple_expansion',
        uuid: 'pd2',
      },
    ]);

    expect(kinds(units), 'one refusal, one row').toEqual(['leaves']);
    const leaf = callsOf(units[0])[0]?.leaf;
    expect(
      leaf?.body.some((piece) => piece.kind === 'diff'),
      'the change it would have made still draws',
    ).toBe(true);
    expect(
      leaf?.body.map((piece) => (piece.kind === 'text' ? piece.text : '')).join(''),
      'and the CLI said why',
    ).toContain('Contains simple_expansion');
  });

  it("reads a refusal's reason past a blank message", () => {
    // The CLI sends `message: ""` beside a real `decision_reason` on some
    // refusals; a plain `message ?? decision_reason` reads the blank as words.
    const units = fold([
      said([use('toolu_blank', 'Bash', { command: 'echo $HOME' })]),
      {
        type: 'system',
        subtype: 'permission_denied',
        tool_name: 'Bash',
        tool_use_id: 'toolu_blank',
        decision_reason: 'Contains simple_expansion',
        message: '',
        uuid: 'pd3',
      },
    ]);

    expect(callsOf(units[0])[0]?.leaf.denied?.reason, 'the reason that is there').toBe(
      'Contains simple_expansion',
    );
  });

  it('draws a refusal as its own notice when the page holds no call row for it', () => {
    // Nothing is dropped: a refusal whose call this fold does not carry - a
    // page opened after the call, or a call drawn as something else - still
    // draws as a row of its own.
    const units = fold([
      {
        type: 'system',
        subtype: 'permission_denied',
        tool_name: 'Bash',
        tool_use_id: 'toolu_gone',
        decision_reason_type: 'other',
        decision_reason: 'Contains simple_expansion',
        message: 'Contains simple_expansion',
        uuid: 'pd1',
      },
    ]);

    expect(kinds(units), 'the frame draws rather than vanishing').toEqual(['notice']);
    const notice = noticeOf(units[0]);
    expect(notice?.severity, 'a refusal reads as an error').toBe('error');
    expect(notice?.mark).toBe('permission_denied');
    expect(notice?.text, 'the tool and the reason').toContain('Bash');
    expect(notice?.text, 'the CLI said why').toContain('Contains simple_expansion');
    expect(notice?.fields, 'the open body names the refused call and why').toEqual([
      { label: 'tool', value: 'Bash' },
      { label: 'call', value: 'toolu_gone' },
      { label: 'reason', value: 'Contains simple_expansion' },
      { label: 'decision', value: 'other' },
    ]);
    expect(notice?.raw, 'and the frame itself stays reachable').toContain('toolu_gone');
  });

  it("keeps a refusal the server attributed to a dispatch out of the session's rows", () => {
    // **Contract guard, not new behaviour**: the skip is the dispatch rule
    // that predates #2767. What it pins is the half the client owes the
    // server - once the server stamps the dispatch, the refusal must not also
    // draw here as a row the session itself made, because the dispatch's
    // expansion is where it draws.
    const refusal = {
      type: 'system',
      subtype: 'permission_denied',
      tool_name: 'Bash',
      tool_use_id: 'toolu_denied',
      decision_reason_type: 'subcommandResults',
      message: 'Permission to use Bash has been denied.',
      uuid: 'pd2',
    };

    expect(
      fold([{ ...refusal, parent_tool_use_id: 'toolu_dispatch' }]),
      'the dispatch draws it, not the session',
    ).toHaveLength(0);
    const control = fold([refusal]);
    const notice = noticeOf(control[0]);
    expect(notice?.severity, "control: the session's own refusal still draws").toBe('error');
    expect(notice?.text, 'with the refusal the arm words it as').toContain('refused');
  });

  it('draws an api error with its status and retry, and an informational line at its level', () => {
    const units = fold([
      {
        type: 'system',
        subtype: 'api_error',
        level: 'error',
        // The real row's shape: `message` is the provider body serialised
        // into a string, `formatted` the line written for a reader.
        error: {
          message: '{"type":"error","error":{"type":"overloaded_error"}}',
          formatted: '502 Durable Object is overloaded, retrying',
          status: 502,
        },
        retryInMs: 610,
        retryAttempt: 1,
        maxRetries: 300,
        uuid: 'ae1',
      },
      {
        type: 'system',
        subtype: 'informational',
        content: 'Goal cleared after an unrecoverable error',
        level: 'warning',
        uuid: 'in1',
      },
    ]);

    expect(kinds(units), 'two frames, two lines').toEqual(['notice', 'notice']);
    const failed = noticeOf(units[0]);
    expect(failed?.severity, 'the api error reads at its level').toBe('error');
    expect(failed?.mark).toBe('api_error');
    expect(failed?.text, 'the reader-facing line wins over the raw body').toContain(
      '502 Durable Object is overloaded, retrying',
    );
    expect(failed?.text, 'and never draws the provider JSON').not.toContain('overloaded_error');
    expect(failed?.text, 'the status').toContain('502');
    expect(failed?.sub, 'and the retry delay').toContain('610ms');
    expect(failed?.fields, 'the open body carries the incident as labelled facts').toEqual([
      { label: 'message', value: '502 Durable Object is overloaded, retrying' },
      { label: 'status', value: 'HTTP 502' },
      { label: 'level', value: 'error' },
      { label: 'attempt', value: '1 of 300' },
      { label: 'retry in', value: '610ms' },
    ]);
    const info = noticeOf(units[1]);
    expect(info?.severity, 'the informational line reads at its own level').toBe('warning');
    expect(info?.mark).toBe('informational');
    expect(info?.text).toBe('Goal cleared after an unrecoverable error');
    expect(info?.fields).toEqual([
      { label: 'content', value: 'Goal cleared after an unrecoverable error' },
      { label: 'level', value: 'warning' },
    ]);

    // An EMPTY `formatted` must not swallow the row: the first non-blank of
    // the two wins, or a 502 row would read as a bare status.
    const carried = noticeOf(
      fold([
        {
          type: 'system',
          subtype: 'api_error',
          level: 'error',
          error: { message: 'connection reset by peer', formatted: '', status: 502 },
          uuid: 'ae2',
        },
      ])[0],
    );
    expect(carried?.text, 'a blank formatted line falls back to the message').toContain(
      'connection reset by peer',
    );
  });

  it('draws a model swap as a warning and names the model it left and the one it fell to', () => {
    const units = fold([
      {
        type: 'system',
        subtype: 'model_fallback',
        content: 'Fable 5 is unavailable; continuing on Opus 5.',
        trigger: 'overloaded',
        original_model: 'claude-fable-5-1',
        fallback_model: 'claude-opus-5-5',
        uuid: 'mf1',
      },
      {
        type: 'system',
        subtype: 'model_refusal_fallback',
        content: 'The model refused; the response was retried on Opus 5.',
        trigger: 'refusal',
        scope: 'local',
        original_model: 'claude-fable-5-1',
        fallback_model: 'claude-opus-5-5',
        uuid: 'mrf1',
      },
      {
        type: 'system',
        subtype: 'model_refusal_no_fallback',
        content: 'The model refused and no fallback is configured.',
        original_model: 'claude-opus-5-5',
        api_refusal_category: 'cyber',
        uuid: 'mrn1',
      },
      {
        type: 'system',
        subtype: 'model_consent_fallback',
        content: 'The session continues on the standard model.',
        choice: 'consent',
        original_model: 'claude-fable-5-1',
        fallback_model: 'claude-opus-5-5',
        persisted_as_default: true,
        uuid: 'mcf1',
      },
      {
        type: 'system',
        subtype: 'model_consent_fallback',
        content: 'The session continues on the standard model.',
        choice: 'cancelled',
        original_model: 'claude-fable-5-1',
        fallback_model: 'claude-opus-5-5',
        persisted_as_default: false,
        uuid: 'mcf2',
      },
    ]);

    expect(kinds(units), 'five swaps, five lines').toEqual([
      'notice',
      'notice',
      'notice',
      'notice',
      'notice',
    ]);

    const fallback = noticeOf(units[0]);
    expect(fallback?.severity, 'a swap is a warning').toBe('warning');
    expect(fallback?.mark).toBe('model_fallback');
    expect(fallback?.text, "the CLI's own line is the row's words").toBe(
      'Fable 5 is unavailable; continuing on Opus 5.',
    );
    expect(fallback?.fields, 'the open body names the swap').toEqual([
      { label: 'trigger', value: 'overloaded' },
      { label: 'original model', value: 'claude-fable-5-1' },
      { label: 'fallback model', value: 'claude-opus-5-5' },
    ]);
    expect(fallback?.raw, 'and the frame stays reachable').toContain('claude-fable-5-1');

    const refused = noticeOf(units[1]);
    expect(refused?.severity).toBe('warning');
    expect(refused?.mark).toBe('model_refusal_fallback');
    expect(refused?.fields, 'the refusal keeps its scope').toEqual([
      { label: 'trigger', value: 'refusal' },
      { label: 'original model', value: 'claude-fable-5-1' },
      { label: 'fallback model', value: 'claude-opus-5-5' },
      { label: 'scope', value: 'local' },
    ]);

    const bare = noticeOf(units[2]);
    expect(bare?.severity).toBe('warning');
    expect(bare?.mark).toBe('model_refusal_no_fallback');
    expect(bare?.fields, 'a refusal with no fallback still names why').toEqual([
      { label: 'original model', value: 'claude-opus-5-5' },
      { label: 'refusal category', value: 'cyber' },
    ]);

    const consent = noticeOf(units[3]);
    expect(consent?.severity).toBe('warning');
    expect(consent?.mark).toBe('model_consent_fallback');
    expect(consent?.fields, 'a default rewritten by the decline is named').toEqual([
      { label: 'original model', value: 'claude-fable-5-1' },
      { label: 'fallback model', value: 'claude-opus-5-5' },
      { label: 'persisted as default', value: 'true' },
    ]);

    const plain = noticeOf(units[4]);
    expect(plain?.mark).toBe('model_consent_fallback');
    expect(plain?.fields, 'an ordinary decline does not claim a default rewrite').toEqual([
      { label: 'original model', value: 'claude-fable-5-1' },
      { label: 'fallback model', value: 'claude-opus-5-5' },
    ]);
  });

  it('draws a memory recall as one line naming how many and which', () => {
    const paths = [
      '/home/you/.claude/projects/forge/memory/the-base-fetch-budget.md',
      '/home/you/.claude/projects/forge/memory/the-switch-watch.md',
    ];
    const units = fold([
      {
        type: 'system',
        subtype: 'memory_recall',
        mode: 'select',
        memories: paths.map((path) => ({ path, scope: 'personal' })),
        uuid: 'mr1',
      },
    ]);

    expect(kinds(units), 'one frame, one line').toEqual(['notice']);
    const recall = noticeOf(units[0]);
    expect(recall?.severity, 'a recall is information, not a warning').toBe('info');
    expect(recall?.mark).toBe('memory_recall');
    expect(recall?.text, 'the row counts the memories, not the paths twice').toBe(
      'Recalled 2 memories',
    );
    expect(recall?.fields, 'the open body names every path').toEqual([
      { label: 'path', value: paths[0] },
      { label: 'path', value: paths[1] },
    ]);

    const single = noticeOf(
      fold([
        {
          type: 'system',
          subtype: 'memory_recall',
          mode: 'select',
          memories: [{ path: paths[0], scope: 'personal' }],
          uuid: 'mr2',
        },
      ])[0],
    );
    expect(single?.text, 'one memory is singular').toBe('Recalled 1 memory');

    // A synthesized memory has a sentinel path and a body; the body is the
    // memory a reader can use, and it must not be hidden behind the count.
    const synth = noticeOf(
      fold([
        {
          type: 'system',
          subtype: 'memory_recall',
          mode: 'synthesize',
          memories: [
            {
              path: '<synthesis:DIR>',
              scope: 'organization',
              content: 'A distilled paragraph from the memory store.',
            },
          ],
          uuid: 'mr3',
        },
      ])[0],
    );
    expect(synth?.text).toBe('Recalled 1 memory');
    expect(synth?.fields, 'the body is drawn, and the sentinel is not a path').toEqual([
      { label: 'content', value: 'A distilled paragraph from the memory store.' },
    ]);

    const empty = noticeOf(
      fold([
        {
          type: 'system',
          subtype: 'memory_recall',
          mode: 'select',
          memories: [],
          uuid: 'mr4',
        },
      ])[0],
    );
    expect(empty?.text, 'an empty recall still draws a line').toBe('Recalled 0 memories');
    expect(empty?.fields, 'and carries no facts').toBeUndefined();
  });

  /**
   * **Every local-command shape draws one row.** The real 2.1.280 shape is a
   * `<command-name>` frame, then a `<local-command-stdout>` frame that carries
   * `commandRun` itself; the print names the command it belongs to, so a rule
   * that opened a row on `named` would draw two.
   */
  it('draws every local-command shape as one row', () => {
    const localCommand = (
      uuid: string,
      content: string,
      extra: Record<string, unknown> = {},
    ): unknown => ({
      type: 'system',
      subtype: 'local_command',
      content,
      level: 'info',
      ...extra,
      uuid,
    });
    const cases: Array<{
      name: string;
      frames: unknown[];
      verify: (units: Unit[], label: (message: string) => string) => void;
    }> = [
      {
        name: 'draws the real two-frame command as one row, even when the print names itself',
        frames: [
          localCommand('lc1', '<command-name>/usage</command-name>', {
            contextUsage: { percent: 12 },
            usageReport: { total_cost_usd: 1.23 },
          }),
          localCommand('lc2', '<local-command-stdout>Session cost: $1.23</local-command-stdout>', {
            commandRun: { command: 'usage', args: '--verbose' },
            contextUsage: { percent: 12 },
          }),
        ],
        verify: (units, label) => {
          expect(kinds(units), label('two frames, one command row')).toEqual(['notice']);
          const row = noticeOf(units[0]);
          expect(row?.severity, label('a local command is information')).toBe('info');
          expect(row?.mark, label('the local command mark')).toBe('local_command');
          expect(row?.text, label('the row names the command once, with the slash')).toBe(
            'Ran /usage',
          );
          expect(row?.fields, label('the print and the name frame together')).toEqual([
            { label: 'output', value: 'Session cost: $1.23' },
            { label: 'level', value: 'info' },
            { label: 'context usage', value: '{"percent":12}' },
            { label: 'usage report', value: '{"total_cost_usd":1.23}' },
            { label: 'args', value: '--verbose' },
          ]);
          expect(row?.raw, label('the name frame is reachable')).toContain('command-name');
          expect(row?.raw, label("and the print's own frame rides beside it")).toContain(
            '--verbose',
          );
        },
      },
      {
        name: 'draws the modern single-frame command, name and print together, as one row',
        frames: [
          localCommand(
            'lc12',
            '<command-name>/usage</command-name>' +
              '<local-command-stdout>Session cost: $1.23</local-command-stdout>',
            { commandRun: { command: 'usage' } },
          ),
        ],
        verify: (units, label) => {
          expect(kinds(units), label('one notice row')).toEqual(['notice']);
          const row = noticeOf(units[0]);
          expect(row?.text, label('the single frame names its command')).toBe('Ran /usage');
          expect(row?.fields, label('and keeps its print')).toContainEqual({
            label: 'output',
            value: 'Session cost: $1.23',
          });
        },
      },
      {
        name: 'draws the classic pair, a print with no commandRun, as one row',
        frames: [
          localCommand('lc3', '<command-name>/compact</command-name>'),
          localCommand('lc4', '<local-command-stdout>Compacted.</local-command-stdout>'),
        ],
        verify: (units, label) => {
          expect(kinds(units), label('one notice row')).toEqual(['notice']);
          const row = noticeOf(units[0]);
          expect(row?.text, label('the classic pair names its command')).toBe('Ran /compact');
          expect(row?.fields, label('and keeps its print')).toContainEqual({
            label: 'output',
            value: 'Compacted.',
          });
        },
      },
      {
        name: 'names a lone print from its commandRun, without the slash',
        frames: [
          localCommand('lc5', '<local-command-stdout>no name frame</local-command-stdout>', {
            commandRun: { command: 'usage', args: '--fast' },
          }),
        ],
        verify: (units, label) => {
          expect(kinds(units), label('one notice row')).toEqual(['notice']);
          const row = noticeOf(units[0]);
          expect(row?.text, label('the print names its own command, normalised')).toBe(
            'Ran /usage',
          );
          expect(row?.fields, label('and keeps its print')).toContainEqual({
            label: 'output',
            value: 'no name frame',
          });
        },
      },
      {
        name: 'reads the headless bare name and its args',
        frames: [localCommand('lc6', '/usage --fast')],
        verify: (units, label) => {
          const row = noticeOf(units[0]);
          expect(row?.text, label('a bare command line names the command and keeps its args')).toBe(
            'Ran /usage --fast',
          );
        },
      },
      {
        name: 'does not attach a print to an older command across another unit',
        frames: [
          localCommand('lc7', '<command-name>/usage</command-name>'),
          said([text('working')]),
          localCommand('lc8', '<local-command-stdout>late print</local-command-stdout>', {
            commandRun: { command: 'usage' },
          }),
        ],
        verify: (units, label) => {
          expect(
            kinds(units),
            label('the name row, the text, and the print as its own row'),
          ).toEqual(['notice', 'text', 'notice']);
          expect(
            noticeOf(units[0])?.fields?.some((field) => field.label === 'output'),
            label('the older command does not gain a late output'),
          ).toBe(false);
          expect(
            noticeOf(units[2])?.fields,
            label('the late print carries its output'),
          ).toContainEqual({ label: 'output', value: 'late print' });
        },
      },
      {
        name: 'spends the handle: a second print opens its own row',
        frames: [
          localCommand('lc9', '<command-name>/usage</command-name>'),
          localCommand('lc10', '<local-command-stdout>first</local-command-stdout>'),
          localCommand('lc11', '<local-command-stdout>second</local-command-stdout>', {
            commandRun: { command: 'usage' },
          }),
        ],
        verify: (units, label) => {
          expect(kinds(units), label('the first command and the second print')).toEqual([
            'notice',
            'notice',
          ]);
          expect(
            noticeOf(units[0])?.fields?.filter((field) => field.label === 'output'),
            label('the first row keeps one output'),
          ).toEqual([{ label: 'output', value: 'first' }]);
          expect(
            noticeOf(units[1])?.fields,
            label('the second print carries its output'),
          ).toContainEqual({ label: 'output', value: 'second' });
        },
      },
    ];
    for (const { name, frames, verify } of cases) {
      verify(fold(frames), (message) => `${name}: ${message}`);
    }
  });

  it('draws a development-intent fact as one low-key line', () => {
    const units = fold([
      {
        type: 'system',
        subtype: 'dev_intent',
        kind: 'android_app',
        trigger: 'android_manifest',
        uuid: 'di1',
      },
    ]);

    expect(kinds(units), 'one frame, one line').toEqual(['notice']);
    const intent = noticeOf(units[0]);
    expect(intent?.severity, 'a project fact is quiet').toBe('info');
    expect(intent?.mark).toBe('dev_intent');
    expect(intent?.text, 'the kind in words').toBe('Project: Android app');
    expect(intent?.fields, 'the evidence the scan fired on').toEqual([
      { label: 'trigger', value: 'android_manifest' },
    ]);

    const ios = noticeOf(
      fold([
        {
          type: 'system',
          subtype: 'dev_intent',
          kind: 'ios_app',
          trigger: 'xcode_project',
          uuid: 'di2',
        },
      ])[0],
    );
    expect(ios?.text, 'the other known kind reads in words too').toBe('Project: iOS app');

    const other = noticeOf(
      fold([
        {
          type: 'system',
          subtype: 'dev_intent',
          kind: 'vision_os',
          trigger: 'project_scan',
          uuid: 'di3',
        },
      ])[0],
    );
    expect(other?.text, 'a kind this build has no word for is named as itself').toBe(
      'Project: vision_os',
    );
  });

  it('gives a refusal fallback with no words a sentence of its own', () => {
    const row = noticeOf(
      fold([
        {
          type: 'system',
          subtype: 'model_refusal_fallback',
          trigger: 'refusal',
          direction: 'retry',
          original_model: 'claude-fable-5-1',
          fallback_model: 'claude-opus-5-5',
          uuid: 'milent',
        },
      ])[0],
    );

    expect(row?.text, 'the row never draws blank when the frame carries no content').toBe(
      'The session changed model.',
    );
  });

  it('draws a notification, warning only when its priority is immediate', () => {
    const units = fold([
      {
        type: 'system',
        subtype: 'notification',
        text: 'a stop hook errored',
        priority: 'immediate',
        uuid: 'n1',
      },
      { type: 'system', subtype: 'notification', text: 'the queue drained', uuid: 'n2' },
    ]);

    expect(kinds(units), 'both draw').toEqual(['notice', 'notice']);
    expect(noticeOf(units[0])?.severity, 'an immediate one is a warning').toBe('warning');
    expect(noticeOf(units[0])?.text).toBe('a stop hook errored');
    expect(noticeOf(units[0])?.fields).toEqual([
      { label: 'text', value: 'a stop hook errored' },
      { label: 'priority', value: 'immediate' },
    ]);
    expect(noticeOf(units[1])?.severity, 'the ordinary one is informational').toBe('info');
    expect(noticeOf(units[1])?.mark).toBe('notification');
    expect(noticeOf(units[1])?.fields, 'an absent priority draws no empty fact').toEqual([
      { label: 'text', value: 'the queue drained' },
    ]);
  });

  it('draws a system subtype it does not know, and stays silent for one drawn elsewhere', () => {
    const future = fold([{ type: 'system', subtype: 'future_state', uuid: 'f1' }]);
    expect(kinds(future), 'a subtype the CLI adds still draws').toEqual(['notice']);
    expect(noticeOf(future[0])?.mark).toBe('future_state');
    expect(noticeOf(future[0])?.text).toBe('unhandled frame: system/future_state');
    expect(
      noticeOf(future[0])?.fields,
      'a frame carrying nothing but its identity draws no empty fact list',
    ).toBeUndefined();

    // An unmodelled subtype that DOES carry fields draws them as the body,
    // named in words rather than left as the wire's spelling.
    const timed = fold([
      { type: 'system', subtype: 'turn_duration', durationMs: 4210, messageCount: 4, uuid: 't1' },
    ]);
    expect(noticeOf(timed[0])?.fields).toEqual([
      { label: 'duration ms', value: '4210' },
      { label: 'message count', value: '4' },
    ]);

    const elsewhere = fold([
      { type: 'system', subtype: 'background_tasks_changed', tasks: [], uuid: 'b1' },
      { type: 'system', subtype: 'init', uuid: 'i1' },
      // **A dispatch's progress is its card's**, so the chat draws nothing
      // for its ticks; one row per tool use would bury the turn.
      {
        type: 'system',
        subtype: 'task_progress',
        task_id: 't-1',
        description: 'Running Echo a test string',
        usage: { total_tokens: 10340, tool_uses: 1, duration_ms: 1848 },
        last_tool_name: 'Bash',
        uuid: 'p1',
      },
    ]);
    expect(kinds(elsewhere), 'a list another surface draws, and the handshake').toEqual([]);

    // **A Workflow call builds no card**, so its progress has no other surface
    // and keeps drawing here rather than vanishing.
    const workflow = fold([
      {
        type: 'system',
        subtype: 'task_progress',
        task_id: 'w-1',
        description: 'Fanout: ping',
        summary: 'Fan out two trivial agents',
        workflow_progress: [
          { type: 'workflow_phase', index: 1, title: 'Fanout' },
          {
            type: 'workflow_agent',
            index: 1,
            label: 'ping',
            state: 'done',
            tokens: 9072,
          },
        ],
        uuid: 'w1',
      },
    ]);
    expect(kinds(workflow), 'no card exists to carry it').toEqual(['notice']);
    expect(noticeOf(workflow[0])?.text).toBe('unhandled frame: system/task_progress');
  });

  it("draws a closed turn's unanswered question as a card, not a call row", () => {
    // The turn closed and the dock cleared without an answer, so the card is
    // the question's only trace: it keeps the words the reader was asked,
    // where the call leaf named only the tool. The mark says what the cleared
    // dock would otherwise leave ambiguous: nobody replied, it did not fail.
    const asked = said([
      use('toolu_q', 'AskUserQuestion', {
        questions: [
          { question: 'which way?', options: [{ label: 'a' }, { label: 'b' }] },
          { question: 'and how fast?', options: [{ label: 'now' }] },
        ],
      }),
    ]);

    const units = fold([asked], null, false, true);
    expect(kinds(units), 'the card, with no call row beside it').toEqual(['question']);
    const card = units[0];
    const pairs = card?.kind === 'question' ? card.asked : [];
    expect(
      pairs.map((pair) => pair.question),
      'every question it asked',
    ).toEqual(['which way?', 'and how fast?']);
    expect(
      pairs.map((pair) => pair.state),
      'each marked unanswered',
    ).toEqual(['unanswered', 'unanswered']);
    expect(pairs[0]?.picked_labels, 'with nothing picked').toEqual([]);
    expect(pairs[0]?.typed_note, 'and nothing typed').toBeNull();
  });

  it('draws the call row for a question that asked nothing', () => {
    // A closed turn with no readable questions has no card to build; the leaf
    // named the call, where an empty card would draw nothing at all.
    const asked = said([use('toolu_q', 'AskUserQuestion', { questions: [] })]);

    expect(kinds(fold([asked], null, false, true)), 'the call row draws').toEqual(['leaves']);
  });
});

/**
 * The CLI's own repository events, which now belong to the working-tree strip:
 * a mutation is the tree's own news, and a published change's state is its PR
 * row. The conversation keeps only the four transitions a reader would
 * otherwise miss.
 */
describe("the CLI's repository events", () => {
  it('keeps a tree mutation off the conversation, where the strip carries it', () => {
    const units = fold([
      { type: 'system', subtype: 'vcs_state_changed', kind: 'commit', branch: 'main', uuid: 'v1' },
      { type: 'system', subtype: 'vcs_state_changed', kind: 'push', branch: 'main', uuid: 'v2' },
      { type: 'system', subtype: 'vcs_state_changed', kind: 'merge', uuid: 'v3' },
      {
        type: 'system',
        subtype: 'vcs_state_changed',
        kind: 'checkout',
        branch: 'topic',
        uuid: 'v4',
      },
    ]);

    expect(units, "the tree event is the strip's line, not a conversation row").toEqual([]);
  });

  it('draws the four transitions a reader would miss, and leaves the rest to the PR row', () => {
    const units = fold([
      {
        type: 'system',
        subtype: 'code_change_published',
        provider: 'github',
        url: 'https://github.com/example/example/pull/123',
        repo: 'example/example',
        identifier: '123',
        action: 'created',
        branch: 'main',
        uuid: 'c1',
      },
      {
        type: 'system',
        subtype: 'code_change_published',
        provider: 'gitlab',
        url: 'https://gitlab.com/group/proj/-/merge_requests/45',
        repo: 'group/proj',
        identifier: '45',
        action: 'merged',
        uuid: 'c2',
      },
      {
        type: 'system',
        subtype: 'code_change_published',
        provider: 'github',
        url: 'https://github.com/team/app/pull/11',
        repo: 'team/app',
        identifier: '11',
        action: 'closed',
        uuid: 'c3',
      },
      {
        type: 'system',
        subtype: 'code_change_published',
        provider: 'github',
        url: 'https://github.com/example/example/pull/12',
        repo: 'example/example',
        identifier: '12',
        action: 'reopened',
        uuid: 'c4',
      },
      {
        type: 'system',
        subtype: 'code_change_published',
        provider: 'github',
        url: 'https://github.com/example/example/pull/123',
        repo: 'example/example',
        identifier: '123',
        action: 'edited',
        uuid: 'c5',
      },
      {
        type: 'system',
        subtype: 'code_change_published',
        provider: 'github',
        repo: 'example/example',
        identifier: '123',
        uuid: 'c6',
      },
      {
        type: 'system',
        subtype: 'code_change_published',
        provider: 'github',
        url: 'https://github.com/example/example/pull/123',
        repo: 'example/example',
        identifier: '123',
        action: 'pushed',
        uuid: 'c7',
      },
    ]);

    expect(units.map((unit) => noticeOf(unit)?.text)).toEqual([
      'PR #123 created in example/example',
      'MR #45 merged in group/proj',
      'PR #11 closed in team/app',
      'PR #12 reopened in example/example',
    ]);
    expect(noticeOf(units[0])?.sub, 'the URL is what a reader opens').toBe(
      'https://github.com/example/example/pull/123',
    );
    expect(noticeOf(units[0])?.mark).toBe('code_change_published');
    expect(noticeOf(units[0])?.fields, "the frame's own fields stay reachable").toEqual([
      { label: 'action', value: 'created' },
      { label: 'provider', value: 'github' },
      { label: 'repository', value: 'example/example' },
      { label: 'change', value: '123' },
      { label: 'branch', value: 'main' },
      { label: 'url', value: 'https://github.com/example/example/pull/123' },
    ]);
    expect(
      noticeOf(units[0])?.raw,
      'the frame itself stays reachable, which is rule 25 for these rows',
    ).toContain('"identifier":"123"');
  });
});

describe('a page facts object kept across publishes', () => {
  it('reuses the previous object while the facts hold and replaces it on a change', () => {
    const first = pageFactsOf([
      { messages: [said([use('toolu_task', 'Task', { description: 'review' })])] },
    ]);
    expect(first.dispatches.size, 'precondition: the page carries a dispatch').toBe(1);

    const same = pageFactsOf([
      { messages: [said([use('toolu_task', 'Task', { description: 'review' })])] },
    ]);
    expect(same, 'precondition: a re-derive is a fresh object').not.toBe(first);
    expect(heldFacts(first, same), 'unchanged content keeps the first object').toBe(first);

    const changed = pageFactsOf([
      { messages: [said([use('toolu_task', 'Task', { description: 'review' })])] },
      { messages: [said([use('toolu_task_2', 'Task', { description: 'second' })])] },
    ]);
    expect(changed, 'a new fact is a new object').not.toBe(first);
    expect(heldFacts(first, changed), 'and the change reaches the memo').toBe(changed);
  });

  it('re-folds only the turns that read the changed fact', () => {
    const a = { messages: [said([use('c-a', 'Bash', { command: 'ls' })])] };
    const child = { messages: [said([use('c-b', 'Task', { description: 'review' })])] };
    const notice = {
      messages: [
        heard([
          text(
            '<task-notification>\n<tool-use-id>c-b</tool-use-id>\n<status>completed</status>\n' +
              '<summary>Agent "Review" finished</summary>\n</task-notification>',
          ),
        ]),
      ],
    };
    const before = pageFactsOf([a]);
    const after = pageFactsOf([a, child]);
    expect(after.dispatches.has('c-b'), 'precondition: the new fact names the dispatch').toBe(true);

    const kept = turnFold(a, null, false, true, before);
    expect(
      turnFold(a, null, false, true, after),
      'a turn naming no changed id reuses its fold',
    ).toBe(kept);
    const named = turnFold(notice, null, false, true, before);
    expect(
      turnFold(notice, null, false, true, after),
      'a turn naming the changed id folds afresh',
    ).not.toBe(named);
  });

  it('invalidates a turn for every carrier and fact kind a changed call id can take', () => {
    const factsOf = (patch: Partial<PageFacts> = {}): PageFacts => ({
      settled: new Map(),
      drawn: new Set(),
      dispatches: new Set(),
      vaultAskPending: false,
      vaultCalls: new Set(),
      ...patch,
    });
    const none = factsOf();

    const system = {
      messages: [
        {
          type: 'system',
          subtype: 'task_notification',
          task_id: 't-sys',
          tool_use_id: 'c-sys',
          status: 'completed',
          summary: 'done',
          output_file: '',
          uuid: 'n-sys',
          session_id: 's',
        },
      ],
    };
    const queued = {
      messages: [
        heard([
          {
            type: 'queued_command',
            commandMode: 'task-notification',
            prompt:
              '<task-notification>\n<tool-use-id>c-q</tool-use-id>\n<status>completed</status>\n' +
              '<summary>done</summary>\n</task-notification>',
          },
        ]),
      ],
    };
    const result = {
      messages: [
        heard([{ type: 'tool_result', tool_use_id: 'c-res', content: 'ok', is_error: false }]),
      ],
    };
    for (const [label, turn, id] of [
      ['system notice', system, 'c-sys'],
      ['queued notice', queued, 'c-q'],
      ['tool result', result, 'c-res'],
    ] as const) {
      const first = turnFold(turn, null, false, true, none);
      const after = factsOf({ dispatches: new Set([id]) });
      expect(turnFold(turn, null, false, true, after), `${label} carrier invalidates`).not.toBe(
        first,
      );
    }

    const call = { messages: [said([use('c-settled', 'Bash', { command: 'ls' })])] };
    const firstCall = turnFold(call, null, false, true, none);
    expect(
      turnFold(call, null, false, true, factsOf({ settled: new Map([['c-settled', 't1']]) })),
      'a settled fact invalidates the call that reads it',
    ).not.toBe(firstCall);

    const stop = { messages: [said([use('c-stop', 'TaskStop', { task_id: 't1' })])] };
    const firstStop = turnFold(stop, null, false, true, none);
    expect(
      turnFold(stop, null, false, true, factsOf({ drawn: new Set(['c-stop']) })),
      'a drawn stop fact invalidates the stop that reads it',
    ).not.toBe(firstStop);
  });

  it('re-folds a turn when the vault pending fact flips, swapping waiting for running', () => {
    const vaultTurn = (): { messages: unknown[] } => ({
      messages: [
        said([
          use('c-vault', 'vault__batch', {
            actions: [{ tool: 'vault__update', args: { id: 'cipher-bank' } }],
          }),
        ]),
      ],
    });
    const facts = (vaultAskPending: boolean): PageFacts => ({
      settled: new Map(),
      drawn: new Set(),
      dispatches: new Set(),
      vaultAskPending,
      vaultCalls: new Set(['c-vault']),
    });
    const chips = (units: Unit[]): string[] =>
      units.flatMap((unit) =>
        callsOf(unit).flatMap((call) => (call.leaf.forge?.chips ?? []).map((chip) => chip.text)),
      );
    const turn = vaultTurn();
    const waiting = turnFold(turn, null, true, false, facts(true));
    expect(chips(waiting), 'while the ask is pending the call waits').toEqual([
      'waiting for your approval',
    ]);
    // The memo side of the vault-call guard: the memo that folded the waiting
    // turn still names the call when the new facts no longer list it.
    const memoOnly = turnFold(turn, null, true, false, {
      ...facts(false),
      vaultCalls: new Set(),
    });
    expect(chips(memoOnly), 'the memo-side vault call check re-folds the turn').toEqual([
      'running',
    ]);
    const running = turnFold(vaultTurn(), null, true, false, facts(false));
    expect(chips(running), 'the same turn re-folds once the ask resolves').toEqual(['running']);

    const plain = {
      messages: [said([use('c-bash', 'Bash', { command: 'ls' })])],
    };
    const plainFold = turnFold(plain, null, true, false, facts(true));
    expect(
      turnFold(plain, null, true, false, facts(false)),
      'a turn with no vault call keeps its memo across a flag flip',
    ).toBe(plainFold);
  });
});

describe("a Bash call's edit diff, live and replayed", () => {
  const frames = (): unknown[] => [
    said([use('toolu_bash_diff', 'Bash', { command: 'bun run scripts/retune-chat.ts' })], {
      uuid: 'a-diff',
    }),
    heard([result('toolu_bash_diff', 'retuned 3 files')], {
      uuid: 'u-diff',
      tool_use_result: {
        bashEditDiff: {
          files: [
            {
              filePath: 'src/a.ts',
              hunks: [
                {
                  oldStart: 1,
                  oldLines: 2,
                  newStart: 1,
                  newLines: 2,
                  lines: [' keep', '-old', '+new'],
                },
              ],
            },
            {
              filePath: 'src/b.ts',
              created: true,
              hunks: [{ oldStart: 0, oldLines: 0, newStart: 1, newLines: 1, lines: ['+fresh'] }],
            },
          ],
          changedFiles: ['src/a.ts', 'src/b.ts'],
        },
      },
    }),
  ];

  it('folds the live user frame and the replayed transcript record to the same leaf and figure', () => {
    const live = callsOf(fold(frames(), null, true, false)[0])[0]?.leaf;
    const replay = callsOf(fold(structuredClone(frames()), null, false, true)[0])[0]?.leaf;
    expect(live, 'precondition: the live fold drew the Bash call').toBeDefined();
    expect(replay, 'precondition: the replayed fold drew the Bash call').toBeDefined();
    expect(live?.bashDiff, 'both paths carry the parsed diff').toEqual(replay?.bashDiff);
    expect(live?.bashDiff ?? null, 'the record parsed into a diff').not.toBeNull();
    expect(live?.body, 'the output body matches').toEqual(replay?.body);
    expect(bashDiffFigure(live?.bashDiff ?? null), 'the live figure').toBe(
      '2 files \u{b7} +2 \u{2212}1',
    );
    expect(bashDiffFigure(replay?.bashDiff ?? null), 'the replayed figure is the same').toBe(
      '2 files \u{b7} +2 \u{2212}1',
    );
  });
});
