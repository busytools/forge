import { readFileSync } from 'node:fs';

import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';

import { beingWritten, type Turn as HeldTurn } from './conversation';
import Turn from './Turn.svelte';
import { fold } from './units';

/** A turn holding `messages`, drawn as the page draws it. */
const draw = (...messages: unknown[]): string =>
  render(Turn, { props: { turn: { key: 't1', messages, live: false } as HeldTurn } }).body;

/** The same turn while its frames are still arriving. */
const live = (...messages: unknown[]): string =>
  render(Turn, { props: { turn: { key: 't1', messages, live: true } as HeldTurn } }).body;

/** The same turn as a page carried it, while the seat says a turn is running. */
const seatRunning = (...messages: unknown[]): string =>
  render(Turn, {
    props: { turn: { key: 't1', messages, live: false, running: true } as HeldTurn },
  }).body;

/** One assistant message carrying prose and the counters of its own call. */
const working = {
  type: 'assistant',
  uuid: 'a1',
  timestamp: '2026-10-01T06:00:00Z',
  message: {
    id: 'm1',
    role: 'assistant',
    model: 'claude-opus-5',
    content: [{ type: 'text', text: 'working' }],
    usage: {
      input_tokens: 100,
      output_tokens: 20,
      cache_read_input_tokens: 1000,
      cache_creation_input_tokens: 0,
    },
  },
};

const prompt = (text: string): unknown => ({
  type: 'user',
  message: { role: 'user', content: [{ type: 'text', text }] },
  uuid: 'u1',
});

const said = (content: unknown[], id = 'm1'): unknown => ({
  type: 'assistant',
  message: { id, role: 'assistant', model: 'claude-opus-5', content },
});

const use = (id: string, name: string, input: unknown): unknown => ({
  type: 'tool_use',
  id,
  name,
  input,
});

const result = (id: string, value: string, record?: unknown): unknown => ({
  type: 'user',
  message: { role: 'user', content: [{ type: 'tool_result', tool_use_id: id, content: value }] },
  uuid: `r-${id}`,
  ...(record === undefined ? {} : { tool_use_result: record }),
});

/** The frame a turn ends on, which is the only carrier of a session cost. */
const ended = (uuid: string, total: number): unknown => ({
  type: 'result',
  uuid,
  duration_ms: 1000,
  duration_api_ms: 500,
  total_cost_usd: total,
  usage: {},
});

/**
 * The key of each report row a fold draws for this turn, oldest first.
 *
 * Asked of the fold rather than written out, because the key is the fold's own
 * - a fixture naming one would be asserting the name rather than the row.
 */
const reportKeys = (turn: HeldTurn): string[] =>
  fold(turn.messages, null, beingWritten(turn))
    .filter((unit) => unit.kind === 'report')
    .map((unit) => unit.key);

/** Everything between two tags, so an assertion reads a row rather than a page. */
const between = (body: string, from: string, to: string): string => {
  const start = body.indexOf(from);
  const end = body.indexOf(to, start + 1);
  return start === -1 ? '' : body.slice(start, end === -1 ? undefined : end);
};

describe('one turn, as the page draws it', () => {
  /**
   * **Every row carries the fold's own key**, which is what the column's anchor
   * finds the reader's row by when the layout moves under them
   * (`chat/anchor.ts`): a row measures taller as its stretch is corrected, and
   * without a key on the row there is nothing to put the reader back on.
   */
  it("carries each unit's key on the row, for the column's anchor", () => {
    const whose = {
      type: 'user',
      uuid: 'u1',
      message: { role: 'user', content: [{ type: 'text', text: 'what is this' }] },
    };
    const body = draw(whose, said([{ type: 'text', text: 'one line of prose' }]));

    // Both attributes on the same div, in whichever order the renderer writes
    // them: the order is not this test's business, the pairing is.
    const carrying = (name: string): RegExp =>
      new RegExp(`<div\\b(?=[^>]*\\bclass="${name}")(?=[^>]*\\bdata-k="[^"]+")[^>]*>`);

    expect(body, "the reader's own row carries its key").toMatch(carrying('mine'));
    expect(body, 'and the work rows theirs').toMatch(carrying('unit'));
    // **And each carries its turn's key too**: the fold names an id-less frame
    // within its own turn, so two turns can carry the same unit key and an
    // unprefixed lookup could hold a row of the wrong one.
    expect(body, "the row's key is its turn's").toContain('data-k="t1:');
  });

  it('draws what the reader said, and the work under it', () => {
    const body = draw(
      prompt('run the gate'),
      // The call rides inside the assistant's own content, which is the shape
      // the wire uses: a message is a frame, and its blocks are what it said
      // and what it called.
      said([
        { type: 'text', text: 'running it now' },
        use('c1', 'Bash', { command: 'just check' }),
      ]),
      result('c1', 'all green'),
    );

    // The reader's turn carries no label: the rule beside it is the
    // attribution, which is the design's own decision rather than a missing
    // word.
    const mine = between(body, '<div class="mine"', '</div>');
    expect(mine).toContain('run the gate');
    expect(mine, 'and nothing in it names the speaker').not.toMatch(/you|user|prompt/i);
    expect(
      between(body, '<div class="work">', '<details'),
      'the work block draws the prose',
    ).toContain('running it now');
    expect(body).toContain('just check');
  });

  it('draws what the reader typed as the document the terminal draws', () => {
    // The view this client replaced sent a user block through the same
    // markdown path it sent an assistant's, so a heading someone types arrives
    // as a heading and a fence as the page's own code panel. The issue names
    // the shapes where the two readings diverge most - a fence, an inline
    // span, and a fence that never closes, which in a prompt is normal rather
    // than an error.
    const body = draw(prompt('Run this:\n\n```sh\njust check\n```\n\nand read `out`.'));

    expect(body, 'a fence in what the reader typed draws as the code panel').toContain(
      'class="code panel"',
    );
    expect(body, 'and an inline span draws as a code span').toContain('<code>out</code>');
    expect(body, 'and the words are still there').toContain('just check');
  });

  it('keeps the newlines a reader typed, which assistant prose does not', () => {
    // The split the view this client replaced kept: a user block goes through
    // the same path with its newlines preserved, an assistant block without
    // them. A prompt is usually several lines, so this is the shape a person
    // meets first.
    const typed = draw(prompt('first line\nsecond line'));
    const answered = draw(said([{ type: 'text', text: 'first line\nsecond line' }]));

    expect(typed, 'the break the reader typed survives').toContain('<br>');
    expect(answered, 'and the assistant prose still joins').not.toContain('<br>');
  });

  /**
   * **A text block with no words draws nothing.** The fold pushed a row for
   * every text block it met, so an empty or whitespace-only one drew a band
   * of blank space the frame never carried - a reader's empty block drew the
   * `.mine` inset, a reply's drew a prose line of air (the maintainer,
   * 2026-12-04).
   */
  it('draws nothing for a text block with no words', () => {
    expect(draw(said([{ type: 'text', text: '' }])), 'an empty reply draws no line').not.toContain(
      'class="prose"',
    );
    expect(
      draw(said([{ type: 'text', text: '\n \n' }])),
      'nor a whitespace-only one',
    ).not.toContain('class="prose"');
    expect(draw(prompt('')), "an empty reader's block draws no row").not.toContain('class="mine"');
    expect(draw(prompt(' \n ')), 'nor a whitespace-only one').not.toContain('class="mine"');
  });

  /**
   * The control for the skip above: a block that came with a file is that
   * file's only carrier, so an empty text block holding one still draws -
   * skipping it would drop the attachment the frame carried (rule 25).
   */
  it("keeps a reader's row when a file came with no words", () => {
    const attached = {
      type: 'user',
      message: {
        role: 'user',
        content: [
          { type: 'text', text: '' },
          {
            type: 'image',
            source: {
              type: 'base64',
              media_type: 'image/png',
              data: 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=',
            },
          },
        ],
      },
      uuid: 'u9',
    };

    const body = draw(attached);
    expect(body, 'the row still draws for its file').toContain('class="mine"');
    expect(body, 'and the file is still named').toContain('image/png');
  });

  /**
   * **A notice's title is its one line.** The informational and task-ending
   * carriers pass frame text through, and a leading or trailing newline then
   * drew an empty line box above or below the words (the maintainer,
   * 2026-12-04). The fold trims the title, so the row measures its line.
   */
  it('draws a notice title trimmed, so an edge newline draws no line box', () => {
    const body = draw(
      {
        type: 'system',
        subtype: 'task_notification',
        summary: '\nA background command completed\n',
        uuid: 'n1',
      },
      { type: 'system', subtype: 'informational', content: '\nGoal cleared\n', uuid: 'n2' },
    );
    const titles = [...body.matchAll(/<span class="tn">([\s\S]*?)<\/span>/g)].map(
      (hit) => hit[1] ?? '',
    );
    expect(titles, 'both notice titles drew').toHaveLength(2);
    expect(titles, 'the task ending draws its summary, trimmed').toContain(
      'A background command completed',
    );
    expect(titles, 'the informational line draws trimmed too').toContain('Goal cleared');
  });

  /** An informational frame with no words at all still draws (rule 25), as
   * the frame it is rather than as a blank notice line. */
  it('draws an informational frame with no words as the frame, not a blank line', () => {
    const body = draw({
      type: 'system',
      subtype: 'informational',
      content: '\n \n',
      uuid: 'i1',
    });
    expect(body, 'the frame is still on the page').toContain(
      'unhandled frame: system/informational',
    );
  });

  /** The machinery's own line is trimmed at the fold, so neither its row nor
   * its open body carries the frame's edge newlines. */
  it("trims the machinery's own line", () => {
    const nudge = {
      type: 'user',
      uuid: 'forge_nudge_kick',
      message: {
        role: 'user',
        content: [{ type: 'text', text: '\n\nKick: pick up the row\n' }],
      },
    };
    const draft = { key: 't1', messages: [nudge], live: false } as HeldTurn;
    const rows = fold(draft.messages, null, beingWritten(draft)).flatMap((unit) =>
      unit.kind === 'leaves' ? unit.rows : [],
    );
    const saidRow = rows.find((row) => row.tag === 'nudge');
    expect(saidRow?.text, 'the row carries the trimmed words').toBe('Kick: pick up the row');
  });

  /**
   * **Every provisional carrier's title is trimmed at the fold.** api_error,
   * notification, model_fallback and permission_denied pass frame text into a
   * title under `pre-line`, so an edge newline in any of them drew an empty
   * line box inside the row (the maintainer, 2026-12-04).
   */
  it('trims a provisional notice title, so an edge newline draws no line box', () => {
    const body = draw(
      {
        type: 'system',
        subtype: 'permission_denied',
        tool_name: '\nBash\n',
        message: '\nContains simple_expansion\n',
        uuid: 'p1',
      },
      {
        type: 'system',
        subtype: 'api_error',
        error: { formatted: '\n502 upstream request failed\n', status: 502 },
        level: 'error',
        retryAttempt: 1,
        maxRetries: 300,
        retryInMs: 570,
        uuid: 'e1',
      },
      {
        type: 'system',
        subtype: 'model_fallback',
        content: '\nFable 5 is unavailable; continuing on Opus 5.\n',
        uuid: 'm1',
      },
      {
        type: 'system',
        subtype: 'notification',
        text: '\nNear rate-limit threshold.\n',
        uuid: 'n1',
      },
    );
    const titles = [...body.matchAll(/<span class="tn">([\s\S]*?)<\/span>/g)].map(
      (hit) => hit[1] ?? '',
    );
    expect(titles.length, 'all four carriers drew').toBe(4);
    for (const title of titles) {
      expect(title, 'no title carries an edge newline').toBe(title.trim());
    }
    expect(titles).toContain('Bash refused: Contains simple_expansion');
    expect(titles).toContain('502 upstream request failed HTTP 502');
    expect(titles).toContain('Fable 5 is unavailable; continuing on Opus 5.');
    expect(titles).toContain('Near rate-limit threshold.');
  });

  /**
   * **The refusal's reason is the first NON-BLANK of `message` and
   * `decision_reason`** (the maintainer, 2026-12-04): `??` kept an
   * empty-string message and swallowed a reason that was there, where the
   * call row's reason and the notice's own reason fact each read the first
   * of the two that says anything. **The fields read the same first
   * NON-BLANK**, so the reason fact cannot vanish where the title names it:
   * the old expression kept an empty `decision_reason` and dropped the
   * message that says the reason.
   */
  it('draws a refusal on the first non-blank of its two reasons', () => {
    const denied = {
      type: 'system',
      subtype: 'permission_denied',
      tool_name: 'Bash',
      message: '',
      decision_reason: 'denied by policy',
      uuid: 'p2',
    };
    const body = draw(denied);
    expect(body, 'the reason the frame carried draws in the title').toContain(
      'Bash refused: denied by policy',
    );
    const inverse = { ...denied, message: 'denied by policy', decision_reason: '' };
    const withFields = draw(inverse);
    expect(withFields, 'the reason fact carries the message the title took').toContain(
      '<span class="k">reason</span><span class="v">denied by policy</span>',
    );
  });

  /**
   * **A turn failure is one line** (the maintainer, 2026-12-04): the head and the
   * diagnostic join with a separator, a diagnostic's interior newline
   * collapsed, so the notice title draws one line and no empty line box. A
   * failure with no head and an error draws the error in the head's slot -
   * never a separator promising a head that is not there.
   */
  it('draws a turn failure as one line, its diagnostic joined', () => {
    const failed = {
      type: 'result',
      uuid: 'r1',
      is_error: true,
      subtype: 'error_during_execution',
      errors: ['aborted_streaming\n[ede_diagnostic] result_type=user last_content_type=n/a'],
      terminal_reason: 'aborted_streaming',
      duration_ms: 1000,
      duration_api_ms: 500,
      usage: {},
    };
    const body = draw(said([{ type: 'text', text: 'one line of prose' }]), failed);
    const at = body.indexOf('Turn failed:');
    const title = body.slice(at, body.indexOf('</span>', at));
    expect(title, 'the head and the diagnostic join with a separator').toBe(
      'Turn failed: error_during_execution \u{b7} aborted_streaming - aborted_streaming [ede_diagnostic] result_type=user last_content_type=n/a',
    );
    expect(title, 'and no newline survives into the title').not.toContain('\n');
  });

  /**
   * **The orphan skill body is the one plain carrier allowed its breaks**
   * (the maintainer, 2026-12-04): with no heading and no call waiting for it,
   * a skill's body draws as a plain notice marked `multiline`, its text
   * trimmed, so the body keeps its lines while its edges draw no empty line.
   */
  it('marks the orphan skill body as one plain carrier keeping its breaks', () => {
    const orphan = {
      type: 'user',
      uuid: 'forge_nudge_orphan',
      isMeta: true,
      message: {
        role: 'user',
        content: [{ type: 'text', text: 'first line of the skill\nsecond line of the skill' }],
      },
    };
    const draft = { key: 't1', messages: [orphan], live: false } as HeldTurn;
    const units = fold(draft.messages, null, beingWritten(draft));
    const notice = units.find((unit) => unit.kind === 'notice');
    expect(
      notice?.kind === 'notice' ? notice.notice.multiline : null,
      'the marker rides the notice',
    ).toBe(true);
    expect(
      notice?.kind === 'notice' ? notice.notice.text : '',
      'and the text is the body, trimmed',
    ).toBe('first line of the skill\nsecond line of the skill');
    const body = draw(orphan);
    expect(body, 'the plain row wears the marker class').toContain('leaf nrow multiline');
  });

  it('draws what the model thought as a collapsed row carrying its words joined', () => {
    // The view this client replaced rendered no thinking text at all - its arm
    // set a status and traced a count - so this is the client beyond it rather
    // than beside it, in that view's own collapsed vocabulary: the row carries
    // the thought joined into one line, and the layout breaks it at the row's
    // width, where a reader expects the row to end.
    const body = draw(
      said([
        {
          type: 'thinking',
          thinking: 'first the model wondered\nand then it kept going',
          signature: 'sig',
        },
      ]),
    );

    // The summary alone, because the words are in the body too: an assertion on
    // the whole render passes whether or not the row carries them.
    const at = body.indexOf('<span class="tn">');
    const summary = body.slice(at, body.indexOf('</summary>', at));
    expect(summary, 'the row leads with the thought joined, not cut at its newline').toContain(
      'first the model wondered and then it kept going',
    );
    expect(summary, 'and carries the shared disclosure chevron').toContain('#i-chev');
    expect(body, 'with the whole of it inside').toContain('and then it kept going');
  });

  it("draws a hook's own run as the row the fold made, closed on its first line", () => {
    // The wiring is one line in this component's arm list, and nothing else
    // here covers it: the row's own tests render it directly, and axe sees it
    // through the page rather than through this turn. A hook outside a session
    // start is the row on its own; the start's own arm is asserted below.
    const body = draw(
      {
        type: 'system',
        subtype: 'hook_started',
        hook_id: 'h1',
        hook_name: 'PostToolUse:Edit',
        hook_event: 'PostToolUse',
        uuid: 'h1',
      },
      {
        type: 'system',
        subtype: 'hook_response',
        hook_id: 'h1',
        hook_name: 'PostToolUse:Edit',
        hook_event: 'PostToolUse',
        output: 'format check failed',
        stdout: 'format check failed',
        stderr: '',
        exit_code: 2,
        outcome: 'error',
        uuid: 'h2',
      },
    );

    expect(body, 'the run is a row of the turn rather than a drop').toContain(
      'class="leaf hookrow"',
    );
    // The summary alone, because the output is in the body too: an assertion on
    // the whole render passes whether or not the first line reached the row.
    const at = body.indexOf('<summary');
    const summary = body.slice(at, body.indexOf('</summary>', at));
    expect(summary, 'the hook it matched, without opening it').toContain('PostToolUse:Edit');
    expect(summary, "with the output's first line on the closed row").toContain(
      'format check failed',
    );
    expect(body, 'and the whole of what it printed behind the row').toContain(
      'format check failed',
    );

    // A session start reaches the page as the one row the fold made of it,
    // rather than as the hook rows the individual arm draws.
    const start = draw(
      {
        type: 'system',
        subtype: 'hook_started',
        hook_id: 's1',
        hook_name: 'SessionStart:startup',
        hook_event: 'SessionStart',
        uuid: 's1',
      },
      {
        type: 'system',
        subtype: 'hook_response',
        hook_id: 's1',
        hook_name: 'SessionStart:startup',
        hook_event: 'SessionStart',
        output: 'memory index loaded',
        stdout: 'memory index loaded',
        stderr: '',
        exit_code: 0,
        outcome: 'success',
        uuid: 's2',
      },
    );
    expect(start, "the start's hooks draw as one row of the turn").toContain(
      'class="leaf hookgroup"',
    );
    expect(start, 'closed on what fired and how many it carried').toContain(
      'session start \u{b7} 1 hook',
    );
    expect(
      start.match(/class="leaf hookrow"/g),
      'and no row of its own for the hook the start gathered',
    ).toBeNull();
  });

  it('draws a running row for a turn the frames built and no result has settled', () => {
    // The wiring this rides on is one line: `turn.live` reaching the fold. It
    // cannot be inferred from the frames - a saved page carries no result
    // frame either - so the caller's fact is the only carrier, and this pins
    // that it is passed.
    const running = between(live(working), '<details class="turninfo"', '</details>');
    expect(running, 'a ring, not a settled check').toContain('class="ring"');
    expect(running, 'the figures the frames carry').toContain('100\u{2191}');
    // The count rides the summary only when the record carries one, and this
    // fixture's carries none: the facts grid's own `thinking` label (a dash
    // included) is behind the row's open, and `Report.test.ts`'s.
    expect(running, 'and no thinking segment, which this record has none of').not.toContain(
      'thinking',
    );
    expect(running, 'and no cost segment for a figure no frame has carried yet').not.toContain(
      'cumulative',
    );

    expect(draw(working), 'the same frames read as a page draw no row at all').not.toContain(
      'turninfo',
    );
  });

  it('draws no report row for a turn the pin is holding, and takes it back when the pin lets go', () => {
    // The pin holds this turn's row - the running one while the turn is written
    // and the finished one for the beat after it ends - so the turn draws none
    // of it: the same figures twice on one page is the defect. The settled row
    // comes back here the moment the pin lets go, which is the half that makes
    // this a move rather than a loss.
    const at = (turn: HeldTurn, carried: string | null): string =>
      render(Turn, { props: { turn, carried } }).body;
    const settled: HeldTurn = {
      key: 't1',
      live: false,
      messages: [working, ended('r-1', 12.5)],
    };
    const [held] = reportKeys(settled);

    const writing: HeldTurn = { key: 't1', messages: [working], live: true };
    const seated: HeldTurn = { key: 't1', messages: [working], live: false, running: true };

    expect(
      at(writing, reportKeys(writing)[0] ?? null),
      'a running turn the frames built',
    ).not.toContain('turninfo');
    expect(
      at(seated, reportKeys(seated)[0] ?? null),
      'and one whose turn the seat says is running',
    ).not.toContain('turninfo');
    expect(at(settled, held ?? null), 'nor the finished row while the pin holds it').not.toContain(
      'turninfo',
    );
    expect(at(settled, null), 'and the turn takes it back when the pin lets go').toContain(
      'turninfo',
    );
  });

  it('drops the row the pin holds, and no other row the turn carries', () => {
    // **The pin holds one row, so the turn stands aside for one.** A turn can
    // carry two report rows - one per Result that landed in it, which is what a
    // refused ask or a queued prompt that never arrived as a frame leaves - and
    // a filter that dropped every report row would lose the row the pin never
    // took, for as long as the pin holds the one it did.
    const at = (turn: HeldTurn, carried: string | null): string =>
      render(Turn, { props: { turn, carried } }).body;
    const rows = (body: string): number => (body.match(/details class="turninfo"/g) ?? []).length;
    const twice: HeldTurn = {
      key: 't1',
      live: false,
      messages: [
        said([{ type: 'text', text: 'one' }], 'm1'),
        ended('r-1', 12.5),
        said([{ type: 'text', text: 'two' }], 'm2'),
        ended('r-2', 9),
      ],
    };
    const keys = reportKeys(twice);

    expect(keys, 'the turn carries a row per Result').toHaveLength(2);
    expect(rows(at(twice, null)), 'with the pin holding none, both draw').toBe(2);
    expect(rows(at(twice, keys[1] ?? '')), 'and with one held, the other still draws').toBe(1);
  });

  it('draws the running row for a turn the seat says is running', () => {
    // The other carrier of the same fact, and it is a different one: a turn the
    // client reached mid-flight has its row from a page, so `running` is what
    // reaches the fold - and a live turn written over it would be one turn in
    // two. The row draws the bar from it exactly as it does for `live`.
    const running = between(seatRunning(working), '<details class="turninfo"', '</details>');
    expect(running, 'a ring, not a settled check').toContain('class="ring"');
    expect(running, 'the figures the frames carry').toContain('100\u{2191}');
    // The count rides the summary only when the record carries one, and this
    // fixture's carries none: the facts grid's own `thinking` label (a dash
    // included) is behind the row's open, and `Report.test.ts`'s.
    expect(running, 'and no thinking segment, which this record has none of').not.toContain(
      'thinking',
    );
  });

  it('draws the runs the fold cut, rather than regrouping what it holds', () => {
    // An ANSWERED question splits a run, so this turn holds TWO groups with a
    // card between them. A component that grouped its own rows instead of
    // drawing the fold's would merge them into one - and every other test here
    // passes either way, which is what makes this the one that pins it.
    const body = draw(
      said([
        use('c1', 'Read', { file_path: 'a.rs' }),
        use('q1', 'AskUserQuestion', {
          questions: [{ question: 'Which one?', options: [{ label: 'a' }] }],
        }),
        use('c2', 'Read', { file_path: 'b.rs' }),
      ]),
      result('q1', 'answered', { answers: { 'Which one?': 'a' } }),
      // A notice is a unit of its own: a static row in the run's inset, but
      // not a work run, so the count below must not see it as one. The second
      // carries a raw frame, so it draws as the disclosure shape - both shapes
      // must stay out of a leaves list.
      {
        type: 'system',
        uuid: 'n1',
        subtype: 'forge_notice',
        severity: 'info',
        text: 'Goal cleared',
      },
      {
        type: 'system',
        uuid: 'n2',
        subtype: 'notification',
        text: 'the nightly job holds the lock',
      },
    );

    // The notice is not a run, so its unit holds the row with no leaves list
    // around it: the row takes the run's inset itself, where a `.leaves` block
    // would give a single line the whole run's outer spacing.
    const runs =
      body.match(/<div class="leaves">(?:<!--[^>]*-->)*<details class="leaf(?![^>]*\bnrow\b)/g) ??
      [];
    expect(body, 'the notice draws straight into its unit').toMatch(
      /<div class="unit"[^>]*>(?:<!--[^>]*-->)*<div class="leaf nrow"/,
    );
    // The control for the negative below: the second notice opens, so the
    // disclosure shape is in the body for it to reject, not merely absent.
    expect(body, 'the provisional notice draws as a disclosure').toContain(
      '<details class="leaf nrow"',
    );
    expect(body, 'and no leaves block seats it').not.toMatch(
      /<div class="leaves">(?:<!--[^>]*-->)*(?:<details class="leaf nrow"|<div class="leaf nrow")/,
    );
    expect(runs, 'two runs, so two leaf lists').toHaveLength(2);
    expect(body, 'the notice drew beside them').toContain('Goal cleared');
    expect(body).toContain('<div class="card">');
    expect(body, 'and each run keeps its own call').toContain('a.rs');
    expect(body, 'and the other its own').toContain('b.rs');
  });

  it('draws a capped question as its own row, opening on the omission', () => {
    // A capped answers record leaves no card to read (#2374): the row draws as
    // the question it asked, with the question glyph, and opens on the size
    // the page left out. The visible result prose the CLI sent still draws -
    // nothing the wire carried is dropped.
    const body = draw(
      said([
        use('q1', 'AskUserQuestion', {
          questions: [{ question: 'Which one?', options: [{ label: 'a' }] }],
        }),
      ]),
      result('q1', 'User has answered your questions: Which one?="a"', {
        omitted: true,
        bytes: 5_200_000,
      }),
    );
    expect(body, 'a row rather than a card').not.toContain('<div class="card">');
    expect(body, 'wearing the question glyph').toContain('#i-question');
    expect(body, 'titled by the question it asked').toContain('Which one?');
    expect(body, 'opening on the size the page left out').toContain(
      '<span class="patchmark">omitted, 5.0 MB</span>',
    );
    expect(body, 'and the prose the CLI sent still draws').toContain(
      'User has answered your questions: Which one?="a"',
    );
  });

  it('names what a turn attached, keeping its pixels behind the open', () => {
    const attached = {
      type: 'user',
      message: {
        role: 'user',
        content: [
          { type: 'text', text: 'what is wrong with this layout?' },
          {
            type: 'image',
            source: {
              type: 'base64',
              media_type: 'image/png',
              data: 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=',
            },
          },
        ],
      },
      uuid: 'u2',
    };

    const body = draw(attached);
    // The words are read inside the turn's own block; what came with them draws
    // after the prose, so its name and its size are asserted on the page.
    const mine = between(body, '<div class="mine"', '<summary class="attrow"');
    expect(mine, 'the words are still the turn').toContain('what is wrong with this layout?');
    expect(body, 'and what came with them is named').toContain('image/png');
    expect(body, 'with the size the payload states').toContain('68 B');
    expect(body, 'the row opens like a tool result').toContain('<details class="attshot"');
    expect(body, 'and a closed row decodes nothing').not.toContain('iVBORw0KGgo');
  });

  it('draws no size for an attachment the wire gave as a url', () => {
    const linked = {
      type: 'user',
      message: {
        role: 'user',
        content: [
          { type: 'text', text: 'this one is a link' },
          {
            type: 'image',
            source: { type: 'url', media_type: 'image/png', url: 'https://example.test/a.png' },
          },
        ],
      },
      uuid: 'u3',
    };

    const body = draw(linked);
    expect(body, 'the name the wire gave it').toContain('image/png');
    // A payload with no length has no size, and the span that would hold one
    // draws a bare dash in its place.
    expect(body, 'and no size beside it').not.toContain('<span class="n">');
  });

  it('draws a hook run that landed after the result in the group', () => {
    // A Stop hook's frames arrive at the turn's end, after the result that
    // settled it. The run is work the turn did, so it rides the rows like any
    // other work the turn did.
    const body = draw(
      said([{ type: 'text', text: 'Folding the earlier context down first.' }]),
      {
        type: 'system',
        subtype: 'stop_hook_summary',
        hookCount: 1,
        hookInfos: [],
        uuid: 'hooks-1',
      },
      { type: 'result', uuid: 'r1', duration_ms: 1000, duration_api_ms: 500, usage: {} },
      {
        type: 'system',
        subtype: 'hook_started',
        hook_id: 'h1',
        hook_name: 'Stop:check',
        hook_event: 'Stop',
        uuid: 'h1',
      },
    );

    const at = (marker: string): number => body.indexOf(marker);
    expect(
      at('class="leaf hookrow"'),
      'the run drew, in the group it belongs to',
    ).toBeGreaterThanOrEqual(0);
  });

  it('draws the compaction point where the boundary landed', () => {
    const boundary = {
      type: 'system',
      subtype: 'compact_boundary',
      uuid: 'cb-1',
      compact_metadata: { trigger: 'auto', pre_tokens: 68_031 },
    };

    const body = draw(
      prompt('compact it and carry on'),
      said([{ type: 'text', text: 'Folding the earlier context down first.' }]),
      boundary,
    );

    expect(body, 'the boundary leaves the row the settled shape draws').toContain('class="cpoint"');
    expect(body, 'carrying the count the frame gave it').toContain('68.0k before');
  });

  it('draws a mutation with its diff already open', () => {
    const body = draw(
      said([
        use('c1', 'Edit', {
          file_path: 'crates/forge-web/src/home.css',
          old_string: 'flex: none;',
          new_string: 'flex: 0 1 auto;',
        }),
      ]),
    );

    expect(
      between(body, '<details', '</details>'),
      'a mutation opens without being asked',
    ).toContain('open');
    expect(body).toContain('class="ln d"');
    expect(body).toContain('class="ln a"');
  });

  it('leaves a call that is still out closed, with the ring for a status', () => {
    // A call still out belongs to a turn the seat reports as running: a
    // SETTLED turn's unanswered call is the restart's unterminated one, and
    // that draws failed (#1836).
    const body = seatRunning(said([use('c1', 'Bash', { command: 'just check' })]));

    // The GROUP opens - the mockup draws a run open - and the call inside it
    // waits to be asked, which is the difference from the view this client
    // replaced: it expanded everything at once and the page opens one call at
    // a time.
    const leaf = body.slice(body.indexOf('<details class="leaf"'));
    expect(leaf, 'the call is on the page').not.toBe('');
    expect(leaf.slice(0, leaf.indexOf('>')), 'it waits to be asked').not.toContain('open');
    expect(leaf).toContain('<span class="ring"></span>');
  });

  it('draws a closed turn unanswered call failed, never the ring', () => {
    // The wiring this fix carries (#1836): a turn the seat has SETTLED
    // tells its fold so, and the call the frames never answered draws the
    // failure mark - the restart's row. Dropping that fourth argument at the
    // mount puts the ring back and leaves the spinner standing.
    const body = draw(said([use('c1', 'Bash', { command: 'just check' })]));

    const leaf = body.slice(body.indexOf('<details class="leaf"'));
    expect(leaf, 'the call is on the page').not.toBe('');
    expect(leaf, 'the call the turn never answered still spins').not.toContain(
      '<span class="ring"></span>',
    );
    expect(leaf, 'the failure mark is the family glyph in the error tone').toContain(
      '<svg class="ic gl err">',
    );
    // The body's words - `no result`, the fold's own line for a call that came
    // back with nothing - are drawn onto the row's open now: `leaves.test.ts`
    // pins the synthesis and `Call.test.ts` the drawing.
  });

  it('tags the org by the seat the page is drawing, not by the row alone', () => {
    // Whether the tag appears is a comparison against THIS reader's org, so
    // the row cannot decide it: the seat has to reach the fold. A turn drawn
    // with no seat in hand claims no tag rather than guessing at a stranger.
    const envelope = (org: string): unknown => ({
      type: 'user',
      message: {
        role: 'user',
        content: [
          {
            type: 'text',
            text: `[Message id=m-1 from agent 'gateway-backend' (org '${org}')]\n\nhi`,
          },
        ],
      },
      uuid: 'u1',
    });
    const seat = { org: 'Busytools', project: 'forge', label: 'chat-kinds' };
    const drawSeated = (org: string): string =>
      render(Turn, {
        props: {
          turn: { key: 't1', messages: [envelope(org)], live: false } as HeldTurn,
          slot: seat,
        },
      }).body;

    expect(drawSeated('Gateway'), 'a counterparty outside the reader own org is tagged').toContain(
      '<span class="org">Gateway</span>',
    );
    expect(drawSeated('Busytools'), 'and one inside it carries no tag at all').not.toContain(
      'class="org"',
    );
    expect(
      draw(envelope('Gateway')),
      'and with no seat to compare against, the org the envelope carries stands as it is',
    ).toContain('<span class="org">Gateway</span>');
  });
});

describe('the block the reader typed', () => {
  it('is marked by its line alone, with no wash behind it', () => {
    // The wash duplicated the line, and over a turn of several user messages
    // the column read as banded rather than as marked. Read off the sheet:
    // jsdom performs no layout, so nothing rendered can see a background.
    const sheet = readFileSync(new URL('../assets/web.css', import.meta.url), 'utf8');
    const at = sheet.indexOf('.mine {');
    expect(at, '.mine is in the sheet').toBeGreaterThan(-1);
    const mine = sheet.slice(at, sheet.indexOf('}', at));
    expect(mine, 'the line is the mark').toContain('border-left: 1px solid var(--accent)');
    expect(mine, 'and nothing washes the block behind it').not.toContain('background');
  });
});
