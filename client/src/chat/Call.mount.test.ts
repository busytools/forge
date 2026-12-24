// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

import Call from './Call.svelte';
import type { ToolLeaf } from './leaves';
import { leafOf } from './leaves';
import { outputs } from './outputs.svelte';
import { subagents } from './subagents.svelte';
import Refold from './testing/call-refold.svelte';
import type { SubagentCard } from '../session/wire';

/** A backgrounded call that has ended, as the fold hands it to the row. */
const backgrounded: ToolLeaf = {
  id: 'toolu_bgwatch',
  row: { kind: 'family', family: 'bash' },
  name: 'Bash',
  title: 'watch the run',
  command: 'gh run watch',
  status: 'completed',
  backgrounded: true,
  note: null,
  stop: null,
  body: [{ kind: 'text', text: 'Command running in background with ID: bj5g0t2kq.' }],
  mutation: null,
  decision: null,
  forge: null,
  skill: null,
  image: null,
  imageNote: null,
};

describe('the call row, mounted', () => {
  afterEach(() => {
    outputs.clear('seat');
    subagents.sync(null);
    document.body.innerHTML = '';
  });

  /**
   * The on-open read is the row's own ask: a settled backgrounded call reads
   * once per open, and the ask goes over the column's connection, which the
   * callback is.
   */
  it("asks for the call's own output when the reader opens it, once", () => {
    const asked: string[] = [];
    const app = mount(Call, {
      target: document.body,
      props: {
        k: 'f1',
        call: backgrounded,
        open: true,
        onreadoutput: (id: string) => asked.push(id),
      },
    });
    try {
      flushSync();
      flushSync();
      expect(asked, 'the open asks for this call, exactly once').toEqual(['toolu_bgwatch']);
    } finally {
      void unmount(app);
    }
  });

  /** A call that ran in the foreground has no task, so there is no file to ask about. */
  it('asks for nothing when the call ran in the foreground', () => {
    const asked: string[] = [];
    const app = mount(Call, {
      target: document.body,
      props: {
        k: 'f2',
        call: { ...backgrounded, id: 'toolu_fg', backgrounded: false },
        open: true,
        onreadoutput: (id: string) => asked.push(id),
      },
    });
    try {
      flushSync();
      expect(asked, 'no ask for a call with no task').toEqual([]);
    } finally {
      void unmount(app);
    }
  });

  /** A row with no column to ask through draws what it has and invents nothing. */
  it('asks for nothing when the row has no way to ask', () => {
    const app = mount(Call, {
      target: document.body,
      props: { k: 'f3', call: backgrounded, open: true },
    });
    try {
      flushSync();
      expect(document.body.textContent ?? '', 'the ack still draws').toContain('bj5g0t2kq');
    } finally {
      void unmount(app);
    }
  });

  /**
   * The fold hands the row a NEW object on every frame the turn appends, so
   * an effect keyed on the call would ask per frame of the row's own
   * streaming turn - a dispatch, a file read and an answer each. The row
   * remembers the id it asked for in this open, so a re-fold asks nothing.
   */
  it('asks nothing more when the fold re-hands the call', () => {
    const asked: string[] = [];
    const app = mount(Refold, {
      target: document.body,
      props: { call: backgrounded, onreadoutput: (id: string) => asked.push(id) },
    }) as unknown as { refold: () => void };
    try {
      flushSync();
      app.refold();
      app.refold();
      flushSync();
      expect(asked, 'value-identical re-folds ask nothing').toEqual(['toolu_bgwatch']);
    } finally {
      void unmount(app);
    }
  });

  /**
   * **A running row holds a watch.** The file the CLI streams a backgrounded
   * call's output to is there from launch - its path composes from the launch
   * frame's session and task ids and the seat's cwd slug - so while the row
   * is open and the call still runs the row asks the server to tail it, and
   * nothing sets an interval.
   */
  it('an open running row starts a watch and sets no interval', () => {
    vi.useFakeTimers();
    const interval = vi.spyOn(globalThis, 'setInterval');
    try {
      const watched: [string, boolean][] = [];
      const asked: string[] = [];
      const app = mount(Refold, {
        target: document.body,
        props: {
          call: { ...backgrounded, status: 'in_progress' as const },
          onreadoutput: (id: string) => asked.push(id),
          onwatchoutput: (id: string, watch: boolean) => watched.push([id, watch]),
        },
      }) as unknown as { refold: () => void };
      try {
        flushSync();
        expect(watched, 'the open starts the watch at once').toEqual([['toolu_bgwatch', true]]);
        expect(asked, 'a running row asks for no read of its own').toEqual([]);
        expect(interval, 'the row sets no interval').not.toHaveBeenCalled();
        app.refold();
        app.refold();
        flushSync();
        expect(watched, 'value-identical re-folds keep the one watch').toEqual([
          ['toolu_bgwatch', true],
        ]);
        vi.advanceTimersByTime(5_000);
        expect(watched, 'and time passing sends no further watch').toEqual([
          ['toolu_bgwatch', true],
        ]);
        expect(asked, 'nor any timed read').toEqual([]);
      } finally {
        void unmount(app);
      }
    } finally {
      interval.mockRestore();
      vi.useRealTimers();
    }
  });

  /** A closed or unmounted running row holds no watch, and a lost background stops one too. */
  it('closing or unmounting sends watch false', async () => {
    const watched: [string, boolean][] = [];
    const app = mount(Call, {
      target: document.body,
      props: {
        k: 'f6',
        call: { ...backgrounded, status: 'in_progress' as const },
        onwatchoutput: (id: string, watch: boolean) => watched.push([id, watch]),
      },
    });
    flushSync();
    expect(watched, 'a closed row watches nothing').toEqual([]);
    const row = document.querySelector('details');
    if (!(row instanceof HTMLDetailsElement)) throw new Error('the row drew no details');
    row.open = true;
    row.dispatchEvent(new Event('toggle'));
    flushSync();
    expect(watched, 'opening the row starts the watch').toEqual([['toolu_bgwatch', true]]);

    row.open = false;
    row.dispatchEvent(new Event('toggle'));
    flushSync();
    expect(watched, 'closing the row stops the watch').toEqual([
      ['toolu_bgwatch', true],
      ['toolu_bgwatch', false],
    ]);

    row.open = true;
    row.dispatchEvent(new Event('toggle'));
    flushSync();
    expect(watched.at(-1), 're-opening starts it again').toEqual(['toolu_bgwatch', true]);
    await unmount(app);
    expect(watched.at(-1), 'unmounting stops the watch').toEqual(['toolu_bgwatch', false]);

    const other: [string, boolean][] = [];
    const second = mount(Refold, {
      target: document.body,
      props: {
        call: { ...backgrounded, status: 'in_progress' as const },
        onwatchoutput: (id: string, watch: boolean) => other.push([id, watch]),
      },
    }) as unknown as { unbackground: () => void };
    try {
      flushSync();
      expect(other, 'the second row starts its watch').toEqual([['toolu_bgwatch', true]]);
      second.unbackground();
      flushSync();
      expect(other, 'leaving the background stops it').toEqual([
        ['toolu_bgwatch', true],
        ['toolu_bgwatch', false],
      ]);
    } finally {
      void unmount(second);
    }
  });

  /**
   * **A settled row reads once, finally.** The open asks for the tail's final
   * state, and the settle of a run in flight stops the watch before sending
   * the same one final read.
   */
  it("a settled row's open still sends one final read once", () => {
    const asked: [string, boolean | undefined][] = [];
    const watched: [string, boolean][] = [];
    const app = mount(Refold, {
      target: document.body,
      props: {
        call: backgrounded,
        onreadoutput: (id: string, final?: boolean) => asked.push([id, final]),
        onwatchoutput: (id: string, watch: boolean) => watched.push([id, watch]),
      },
    }) as unknown as { refold: () => void };
    try {
      flushSync();
      expect(watched, 'a settled row holds no watch').toEqual([]);
      expect(asked, 'its open sends one final read').toEqual([['toolu_bgwatch', true]]);
      app.refold();
      flushSync();
      expect(asked, 'and a re-fold asks nothing more').toEqual([['toolu_bgwatch', true]]);
    } finally {
      void unmount(app);
    }

    const runningAsked: [string, boolean | undefined][] = [];
    const runningWatched: [string, boolean][] = [];
    const running = mount(Refold, {
      target: document.body,
      props: {
        call: { ...backgrounded, status: 'in_progress' as const },
        onreadoutput: (id: string, final?: boolean) => runningAsked.push([id, final]),
        onwatchoutput: (id: string, watch: boolean) => runningWatched.push([id, watch]),
      },
    }) as unknown as { settle: () => void; refold: () => void };
    try {
      flushSync();
      expect(runningWatched, 'a running row holds a watch').toEqual([['toolu_bgwatch', true]]);
      expect(runningAsked, 'and sends no read of its own').toEqual([]);
      running.settle();
      flushSync();
      expect(runningWatched, 'settling stops the watch').toEqual([
        ['toolu_bgwatch', true],
        ['toolu_bgwatch', false],
      ]);
      expect(runningAsked, 'and asks once, final, for the ending tail').toEqual([
        ['toolu_bgwatch', true],
      ]);
      running.refold();
      flushSync();
      expect(runningAsked, 'a settled re-fold asks nothing more').toHaveLength(1);
    } finally {
      void unmount(running);
    }
  });

  /** Closing forgets the ask, so the re-open asks again - the read heals a file gone between visits. */
  it('asks again after a close and a re-open', () => {
    const asked: string[] = [];
    const app = mount(Call, {
      target: document.body,
      props: {
        k: 'f4',
        call: backgrounded,
        onreadoutput: (id: string) => asked.push(id),
      },
    });
    try {
      flushSync();
      expect(asked, 'a closed row asks nothing').toEqual([]);

      const row = document.querySelector('details');
      if (!(row instanceof HTMLDetailsElement)) throw new Error('the row drew no details');
      row.open = true;
      row.dispatchEvent(new Event('toggle'));
      flushSync();
      expect(asked, 'the open asks').toEqual(['toolu_bgwatch']);

      row.open = false;
      row.dispatchEvent(new Event('toggle'));
      flushSync();
      row.open = true;
      row.dispatchEvent(new Event('toggle'));
      flushSync();
      expect(asked, 'and the re-open asks again').toEqual(['toolu_bgwatch', 'toolu_bgwatch']);
    } finally {
      void unmount(app);
    }
  });

  /**
   * A capped edit names what the page left out on its marks line, beside the
   * figures it already draws - not as a body line of its own (#2374).
   */
  it('draws an omitted edit on the marks line, not as body prose', () => {
    const capped: ToolLeaf = {
      ...backgrounded,
      id: 'toolu_edit',
      row: { kind: 'family', family: 'edit' },
      name: 'Edit',
      title: 'a.rs',
      backgrounded: false,
      body: [{ kind: 'diff', old: 'one', new: 'two' }],
      mutation: {
        hunks: 1,
        added: 1,
        removed: 1,
        all: false,
        outside: true,
        omitted: 5_200_000,
      },
    };
    const app = mount(Call, {
      target: document.body,
      props: { k: 'f6', call: capped, open: true },
    });
    try {
      flushSync();
      expect(
        Array.from(document.querySelectorAll('.patchline .patchmark')).map((el) => el.textContent),
        'the marks line carries both figures',
      ).toEqual(['changed outside this edit', 'omitted, 5.0 MB']);
      expect(
        Array.from(document.querySelectorAll('.term, .prose')).some((el) =>
          el.textContent.includes('omitted'),
        ),
        'and no body text repeats it',
      ).toBe(false);
    } finally {
      void unmount(app);
    }
  });

  /**
   * A capped question's row keeps the question's own glyph and opens on the
   * size the page left out, drawn in the diff's marks line (#2374).
   */
  it('draws a capped question as a question row that opens on the omission', () => {
    const capped: ToolLeaf = {
      ...backgrounded,
      id: 'toolu_q',
      row: { kind: 'family', family: 'question' },
      name: 'AskUserQuestion',
      title: 'Which colour?',
      backgrounded: false,
      body: [{ kind: 'omitted', bytes: 100_166 }],
    };
    const app = mount(Call, {
      target: document.body,
      props: { k: 'f5', call: capped, open: true },
    });
    try {
      flushSync();
      expect(
        document.querySelector('summary use')?.getAttribute('href'),
        'the question glyph, not the tool glyph',
      ).toBe('#i-question');
      expect(
        document.querySelector('.body .patchline .patchmark')?.textContent,
        'the omission on the marks line',
      ).toBe('omitted, 98 KB');
    } finally {
      void unmount(app);
    }
  });

  /**
   * A refusal rides the row it refused: the wire's own subtype is the chip,
   * so the call that failed says the CLI refused it rather than only that it
   * never came back (#2764).
   */
  it('draws a permission refusal as the chip on the call row it names', () => {
    const app = mount(Call, {
      target: document.body,
      props: {
        k: 'f-denied',
        call: {
          ...backgrounded,
          status: 'failed',
          denied: { mark: 'permission_denied', reason: 'Contains simple_expansion' },
        },
      },
    });
    try {
      flushSync();
      expect(
        document.querySelector('summary .fam-chip')?.textContent,
        'the row says the CLI refused it',
      ).toBe('permission_denied');
    } finally {
      void unmount(app);
    }
  });

  /**
   * A third-party MCP call whose input happens to carry a command is still
   * markdown: the lane is the forge terminal's run, not the field's presence,
   * so another server's rendering cannot change here.
   */
  it('draws a third-party MCP result as markdown even when its input carried a command', () => {
    const app = mount(Call, {
      target: document.body,
      props: {
        k: 'f-acme',
        open: true,
        call: {
          ...backgrounded,
          row: { kind: 'mcp' },
          name: 'mcp__acme__deploy',
          title: 'deploy staging',
          command: 'deploy --prod',
          status: 'failed',
          body: [{ kind: 'text', text: 'deployed **staging**' }],
        },
      },
    });
    try {
      flushSync();
      expect(document.querySelector('.panel.bodytext'), 'not the terminal box').toBeNull();
      expect(
        document.querySelector('.pbody')?.textContent,
        'the server wrote markdown, and markdown is what draws',
      ).toContain('deployed');
    } finally {
      void unmount(app);
    }
  });

  /**
   * **A settled call with no result is a failure, not a held card.** The fold
   * used to build a pending card from the call's input even after the call
   * settled failed without a result, which put "waiting for your approval" on
   * a dead row and hid the failure tail behind it.
   */
  it('draws an abandoned forge call as its failure tail, with no pending card', () => {
    const call = leafOf(
      'toolu_v',
      'mcp__forge__vault__update',
      { id: 'cipher-bank', name: 'bank' },
      undefined,
      undefined,
      undefined,
      true,
    );
    expect(call.status, 'an abandoned call settles failed').toBe('failed');
    expect(call.forge, 'and carries no card').toBeNull();
    const app = mount(Call, {
      target: document.body,
      props: { k: 'f-vault-abandoned', call, open: true },
    });
    try {
      flushSync();
      const summary = document.querySelector('summary');
      expect(
        summary?.querySelector('.fam-tail')?.textContent,
        'the failure tail draws the reason',
      ).toBe('no result');
      expect(summary?.textContent ?? '', 'no pending card chip draws').not.toContain(
        'waiting for your approval',
      );
      expect(
        Array.from(summary?.querySelectorAll('.fam-chip') ?? []),
        'and no card chips draw',
      ).toEqual([]);
    } finally {
      void unmount(app);
    }
  });

  /**
   * A partially failed vault batch arrives as `is_error: true` with its
   * per-item results JSON as the body. The row keeps its results card: the
   * title and chips draw on the closed row, never the `{` first line of the
   * JSON as a failure tail, and opening draws the card.
   */
  it('keeps the results card and chips on a partially failed vault batch row', () => {
    const call = leafOf(
      'toolu_vault_batch',
      'mcp__forge__vault__batch',
      {
        actions: [
          { tool: 'vault__update', args: {} },
          { tool: 'vault__trash', args: {} },
          { tool: 'vault__folder_create', args: {} },
        ],
      },
      {
        type: 'tool_result',
        tool_use_id: 'toolu_vault_batch',
        is_error: true,
        content: [
          {
            type: 'text',
            text: JSON.stringify(
              {
                results: [
                  {
                    index: 1,
                    tool: 'vault__update',
                    summary: "change password on 'bank'",
                    outcome: 'applied',
                    result: {},
                  },
                  {
                    index: 2,
                    tool: 'vault__trash',
                    summary: "move 'old forum' to the trash",
                    outcome: 'failed',
                    error: 'vaultwarden answered 404',
                  },
                  {
                    index: 3,
                    tool: 'vault__folder_create',
                    summary: "create folder 'Finance'",
                    outcome: 'applied',
                    result: {},
                  },
                ],
              },
              null,
              2,
            ),
          },
        ],
      },
    );
    expect(call.status, 'the error result settles the row as failed').toBe('failed');
    const app = mount(Call, { target: document.body, props: { k: 'f-vault-batch', call } });
    try {
      flushSync();
      const summary = document.querySelector('summary');
      expect(summary?.querySelector('.tn')?.textContent, 'the card title is the row title').toBe(
        'applied 2 of 3 vault actions',
      );
      expect(
        Array.from(summary?.querySelectorAll('.fam-chip') ?? []).map((chip) => chip.textContent),
        'both chips draw on the closed row',
      ).toEqual(['2 applied', '1 failed']);
      expect(
        summary?.querySelector('.fam-tail'),
        'no JSON first line draws as the tail',
      ).toBeNull();
      expect(summary?.textContent ?? '', 'the raw body never reaches the row').not.toContain('{');

      const row = document.querySelector('details');
      if (!(row instanceof HTMLDetailsElement)) throw new Error('the row drew no details');
      row.open = true;
      row.dispatchEvent(new Event('toggle'));
      flushSync();
      expect(
        document.querySelector('.body .fam-list'),
        'opening draws the results card',
      ).not.toBeNull();
      const states = Array.from(document.querySelectorAll('.body .fam-state')).map(
        (state) => state.textContent,
      );
      expect(states, 'every item state draws').toEqual(['applied', 'failed', 'applied']);
      expect(document.querySelector('.body')?.textContent, 'with the failed reason').toContain(
        "move 'old forum' to the trash: vaultwarden answered 404",
      );
    } finally {
      void unmount(app);
    }
  });

  /**
   * A run refused before it started is a reason, not command output: the
   * hand-off's sentence keeps the prose lane rather than sitting under a `$`
   * line for a command that never ran.
   */
  it('draws a refused terminal run as its reason, not as command output', () => {
    const app = mount(Call, {
      target: document.body,
      props: {
        k: 'f-refused-run',
        open: true,
        call: {
          ...backgrounded,
          row: { kind: 'forge', family: 'terminal' },
          name: 'mcp__forge__terminal__run',
          title: 'run the tests',
          command: 'cargo test',
          status: 'failed',
          body: [
            {
              kind: 'text',
              text: 'a hand-off is parked on this terminal: the person owns its screen and input until they answer',
            },
          ],
        },
      },
    });
    try {
      flushSync();
      expect(document.querySelector('.panel.bodytext'), 'not the terminal box').toBeNull();
      expect(document.querySelector('.pbody')?.textContent, 'the reason in words').toContain(
        'a hand-off is parked',
      );
    } finally {
      void unmount(app);
    }
  });

  /**
   * A failed terminal run's output is a command's output, not prose: it keeps
   * its lines in the terminal box, under the command that wrote them.
   */
  it("keeps a failed terminal run's lines in the terminal box", () => {
    const failed: ToolLeaf = {
      id: 'toolu_run',
      row: { kind: 'forge', family: 'terminal' },
      name: 'mcp__forge__terminal__run',
      title: 'run the tests',
      command: 'cargo test',
      status: 'failed',
      backgrounded: false,
      note: null,
      stop: null,
      body: [{ kind: 'text', text: 'Exit code 101\nline one\nline two' }],
      mutation: null,
      decision: null,
      forge: null,
      skill: null,
      image: null,
      imageNote: null,
    };
    const app = mount(Call, {
      target: document.body,
      props: { k: 'f-failed-run', call: failed, open: true },
    });
    try {
      flushSync();
      expect(document.querySelector('.pbody'), 'not the prose lane').toBeNull();
      const box = document.querySelector('.panel.bodytext');
      expect(box).not.toBeNull();
      expect(box?.textContent, 'the command that wrote it').toContain('cargo test');
      expect(box?.textContent, 'the lines are kept').toContain('line one\nline two');
    } finally {
      void unmount(app);
    }
  });

  /**
   * A dispatch's expansion draws its calls as the same row the session does,
   * so a nested in-flight vault call takes the seat's vault-ask state through
   * the dispatch: it waits while the ask is pending and runs once it is not.
   * The dispatch row builds its sub-timeline with that state - dropping the
   * flag there leaves the nested row waiting on an ask nobody holds.
   */
  it('chips a nested vault call waiting while the vault ask is pending and running once it resolves', () => {
    const card: SubagentCard = {
      name: 'review the fold',
      dispatch_id: 'toolu_task',
      agent_type: 'code-reviewer',
      running: true,
      failed: false,
      backgrounded: false,
      ended_at: null,
      calls: 1,
      tail: [],
      usage: null,
    };
    subagents.sync([card]);
    const dispatchLeaf: ToolLeaf = {
      ...backgrounded,
      id: 'toolu_task',
      row: { kind: 'family', family: 'tool' },
      name: 'Task',
      title: 'review the fold',
      command: null,
      backgrounded: false,
      body: [{ kind: 'text', text: 'Report: **closed**.' }],
    };
    const turns = [
      {
        messages: [
          {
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
          },
          {
            type: 'assistant',
            parent_tool_use_id: 'toolu_task',
            message: {
              role: 'assistant',
              content: [
                {
                  type: 'tool_use',
                  id: 'c-vault',
                  name: 'mcp__forge__vault__batch',
                  input: { actions: [{ tool: 'vault__update', args: { id: 'cipher-bank' } }] },
                },
              ],
            },
          },
        ],
      },
    ];
    const chipsOf = (vaultAskPending: boolean | undefined): string[] => {
      const app = mount(Call, {
        target: document.body,
        props: {
          k: 'dispatch',
          call: dispatchLeaf,
          open: true,
          turns,
          ...(vaultAskPending === undefined ? {} : { vaultAskPending }),
        },
      });
      try {
        flushSync();
        const nested = document.querySelector('.sg-tl details.leaf');
        return Array.from(nested?.querySelectorAll('summary .fam-chip') ?? []).map(
          (chip) => `${chip.textContent} ${chip.className.replace('fam-chip', '').trim()}`,
        );
      } finally {
        void unmount(app);
        document.body.innerHTML = '';
      }
    };
    expect(chipsOf(undefined), 'default: while the ask is pending the held call waits').toEqual([
      'waiting for your approval warn',
    ]);
    expect(chipsOf(false), 'once no vault ask is pending the held call runs').toEqual([
      'running info',
    ]);
  });
});
