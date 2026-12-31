import { readFileSync } from 'node:fs';

import { render } from 'svelte/server';
import { afterEach, describe, expect, it } from 'vitest';

import Call from './Call.svelte';
import type { DispatchAccess } from './dispatches.svelte';
import { leafOf, opensByDefault, type ToolLeaf } from './leaves';
import { outputs } from './outputs.svelte';
import { subagents } from './subagents.svelte';
import type { SubagentCard } from '../session/wire';

/** A backgrounded call that has ended, as the fold hands it to the row. */
const backgrounded = (note: ToolLeaf['note']): ToolLeaf => ({
  id: 'toolu_012ygCheCDa6s8YmU5JxxVp2',
  row: { kind: 'family', family: 'bash' },
  name: 'Bash',
  title: 'Echo test string after brief sleep',
  command: 'sleep 2 && echo test string',
  status: 'completed',
  backgrounded: true,
  note,
  stop: null,
  body: [{ kind: 'text', text: 'Command running in background with ID: bj5g0t2kq.' }],
  mutation: null,
  decision: null,
  forge: null,
  skill: null,
  image: null,
  imageNote: null,
});

/** The body's plain-text panels, as the reader sees them. */
const boxes = (body: string): string[] =>
  [...body.matchAll(/<div class="panel bodytext">([\s\S]*?)<\/div>/g)].map((box) => box[1] ?? '');

/** An MCP call, as the fold hands it to the row. */
const mcp = (name: string, text: string): ToolLeaf => ({
  id: 'toolu_mcp',
  row: { kind: 'browser' },
  name,
  title: 'browser: https://example.org',
  command: null,
  status: 'completed',
  backgrounded: false,
  note: null,
  stop: null,
  body: [{ kind: 'text', text }],
  mutation: null,
  decision: null,
  forge: null,
  skill: null,
  image: null,
  imageNote: null,
});

describe('the row one call draws', () => {
  /**
   * A closed row carries its summary and nothing else.
   *
   * **The giant seat's own cost is the bodies of rows nobody opened** - a
   * harness conversation runs hundreds of them - so the body is drawn onto
   * the open rather than held under every closed summary. The picture branch
   * already pays this rule; this is its other half.
   */
  it('carries summary markup only while it is closed', () => {
    const closed = render(Call, { props: { k: 'f1', call: backgrounded(null) } }).body;
    const under = closed.slice(closed.indexOf('</summary>'));
    expect(under, 'no body under a closed row').not.toContain('bj5g0t2kq');

    const open = render(Call, { props: { k: 'f1', call: backgrounded(null), open: true } }).body;
    expect(open, 'and the body is drawn onto the open').toContain('bj5g0t2kq');
  });

  /**
   * A call that came back with nothing says so in words, not colour alone.
   *
   * The line is the fold's own (`leaves.test.ts` pins the synthesis), and the
   * row draws it onto its open like any other body: this is the drawing's pin.
   */
  it('says a call that came back with nothing in words', () => {
    const nothing: ToolLeaf = {
      ...backgrounded(null),
      body: [{ kind: 'text', text: 'no result' }],
    };
    const closed = render(Call, { props: { k: 'n1', call: nothing } }).body;
    expect(closed.slice(closed.indexOf('</summary>')), 'nothing under a closed row').not.toContain(
      'no result',
    );
    const open = render(Call, { props: { k: 'n1', call: nothing, open: true } }).body;
    expect(open, 'and the words are drawn onto the open').toContain('no result');
  });

  /**
   * **The row carries the fold's own name, not the wire id.** Two id-less
   * `tool_use` calls leave the wire id empty, so the leaves list hands the
   * fold's key down and the row draws that: keys stay unique, which is what
   * the column's anchor would need of them.
   */
  it("carries the fold's key on the row", () => {
    const named = render(Call, { props: { call: backgrounded(null), k: 'f7' } }).body;
    expect(named, "the fold's own name for the row").toContain('data-k="call-f7"');
  });

  it("opens onto the skill a Skill call loaded, which is the row's right data", () => {
    // The call's own result is the CLI's "Launching skill: ..." line, which
    // says nothing; the fold hangs the skill's body on the call, and the row
    // opens onto that instead.
    const drawn = render(Call, {
      props: {
        k: 'toolu_skill',
        open: true,
        call: {
          id: 'toolu_skill',
          row: { kind: 'family', family: 'skill' },
          name: 'Skill',
          title: 'unslop',
          command: null,
          status: 'completed',
          note: null,
          body: [{ kind: 'text', text: 'Launching skill: unslop' }],
          mutation: null,
          decision: null,
          forge: null,
          skill: '# Unslop\n\nEdit text to remove AI patterns.',
          image: null,
          imageNote: null,
        } as ToolLeaf,
      },
    }).body;

    expect(drawn, 'the skill is drawn as markdown').toContain('<h1>');
    expect(drawn, 'and the launch line draws nowhere').not.toContain('Launching skill');
  });

  /**
   * **An MCP result is markdown, one style for every call.** The maintainer, live round
   * 2026-10-07: an expanded browser call showed its words raw - headings and
   * fences as themselves. A local command's OUTPUT is not prose and stays the
   * terminal box; an MCP result is what a server wrote, and servers write
   * markdown.
   */
  it('renders an MCP result as markdown, not as a terminal box', () => {
    const drawn = render(Call, {
      props: {
        k: 'toolu_mcp',
        open: true,
        call: mcp('mcp__playwright__browser_navigate', '### Page\n- Page URL: https://example.org'),
      },
    }).body;

    expect(drawn, 'the result renders as markdown, structure and all').toContain('<h3>');
    expect(drawn, 'and no raw heading survives').not.toContain('### Page');
  });

  /**
   * **The peer card's own voice.** The maintainer, same round: a browser call's body
   * "should follow the same styles like peer messaging does" - peers flow
   * their soft breaks, and the browser's body does too now; literal lines
   * are a fence's business.
   */
  it('renders the family with no mcp prefix as markdown too', () => {
    // **The bare name half of the body branch.** `browser_hand_off` is the
    // family's own tool, so it arrives with no `mcp__` prefix - the branch
    // tests the name against `isBrowserTool` as well, and dropping that half
    // would spoon its body out as a terminal box.
    const drawn = render(Call, {
      props: {
        k: 'toolu_handoff',
        open: true,
        call: mcp('browser_hand_off', 'The person is done in the browser.'),
      },
    }).body;

    expect(drawn, 'a bare browser tool renders markdown, not a terminal box').toContain(
      'The person is done in the browser.',
    );
    expect(drawn, 'and not the terminal box').not.toContain('class="panel bodytext"');
  });

  it('renders a bare forge family result as markdown, not a terminal box', () => {
    const drawn = render(Call, {
      props: {
        k: 'toolu_forge_md',
        open: true,
        call: {
          ...mcp('vault__get', '**done**'),
          row: { kind: 'forge', family: 'vault' },
          title: 'read item 1',
        },
      },
    }).body;

    expect(drawn, 'a bare forge tool renders markdown').toContain('<strong>done</strong>');
    expect(drawn, 'and not the terminal box').not.toContain('class="panel bodytext"');
  });

  it("flows an MCP result's soft breaks like a peer message", () => {
    const drawn = render(Call, {
      props: {
        k: 'toolu_flow',
        open: true,
        call: mcp('mcp__playwright__browser_navigate', 'first line\nsecond line'),
      },
    }).body;

    expect(drawn, 'both lines reach the reader').toContain('first line');
    expect(drawn, 'and they flow rather than drawing as forced breaks').not.toContain('<br>');
  });

  it('keeps a local command output in a plain-text panel', () => {
    const drawn = render(Call, {
      props: { k: 'b1', open: true, call: backgrounded(null) },
    }).body;

    expect(drawn, 'command output draws in the shared panel').toContain('class="panel bodytext"');
    expect(drawn, 'and is not reflowed as prose').toContain(
      'Command running in background with ID',
    );
    // The chrome is one class and one rule, so a call body cannot drift from
    // a code panel: the radius it wears is `.panel`'s.
    const sheet = readFileSync(new URL('../assets/web.css', import.meta.url), 'utf8');
    const panel = /(?:^|\n)\.panel \{([^}]*)\}/.exec(sheet)?.[1] ?? '';
    expect(panel, 'the panel radius').toContain('border-radius: 9px');
    expect(panel, 'the panel ground').toContain('background: var(--s2)');
    // **The hook row's own box does not compose that chrome.** A call body
    // wears `.panel`; `.term` stays the hook inset, so the two are told apart
    // by their declarations rather than by a restated copy of them.
    const term = /(?:^|\n)\.term \{([^}]*)\}/.exec(sheet)?.[1] ?? '';
    expect(term, 'the hook inset keeps its rule').toContain('border-left');
    expect(term, 'and takes none of the panel radius').not.toContain('border-radius');
    expect(term, 'and none of the panel ground').not.toContain('background');
    // **The body's own tones follow it into the panel.** The `$` prompt and
    // the task's summary/failure lines are colours, and a container move that
    // left them on `.term` would draw them muted in every call body.
    expect(sheet, 'the prompt tone reaches the body').toContain(
      '.term .pfx, .bodytext .pfx { color: var(--dim); }',
    );
    expect(sheet, 'the summary tone reaches the body').toContain(
      '.term .sum, .bodytext .sum { color: var(--ok); }',
    );
    expect(sheet, 'the stop tone reaches the body').toContain(
      '.term .warn, .bodytext .warn { color: var(--warn); }',
    );
    expect(sheet, 'the failure tone reaches the body').toContain(
      '.term .fail, .bodytext .fail { color: var(--bad); }',
    );
  });

  it('draws the picture a call read only while the row is open', () => {
    // Decoding a screenshot is real work, and a column of closed rows must
    // not pay it: the data URL reaches the markup only once the row opens.
    // The fold's test pins what the leaf carries; this pins what a closed row
    // refuses to draw.
    const drawn = render(Call, {
      props: {
        k: 'toolu_shot',
        call: {
          id: 'toolu_shot',
          row: { kind: 'family', family: 'read' },
          name: 'Read',
          title: '/Users/you/shot.png',
          command: null,
          status: 'completed',
          backgrounded: false,
          note: null,
          stop: null,
          body: [],
          mutation: null,
          decision: null,
          forge: null,
          skill: null,
          image: { mime: 'image/png', data: 'AAAA' },
          imageNote: 'original 100x100, displayed at 100x100.',
        } as ToolLeaf,
      },
    }).body;

    expect(drawn, 'the closed row carries no data URL').not.toContain('data:image');
    expect(drawn, 'and none of the caption either').not.toContain('Multiply');
  });

  it('draws the text a result carried beside the picture, not instead of it', () => {
    // A screenshot result carries the path it was saved to (and a PDF read its
    // provenance) as a text block of the same result. The picture drew from an
    // exclusive branch, so that text reached the page nowhere.
    const drawn = render(Call, {
      props: {
        open: true,
        k: 'toolu_shot_text',
        call: {
          id: 'toolu_shot_text',
          row: { kind: 'family', family: 'read' },
          name: 'Read',
          title: '/tmp/playwright/shot.png',
          command: null,
          status: 'completed',
          note: null,
          body: [
            { kind: 'text', text: 'Saved to /tmp/playwright/shot.png' },
            { kind: 'image', mime: 'image/png', uri: null },
          ],
          mutation: null,
          decision: null,
          forge: null,
          skill: null,
          image: { mime: 'image/png', data: 'AAAA' },
          imageNote: 'original 100x100, displayed at 100x100.',
        } as ToolLeaf,
      },
    }).body;

    expect(drawn, 'the picture draws').toContain('data:image');
    expect(drawn, 'and the text the same result carried draws with it').toContain(
      'Saved to /tmp/playwright/shot.png',
    );
  });

  it('draws a backgrounded call notice in the box its own result drew', () => {
    const drawn = boxes(
      render(Call, {
        props: {
          k: 'bg-notice',
          open: true,
          call: backgrounded({
            text: 'Background command "Echo test string after brief sleep" completed (exit code 0)',
            tone: 'sum',
          }),
        },
      }).body,
    );

    expect(drawn, 'one box, as the drawing has it').toHaveLength(1);
    expect(drawn[0], 'the result first').toContain('Command running in background with ID');
    expect(drawn[0], 'and the notice as its last line').toContain('completed (exit code 0)');
    expect(drawn[0], 'in the tone the frame earned').toContain('class="sum"');
  });

  it('draws the notice once, in the last box, when the result is more than one line', () => {
    // A result carrying two text blocks draws two boxes, and the notice closes
    // the LAST of them: written into every box it would draw once per box.
    const call = backgrounded({
      text: 'Background command "Echo test string after brief sleep" completed (exit code 0)',
      tone: 'sum',
    });
    const drawn = boxes(
      render(Call, {
        props: {
          k: 'bg-two',
          open: true,
          call: {
            ...call,
            body: [
              { kind: 'text', text: 'Command running in background with ID: bj5g0t2kq.' },
              { kind: 'text', text: 'and a second line of output' },
            ],
          },
        },
      }).body,
    );

    expect(drawn, 'two boxes, one per block').toHaveLength(2);
    expect(drawn[0], 'the notice is not in the first').not.toContain('exit code 0');
    expect(drawn[1], 'and closes the last').toContain('exit code 0');
  });

  it('says at the row that a call the wire reports as running is still out', () => {
    // The one thing a backgrounded call's own launch result cannot say: that
    // result is a clean one.
    const running = render(Call, {
      props: { k: 'bg-running', call: { ...backgrounded(null), status: 'in_progress' } },
    }).body;

    expect(running, 'the row carries the running class').toContain('class="leaf running"');
    expect(
      render(Call, { props: { k: 'bg-clean', call: backgrounded(null) } }).body,
      'and a settled call does not',
    ).not.toContain('class="leaf running"');
  });

  it('draws a parsed decision as its block, in place of the raw result', () => {
    // The result's JSON and the block carry the same facts; the row draws the
    // block. The fold's tests pin that an unreadable result keeps drawing its
    // text, which is this same branch not taken.
    const drawn = render(Call, {
      props: {
        k: 'toolu_decide',
        open: true,
        call: {
          id: 'toolu_decide',
          row: { kind: 'systemone' },
          name: 'systemone__ask_noul',
          title: 'Is this mechanical?',
          command: null,
          status: 'completed',
          note: null,
          body: [
            {
              kind: 'text',
              text: '{"model":"jev-1.13.0","answer":{"type":"noul","noul":0.93},"usage":{"input_tokens":392,"output_tokens":20}}',
            },
          ],
          mutation: null,
          decision: {
            model: 'jev-1.13.0',
            usage: { input_tokens: 392, output_tokens: 20, cost: null },
            answer: { kind: 'noul', noul: 0.93 },
            question: null,
            criteria: {},
            state: null,
            chips: [{ text: 'yes', tone: 'ok' }],
            figure: '0.93',
          },
          forge: null,
          skill: null,
          image: null,
          imageNote: null,
        } as ToolLeaf,
      },
    }).body;

    expect(drawn, 'the block draws').toContain('class="dec"');
    expect(drawn, 'with the answer as its facts line').toContain(
      '<span class="lb">noul</span>0.93',
    );
    expect(drawn, 'and the raw result box no longer draws').not.toContain('class="term"');
  });

  it('states a decision on its closed row: the word it reads as, the number beside it', () => {
    // The row used to say only the tool word and the question, so a reader
    // scanning closed rows could not see what any of them decided.
    const leaf: ToolLeaf = {
      id: 'toolu_decide',
      row: { kind: 'systemone' },
      name: 'systemone__ask_choice',
      title: 'Which team owns this ticket?',
      command: null,
      status: 'completed',
      backgrounded: false,
      note: null,
      stop: null,
      body: [],
      mutation: null,
      decision: {
        model: 'jev-1.13.0',
        usage: null,
        answer: {
          kind: 'choice',
          choice: 'payments',
          probabilities: [{ name: 'payments', value: 0.84 }],
          confidence: null,
        },
        question: { text: 'Which team owns this ticket?', raw: null },
        criteria: {},
        state: null,
        chips: [{ text: 'pick: payments', tone: 'info' }],
        figure: '0.84',
      },
      forge: null,
      skill: null,
      image: null,
      imageNote: null,
    };
    const drawn = render(Call, { props: { k: 'toolu_decide', call: leaf } }).body;

    expect(drawn, 'the chip carries the answer').toContain(
      '<span class="fam-chip info">pick: payments</span>',
    );
    expect(drawn, 'and the figure its number').toContain('<span class="fam-fig">0.84</span>');

    const failed = render(Call, {
      props: { k: 'toolu_decide', call: { ...leaf, status: 'failed' } },
    }).body;
    expect(failed, 'a failed call draws no answer it does not have').not.toContain('fam-chip');
  });
});

describe('the forge card row', () => {
  /** One `tasks__update` call, as the fold hands it to the row. */
  const tasksUpdate = (over: Partial<ToolLeaf> = {}): ToolLeaf => ({
    id: 'toolu_tasks',
    row: { kind: 'forge', family: 'tasks' },
    name: 'tasks__update',
    title: 'Wire the review notice into the chat',
    command: null,
    status: 'completed',
    backgrounded: false,
    note: null,
    stop: null,
    body: [],
    mutation: null,
    decision: null,
    forge: {
      title: 'Wire the review notice into the chat',
      chips: [{ text: 'in progress', tone: 'info' }],
      figure: 'owner orchestrator',
      pieces: [{ kind: 'kv', pairs: [['changed', 'status']] }],
    },
    skill: null,
    image: null,
    imageNote: null,
    ...over,
  });

  it('draws the subject as the title, the chip and figure beside it, the facts below', () => {
    const drawn = render(Call, { props: { call: tasksUpdate(), k: 't7', open: true } }).body;

    // The subject, never the tool's name: `tasks__update` is plumbing.
    expect(drawn, 'the row is titled by the subject').toContain(
      'Wire the review notice into the chat',
    );
    expect(drawn, 'and never by the tool').not.toContain('tasks__update');
    expect(drawn, 'the state is a chip that carries its own word').toContain('fam-chip info');
    expect(drawn, 'with the word in it').toContain('in progress');
    expect(drawn, 'and the owner is the figure').toContain('owner orchestrator');
    expect(drawn, 'the body draws the facts as one inline run').toContain('fam-meta');
    expect(drawn, 'with the changed field named').toContain('changed');
  });

  it('draws every kind of piece a card body can carry', () => {
    // The body's arms past the meta line - the tag, the quote, the warning
    // line, the list and the empty row - are what every list-bearing card
    // resolves to (tasks, cron, gotify recent, Slack hits, review comments),
    // so an arm losing its words takes them all down together.
    const drawn = render(Call, {
      props: {
        k: 't14',
        open: true,
        call: tasksUpdate({
          forge: {
            title: 'task sweep',
            chips: [],
            figure: null,
            pieces: [
              { kind: 'tag', text: 'tag-words' },
              { kind: 'quote', text: 'quote-words' },
              { kind: 'warnline', label: 'blocked', text: 'warn-words' },
              {
                kind: 'list',
                items: [
                  {
                    id: 'abcdef',
                    state: { text: 'open', tone: 'bad' },
                    text: 'list-words',
                    tag: 'tag-row-words',
                    when: 'when-words',
                  },
                ],
              },
            ],
          },
        }),
      },
    }).body;

    expect(drawn, 'the tag draws').toContain('fam-tag');
    expect(drawn, 'with its words').toContain('tag-words');
    expect(drawn, 'the quote draws').toContain('fam-quote');
    expect(drawn, 'with its words').toContain('quote-words');
    expect(drawn, 'the warning line draws').toContain('fam-warnline');
    expect(drawn, 'with its label and words').toContain('warn-words');
    expect(drawn, 'the list draws').toContain('fam-list');
    expect(drawn, 'with the row state as its own word').toContain('open');
    expect(drawn, 'the row text').toContain('list-words');
    expect(drawn, 'the row tag').toContain('tag-row-words');
    expect(drawn, 'the trailing fact').toContain('when-words');

    const empty = render(Call, {
      props: {
        k: 't15',
        open: true,
        call: tasksUpdate({
          forge: {
            title: 'tasks',
            chips: [],
            figure: null,
            pieces: [{ kind: 'empty', text: 'empty-words' }],
          },
        }),
      },
    }).body;
    expect(empty, 'the empty row draws its own words').toContain('empty-words');
  });

  it('draws a completed result the page cannot read as its own text', () => {
    // A completed call whose result is not JSON draws the text it came back
    // with: the row is a forge row, the card is null, and the text is the one
    // thing a reader has.
    const drawn = render(Call, {
      props: {
        k: 't16',
        open: true,
        call: tasksUpdate({
          status: 'completed',
          forge: null,
          body: [{ kind: 'text', text: 'not json at all' }],
        }),
      },
    }).body;

    expect(drawn, 'the raw text draws').toContain('not json at all');
    expect(drawn, 'and no card chrome is invented for it').not.toContain('fam-meta');
  });

  it('states a failed forge call reason on the row itself', () => {
    const drawn = render(Call, {
      props: {
        call: tasksUpdate({
          status: 'failed',
          forge: null,
          body: [{ kind: 'error', message: 'no task with id t-91c2', detail: '' }],
        }),
        k: 't8',
        open: true,
      },
    }).body;

    expect(drawn, 'the reason rides the row').toContain('fam-tail');
    expect(drawn, 'in its own words').toContain('no task with id t-91c2');
    expect(drawn, 'and the body keeps the whole of it').toContain('errhint');
  });

  it('states a reason that arrived as plain text, which is how an MCP tool fails', () => {
    // The CLI wraps only its OWN refusals in `<tool_use_error>`; an MCP tool's
    // `is_error` answer reaches the fold as text, so a tail that read only the
    // error piece drew nothing at all for the failures a reader most needs.
    const drawn = render(Call, {
      props: {
        call: tasksUpdate({
          status: 'failed',
          forge: null,
          body: [
            {
              kind: 'text',
              text: 'no Slack workspace is bound to Granite/core-v1; add [orgs.slack] workspace = "<label>" to the org, or [orgs.projects.slack] workspace = "<label>" to the project in forge.toml',
            },
          ],
        }),
        k: 't12',
      },
    }).body;

    expect(drawn, 'the reason rides the row').toContain('fam-tail');
    expect(drawn, 'in its own words').toContain('no Slack workspace is bound to Granite/core-v1');
  });

  it('draws a card-supplied tail, which is a clean answer and not a failure', () => {
    // A blocked despawn answers cleanly; the tail is the card's, and the
    // row's own `failed` styling must not be needed for it to draw.
    const drawn = render(Call, {
      props: {
        call: tasksUpdate({
          forge: {
            title: "thread 'implementer' still live",
            chips: [],
            figure: null,
            pieces: [],
            tail: { text: '3 uncommitted files', tone: 'warn' },
          },
        }),
        k: 't10',
      },
    }).body;

    expect(drawn, 'the reason rides the row').toContain('3 uncommitted files');
    expect(drawn, 'in the warn tone the card stated').toContain('fam-tail warn');
  });

  it('draws the meter a card asks for, where its numbers are', () => {
    const drawn = render(Call, {
      props: {
        call: tasksUpdate({
          row: { kind: 'forge', family: 'agents' },
          name: 'agents__capacity',
          forge: {
            title: 'thread capacity',
            chips: [
              { text: '7 live', tone: 'plain' },
              { text: 'cap 8', tone: 'dim' },
            ],
            figure: '1 free',
            pieces: [],
            meter: { fill: 7, of: 8 },
            glyph: 'gauge',
          },
        }),
        k: 't11',
      },
    }).body;

    expect(drawn, 'the bar draws').toContain('fam-meter');
    expect(drawn, 'filled to the count against the cap').toContain('width: 88%');
    expect(drawn, 'with both numbers still stated in words').toContain('7 live');
    expect(drawn, "the card's own mark, not the family's").toContain('href="#i-gauge"');
  });

  it('keeps the reason off every other failed row', () => {
    // The maintainer's shape: the tail is the MCP family cards' own, and a generic call
    // row keeps its reason in the body alone.
    const drawn = render(Call, {
      props: {
        call: {
          ...tasksUpdate(),
          row: { kind: 'family', family: 'bash' },
          name: 'Bash',
          status: 'failed',
          forge: null,
          body: [{ kind: 'error', message: 'exit code 1', detail: '' }],
        } as ToolLeaf,
        k: 't9',
        open: true,
      },
    }).body;

    expect(drawn, 'the reason draws in the body').toContain('exit code 1');
    expect(drawn, 'and not on the row').not.toContain('fam-tail');
  });
});

describe('the dispatch row, joined to its instance', () => {
  /**
   * A `Task` dispatch, as the fold hands it to the row: the call itself is
   * COMPLETED - the CLI's launch-ack answered it in a second - while the
   * instance it opened runs on for minutes.
   */
  const dispatch = (): ToolLeaf => ({
    id: 'toolu_task',
    row: { kind: 'family', family: 'tool' },
    name: 'Task',
    title: 'review the fold',
    command: null,
    status: 'completed',
    backgrounded: false,
    note: null,
    stop: null,
    body: [{ kind: 'text', text: 'Report: **closed**.' }],
    mutation: null,
    decision: null,
    forge: null,
    skill: null,
    image: null,
    imageNote: null,
  });

  const card = (over: Partial<SubagentCard> = {}): SubagentCard => ({
    name: 'review the fold',
    dispatch_id: 'toolu_task',
    agent_type: 'code-reviewer',
    running: true,
    failed: false,
    backgrounded: false,
    ended_at: null,
    calls: 3,
    tail: [],
    usage: { total_tokens: 12_000, tool_uses: 3, duration_ms: 184_000 },
    ...over,
  });

  /** A dispatch binding whose open row already holds `messages`. */
  const shown = (messages: unknown[]): DispatchAccess => ({
    open: () => {},
    close: () => {},
    earlier: () => {},
    view: () => ({
      messages,
      cursor: null,
      state: 'ready',
      earlierInFlight: false,
      loaded: true,
      earlierError: null,
    }),
  });

  /** The dispatch itself, as the session's own assistant frame carries it. */
  const dispatchFrame = () => ({
    type: 'assistant',
    parent_tool_use_id: null,
    message: {
      role: 'assistant',
      content: [
        {
          type: 'tool_use',
          id: 'toolu_task',
          name: 'Task',
          input: {
            description: 'review the fold',
            prompt: 'do the thing',
            subagent_type: 'code-reviewer',
          },
        },
      ],
    },
  });

  it('draws the instance running while the settled call would have said done', () => {
    subagents.sync([card({ backgrounded: true })]);
    const drawn = render(Call, { props: { call: dispatch(), k: 'task' } }).body;

    expect(drawn, 'the loader is the liveness of the instance, not the call').toContain(
      '<span class="ring"></span>',
    );
    expect(drawn, 'the agent type rides the row').toContain('code-reviewer');
    expect(drawn, 'and the background chip does').toContain('>background<');
    expect(drawn, 'no figures while it runs').not.toContain('sg-fig');

    subagents.sync(null);
  });

  it('draws the figures once the instance settles', () => {
    subagents.sync([card({ running: false })]);
    const drawn = render(Call, { props: { call: dispatch(), k: 'task' } }).body;

    expect(drawn, 'the settled figures').toContain('3 calls \u{b7} 12.0k tokens \u{b7} 3m 04s');
    expect(drawn).not.toContain('<span class="ring"></span>');

    subagents.sync(null);
  });

  it('stops a backgrounded instance at its own report', () => {
    // Its own text is the launch ack, which says nothing a reader acts on -
    // so no output block and no transcript path - while its task facts stay,
    // the same line a foreground row carries minus the path.
    subagents.sync([card({ backgrounded: true, running: false })]);
    const drawn = render(Call, {
      props: {
        call: dispatch(),
        k: 'task',
        open: true,
        dispatch: shown([
          dispatchFrame(),
          {
            type: 'system',
            subtype: 'task_started',
            tool_use_id: 'toolu_task',
            task_id: 't1',
            task_type: 'local_agent',
            spawn_depth: 1,
          },
        ]),
      },
    }).body;

    expect(drawn, 'no output block').not.toContain('sg-result');
    expect(drawn, 'the task facts are drawn either way').toContain('sg-meta');
    expect(drawn, 'and the transcript path is not').not.toContain('output file');

    subagents.sync(null);
  });

  it('draws the instance own report once, not twice off the notification', () => {
    // The notification's summary echoes the agent's final message; the
    // timeline draws that message as its own prose, and a block drawn from
    // the summary too would show the whole report twice.
    subagents.sync([card({ running: false })]);
    const drawn = render(Call, {
      props: {
        call: dispatch(),
        k: 'task',
        open: true,
        dispatch: shown([
          // Server-shaped: the dispatch's own unparented frames first, then
          // the parented frames the instance wrote.
          dispatchFrame(),
          {
            type: 'system',
            subtype: 'task_notification',
            tool_use_id: 'toolu_task',
            task_id: 't1',
            status: 'completed',
            summary: 'unique-report-text',
          },
          {
            type: 'assistant',
            parent_tool_use_id: 'toolu_task',
            message: {
              role: 'assistant',
              content: [{ type: 'text', text: 'unique-report-text' }],
            },
          },
        ]),
      },
    }).body;

    expect(drawn.split('unique-report-text').length - 1, 'the report draws once').toBe(1);

    subagents.sync(null);
  });

  it('crosses a failed instance even while the roster still calls it running', () => {
    // `failed` comes from the dispatch's answer and can land before the
    // roster settles the task: the cross leads the ring, so the row never
    // wears a spinner over work that already failed.
    subagents.sync([card({ running: true, failed: true })]);
    const drawn = render(Call, { props: { call: dispatch(), k: 'task' } }).body;

    expect(drawn, 'the cross draws').toContain('i-x');
    expect(drawn, 'and the ring does not').not.toContain('<span class="ring">');

    subagents.sync(null);
  });

  it('leaves a call that opened no instance exactly as it was', () => {
    // No card in the store: a plain call row, whose liveness is its own
    // status - which is what a pre-resume dispatch draws.
    subagents.sync(null);
    const drawn = render(Call, { props: { call: dispatch(), k: 'task' } }).body;

    expect(drawn, 'settled, so no loader').not.toContain('<span class="ring"></span>');
    expect(drawn, 'and none of the instance chrome').not.toContain('sg-ty');
    expect(drawn, 'nor figures').not.toContain('sg-fig');
  });

  it('opens onto the instance own timeline, read from the turn own frames', () => {
    subagents.sync([card({ running: true })]);
    const messages = [
      dispatchFrame(),
      {
        type: 'assistant',
        parent_tool_use_id: 'toolu_task',
        message: {
          role: 'assistant',
          content: [{ type: 'tool_use', id: 'c1', name: 'Grep', input: { pattern: 'subagent' } }],
        },
      },
      {
        type: 'user',
        parent_tool_use_id: 'toolu_task',
        message: {
          role: 'user',
          content: [{ type: 'tool_result', tool_use_id: 'c1', content: '3 matches' }],
        },
      },
      {
        type: 'assistant',
        parent_tool_use_id: 'toolu_task',
        message: {
          role: 'assistant',
          content: [{ type: 'text', text: 'Report: **two nits** on the fold.' }],
        },
      },
    ];

    const drawn = render(Call, {
      props: { call: dispatch(), k: 'task', open: true, dispatch: shown(messages) },
    }).body;

    expect(drawn, 'the brief it was given').toContain('do the thing');
    expect(drawn, 'every call the frames hold, not just the card tail').toContain('subagent');
    // The nested call's own result is its own row's body, and a closed row
    // carries none - the timeline fold's carrying of the results is
    // `timeline.test.ts`'s (it reads the result out of the leaf's body).
    expect(drawn, 'the brief renders as markdown, structure and all').toContain('class="prose"');
    expect(drawn, 'and so does the prose the instance wrote between calls').toContain(
      '<strong>two nits</strong>',
    );
    expect(drawn, 'the result text renders as prose too, not a terminal box').toContain(
      '<strong>closed</strong>',
    );

    subagents.sync(null);
  });

  it('draws a refusal with no call row with the notice level and chip', () => {
    // Rule 25: a refusal whose call this expansion does not hold still draws
    // rather than vanishing - and it draws as the session's own notice does,
    // with the level's glyph and the wire's chip, so a plain line is not the
    // face a refusal gets inside a dispatch.
    subagents.sync([card({ running: true })]);
    const drawn = render(Call, {
      props: {
        call: dispatch(),
        k: 'task',
        open: true,
        dispatch: shown([
          dispatchFrame(),
          {
            type: 'system',
            subtype: 'permission_denied',
            tool_name: 'Bash',
            tool_use_id: 'c-gone',
            decision_reason_type: 'subcommandResults',
            message: 'Permission to use Bash has been denied.',
            parent_tool_use_id: 'toolu_task',
          },
        ]),
      },
    }).body;

    expect(drawn, 'the refusal draws').toContain('Bash refused');
    expect(drawn, 'with the error level glyph').toContain('#i-error');
    expect(drawn, "and the wire's own subtype as the chip").toContain('permission_denied');
    expect(drawn, 'on the notice row face, not a bare line').toContain('sg-pr sg-refusal');

    subagents.sync(null);
  });
});

describe('the output a backgrounded row reads back', () => {
  afterEach(() => outputs.clear('seat'));

  /**
   * The answer the row asked for, drawn onto its open: the command's own
   * bytes with the escapes taken off HERE - which is the page's job, because
   * the read hands over exactly what the command wrote.
   */
  it("draws the command's tail onto the open, escapes taken off", () => {
    outputs.post('seat', 'toolu_012ygCheCDa6s8YmU5JxxVp2', {
      kind: 'lines',
      lines: ['\u001b[32mline one\u001b[0m', 'line two'],
    });

    const open = render(Call, { props: { k: 'f1', call: backgrounded(null), open: true } }).body;
    expect(open, 'the tail draws').toContain('line one');
    expect(open, 'and the escapes came off at the drawing').not.toContain('\u001b[32m');
  });

  /**
   * **The box draws the command's colours.** The read hands over what the
   * command wrote, escapes and all; the box reads them into the sheet's
   * palette so a coloured tail looks like the terminal's, and no escape
   * survives onto the page.
   */
  it("draws the command's own colours, in the sheet's palette", () => {
    outputs.post('seat', 'toolu_012ygCheCDa6s8YmU5JxxVp2', {
      kind: 'lines',
      lines: ['\u001b[32mCompiling\u001b[0m forge-server', '\u001b[1;91merror\u001b[0m: boom'],
    });

    const open = render(Call, { props: { k: 'f1', call: backgrounded(null), open: true } }).body;
    expect(open, 'the colour is a class the sheet styles').toContain('class="ansi-green"');
    expect(open, 'a bright colour and bold together too').toContain('ansi-bright-red ansi-bold');
    expect(open, 'and the words are still there').toContain('Compiling');
    expect(open, 'with no raw escape left on the page').not.toContain('\u001b');
  });

  /**
   * And the same renderer draws a FOREGROUND call's result: the fold keeps the
   * escapes on the body for the box, so the two boxes cannot draw the same
   * bytes two ways.
   */
  it('draws a foreground result in the same colours', () => {
    const leaf: ToolLeaf = {
      ...backgrounded(null),
      backgrounded: false,
      body: [{ kind: 'text', text: '\u001b[33mwarn\u001b[0m: one step skipped' }],
    };

    const open = render(Call, { props: { k: 'f1', call: leaf, open: true } }).body;
    expect(open, 'the result box draws the colour').toContain('class="ansi-yellow"');
    expect(open, 'with the words kept').toContain('one step skipped');
    expect(open, 'and no raw escape').not.toContain('\u001b');
  });

  /**
   * A search's hits are read off the plain text: the escapes a body keeps for
   * the terminal box are not part of a location or a line, and left on, the
   * residue draws ON them. The teeth are the last assertion - no sequence
   * reaches the page for a hit to carry.
   */
  it('reads a search its hits even when the command coloured them', () => {
    const leaf: ToolLeaf = {
      ...backgrounded(null),
      backgrounded: false,
      name: 'Grep',
      title: 'pattern',
      body: [
        {
          kind: 'text',
          text: '\u001b[35msrc/a.rs\u001b[0m:12:\u001b[32mconst x = 1;\u001b[0m',
        },
      ],
    };

    const open = render(Call, { props: { k: 'f1', call: leaf, open: true } }).body;
    expect(open, 'the location draws as a hit').toContain('src/a.rs');
    expect(open, 'with its line').toContain('const x = 1;');
    expect(open, 'and no escape on the page').not.toContain('\u001b');
  });

  /** The read never answers blank: a reason is drawn in words. */
  it('names a reason where there is no tail, never a blank', () => {
    outputs.post('seat', 'toolu_012ygCheCDa6s8YmU5JxxVp2', { kind: 'file_gone' });

    const open = render(Call, { props: { k: 'f1', call: backgrounded(null), open: true } }).body;
    expect(open, 'the reason is drawn in words').toContain('the output file is gone');

    outputs.post('seat', 'toolu_012ygCheCDa6s8YmU5JxxVp2', { kind: 'no_path' });
    const bare = render(Call, { props: { k: 'f1', call: backgrounded(null), open: true } }).body;
    expect(bare, 'so is the no-path reason').toContain('no output file was recorded for this call');
  });

  /**
   * **While the call runs, a read that found nothing is "not yet", not a
   * missing file**: the path composes from the task id, so a read that has not
   * found the file yet is not a call that never recorded one - the settled
   * wording would be a claim the row cannot make while it runs.
   */
  it('says the output has not appeared yet while the call still runs', () => {
    const running: ToolLeaf = { ...backgrounded(null), status: 'in_progress' };
    outputs.post('seat', 'toolu_012ygCheCDa6s8YmU5JxxVp2', { kind: 'no_path' });

    const open = render(Call, { props: { k: 'f1', call: running, open: true } }).body;
    expect(open, 'a running call with nothing to read says so').toContain(
      'the output has not appeared yet',
    );
    expect(open, 'and not the settled wording about a call that never had a file').not.toContain(
      'no output file was recorded for this call',
    );

    outputs.post('seat', 'toolu_012ygCheCDa6s8YmU5JxxVp2', { kind: 'lines', lines: [] });
    const empty = render(Call, { props: { k: 'f1', call: running, open: true } }).body;
    expect(empty, 'an empty file while it runs is the same not-yet').toContain(
      'the output has not appeared yet',
    );
  });

  /**
   * The live mark rides the tail only while the call runs: a settled row's
   * tail is the finished output, and a mark saying it is still being written
   * would be false.
   */
  it('marks the tail live while the call runs, and not once it has settled', () => {
    outputs.post('seat', 'toolu_012ygCheCDa6s8YmU5JxxVp2', {
      kind: 'lines',
      lines: ['building...'],
    });

    const running: ToolLeaf = { ...backgrounded(null), status: 'in_progress' };
    const open = render(Call, { props: { k: 'f1', call: running, open: true } }).body;
    expect(open, 'a running tail draws its live mark').toContain('>live<');

    const settled = render(Call, { props: { k: 'f1', call: backgrounded(null), open: true } }).body;
    expect(settled, 'and a settled tail draws none').not.toContain('>live<');
  });

  /**
   * **The stop is the row's mark, and a stopped call is not live.** The CLI
   * sends no ending for a task the `TaskStop` tool stopped, so this mark is
   * the only thing on screen that says it ended - and a row carrying it must
   * not still read as work in flight.
   */
  it('states the task a TaskStop stopped, and draws no live mark for it', () => {
    const TASK = 'bwhz36mlt';
    const stopped: ToolLeaf = { ...backgrounded(null), status: 'killed', stop: TASK };

    const closed = render(Call, { props: { k: 's1', call: stopped } }).body;
    expect(closed, 'the stop rides the closed row').toContain('>stopped<');
    expect(closed, 'and names the task it stopped').toContain(`stopped task ${TASK}`);
    expect(closed, 'a stopped call does not read as live').not.toContain('class="leaf running"');
    expect(closed, 'and carries no running ring').not.toContain('class="ring"');
  });

  /**
   * An empty tail is not nothing said: a zero-byte file, a path that names a
   * directory and a file of undecodable bytes all read as no lines, and an
   * empty box would be the blank the contract forbids.
   */
  it('says a tail that read as no lines in words', () => {
    outputs.post('seat', 'toolu_012ygCheCDa6s8YmU5JxxVp2', { kind: 'lines', lines: [] });

    const open = render(Call, { props: { k: 'f1', call: backgrounded(null), open: true } }).body;
    expect(open, 'the empty tail is drawn as the word it is').toContain(
      'the command wrote nothing',
    );
  });

  /** Rule 25 at the seam: a shape the build cannot name draws as itself. */
  it('draws an answer it cannot name rather than reading it as nothing', () => {
    outputs.post('seat', 'toolu_012ygCheCDa6s8YmU5JxxVp2', { kind: 'unknown' });

    const open = render(Call, { props: { k: 'f1', call: backgrounded(null), open: true } }).body;
    expect(open, 'the unknown shape is drawn plainly').toContain('the output arrived in a shape');
  });

  /** The tail draws even where the call's own body drew nothing: the row opens on the answer. */
  it('draws the tail for a row whose own body drew nothing', () => {
    outputs.post('seat', 'toolu_012ygCheCDa6s8YmU5JxxVp2', {
      kind: 'lines',
      lines: ['late line'],
    });

    const bare: ToolLeaf = { ...backgrounded(null), body: [] };
    const open = render(Call, { props: { k: 'f1', call: bare, open: true } }).body;
    expect(open, 'the tail draws with no other body').toContain('late line');
  });
});

describe('a tool-search row', () => {
  /** A tool-search call, as the fold hands it to the row. */
  const searchLeaf = (
    body: ToolLeaf['body'],
    title = 'loaded 2 tools \u{b7} vault get, search',
  ): ToolLeaf => ({
    id: 'toolu_ts_search',
    row: { kind: 'family', family: 'toolsearch' },
    name: 'ToolSearch',
    title,
    command: null,
    status: 'completed',
    backgrounded: false,
    note: null,
    stop: null,
    body,
    mutation: null,
    decision: null,
    forge: null,
    skill: null,
    image: null,
    imageNote: null,
  });

  /**
   * **The open row states the query and each loaded tool as short name and
   * wire name.** The mock's picked-open drawing, drawn from the `tools`
   * piece the fold builds.
   */
  it('draws the raw query and each loaded tool as its short and wire name', () => {
    const drawn = boxes(
      render(Call, {
        props: {
          k: 'ts1',
          open: true,
          call: searchLeaf([
            {
              kind: 'tools',
              query: 'select:vault__get,vault__search',
              loaded: [
                { short: 'vault get', wire: 'vault__get' },
                { short: 'vault search', wire: 'vault__search' },
              ],
              note: null,
            },
          ]),
        },
      }).body,
    );

    expect(drawn, 'one box holds the whole body').toHaveLength(1);
    const box = (drawn[0] ?? '').replace(/<!--[\s\S]*?-->/g, '');
    const lines = box.split(/<br\s*\/?>/);
    expect(lines, 'the query line and one line per loaded tool').toHaveLength(3);
    expect(lines[0], 'the query label, two spaces, then the raw query').toBe(
      '<span class="dim">query</span>  select:vault__get,vault__search',
    );
    expect(lines[1], 'a loaded tool as its short name beside its wire name').toBe(
      '<span class="tsn">vault get</span> \u{b7} <span class="dim">vault__get</span>',
    );
    expect(lines[2], 'the next loaded tool in result order').toBe(
      '<span class="tsn">vault search</span> \u{b7} <span class="dim">vault__search</span>',
    );
    expect(box, 'never the no-result fallback').not.toContain('no result');
  });

  it('draws a bare loaded tool once, with no wire half when short and wire match', () => {
    const drawn = boxes(
      render(Call, {
        props: {
          k: 'ts11',
          open: true,
          call: searchLeaf(
            [
              {
                kind: 'tools',
                query: '',
                loaded: [
                  { short: 'TaskStop', wire: 'TaskStop' },
                  { short: 'WebFetch', wire: 'WebFetch' },
                  { short: 'vault__', wire: 'vault__' },
                ],
                note: null,
              },
            ],
            'loaded 3 tools \u{b7} TaskStop, WebFetch, vault__',
          ),
        },
      }).body,
    );

    expect(drawn, 'one box holds the whole body').toHaveLength(1);
    const box = (drawn[0] ?? '').replace(/<!--[\s\S]*?-->/g, '');
    const lines = box.split(/<br\s*\/?>/);
    expect(lines, 'each bare tool draws once, including a fallback name equal to its wire').toEqual(
      [
        '<span class="tsn">TaskStop</span>',
        '<span class="tsn">WebFetch</span>',
        '<span class="tsn">vault__</span>',
      ],
    );
  });

  it('draws a mixed loaded list with the wire half only where it differs from the short name', () => {
    const drawn = boxes(
      render(Call, {
        props: {
          k: 'ts12',
          open: true,
          call: searchLeaf(
            [
              {
                kind: 'tools',
                query: '',
                loaded: [
                  { short: 'vault get', wire: 'vault__get' },
                  { short: 'TaskStop', wire: 'TaskStop' },
                ],
                note: null,
              },
            ],
            'loaded 2 tools \u{b7} vault get, TaskStop',
          ),
        },
      }).body,
    );

    expect(drawn, 'one box holds the whole body').toHaveLength(1);
    const box = (drawn[0] ?? '').replace(/<!--[\s\S]*?-->/g, '');
    const lines = box.split(/<br\s*\/?>/);
    expect(lines, 'a differing wire name keeps its wire half and a bare tool draws once').toEqual([
      '<span class="tsn">vault get</span> \u{b7} <span class="dim">vault__get</span>',
      '<span class="tsn">TaskStop</span>',
    ]);
  });

  /**
   * **A no-match result prints the CLI's own sentence under the query line.**
   * The sentence is the result's note, and an empty tool list draws no line.
   */
  it('draws the no-match sentence after the query line when nothing loaded', () => {
    const drawn = boxes(
      render(Call, {
        props: {
          k: 'ts2',
          open: true,
          call: searchLeaf(
            [
              {
                kind: 'tools',
                query: 'SendMessage',
                loaded: [],
                note: 'No matching deferred tools found',
              },
            ],
            "tool search \u{b7} 'SendMessage' \u{b7} no match",
          ),
        },
      }).body,
    );

    expect(drawn, 'one box holds the whole body').toHaveLength(1);
    const box = (drawn[0] ?? '').replace(/<!--[\s\S]*?-->/g, '');
    const lines = box.split(/<br\s*\/?>/);
    expect(lines, 'the query line and the sentence after a break').toEqual([
      '<span class="dim">query</span>  SendMessage',
      'No matching deferred tools found',
    ]);
    expect(box, 'no tool line is drawn for an empty list').not.toContain('class="tsn"');
  });

  /**
   * **An empty query draws no `query` label with nothing after it.** The label
   * and its two-space gap belong to the query line, so a piece with no query
   * and no loaded tools draws only the note the result carried.
   */
  it('draws only the note line for an empty-query no-match piece', () => {
    const drawn = boxes(
      render(Call, {
        props: {
          k: 'ts4',
          open: true,
          call: searchLeaf(
            [{ kind: 'tools', query: '', loaded: [], note: 'No matching deferred tools found' }],
            'ToolSearch',
          ),
        },
      }).body,
    );

    expect(drawn, 'one box holds the whole body').toHaveLength(1);
    const box = (drawn[0] ?? '').replace(/<!--[\s\S]*?-->/g, '');
    expect(box, 'the note alone, with no query label and no leading break').toBe(
      'No matching deferred tools found',
    );
  });

  it('draws the ToolSearch word when an empty-query piece carries nothing else', () => {
    // Rule 22: an opened row is never blank.
    const drawn = boxes(
      render(Call, {
        props: {
          k: 'ts5',
          open: true,
          call: searchLeaf([{ kind: 'tools', query: '', loaded: [], note: null }], 'ToolSearch'),
        },
      }).body,
    );

    expect(drawn, 'one box holds the whole body').toHaveLength(1);
    const box = (drawn[0] ?? '').replace(/<!--[\s\S]*?-->/g, '');
    expect(box, 'the body never draws blank').toBe('ToolSearch');
  });

  it('draws the ToolSearch word when an empty-query piece carries a blank note', () => {
    // A blank note is no note: it must not defeat the fallback or draw an
    // empty box.
    const drawn = boxes(
      render(Call, {
        props: {
          k: 'ts7',
          open: true,
          call: searchLeaf([{ kind: 'tools', query: '', loaded: [], note: '' }], 'ToolSearch'),
        },
      }).body,
    );

    expect(drawn, 'one box holds the whole body').toHaveLength(1);
    const box = (drawn[0] ?? '').replace(/<!--[\s\S]*?-->/g, '');
    expect(box, 'the body never draws blank').toBe('ToolSearch');
  });

  it('draws no trailing blank line for a whitespace-only note', () => {
    const drawn = boxes(
      render(Call, {
        props: {
          k: 'ts8',
          open: true,
          call: searchLeaf(
            [
              {
                kind: 'tools',
                query: 'select:vault__get',
                loaded: [{ short: 'vault get', wire: 'vault__get' }],
                note: '  ',
              },
            ],
            'loaded 1 tool \u{b7} vault get',
          ),
        },
      }).body,
    );

    expect(drawn, 'one box holds the whole body').toHaveLength(1);
    const box = (drawn[0] ?? '').replace(/<!--[\s\S]*?-->/g, '');
    const lines = box.split(/<br\s*\/?>/);
    expect(lines, 'the query line and the tool line only').toEqual([
      '<span class="dim">query</span>  select:vault__get',
      '<span class="tsn">vault get</span> \u{b7} <span class="dim">vault__get</span>',
    ]);
  });

  it('draws the ToolSearch word when an empty-query piece carries an escape-only note', () => {
    const drawn = boxes(
      render(Call, {
        props: {
          k: 'ts9',
          open: true,
          call: searchLeaf(
            [{ kind: 'tools', query: '', loaded: [], note: '\u001b[31m\u001b[0m' }],
            'ToolSearch',
          ),
        },
      }).body,
    );

    expect(drawn, 'one box holds the whole body').toHaveLength(1);
    const box = (drawn[0] ?? '').replace(/<!--[\s\S]*?-->/g, '');
    expect(box, 'the escape-only note is treated as absent').toBe('ToolSearch');
  });

  it('strips escapes from a tool-search body note', () => {
    const drawn = boxes(
      render(Call, {
        props: {
          k: 'ts10',
          open: true,
          call: searchLeaf(
            [
              {
                kind: 'tools',
                query: 'SendMessage',
                loaded: [],
                note: '\u001b[31mRed\u001b[0m',
              },
            ],
            "tool search \u{b7} 'SendMessage' \u{b7} no match",
          ),
        },
      }).body,
    );

    expect(drawn, 'one box holds the whole body').toHaveLength(1);
    const box = (drawn[0] ?? '').replace(/<!--[\s\S]*?-->/g, '');
    const lines = box.split(/<br\s*\/?>/);
    expect(lines, 'the query line then the note with its escapes stripped').toEqual([
      '<span class="dim">query</span>  SendMessage',
      'Red',
    ]);
    expect(box, 'no escape bytes in the box').not.toContain('\u001b');
  });

  it('starts an empty-query tool list with the tool line, not the query label', () => {
    const drawn = boxes(
      render(Call, {
        props: {
          k: 'ts6',
          open: true,
          call: searchLeaf(
            [
              {
                kind: 'tools',
                query: '',
                loaded: [{ short: 'vault get', wire: 'vault__get' }],
                note: null,
              },
            ],
            'ToolSearch',
          ),
        },
      }).body,
    );

    expect(drawn, 'one box holds the whole body').toHaveLength(1);
    const box = (drawn[0] ?? '').replace(/<!--[\s\S]*?-->/g, '');
    const lines = box.split(/<br\s*\/?>/);
    expect(lines, 'the tool line leads the body, with no empty line above it').toEqual([
      '<span class="tsn">vault get</span> \u{b7} <span class="dim">vault__get</span>',
    ]);
    expect(box, 'no bare query label').not.toContain('>query<');
  });
});

describe("a Bash call's edit diff", () => {
  const PACKED = {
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
        hunks: [
          {
            oldStart: 0,
            oldLines: 0,
            newStart: 1,
            newLines: 1,
            lines: ['+fresh'],
          },
        ],
      },
    ],
    changedFiles: ['src/a.ts', 'src/b.ts'],
  };

  const bash = (record: unknown, content = 'formatted'): ToolLeaf =>
    leafOf(
      'toolu_bash_diff',
      'Bash',
      { command: './scripts/format.sh' },
      { type: 'tool_result', content },
      record,
    );

  const closed = (call: ToolLeaf): string =>
    render(Call, { props: { k: 'bash-diff', call, open: false } }).body;
  const open = (call: ToolLeaf): string =>
    render(Call, { props: { k: 'bash-diff', call, open: true } }).body;

  it('opens the diff row by default, and draws the figure with no body once the reader collapses it', () => {
    const leaf = bash({ bashEditDiff: PACKED });
    expect(
      opensByDefault(leaf.name, leaf.body, leaf.decision, leaf.bashDiff ?? null),
      'open by default',
    ).toBe(true);
    const summary = closed(leaf);
    expect(summary, 'the summary carries the figure').toContain(
      '<span class="fam-fig">2 files \u{b7} +2 \u{2212}1</span>',
    );
    expect(summary, 'no patch panel while closed').not.toContain('class="code panel"');
    expect(summary, 'no grid while closed').not.toContain('class="dif"');
    expect(summary, 'no caption while closed').not.toContain('class="patchline"');
  });

  it('opens onto the output, then one patch panel with the file chips and caption', () => {
    const leaf = bash({ bashEditDiff: PACKED });
    const body = open(leaf);
    expect(body, 'the output draws').toContain('formatted');
    expect(body, 'the patch panel draws').toContain('class="code panel"');
    expect(body, 'a header per file').toContain('class="filehead"');
    expect(body, 'the paths are named').toContain('src/a.ts');
    expect(body, 'the created chip is text').toContain('<span class="fh-chip new">created</span>');
    expect(body, 'the caption repeats the figure').toContain(
      '<span class="patchsize">2 files \u{b7} +2 \u{2212}1</span>',
    );
    expect(body, 'no moreFiles caption at zero').not.toContain('more files');
    expect(body.indexOf('formatted'), 'output precedes the patch panel').toBeLessThan(
      body.indexOf('class="filehead"'),
    );
    expect(body.indexOf('class="filehead"'), 'the caption follows the panel').toBeLessThan(
      body.indexOf('class="patchline"'),
    );
    expect(
      body,
      'changed paths draw only for an unavailable diff, even when the record lists them',
    ).not.toContain('changed:');
  });

  it('draws a deleted chip and both chips when both marks are true', () => {
    const leaf = bash({
      bashEditDiff: {
        files: [
          {
            filePath: 'src/gone.ts',
            deleted: true,
            hunks: [{ oldStart: 1, oldLines: 1, newStart: 0, newLines: 0, lines: ['-x'] }],
          },
          { filePath: 'src/both.ts', created: true, deleted: true, hunks: [] },
        ],
      },
    });
    const body = open(leaf);
    expect(body, 'a deleted chip').toContain('<span class="fh-chip del">deleted</span>');
    expect(
      body.match(/<span class="fh-chip new">created<\/span>/g),
      'one created chip on the both-marked file',
    ).toHaveLength(1);
    expect(
      body.match(/<span class="fh-chip del">deleted<\/span>/g),
      'both files carry the deleted chip',
    ).toHaveLength(2);
  });

  it('draws the diff as the body when the output printed nothing', () => {
    const leaf = bash({ bashEditDiff: PACKED }, '');
    expect(leaf.body, 'the body carries no text piece').toEqual([]);
    const body = open(leaf);
    expect(body, 'the diff still draws').toContain('class="code panel"');
    expect(body, 'and no no-result words appear').not.toContain('no result');
  });

  it('draws skipped as its caption alone, with no figure and no panel', () => {
    const leaf = bash({ bashEditDiff: { skipped: true } }, 'RESET-OUTPUT-TEXT');
    const summary = closed(leaf);
    expect(summary, 'no figure on a skipped diff').not.toContain('fam-fig');
    const body = open(leaf);
    expect(body, 'the skipped caption').toContain('diff skipped (destructive git command)');
    expect(body, 'the output still draws').toContain('RESET-OUTPUT-TEXT');
    expect(body, 'no patch panel').not.toContain('class="code panel"');
    expect(body, 'no grid').not.toContain('class="dif"');
    expect(body.indexOf('RESET-OUTPUT-TEXT'), 'output comes before the caption').toBeLessThan(
      body.indexOf('diff skipped'),
    );
  });

  it('lets skipped win over unavailable, listed files and moreFiles', () => {
    const leaf = bash(
      {
        bashEditDiff: {
          skipped: true,
          unavailable: true,
          changedFiles: ['src/a.ts'],
          files: PACKED.files,
          moreFiles: 2,
        },
      },
      'done',
    );
    const body = open(leaf);
    expect(body, 'the skipped caption draws').toContain('diff skipped (destructive git command)');
    expect(body, 'unavailable does not draw').not.toContain('diff unavailable');
    expect(body, 'changed paths do not draw').not.toContain('changed:');
    expect(body, 'moreFiles does not draw').not.toContain('more file');
    expect(body, 'no panel draws').not.toContain('class="code panel"');
    expect(body, 'no figure draws').not.toContain('fam-fig');
  });

  it('draws unavailable with changed paths, and alone without them', () => {
    const withPaths = bash(
      {
        bashEditDiff: {
          unavailable: true,
          changedFiles: ['docs/api.md', 'docs/api-index.md'],
        },
      },
      'WROTE-DOCS-TEXT',
    );
    expect(closed(withPaths), 'no figure on unavailable').not.toContain('fam-fig');
    const body = open(withPaths);
    expect(body, 'the unavailable caption').toContain('diff unavailable');
    expect(body, 'the changed paths are named').toContain(
      'changed: docs/api.md, docs/api-index.md',
    );
    expect(body, 'the changed paths ride the wrapping span').toContain(
      '<span class="patchsize">changed: docs/api.md, docs/api-index.md</span>',
    );
    expect(body, 'no patch panel').not.toContain('class="code panel"');
    expect(body, 'no grid').not.toContain('class="dif"');
    expect(body.indexOf('WROTE-DOCS-TEXT'), 'output precedes the caption').toBeLessThan(
      body.indexOf('diff unavailable'),
    );

    const alone = bash({ bashEditDiff: { unavailable: true } }, 'wrote docs');
    expect(closed(alone), 'no figure on an unavailable diff with no files').not.toContain(
      'fam-fig',
    );
    const aloneBody = open(alone);
    expect(aloneBody, 'unavailable alone still draws').toContain('diff unavailable');
    expect(aloneBody, 'no changed path span').not.toContain('changed:');
    expect(aloneBody, 'no patch panel').not.toContain('class="code panel"');
    expect(aloneBody, 'no moreFiles caption').not.toContain('more file');
  });

  it('draws listed files beside an unavailable note, with the figure and moreFiles caption', () => {
    const leaf = bash(
      {
        bashEditDiff: {
          files: PACKED.files,
          moreFiles: 2,
          changedFiles: ['src/a.ts', 'src/b.ts', 'build/huge.bin'],
          unavailable: true,
        },
      },
      'WROTE-FILES-TEXT',
    );
    expect(closed(leaf), 'the closed row carries the listed-files figure').toContain(
      '<span class="fam-fig">2 files \u{b7} +2 \u{2212}1</span>',
    );
    const body = open(leaf);
    expect(body, 'the patch panel draws').toContain('class="code panel"');
    expect(body, 'a header per listed file').toContain('class="filehead"');
    expect(body, 'the caption repeats the figure').toContain(
      '<span class="patchsize">2 files \u{b7} +2 \u{2212}1</span>',
    );
    expect(body, 'the moreFiles caption draws').toContain(
      '<span class="patchmark">2 more files</span>',
    );
    expect(body, 'the unavailable note draws').toContain('diff unavailable');
    expect(body, 'the changed paths draw').toContain('changed: src/a.ts, src/b.ts, build/huge.bin');
    expect(body.indexOf('WROTE-FILES-TEXT'), 'output precedes the panel').toBeLessThan(
      body.indexOf('class="code panel"'),
    );
    expect(body.indexOf('class="code panel"'), 'the panel precedes the note').toBeLessThan(
      body.indexOf('diff unavailable'),
    );
  });

  it('draws moreFiles beside an unavailable note when no files are listed', () => {
    const leaf = bash(
      {
        bashEditDiff: {
          files: [],
          moreFiles: 2,
          changedFiles: ['build/huge.bin'],
          unavailable: true,
        },
      },
      'SKIPPED-HUGE-TEXT',
    );
    expect(closed(leaf), 'no figure without listed files').not.toContain('fam-fig');
    const body = open(leaf);
    expect(body, 'the moreFiles caption draws').toContain(
      '<span class="patchmark">2 more files</span>',
    );
    expect(body, 'the unavailable note draws').toContain('diff unavailable');
    expect(body, 'the changed paths draw').toContain('changed: build/huge.bin');
    expect(body, 'no patch panel').not.toContain('class="code panel"');
    expect(body.indexOf('SKIPPED-HUGE-TEXT'), 'output precedes the caption').toBeLessThan(
      body.indexOf('2 more files'),
    );
    expect(body.indexOf('2 more files'), 'the caption precedes the note').toBeLessThan(
      body.indexOf('diff unavailable'),
    );
  });

  it('draws only the moreFiles caption when no files are listed', () => {
    const three = bash({ bashEditDiff: { files: [], moreFiles: 3 } }, 'RENAMED-OUTPUT-TEXT');
    expect(three.bashDiff ?? null, 'the diff exists to carry moreFiles').not.toBeNull();
    expect(closed(three), 'no figure draws').not.toContain('fam-fig');
    const body = open(three);
    expect(body, 'the caption is the only patch content').toContain('3 more files');
    expect(body, 'no patch panel draws').not.toContain('class="code panel"');
    expect(body, 'no patchsize totals draw').not.toContain('patchsize');
    expect(body.indexOf('RENAMED-OUTPUT-TEXT'), 'output precedes the caption').toBeLessThan(
      body.indexOf('3 more files'),
    );

    const one = bash({ bashEditDiff: { files: [], moreFiles: 1 } }, 'renamed');
    expect(open(one), 'the caption keeps the fixed wording at one').toContain('1 more files');
  });

  it('draws the figure caption and appends the moreFiles marker when files are listed', () => {
    const leaf = bash({ bashEditDiff: { ...PACKED, moreFiles: 2 } }, 'formatted');
    expect(closed(leaf), 'the closed figure counts listed files only').toContain(
      '<span class="fam-fig">2 files \u{b7} +2 \u{2212}1</span>',
    );
    const body = open(leaf);
    expect(body, 'the caption repeats the listed totals').toContain(
      '<span class="patchsize">2 files \u{b7} +2 \u{2212}1</span>',
    );
    expect(body, 'and appends the moreFiles marker').toContain(
      '<span class="patchmark">2 more files</span>',
    );
    expect(body.indexOf('class="code panel"'), 'the panel precedes the caption').toBeLessThan(
      body.indexOf('<span class="patchmark">2 more files</span>'),
    );

    const one = bash({ bashEditDiff: { ...PACKED, moreFiles: 1 } }, 'formatted');
    expect(open(one), 'the caption keeps the fixed wording at one').toContain(
      '<span class="patchmark">1 more files</span>',
    );
  });

  it('draws the image and its Bash diff together in the open row', () => {
    const leaf = leafOf(
      'toolu_bash_shot',
      'Bash',
      { command: 'screenshot.sh' },
      {
        type: 'tool_result',
        content: [
          {
            type: 'image',
            source: { type: 'base64', media_type: 'image/png', data: 'AAAA' },
          },
        ],
      },
      { bashEditDiff: PACKED },
    );
    expect(leaf.image, 'precondition: the result carries an image').not.toBeNull();
    expect(closed(leaf), 'the closed row carries the figure').toContain(
      '<span class="fam-fig">2 files \u{b7} +2 \u{2212}1</span>',
    );
    const body = open(leaf);
    expect(body, 'the picture draws').toContain('data:image/png;base64,AAAA');
    expect(body, 'the patch panel draws').toContain('class="code panel"');
    expect(body, 'a header per listed file').toContain('class="filehead"');
    expect(body, 'the caption repeats the figure').toContain(
      '<span class="patchsize">2 files \u{b7} +2 \u{2212}1</span>',
    );
    expect(
      body.indexOf('data:image/png;base64,AAAA'),
      'the picture precedes the patch panel',
    ).toBeLessThan(body.indexOf('class="code panel"'));
  });

  it('draws the omitted marker after the output for a capped Bash record', () => {
    const leaf = bash({ omitted: true, bytes: 5_200_000 }, 'OK-OUTPUT-TEXT');
    expect(leaf.bashDiff, 'no diff on an omitted record').toBeNull();
    expect(
      opensByDefault(leaf.name, leaf.body, leaf.decision, leaf.bashDiff ?? null),
      'opens on the omission',
    ).toBe(true);
    const body = open(leaf);
    expect(body, 'the output draws').toContain('OK-OUTPUT-TEXT');
    expect(body, 'the omitted marker draws').toContain('omitted, 5.0 MB');
    expect(body, 'in the patchline chrome').toContain('class="patchmark"');
    expect(body.indexOf('OK-OUTPUT-TEXT'), 'output precedes the marker').toBeLessThan(
      body.indexOf('omitted, 5.0 MB'),
    );
    expect(closed(leaf), 'no figure').not.toContain('fam-fig');
  });

  it('keeps the output and the row intact for a malformed record', () => {
    const leaf = bash({ bashEditDiff: { files: 'nope' } }, 'STILL-HERE-TEXT');
    expect(leaf.bashDiff).toBeNull();
    expect(closed(leaf), 'no figure').not.toContain('fam-fig');
    const body = open(leaf);
    expect(body, 'the output still draws').toContain('STILL-HERE-TEXT');
    expect(body, 'no patch panel').not.toContain('class="code panel"');
    expect(body, 'no grid').not.toContain('class="dif"');
  });

  it('styles the file headers, chips and wrapping caption from the existing tokens', () => {
    const sheet = readFileSync(new URL('../assets/web.css', import.meta.url), 'utf8');
    expect(sheet, 'the path ellipsizes').toContain(
      '.fh-path { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; min-width: 0; }',
    );
    expect(sheet, 'the caption wraps').toContain('flex-wrap: wrap; gap: 0 6px;');
    expect(sheet, 'the changed paths break anywhere inside the sheet').toContain(
      '.patchsize { margin-right: 2px; overflow-wrap: anywhere; min-width: 0; }',
    );
    expect(sheet, 'created chip uses the ok token').toContain(
      '.fh-chip.new { color: var(--ok); border-color: rgba(130,199,107,.4); }',
    );
    expect(sheet, 'deleted chip uses the bad token').toContain(
      '.fh-chip.del { color: var(--bad); border-color: rgba(224,104,62,.4); }',
    );
    expect(sheet, 'the first file header drops its top border').toContain(
      '.panel > .filehead:first-child { border-top: 0; }',
    );
  });
});
