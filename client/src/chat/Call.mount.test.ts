// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

import Call from './Call.svelte';
import Leaves from './Leaves.svelte';
import { dispatches, type DispatchAccess } from './dispatches.svelte';
import type { ToolLeaf } from './leaves';
import { leafOf } from './leaves';
import type { WorkRow } from './units';
import { outputs } from './outputs.svelte';
import { subagents } from './subagents.svelte';
import { chatStub, type ChatStubOptions } from './testing/chat-stub';
import Refold from './testing/call-refold.svelte';
import type { SubagentCard } from '../session/wire';
import type { SessionSlot } from '../wire/types';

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
      'vault__update',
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
      'vault__batch',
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
          name: 'terminal__run',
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
   * its lines in the terminal box, under the command that wrote them. The
   * legacy `mcp__forge__` spelling on replay reads the same.
   */
  it("keeps a failed terminal run's lines in the terminal box", () => {
    const failed: ToolLeaf = {
      id: 'toolu_run',
      row: { kind: 'forge', family: 'terminal' },
      name: 'terminal__run',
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
    for (const [k, name] of [
      ['f-failed-run', 'terminal__run'],
      ['f-failed-run-legacy', 'mcp__forge__terminal__run'],
    ] as const) {
      const app = mount(Call, {
        target: document.body,
        props: { k, call: { ...failed, name }, open: true },
      });
      try {
        flushSync();
        expect(document.querySelector('.pbody'), `${name}: not the prose lane`).toBeNull();
        const box = document.querySelector('.panel.bodytext');
        expect(box).not.toBeNull();
        expect(box?.textContent, `${name}: the command that wrote it`).toContain('cargo test');
        expect(box?.textContent, `${name}: the lines are kept`).toContain('line one\nline two');
      } finally {
        void unmount(app);
      }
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
    const messages = [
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
              name: 'vault__batch',
              input: { actions: [{ tool: 'vault__update', args: { id: 'cipher-bank' } }] },
            },
          ],
        },
      },
    ];
    const binding: DispatchAccess = {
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
    };
    const chipsOf = (vaultAskPending: boolean | undefined): string[] => {
      const app = mount(Call, {
        target: document.body,
        props: {
          k: 'dispatch',
          call: dispatchLeaf,
          open: true,
          dispatch: binding,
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

describe('the dispatch row, mounted', () => {
  const ORCHESTRATOR: SessionSlot = { org: 'Busytools', project: 'forge', label: 'orchestrator' };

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

  /**
   * The dispatch itself, as the session's own assistant frame carries it - the
   * unparented own frame the server prepends to a dispatch page.
   */
  const dispatchFrame = () => ({
    type: 'assistant',
    uuid: 'a-dispatch',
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

  /** One line the instance wrote, stamped with its own uuid. */
  const prose = (uuid: string, text: string) => ({
    type: 'assistant',
    uuid,
    parent_tool_use_id: 'toolu_task',
    message: { role: 'assistant', content: [{ type: 'text', text }] },
  });

  /** One call the instance made, parented under the dispatch. */
  const callFrame = (id: string, uuid: string, command: string) => ({
    type: 'assistant',
    uuid,
    parent_tool_use_id: 'toolu_task',
    message: {
      role: 'assistant',
      content: [{ type: 'tool_use', id, name: 'Bash', input: { command } }],
    },
  });

  /** The frame that answers one of the instance's calls. */
  const resultFrame = (id: string, uuid: string, text: string) => ({
    type: 'user',
    uuid,
    parent_tool_use_id: 'toolu_task',
    message: {
      role: 'user',
      content: [{ type: 'tool_result', tool_use_id: id, content: text }],
    },
  });

  interface Mounted {
    stub: ReturnType<typeof chatStub>;
    app: ReturnType<typeof mount>;
    row(): HTMLDetailsElement;
    open(): void;
    collapse(): void;
  }

  /** Mount one dispatch row over a stub connection and its dispatch binding. */
  function mounted(openFirst = false, options: ChatStubOptions = {}): Mounted {
    const stub = chatStub(ORCHESTRATOR, options);
    subagents.sync([card]);
    const binding: DispatchAccess = {
      open: (id) => dispatches.open(stub.connection, ORCHESTRATOR, id),
      close: (id) => dispatches.close(stub.connection, ORCHESTRATOR, id),
      earlier: (id) => dispatches.earlier(stub.connection, ORCHESTRATOR, id),
      view: (id) => dispatches.view(ORCHESTRATOR, id),
    };
    const app = mount(Call, {
      target: document.body,
      props: { k: 'dispatch', call: dispatchLeaf, open: openFirst, dispatch: binding },
    });
    flushSync();
    const row = (): HTMLDetailsElement => {
      const found = document.querySelector('details[data-sg="toolu_task"]');
      if (!(found instanceof HTMLDetailsElement)) throw new Error('the dispatch row drew');
      return found;
    };
    return {
      stub,
      app,
      row,
      open(): void {
        row().open = true;
        row().dispatchEvent(new Event('toggle'));
        flushSync();
      },
      collapse(): void {
        row().open = false;
        row().dispatchEvent(new Event('toggle'));
        flushSync();
      },
    };
  }

  /**
   * Answer the dispatch page ask from the stub, in the server's shape: the
   * dispatch's own unparented frames first, then the parented page slice.
   */
  function answer(
    m: Mounted,
    messages: unknown[],
    cursor: string | null = null,
    state: 'frames' | 'empty' | 'unavailable' = 'frames',
  ): void {
    m.stub.send({
      kind: 'dispatch_page',
      conversation: ORCHESTRATOR,
      dispatch: 'toolu_task',
      messages,
      cursor,
      state,
    });
  }

  afterEach(() => {
    subagents.sync(null);
    document.body.innerHTML = '';
  });

  it('draws no loading line or dispatch body when the row has no column binding', () => {
    const stub = chatStub(ORCHESTRATOR);
    subagents.sync([card]);
    const app = mount(Call, {
      target: document.body,
      props: { k: 'dispatch-no-column', call: dispatchLeaf, open: true },
    });
    try {
      flushSync();
      const text = document.body.textContent ?? '';
      expect(text, 'no permanent loading line draws').not.toContain('Loading agent transcript');
      expect(text, 'the normal call body draws instead').toContain('closed');
      expect(stub.asks.dispatchPage, 'and nothing is asked').toEqual([]);
    } finally {
      void unmount(app);
      subagents.sync(null);
      document.body.innerHTML = '';
    }
  });

  it('sends dispatch_page and watch_dispatch true on expand, and nothing while shut', () => {
    const m = mounted();
    try {
      expect(m.stub.asks.dispatchPage, 'a shut row asks for nothing').toEqual([]);
      expect(m.stub.asks.watchDispatch, 'and watches nothing').toEqual([]);
      expect(document.body.textContent ?? '', 'nor draws a loading line').not.toContain(
        'Loading agent transcript',
      );
      m.open();
      expect(m.stub.asks.dispatchPage, 'the expand asks for the newest page').toEqual([
        { conversation: ORCHESTRATOR, dispatch: 'toolu_task', before: null },
      ]);
      expect(m.stub.asks.watchDispatch, 'and starts the watch').toEqual([
        { conversation: ORCHESTRATOR, dispatch: 'toolu_task', watch: true },
      ]);
    } finally {
      void unmount(m.app);
    }
  });

  it('registers the watch before the page ask on expand and on reconnect', () => {
    const m = mounted();
    try {
      m.open();
      expect(m.stub.asks.order, 'the expand watches before it asks for the page').toEqual([
        { kind: 'watch', watch: true },
        { kind: 'page', before: null },
      ]);
      answer(m, [dispatchFrame()], 'u:c1');
      m.stub.status('closed');
      const beforeReconnect = m.stub.asks.order.length;
      m.stub.status('open');
      expect(
        m.stub.asks.order.slice(beforeReconnect),
        'the reconnect re-registers the watch before the refetch page',
      ).toEqual([
        { kind: 'watch', watch: true },
        { kind: 'page', before: null },
      ]);
    } finally {
      void unmount(m.app);
    }
  });

  it('draws loading, then the loaded timeline from the dispatch_page answer', () => {
    const m = mounted();
    try {
      m.open();
      expect(
        document.querySelector('[role="status"]')?.textContent,
        'the open row says it is loading',
      ).toBe('Loading agent transcript...');
      expect(
        m.row().querySelector('.sg-result')?.textContent ?? '',
        'and the row result prose draws while the transcript loads',
      ).toContain('closed');
      answer(m, [dispatchFrame(), prose('p1', 'first-line')], 'u:c1');
      expect(document.querySelector('[role="status"]'), 'loading gives way').toBeNull();
      const body = m.row().textContent ?? '';
      expect(body, 'the brief the frames carry').toContain('do the thing');
      expect(body, 'the loaded timeline draws').toContain('first-line');
    } finally {
      void unmount(m.app);
    }
  });

  it('draws the timeline from a page of parented frames alone', () => {
    // The server prepends the dispatch's own frames when it has them, but a
    // sidecar or an earlier page can carry only the parented slice: those
    // frames still draw their timeline lines.
    const m = mounted();
    try {
      m.open();
      answer(m, [prose('p1', 'parented-only-line')], 'u:c1');
      const body = m.row().textContent ?? '';
      expect(body, 'the parented frame draws').toContain('parented-only-line');
      expect(body, 'and the ready state draws no loading line').not.toContain(
        'Loading agent transcript',
      );
    } finally {
      void unmount(m.app);
    }
  });

  it('joins a live frame already on the page by identity and appends a new one', () => {
    const m = mounted();
    try {
      m.open();
      answer(m, [dispatchFrame(), prose('p1', 'first-line')], 'u:c1');
      const count = (text: string): number => (m.row().textContent ?? '').split(text).length - 1;
      m.stub.send({
        kind: 'dispatch_frame',
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        msg: prose('p1', 'first-line'),
      });
      expect(count('first-line'), 'the overlapping frame draws once').toBe(1);
      m.stub.send({
        kind: 'dispatch_frame',
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        msg: prose('p2', 'second-line'),
      });
      expect(count('second-line'), 'a new frame appends').toBe(1);
    } finally {
      void unmount(m.app);
    }
  });

  it('updates the row meta and output file from a live own task frame', () => {
    const m = mounted();
    try {
      m.open();
      answer(m, [dispatchFrame(), prose('p1', 'first-line')], 'u:c1');
      m.stub.send({
        kind: 'dispatch_frame',
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        msg: {
          type: 'system',
          subtype: 'task_started',
          uuid: 'own-started',
          tool_use_id: 'toolu_task',
          task_id: 'task-9',
          spawn_depth: 2,
          task_type: 'local_agent',
        },
      });
      let text = m.row().textContent ?? '';
      expect(text, 'the started frame names the task').toContain('task-9');
      expect(text, 'and its kind').toContain('local_agent');
      expect(text, 'and its depth').toContain('depth');
      expect(text, 'while the transcript line stays').toContain('first-line');

      m.stub.send({
        kind: 'dispatch_frame',
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        msg: {
          type: 'system',
          subtype: 'task_notification',
          uuid: 'own-ended',
          tool_use_id: 'toolu_task',
          task_id: 'task-9',
          output_file: '/tmp/agent-transcript.jsonl',
          status: 'completed',
          summary: 'Background agent completed',
        },
      });
      text = m.row().textContent ?? '';
      expect(text, 'the notification draws the output file').toContain(
        '/tmp/agent-transcript.jsonl',
      );
      expect(text, 'under its label').toContain('output file');
      expect(text, 'and keeps the transcript line').toContain('first-line');
    } finally {
      void unmount(m.app);
    }
  });

  it('keeps a live frame arriving before a cut page after the page in order', () => {
    const m = mounted();
    try {
      m.open();
      m.stub.send({
        kind: 'dispatch_frame',
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        msg: prose('p-live', 'live-newer'),
      });
      answer(
        m,
        [dispatchFrame(), prose('p-old', 'page-older'), prose('p-new', 'page-newer')],
        'u:c1',
      );
      const text = m.row().textContent ?? '';
      const count = (needle: string): number => text.split(needle).length - 1;
      expect(count('page-older'), 'the older page line draws once').toBe(1);
      expect(count('page-newer'), 'the newer page line draws once').toBe(1);
      expect(count('live-newer'), 'the live frame draws once').toBe(1);
      expect(
        text.indexOf('page-older') < text.indexOf('page-newer'),
        'the page stays oldest-first',
      ).toBe(true);
      expect(
        text.indexOf('page-newer') < text.indexOf('live-newer'),
        'the live frame lands after the cut page',
      ).toBe(true);
    } finally {
      void unmount(m.app);
    }
  });

  it('clears frames buffered on a dead link before the reconnect refetch answers', () => {
    const m = mounted();
    try {
      m.open();
      answer(m, [dispatchFrame(), prose('p1', 'first-line')], 'u:c1');
      m.stub.status('closed');
      m.stub.status('open');
      m.stub.send({
        kind: 'dispatch_frame',
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        msg: prose('p-stale', 'stale-buffered'),
      });
      expect(
        m.row().textContent ?? '',
        'precondition: the frame buffered on the first reconnect drew',
      ).toContain('stale-buffered');

      // The link drops again before the refetch page lands.
      m.stub.status('closed');
      m.stub.status('open');
      m.stub.send({
        kind: 'dispatch_frame',
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        msg: prose('p-fresh', 'fresh-buffered'),
      });
      answer(m, [dispatchFrame(), prose('p2', 'refetched-page')], null);
      const text = m.row().textContent ?? '';
      expect(text, 'the fresh page draws').toContain('refetched-page');
      expect(text, 'and the frame buffered on the new link joins it').toContain('fresh-buffered');
      expect(text, 'while the stale buffered frame is gone').not.toContain('stale-buffered');
      expect(text, 'and the old page is replaced').not.toContain('first-line');
    } finally {
      void unmount(m.app);
    }
  });

  it('returns a failed dispatch row to loading on a reconnect refetch', () => {
    const m = mounted();
    try {
      m.open();
      m.stub.send({
        kind: 'error',
        what: 'dispatch',
        why: 'forge cannot place this seat',
        seat: ORCHESTRATOR,
      });
      expect(m.row().textContent ?? '', 'precondition: the failure drew').toContain(
        'forge cannot place this seat',
      );

      m.stub.status('closed');
      m.stub.status('open');
      const loading = m.row().textContent ?? '';
      expect(loading, 'the row draws the loading line again').toContain('Loading agent transcript');
      expect(loading, 'not the old failure line').not.toContain(
        'Could not load the agent transcript',
      );
      expect(loading, 'nor the old server sentence').not.toContain('forge cannot place this seat');

      answer(m, [dispatchFrame(), prose('p1', 'refetched-after-failure')], null);
      expect(m.row().textContent ?? '', 'the refetched page draws').toContain(
        'refetched-after-failure',
      );
    } finally {
      void unmount(m.app);
    }
  });

  it('returns empty and unavailable dispatch rows to loading on a reconnect refetch', () => {
    for (const state of ['empty', 'unavailable'] as const) {
      const m = mounted();
      try {
        m.open();
        answer(m, [], null, state);
        const stateWords =
          state === 'empty' ? 'No agent transcript yet' : 'Agent transcript not available';
        expect(m.row().textContent ?? '', `precondition: ${state} drew`).toContain(stateWords);

        m.stub.status('closed');
        m.stub.status('open');
        const loading = m.row().textContent ?? '';
        expect(loading, 'the row draws the loading line again').toContain(
          'Loading agent transcript',
        );
        expect(loading, `not the old ${state} state`).not.toContain(stateWords);
        expect(dispatches.view(ORCHESTRATOR, 'toolu_task')?.state, 'and the entry is loading').toBe(
          'loading',
        );
      } finally {
        void unmount(m.app);
      }
    }
  });

  it('clears the old failure sentence when the reconnect resend cannot cross', () => {
    const m = mounted();
    try {
      m.open();
      m.stub.send({
        kind: 'error',
        what: 'dispatch',
        why: 'forge cannot place this seat',
        seat: ORCHESTRATOR,
      });
      expect(m.row().textContent ?? '', 'precondition: the failure drew').toContain(
        'forge cannot place this seat',
      );

      m.stub.refusePage(true);
      m.stub.status('closed');
      m.stub.status('open');
      const text = m.row().textContent ?? '';
      expect(text, 'the row still says it could not load').toContain(
        'Could not load the agent transcript',
      );
      expect(text, 'without the old server sentence').not.toContain('forge cannot place this seat');
      expect(
        dispatches.view(ORCHESTRATOR, 'toolu_task')?.failure ?? null,
        'and the entry carries no old failure',
      ).toBeNull();
    } finally {
      void unmount(m.app);
    }
  });

  it('collapse sends watch false and drops the entry; re-expand asks again', () => {
    const m = mounted();
    try {
      m.open();
      answer(m, [dispatchFrame(), prose('p1', 'first-line')], 'u:c1');
      expect(
        dispatches.view(ORCHESTRATOR, 'toolu_task'),
        'the open row holds its entry',
      ).toBeDefined();
      m.collapse();
      expect(m.stub.asks.watchDispatch.at(-1), 'collapse stops the watch').toEqual({
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        watch: false,
      });
      expect(
        dispatches.view(ORCHESTRATOR, 'toolu_task'),
        'and drops the fetched frames',
      ).toBeUndefined();
      expect(m.row().textContent ?? '', 'the shut row drops the timeline').not.toContain(
        'first-line',
      );

      m.open();
      expect(
        m.stub.asks.dispatchPage.at(-1),
        'the re-expand asks for the newest page again',
      ).toEqual({ conversation: ORCHESTRATOR, dispatch: 'toolu_task', before: null });
      expect(document.querySelector('[role="status"]')?.textContent, 'and draws loading').toBe(
        'Loading agent transcript...',
      );
    } finally {
      void unmount(m.app);
    }
  });

  it('draws the empty state', () => {
    const m = mounted();
    try {
      m.open();
      answer(m, [], null, 'empty');
      expect(m.row().textContent ?? '').toContain('No agent transcript yet');
      expect(
        m.row().querySelector('.sg-result')?.textContent ?? '',
        'and the row result prose still draws',
      ).toContain('closed');
    } finally {
      void unmount(m.app);
    }
  });

  it('draws the brief and No agent transcript yet for an own-only page', () => {
    const m = mounted();
    try {
      m.open();
      answer(m, [dispatchFrame()], null);
      const text = m.row().textContent ?? '';
      expect(text, 'the brief from the own call frame draws').toContain('do the thing');
      expect(text, 'and the row says there is no transcript yet').toContain(
        'No agent transcript yet',
      );
      expect(
        m.row().querySelector('.sg-result')?.textContent ?? '',
        'the foreground result prose still draws',
      ).toContain('closed');
    } finally {
      void unmount(m.app);
    }
  });

  it('keeps a backgrounded launch-ack result undrawn on an own-only page', () => {
    const stub = chatStub(ORCHESTRATOR);
    subagents.sync([{ ...card, backgrounded: true }]);
    const binding: DispatchAccess = {
      open: (id) => dispatches.open(stub.connection, ORCHESTRATOR, id),
      close: (id) => dispatches.close(stub.connection, ORCHESTRATOR, id),
      earlier: (id) => dispatches.earlier(stub.connection, ORCHESTRATOR, id),
      view: (id) => dispatches.view(ORCHESTRATOR, id),
    };
    const app = mount(Call, {
      target: document.body,
      props: {
        k: 'dispatch-bg',
        call: { ...dispatchLeaf, backgrounded: true, body: [{ kind: 'text', text: 'launch ack' }] },
        open: true,
        dispatch: binding,
      },
    });
    try {
      flushSync();
      stub.send({
        kind: 'dispatch_page',
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        messages: [dispatchFrame()],
        cursor: null,
        state: 'frames',
      });
      const text = document.body.textContent ?? '';
      expect(text, 'the brief draws').toContain('do the thing');
      expect(text, 'and the no-transcript line draws').toContain('No agent transcript yet');
      expect(text, 'the launch ack stays undrawn').not.toContain('launch ack');
    } finally {
      void unmount(app);
      subagents.sync(null);
      document.body.innerHTML = '';
    }
  });

  it('draws the unavailable state', () => {
    const m = mounted();
    try {
      m.open();
      answer(m, [], null, 'unavailable');
      expect(m.row().textContent ?? '').toContain('Agent transcript not available');
      expect(
        m.row().querySelector('.sg-result')?.textContent ?? '',
        'and the row result prose still draws',
      ).toContain('closed');
    } finally {
      void unmount(m.app);
    }
  });

  it('draws failed for an error frame naming the seat', () => {
    const m = mounted();
    try {
      m.open();
      m.stub.send({
        kind: 'error',
        what: 'dispatch',
        why: 'forge cannot place this seat',
        seat: ORCHESTRATOR,
      });
      const view = dispatches.view(ORCHESTRATOR, 'toolu_task');
      expect(view?.failure, 'the seat refusal sentence is kept on the entry').toBe(
        'forge cannot place this seat',
      );
      const text = m.row().textContent ?? '';
      expect(text, 'the failure line draws').toContain('Could not load the agent transcript');
      expect(text, 'and the server sentence draws under it').toContain(
        'forge cannot place this seat',
      );
      expect(
        m.row().querySelector('.sg-result')?.textContent ?? '',
        'and the row result prose still draws',
      ).toContain('closed');
    } finally {
      void unmount(m.app);
    }
  });

  it('announces the failed transcript row as an alert with the server sentence', () => {
    const m = mounted();
    try {
      m.open();
      m.stub.send({
        kind: 'error',
        what: 'dispatch',
        why: 'forge cannot place this seat',
        seat: ORCHESTRATOR,
      });
      const alert = m.row().querySelector('.body [role="alert"]');
      expect(alert, 'the failed state is announced as an alert').not.toBeNull();
      expect(alert?.textContent ?? '', 'with the failure line').toContain(
        'Could not load the agent transcript',
      );
      expect(alert?.textContent ?? '', 'and the server sentence').toContain(
        'forge cannot place this seat',
      );
    } finally {
      void unmount(m.app);
    }
  });

  it('fails a loading row with the server sentence on a client_message refusal', () => {
    const m = mounted(false, { protocol: 64 });
    try {
      m.open();
      m.stub.send({
        kind: 'error',
        what: 'client_message',
        why: 'that is not a message this server knows',
        seat: null,
      });
      const view = dispatches.view(ORCHESTRATOR, 'toolu_task');
      expect(view?.state, 'the loading entry fails').toBe('failed');
      expect(view?.failure, 'carrying the server sentence').toBe(
        'that is not a message this server knows',
      );
      const text = m.row().textContent ?? '';
      expect(text, 'the row draws the failure').toContain('Could not load the agent transcript');
      expect(text, 'and the server sentence').toContain('that is not a message this server knows');
      expect(text, 'not the loading line').not.toContain('Loading agent transcript');
    } finally {
      void unmount(m.app);
    }
  });

  it('re-opens a fresh entry after a client_message refusal', () => {
    const m = mounted(false, { protocol: 64 });
    try {
      m.open();
      m.stub.send({
        kind: 'error',
        what: 'client_message',
        why: 'that is not a message this server knows',
        seat: null,
      });
      expect(dispatches.view(ORCHESTRATOR, 'toolu_task')?.state, 'the loading entry fails').toBe(
        'failed',
      );
      m.collapse();
      m.open();
      expect(m.stub.asks.dispatchPage, 'the re-open asks for the page again').toHaveLength(2);
      answer(m, [dispatchFrame(), prose('p1', 'fresh-after-refusal')], null);
      expect(m.row().textContent ?? '', 'the re-open page draws').toContain('fresh-after-refusal');
    } finally {
      void unmount(m.app);
    }
  });

  it('keeps a loading row and its ask on a client_message refusal from a protocol 65 server', () => {
    for (const protocol of [65, null] as const) {
      const m = mounted(false, { protocol });
      try {
        m.open();
        expect(
          m.stub.asks.dispatchPage,
          `precondition: the ask went out (${protocol})`,
        ).toHaveLength(1);
        m.stub.send({
          kind: 'error',
          what: 'client_message',
          why: 'another frame could not be decoded',
          seat: null,
        });
        const view = dispatches.view(ORCHESTRATOR, 'toolu_task');
        expect(view?.state, `the loading entry stays loading (${protocol})`).toBe('loading');
        expect(view?.failure ?? null, `and carries no failure (${protocol})`).toBeNull();
        expect(m.row().textContent ?? '', `the loading line still draws (${protocol})`).toContain(
          'Loading agent transcript',
        );
        expect(m.stub.asks.dispatchPage, `no re-ask is sent (${protocol})`).toHaveLength(1);

        answer(m, [dispatchFrame(), prose('p1', 'page-after-refusal')], null);
        expect(
          m.row().textContent ?? '',
          `the genuine page answer applies (${protocol})`,
        ).toContain('page-after-refusal');
      } finally {
        void unmount(m.app);
      }
    }
  });

  it('keeps a loaded row drawing when a client_message refusal arrives', () => {
    const m = mounted();
    try {
      m.open();
      answer(m, [dispatchFrame(), prose('p1', 'loaded-line')], 'u:c1');
      m.stub.send({
        kind: 'error',
        what: 'client_message',
        why: 'that is not a message this server knows',
        seat: null,
      });
      const view = dispatches.view(ORCHESTRATOR, 'toolu_task');
      expect(view?.state, 'the loaded entry stays ready').toBe('ready');
      expect(view?.failure ?? null, 'and carries no failure').toBeNull();
      const text = m.row().textContent ?? '';
      expect(text, 'the loaded timeline still draws').toContain('loaded-line');
      expect(text, 'and the failure line does not take the row').not.toContain(
        'Could not load the agent transcript',
      );
    } finally {
      void unmount(m.app);
    }
  });

  it('keeps a buffered frame drawing when a client_message refusal arrives', () => {
    const m = mounted();
    try {
      m.open();
      m.stub.send({
        kind: 'dispatch_frame',
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        msg: prose('p-live', 'buffered-line'),
      });
      m.stub.send({
        kind: 'error',
        what: 'client_message',
        why: 'that is not a message this server knows',
        seat: null,
      });
      const view = dispatches.view(ORCHESTRATOR, 'toolu_task');
      expect(view?.state, 'the buffered entry stays ready').toBe('ready');
      expect(view?.failure ?? null, 'and carries no failure').toBeNull();
      const text = m.row().textContent ?? '';
      expect(text, 'the buffered frame still draws').toContain('buffered-line');
      expect(text, 'and the failure line does not take the row').not.toContain(
        'Could not load the agent transcript',
      );
    } finally {
      void unmount(m.app);
    }
  });

  it('keeps a buffered frame when the seat refusal lands before the first page', () => {
    const m = mounted();
    try {
      m.open();
      m.stub.send({
        kind: 'dispatch_frame',
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        msg: prose('p-live', 'buffered-line'),
      });
      m.stub.send({
        kind: 'error',
        what: 'dispatch',
        why: 'forge cannot place this seat',
        seat: ORCHESTRATOR,
      });
      const text = m.row().textContent ?? '';
      expect(text, 'the buffered frame still draws').toContain('buffered-line');
      expect(text, 'and the failure words do not take the row').not.toContain(
        'Could not load the agent transcript',
      );
      expect(dispatches.view(ORCHESTRATOR, 'toolu_task')?.state, 'the entry stays ready').toBe(
        'ready',
      );
      expect(
        dispatches.view(ORCHESTRATOR, 'toolu_task')?.failure ?? null,
        'and carries no failure sentence',
      ).toBeNull();

      m.stub.send({
        kind: 'dispatch_frame',
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        msg: prose('p-later', 'later-line'),
      });
      const after = m.row().textContent ?? '';
      expect(after, 'a later frame draws too').toContain('later-line');
      expect(after, 'and the buffered frame stays').toContain('buffered-line');
    } finally {
      void unmount(m.app);
    }
  });

  it('draws failed when the socket is closed and the page cannot be asked for', () => {
    const m = mounted();
    try {
      m.stub.status('closed');
      m.open();
      expect(m.row().textContent ?? '').toContain('Could not load the agent transcript');
      expect(
        m.row().querySelector('.sg-result')?.textContent ?? '',
        'and the row result prose still draws',
      ).toContain('closed');
    } finally {
      void unmount(m.app);
    }
  });

  it('buffers a frame arriving before the first page and joins it by identity', () => {
    const m = mounted();
    try {
      m.open();
      m.stub.send({
        kind: 'dispatch_frame',
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        msg: prose('p-live', 'live-line'),
      });
      m.stub.send({
        kind: 'dispatch_frame',
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        msg: prose('p-buffered', 'buffered-only-line'),
      });
      expect(
        m.row().textContent ?? '',
        'the buffered frames draw before the page answers',
      ).toContain('live-line');
      answer(m, [dispatchFrame(), prose('p-live', 'live-line'), prose('p-2', 'page-line')], null);
      const count = (text: string): number => (m.row().textContent ?? '').split(text).length - 1;
      expect(count('live-line'), 'the overlapping buffered frame draws once').toBe(1);
      expect(count('page-line'), 'the rest of the page draws').toBe(1);
      expect(count('buffered-only-line'), 'a buffered frame the page omits still draws once').toBe(
        1,
      );
    } finally {
      void unmount(m.app);
    }
  });

  it('keeps a buffered live frame when the first page answers unavailable', () => {
    const m = mounted();
    try {
      m.open();
      m.stub.send({
        kind: 'dispatch_frame',
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        msg: prose('p-live', 'live-before-page'),
      });
      expect(
        m.row().textContent ?? '',
        'the buffered frame draws before the page answers',
      ).toContain('live-before-page');
      answer(m, [], null, 'unavailable');
      const text = m.row().textContent ?? '';
      expect(text, 'the buffered frame survives the unavailable answer').toContain(
        'live-before-page',
      );
      expect(text, 'and the unavailable words do not take the row').not.toContain(
        'Agent transcript not available',
      );
    } finally {
      void unmount(m.app);
    }
  });

  it('promotes an empty, unavailable or failed row when a live frame arrives', () => {
    for (const state of ['empty', 'unavailable', 'failed'] as const) {
      const m = mounted();
      try {
        m.open();
        if (state === 'empty') {
          answer(m, [], null, 'empty');
        } else if (state === 'unavailable') {
          answer(m, [], null, 'unavailable');
        } else {
          m.stub.send({
            kind: 'error',
            what: 'dispatch',
            why: 'forge cannot place this seat',
            seat: ORCHESTRATOR,
          });
        }
        const before =
          state === 'empty'
            ? 'No agent transcript yet'
            : state === 'unavailable'
              ? 'Agent transcript not available'
              : 'Could not load the agent transcript';
        expect(m.row().textContent ?? '', `${state} draws its words`).toContain(before);
        m.stub.send({
          kind: 'dispatch_frame',
          conversation: ORCHESTRATOR,
          dispatch: 'toolu_task',
          msg: prose(`p-${state}`, `after-${state}`),
        });
        const text = m.row().textContent ?? '';
        expect(text, `${state} promotes to the timeline`).toContain(`after-${state}`);
        expect(text, `${state} words give way`).not.toContain(before);
      } finally {
        void unmount(m.app);
      }
    }
  });

  it('load earlier sends the cursor, draws its in-flight status, and prepends the page', () => {
    const m = mounted();
    try {
      m.open();
      answer(m, [dispatchFrame(), prose('p2', 'newer-line')], 'u:c1');
      const button = m.row().querySelector('button.sg-older');
      if (!(button instanceof HTMLButtonElement)) throw new Error('no load-earlier button');
      expect(button.textContent?.trim(), 'the control names itself').toBe('Load earlier');
      button.click();
      flushSync();
      expect(m.stub.asks.dispatchPage.at(-1), 'the ask carries the page cursor').toEqual({
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        before: 'u:c1',
      });
      expect(button.disabled, 'the control is not natively disabled while in flight').toBe(false);
      expect(
        button.getAttribute('aria-disabled'),
        'the control says it is busy without losing focusability',
      ).toBe('true');
      expect(m.row().querySelector('[role="status"]')?.textContent, 'and says it is loading').toBe(
        'Loading earlier...',
      );

      answer(m, [dispatchFrame(), prose('p1', 'older-line')], null);
      const text = m.row().textContent ?? '';
      expect(text, 'the older page drew').toContain('older-line');
      expect(
        text.indexOf('older-line') < text.indexOf('newer-line'),
        'above the page already held',
      ).toBe(true);
      expect(
        m.row().querySelector('button.sg-older'),
        'no cursor remains, so the control goes',
      ).toBeNull();
      expect(m.row().querySelector('[role="status"]'), 'and the loading line goes').toBeNull();
    } finally {
      void unmount(m.app);
    }
  });

  it('keeps the drawn timeline and control when an earlier page answers unavailable, and retries', () => {
    const m = mounted();
    try {
      m.open();
      answer(m, [dispatchFrame(), prose('p2', 'newer-line')], 'u:c1');
      const button = m.row().querySelector('button.sg-older');
      if (!(button instanceof HTMLButtonElement)) throw new Error('no load-earlier button');
      button.click();
      flushSync();
      answer(m, [], 'u:c1', 'unavailable');
      const text = m.row().textContent ?? '';
      expect(text, 'the drawn timeline stays').toContain('newer-line');
      expect(text, 'the reason draws beside the control').toContain(
        'Could not load earlier frames',
      );
      const view = dispatches.view(ORCHESTRATOR, 'toolu_task');
      expect(view?.state, 'the entry stays ready').toBe('ready');
      expect(view?.cursor, 'the cursor stays askable').toBe('u:c1');
      expect(view?.earlierInFlight, 'nothing is in flight').toBe(false);
      expect(m.row().querySelector('button.sg-older'), 'Load earlier stays').not.toBeNull();

      const retry = [...m.row().querySelectorAll('button')].find(
        (candidate) => candidate.textContent?.trim() === 'Retry',
      );
      if (!(retry instanceof HTMLButtonElement)) throw new Error('no retry button');
      retry.click();
      flushSync();
      expect(m.stub.asks.dispatchPage.at(-1), 'the retry asks for the same page').toEqual({
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        before: 'u:c1',
      });
      expect(m.row().querySelector('[role="status"]')?.textContent, 'and says it is loading').toBe(
        'Loading earlier...',
      );
    } finally {
      void unmount(m.app);
    }
  });

  it('keeps keyboard focus in the row when Retry is pressed', () => {
    const m = mounted();
    try {
      m.open();
      answer(m, [dispatchFrame(), prose('p2', 'newer-line')], 'u:c1');
      const older = m.row().querySelector('button.sg-older');
      if (!(older instanceof HTMLButtonElement)) throw new Error('no load-earlier button');
      older.click();
      flushSync();
      answer(m, [], 'u:c1', 'unavailable');
      const retry = [...m.row().querySelectorAll('button')].find(
        (candidate) => candidate.textContent?.trim() === 'Retry',
      );
      if (!(retry instanceof HTMLButtonElement)) throw new Error('no retry button');
      retry.focus();
      expect(document.activeElement, 'precondition: Retry holds focus').toBe(retry);
      retry.click();
      flushSync();
      expect(m.stub.asks.dispatchPage.at(-1), 'the retry asks the same page').toEqual({
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        before: 'u:c1',
      });
      expect(
        m.row().querySelector('[role="status"]')?.textContent,
        'the in-flight status draws',
      ).toBe('Loading earlier...');
      expect(document.activeElement, 'focus stays in the row, on Load earlier').toBe(older);
      expect(document.activeElement, 'not on the document body').not.toBe(document.body);
    } finally {
      void unmount(m.app);
    }
  });

  it('keeps the drawn timeline when an earlier answer reaches the start', () => {
    const m = mounted();
    try {
      m.open();
      answer(m, [dispatchFrame(), prose('p2', 'newer-line')], 'u:c1');
      const button = m.row().querySelector('button.sg-older');
      if (!(button instanceof HTMLButtonElement)) throw new Error('no load-earlier button');
      button.click();
      flushSync();
      answer(m, [], null, 'empty');
      const text = m.row().textContent ?? '';
      expect(text, 'the drawn timeline stays').toContain('newer-line');
      expect(m.row().querySelector('button.sg-older'), 'the control goes at the start').toBeNull();
      expect(text, 'and no failure draws').not.toContain('Could not load earlier frames');
    } finally {
      void unmount(m.app);
    }
  });

  it('clears an in-flight earlier ask on a dropped socket and keeps an earlier error', () => {
    const dropped = mounted();
    try {
      dropped.open();
      answer(dropped, [dispatchFrame(), prose('p2', 'newer-line')], 'u:c1');
      const button = dropped.row().querySelector('button.sg-older');
      if (!(button instanceof HTMLButtonElement)) throw new Error('no load-earlier button');
      button.click();
      flushSync();
      expect(
        dropped.stub.asks.dispatchPage.at(-1)?.before,
        'precondition: the earlier page is in flight',
      ).toBe('u:c1');
      dropped.stub.status('closed');
      const view = dispatches.view(ORCHESTRATOR, 'toolu_task');
      expect(view?.earlierInFlight, 'a dropped socket clears the in-flight flag').toBe(false);
      expect(view?.earlierError, 'and records no error of its own').toBeNull();
      expect(dropped.row().querySelector('[role="status"]'), 'the loading status goes').toBeNull();
      expect(button.getAttribute('aria-disabled'), 'the control is live again').toBeNull();
    } finally {
      void unmount(dropped.app);
    }

    const errored = mounted();
    try {
      errored.open();
      answer(errored, [dispatchFrame(), prose('p2', 'newer-line')], 'u:c1');
      const button = errored.row().querySelector('button.sg-older');
      if (!(button instanceof HTMLButtonElement)) throw new Error('no load-earlier button');
      button.click();
      flushSync();
      answer(errored, [], 'u:c1', 'unavailable');
      expect(errored.row().textContent ?? '', 'precondition: the earlier error draws').toContain(
        'Could not load earlier frames',
      );
      errored.stub.status('closed');
      const view = dispatches.view(ORCHESTRATOR, 'toolu_task');
      expect(view?.earlierInFlight, 'nothing is in flight').toBe(false);
      expect(view?.earlierError, 'the recorded error survives the drop').toBe(
        'Could not load earlier frames',
      );
      expect(
        errored.row().textContent ?? '',
        'and the error still draws with Retry beside it',
      ).toContain('Could not load earlier frames');
    } finally {
      void unmount(errored.app);
    }
  });

  it('keeps the timeline when the earlier ask cannot go out or the seat is refused', () => {
    const unsent = mounted();
    try {
      unsent.open();
      answer(unsent, [dispatchFrame(), prose('p2', 'newer-line')], 'u:c1');
      unsent.stub.status('closed');
      const button = unsent.row().querySelector('button.sg-older');
      if (!(button instanceof HTMLButtonElement)) throw new Error('no load-earlier button');
      button.click();
      flushSync();
      const view = dispatches.view(ORCHESTRATOR, 'toolu_task');
      expect(view?.state, 'an unsent earlier ask keeps the entry ready').toBe('ready');
      expect(view?.cursor, 'and its cursor').toBe('u:c1');
      expect(view?.earlierInFlight, 'with nothing left in flight').toBe(false);
      const text = unsent.row().textContent ?? '';
      expect(text, 'the drawn timeline stays').toContain('newer-line');
      expect(text, 'and the failure draws beside the control').toContain(
        'Could not load earlier frames',
      );
    } finally {
      void unmount(unsent.app);
    }

    const refused = mounted();
    try {
      refused.open();
      answer(refused, [dispatchFrame(), prose('p2', 'newer-line')], 'u:c1');
      const button = refused.row().querySelector('button.sg-older');
      if (!(button instanceof HTMLButtonElement)) throw new Error('no load-earlier button');
      button.click();
      flushSync();
      refused.stub.send({
        kind: 'error',
        what: 'dispatch',
        why: 'forge holds no session for this seat',
        seat: ORCHESTRATOR,
      });
      const view = dispatches.view(ORCHESTRATOR, 'toolu_task');
      expect(view?.state, 'a refused earlier ask keeps the entry ready').toBe('ready');
      expect(view?.cursor, 'and its cursor').toBe('u:c1');
      expect(view?.earlierInFlight, 'and clears the in-flight flag').toBe(false);
      const text = refused.row().textContent ?? '';
      expect(text, 'the drawn timeline stays').toContain('newer-line');
      expect(text, 'and the failure draws beside the control').toContain(
        'Could not load earlier frames',
      );
      expect(
        refused.row().querySelector('[role="status"]'),
        'the loading status is gone',
      ).toBeNull();
    } finally {
      void unmount(refused.app);
    }
  });

  it('reaches load earlier by keyboard and keeps focus while it is in flight', () => {
    const m = mounted();
    try {
      m.open();
      answer(m, [dispatchFrame(), prose('p2', 'newer-line')], 'u:c1');
      const button = m.row().querySelector('button.sg-older');
      if (!(button instanceof HTMLButtonElement)) throw new Error('no load-earlier button');
      expect(button.type, 'a native button, activated by Enter and Space').toBe('button');
      button.focus();
      expect(document.activeElement, 'it takes keyboard focus').toBe(button);
      button.click();
      flushSync();
      expect(m.stub.asks.dispatchPage.at(-1)?.before, 'the press asks for the earlier page').toBe(
        'u:c1',
      );
      expect(
        document.activeElement,
        'the control keeps keyboard focus while the page is in flight',
      ).toBe(button);
      const asked = m.stub.asks.dispatchPage.length;
      button.click();
      flushSync();
      expect(m.stub.asks.dispatchPage.length, 'a second press while in flight asks nothing').toBe(
        asked,
      );
    } finally {
      void unmount(m.app);
    }
  });

  it('returns focus to the row summary when the last earlier page removes Load earlier', () => {
    const m = mounted();
    try {
      m.open();
      answer(m, [dispatchFrame(), prose('p2', 'newer-line')], 'u:c1');
      const button = m.row().querySelector('button.sg-older');
      if (!(button instanceof HTMLButtonElement)) throw new Error('no load-earlier button');
      button.focus();
      expect(document.activeElement, 'precondition: Load earlier holds focus').toBe(button);
      button.click();
      flushSync();
      expect(
        m.stub.asks.dispatchPage.at(-1)?.before,
        'precondition: the earlier page is asked',
      ).toBe('u:c1');

      answer(m, [dispatchFrame(), prose('p1', 'older-line')], null);
      expect(m.row().textContent ?? '', 'the last earlier page drew').toContain('older-line');
      expect(m.row().querySelector('button.sg-older'), 'Load earlier goes').toBeNull();
      const summary = m.row().querySelector('summary');
      if (!(summary instanceof HTMLElement)) throw new Error('the row drew no summary');
      expect(document.activeElement, 'focus returns to the row summary').toBe(summary);
      expect(document.activeElement, 'not on the document body').not.toBe(document.body);
    } finally {
      void unmount(m.app);
    }
  });

  it('keeps focus on Load earlier when a trimmed earlier page leaves another', () => {
    const m = mounted();
    try {
      m.open();
      answer(m, [dispatchFrame(), prose('p3', 'newer-line')], 'u:c2');
      const button = m.row().querySelector('button.sg-older');
      if (!(button instanceof HTMLButtonElement)) throw new Error('no load-earlier button');
      button.focus();
      expect(document.activeElement, 'precondition: Load earlier holds focus').toBe(button);
      button.click();
      flushSync();
      expect(button.getAttribute('aria-disabled'), 'the ask marks the control busy').toBe('true');

      answer(m, [dispatchFrame(), prose('p2', 'middle-line')], 'u:c1');
      expect(m.row().textContent ?? '', 'the earlier page drew').toContain('middle-line');
      expect(
        m.row().querySelector('button.sg-older'),
        'a cursor remains, so the control stays',
      ).toBe(button);
      expect(document.activeElement, 'focus stays on Load earlier').toBe(button);
      expect(button.getAttribute('aria-disabled'), 'the control is live again').toBeNull();
    } finally {
      void unmount(m.app);
    }
  });

  it('keeps a nested row open when Load earlier prepends a page above it', () => {
    const m = mounted();
    try {
      m.open();
      answer(
        m,
        [
          dispatchFrame(),
          callFrame('call-new', 'a-new', 'echo newer'),
          resultFrame('call-new', 'r-new', 'newer-output'),
          prose('p2', 'newer-line'),
        ],
        'u:c1',
      );
      const nested = (id: string): HTMLDetailsElement => {
        const found = m.row().querySelector(`details[data-callid="${id}"]`);
        if (!(found instanceof HTMLDetailsElement)) throw new Error(`the row drew no ${id}`);
        return found;
      };
      const newer = nested('call-new');
      newer.open = true;
      newer.dispatchEvent(new Event('toggle'));
      flushSync();
      expect(newer.open, 'precondition: the nested row is open').toBe(true);
      expect(newer.textContent ?? '', 'precondition: its body drew').toContain('newer-output');

      const button = m.row().querySelector('button.sg-older');
      if (!(button instanceof HTMLButtonElement)) throw new Error('no load-earlier button');
      button.click();
      flushSync();
      answer(
        m,
        [
          dispatchFrame(),
          callFrame('call-old', 'a-old', 'echo older'),
          resultFrame('call-old', 'r-old', 'older-output'),
          prose('p0', 'older-line'),
        ],
        null,
      );

      const old = nested('call-old');
      expect(old, 'the older page drew its own nested row').not.toBeNull();
      expect(old.open, 'and it opens no row').toBe(false);
      expect(old.textContent ?? '', 'its body stays shut').not.toContain('older-output');
      const kept = nested('call-new');
      expect(kept.open, 'the nested row the reader opened stays open').toBe(true);
      expect(kept.textContent ?? '', 'and its body is still drawn').toContain('newer-output');
      const order = [...m.row().querySelectorAll('details[data-callid]')].map((row) =>
        row.getAttribute('data-callid'),
      );
      expect(order, 'the older row draws above the newer').toEqual(['call-old', 'call-new']);
    } finally {
      void unmount(m.app);
    }
  });

  it('draws repeated tool_use ids in one dispatch, keeping an open row across a prepend', () => {
    const m = mounted();
    try {
      m.open();
      answer(
        m,
        [
          dispatchFrame(),
          callFrame('call-same', 'a-one', 'echo one'),
          callFrame('call-same', 'a-two', 'echo two'),
          resultFrame('call-same', 'r-two', 'second-output'),
          prose('p2', 'newer-line'),
        ],
        'u:c1',
      );
      const rows = (): HTMLDetailsElement[] =>
        [...m.row().querySelectorAll('details[data-callid="call-same"]')].filter(
          (row): row is HTMLDetailsElement => row instanceof HTMLDetailsElement,
        );
      expect(rows(), 'both frames sharing the id drew a row').toHaveLength(2);
      expect(m.row().textContent ?? '', 'the first call draws').toContain('echo one');
      expect(m.row().textContent ?? '', 'the second call draws').toContain('echo two');

      const opened = rows()[1];
      if (opened === undefined) throw new Error('the second call sharing the id drew no row');
      opened.open = true;
      opened.dispatchEvent(new Event('toggle'));
      flushSync();
      expect(opened.open, 'precondition: the nested row is open').toBe(true);
      expect(opened.textContent ?? '', 'precondition: its body drew').toContain('second-output');

      const button = m.row().querySelector('button.sg-older');
      if (!(button instanceof HTMLButtonElement)) throw new Error('no load-earlier button');
      button.click();
      flushSync();
      answer(
        m,
        [
          dispatchFrame(),
          callFrame('call-same', 'a-zero', 'echo zero'),
          resultFrame('call-same', 'r-zero', 'zero-output'),
          prose('p0', 'older-line'),
        ],
        null,
      );

      const after = rows();
      expect(after, 'the older page added its own row for the repeated id').toHaveLength(3);
      expect(after[0]?.open, 'the older row opens no row').toBe(false);
      expect(after[0]?.textContent ?? '', 'and draws its command').toContain('echo zero');
      expect(after[2], 'the row the reader opened is the same node').toBe(opened);
      expect(after[2]?.open, 'and stays open across the prepend').toBe(true);
      expect(after[2]?.textContent ?? '', 'with its body still drawn').toContain('second-output');
    } finally {
      void unmount(m.app);
    }
  });

  it('re-asks a shared terminal entry when another row expands on it', async () => {
    const stub = chatStub(ORCHESTRATOR);
    subagents.sync([card]);
    const binding: DispatchAccess = {
      open: (id) => dispatches.open(stub.connection, ORCHESTRATOR, id),
      close: (id) => dispatches.close(stub.connection, ORCHESTRATOR, id),
      earlier: (id) => dispatches.earlier(stub.connection, ORCHESTRATOR, id),
      view: (id) => dispatches.view(ORCHESTRATOR, id),
    };
    let first: ReturnType<typeof mount> | null = mount(Call, {
      target: document.body,
      props: { k: 'dispatch-1', call: dispatchLeaf, open: true, dispatch: binding },
    });
    const second = mount(Call, {
      target: document.body,
      props: { k: 'dispatch-2', call: dispatchLeaf, open: true, dispatch: binding },
    });
    let third: ReturnType<typeof mount> | null = null;
    try {
      flushSync();
      expect(stub.asks.dispatchPage, 'the shared entry asks one first page').toHaveLength(1);
      stub.send({
        kind: 'dispatch_page',
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        messages: [],
        cursor: null,
        state: 'unavailable',
      });
      expect(document.body.textContent ?? '', 'the terminal state draws').toContain(
        'Agent transcript not available',
      );

      await unmount(first);
      first = null;
      flushSync();
      expect(stub.asks.watchDispatch, 'closing one owner keeps the watch').toHaveLength(1);

      third = mount(Call, {
        target: document.body,
        props: { k: 'dispatch-3', call: dispatchLeaf, open: true, dispatch: binding },
      });
      flushSync();
      expect(stub.asks.watchDispatch, 'the re-expand sends no extra watch').toHaveLength(1);
      expect(stub.asks.dispatchPage, 'the re-expand re-asks the first page').toHaveLength(2);
      expect(stub.asks.dispatchPage.at(-1), 'as the newest page').toEqual({
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        before: null,
      });

      stub.send({
        kind: 'dispatch_page',
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        messages: [dispatchFrame(), prose('p1', 'recovered-line')],
        cursor: null,
        state: 'frames',
      });
      expect(document.body.textContent ?? '', 'the fresh page draws for the open rows').toContain(
        'recovered-line',
      );
    } finally {
      if (third !== null) await unmount(third);
      await unmount(second);
      if (first !== null) await unmount(first);
      subagents.sync(null);
      document.body.innerHTML = '';
    }
  });

  it('keeps a shared dispatch entry and watch until the last open row closes', async () => {
    const stub = chatStub(ORCHESTRATOR);
    subagents.sync([card]);
    const binding: DispatchAccess = {
      open: (id) => dispatches.open(stub.connection, ORCHESTRATOR, id),
      close: (id) => dispatches.close(stub.connection, ORCHESTRATOR, id),
      earlier: (id) => dispatches.earlier(stub.connection, ORCHESTRATOR, id),
      view: (id) => dispatches.view(ORCHESTRATOR, id),
    };
    const first = mount(Call, {
      target: document.body,
      props: { k: 'dispatch-1', call: dispatchLeaf, open: true, dispatch: binding },
    });
    const second = mount(Call, {
      target: document.body,
      props: { k: 'dispatch-2', call: dispatchLeaf, open: true, dispatch: binding },
    });
    try {
      flushSync();
      expect(stub.asks.dispatchPage, 'the shared entry asks for one page').toHaveLength(1);
      expect(stub.asks.watchDispatch, 'and starts one watch').toEqual([
        { conversation: ORCHESTRATOR, dispatch: 'toolu_task', watch: true },
      ]);
      stub.send({
        kind: 'dispatch_page',
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        messages: [dispatchFrame(), prose('p1', 'one-line')],
        cursor: null,
        state: 'frames',
      });
      await unmount(first);
      flushSync();
      expect(stub.asks.watchDispatch, 'closing one owner keeps the watch').toHaveLength(1);
      expect(dispatches.view(ORCHESTRATOR, 'toolu_task'), 'and the entry').toBeDefined();

      await unmount(second);
      flushSync();
      expect(stub.asks.watchDispatch.at(-1), 'the last close ends the watch').toEqual({
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        watch: false,
      });
      expect(dispatches.view(ORCHESTRATOR, 'toolu_task'), 'and drops the entry').toBeUndefined();
    } finally {
      void unmount(first);
      void unmount(second);
      subagents.sync(null);
      document.body.innerHTML = '';
    }
  });

  it('ignores a stale earlier-page answer after collapse and re-expand', () => {
    const m = mounted();
    try {
      m.open();
      answer(m, [dispatchFrame(), prose('p1', 'first-line')], 'u:c1');
      const button = m.row().querySelector('button.sg-older');
      if (!(button instanceof HTMLButtonElement)) throw new Error('no load-earlier button');
      button.click();
      flushSync();
      m.collapse();
      m.open();

      answer(m, [dispatchFrame(), prose('p-old', 'stale-older')], 'u:c0');
      const waiting = m.row().textContent ?? '';
      expect(waiting, 'the fresh entry still waits for its own page').toContain(
        'Loading agent transcript...',
      );
      expect(waiting, 'the stale earlier answer does not seed it').not.toContain('stale-older');

      answer(m, [dispatchFrame(), prose('p-new', 'fresh-new')], null);
      const text = m.row().textContent ?? '';
      expect(text, 'the fresh page draws').toContain('fresh-new');
      expect(text, 'and the stale answer never lands').not.toContain('stale-older');
    } finally {
      void unmount(m.app);
    }
  });

  it('ignores a stale first-page answer after collapse and re-expand', () => {
    const m = mounted();
    try {
      m.open();
      m.collapse();
      m.open();

      answer(m, [dispatchFrame(), prose('p-stale', 'stale-first')], 'u:c-stale');
      const waiting = m.row().textContent ?? '';
      expect(waiting, 'the fresh entry keeps loading').toContain('Loading agent transcript...');
      expect(waiting, 'the stale first-page answer never lands').not.toContain('stale-first');

      answer(m, [dispatchFrame(), prose('p-fresh', 'fresh-first')], null);
      const text = m.row().textContent ?? '';
      expect(text, 'the fresh first page draws').toContain('fresh-first');
      expect(text, 'and the stale page stays out').not.toContain('stale-first');
    } finally {
      void unmount(m.app);
    }
  });

  it('clears the cursor and re-arms the watch on a reconnect refetch', () => {
    const m = mounted();
    try {
      m.open();
      answer(m, [dispatchFrame(), prose('p1', 'first-line')], 'u:c1');
      const button = m.row().querySelector('button.sg-older');
      if (!(button instanceof HTMLButtonElement)) throw new Error('no load-earlier button');
      button.click();
      flushSync();
      expect(
        m.stub.asks.dispatchPage.at(-1)?.before,
        'precondition: the earlier page is in flight',
      ).toBe('u:c1');
      const beforeReconnect = m.stub.asks.order.length;
      m.stub.status('closed');
      m.stub.status('open');

      expect(
        m.stub.asks.order.slice(beforeReconnect),
        'the reconnect watches and refetches the newest page',
      ).toEqual([
        { kind: 'watch', watch: true },
        { kind: 'page', before: null },
      ]);
      expect(
        m.stub.asks.dispatchPage.length,
        'the first page, the earlier ask, and the reconnect refetch',
      ).toBe(3);
      expect(m.stub.asks.dispatchPage.at(-1), 'refetching the newest page').toEqual({
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        before: null,
      });
      expect(m.stub.asks.watchDispatch.at(-1), 'and re-arming the watch').toEqual({
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        watch: true,
      });
      const view = dispatches.view(ORCHESTRATOR, 'toolu_task');
      expect(view?.cursor, 'no old cursor is active during the refetch').toBeNull();
      expect(view?.earlierInFlight, 'and nothing earlier is in flight').toBe(false);
      expect(view?.loaded, 'the refetch is the first page again').toBe(false);
      expect(
        m.row().querySelector('button.sg-older'),
        'Load earlier is not drawn from the old cursor',
      ).toBeNull();

      answer(m, [dispatchFrame(), prose('p2', 'refetched-line')], null);
      const text = m.row().textContent ?? '';
      expect(text, 'the refetched page draws').toContain('refetched-line');
      expect(text, 'and replaces the old timeline').not.toContain('first-line');
    } finally {
      void unmount(m.app);
    }
  });

  it('ignores a dispatch refusal naming another seat', () => {
    const m = mounted();
    try {
      m.open();
      m.stub.send({
        kind: 'error',
        what: 'dispatch',
        why: 'forge holds no session for the other seat',
        seat: { ...ORCHESTRATOR, label: 'elsewhere' },
      });
      expect(m.row().textContent ?? '', 'the other seat refusal leaves this row loading').toContain(
        'Loading agent transcript...',
      );
      answer(m, [dispatchFrame(), prose('p1', 'still-draws')], null);
      expect(m.row().textContent ?? '', 'and its own page still lands').toContain('still-draws');
    } finally {
      void unmount(m.app);
    }
  });

  it('ends the watch and drops the entry when an open row unmounts', async () => {
    const m = mounted(true);
    try {
      expect(m.stub.asks.watchDispatch, 'precondition: the open row watched').toEqual([
        { conversation: ORCHESTRATOR, dispatch: 'toolu_task', watch: true },
      ]);
      expect(dispatches.view(ORCHESTRATOR, 'toolu_task'), 'and held an entry').toBeDefined();
      await unmount(m.app);
      flushSync();
      expect(m.stub.asks.watchDispatch.at(-1), 'unmounting stops the watch').toEqual({
        conversation: ORCHESTRATOR,
        dispatch: 'toolu_task',
        watch: false,
      });
      expect(dispatches.view(ORCHESTRATOR, 'toolu_task'), 'and drops the entry').toBeUndefined();
    } finally {
      subagents.sync(null);
      document.body.innerHTML = '';
    }
  });
});

describe('a Bash call edit diff, mounted', () => {
  afterEach(() => {
    document.body.innerHTML = '';
  });

  const FILES = [
    {
      filePath: 'src/theme.ts',
      hunks: [
        {
          oldStart: 52,
          oldLines: 2,
          newStart: 52,
          newLines: 2,
          lines: [' keep', '-old', '+new'],
        },
      ],
    },
    {
      filePath: 'src/bash-diff.ts',
      created: true,
      hunks: [
        {
          oldStart: 0,
          oldLines: 0,
          newStart: 1,
          newLines: 2,
          lines: ['+export interface BashDiff {', '+}'],
        },
      ],
    },
    {
      filePath: 'src/old-diff.ts',
      deleted: true,
      hunks: [
        {
          oldStart: 1,
          oldLines: 2,
          newStart: 0,
          newLines: 0,
          lines: ['-export const old = true;', '-export default old;'],
        },
      ],
    },
    {
      filePath: 'docs/notes.md',
      hunks: [
        {
          oldStart: 1,
          oldLines: 1,
          newStart: 1,
          newLines: 2,
          lines: [' # Notes', '+## Heading'],
        },
      ],
    },
  ];

  const bashLeaf = (): ToolLeaf =>
    leafOf(
      'toolu_bash_diff',
      'Bash',
      { command: 'bun run scripts/retune-chat.ts' },
      { type: 'tool_result', content: 'retuned 3 files' },
      { bashEditDiff: { files: FILES } },
    );

  it('mounts no diff body for a Bash row the reader collapsed', () => {
    const app = mount(Call, {
      target: document.body,
      props: { k: 'bash-diff-closed', call: bashLeaf(), open: false },
    });
    try {
      flushSync();
      expect(document.querySelector('.dif'), 'no grid while closed').toBeNull();
      expect(document.querySelector('.code.panel'), 'no patch panel while closed').toBeNull();
      expect(document.querySelector('.filehead'), 'no file header while closed').toBeNull();
      expect(document.querySelector('.patchline'), 'no caption while closed').toBeNull();
      expect(
        document.querySelector('summary .fam-fig')?.textContent,
        'the figure rides the summary',
      ).toBe('4 files \u{b7} +4 \u{2212}3');
    } finally {
      void unmount(app);
    }
  });

  it('opens a Bash diff row by default on mount, and keeps a Bash row without a diff closed', () => {
    const rows: WorkRow[] = [
      { tag: 'call', key: 'c-bash-diff', leaf: bashLeaf() },
      {
        tag: 'call',
        key: 'c-bash-plain',
        leaf: leafOf(
          'toolu_bash_plain',
          'Bash',
          { command: 'echo ok' },
          { type: 'tool_result', content: 'ok' },
        ),
      },
    ];
    const app = mount(Leaves, { target: document.body, props: { rows } });
    try {
      flushSync();
      const drawn = [...document.querySelectorAll('details.leaf')].filter(
        (row): row is HTMLDetailsElement => row instanceof HTMLDetailsElement,
      );
      expect(drawn, 'both rows drew').toHaveLength(2);
      const diffRow = drawn[0];
      expect(diffRow?.open, 'the Bash diff row opens on mount').toBe(true);
      const body = diffRow?.querySelector('.body');
      if (body === null || body === undefined) throw new Error('the default-open row drew no body');
      const output = body.querySelector('.panel.bodytext');
      const panel = body.querySelector('.code.panel');
      if (output === null || panel === null) {
        throw new Error('the output panel or the patch panel did not draw');
      }
      expect(output.textContent ?? '', 'the output draws').toContain('retuned 3 files');
      expect(
        output.compareDocumentPosition(panel) & Node.DOCUMENT_POSITION_FOLLOWING,
        'the output precedes the patch panel',
      ).toBeTruthy();
      expect(drawn[1]?.open, 'a Bash row with no diff stays closed').toBe(false);
    } finally {
      void unmount(app);
    }
  });

  it('opens a nested dispatch Bash diff row by default and keeps a plain Bash row closed', () => {
    const card: SubagentCard = {
      name: 'retune the theme',
      dispatch_id: 'toolu_task',
      agent_type: 'code-reviewer',
      running: true,
      failed: false,
      backgrounded: false,
      ended_at: null,
      calls: 2,
      tail: [],
      usage: null,
    };
    subagents.sync([card]);
    const dispatchLeaf: ToolLeaf = {
      ...backgrounded,
      id: 'toolu_task',
      row: { kind: 'family', family: 'tool' },
      name: 'Task',
      title: 'retune the theme',
      command: null,
      backgrounded: false,
      body: [{ kind: 'text', text: 'Report: **closed**.' }],
    };
    const callOf = (id: string, name: string, input: unknown) => ({
      type: 'assistant',
      parent_tool_use_id: 'toolu_task',
      message: { role: 'assistant', content: [{ type: 'tool_use', id, name, input }] },
    });
    const resultOf = (id: string, content: string, record?: unknown) => ({
      type: 'user',
      parent_tool_use_id: 'toolu_task',
      message: { role: 'user', content: [{ type: 'tool_result', tool_use_id: id, content }] },
      ...(record === undefined ? {} : { tool_use_result: record }),
    });
    const messages = [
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
                description: 'retune the theme',
                prompt: 'do the thing',
                subagent_type: 'code-reviewer',
              },
            },
          ],
        },
      },
      callOf('c-bash-diff', 'Bash', { command: 'scripts/retune.sh' }),
      resultOf('c-bash-diff', 'retuned', { bashEditDiff: { files: FILES } }),
      callOf('c-bash-plain', 'Bash', { command: 'echo ok' }),
      resultOf('c-bash-plain', 'ok'),
    ];
    const binding: DispatchAccess = {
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
    };
    const app = mount(Call, {
      target: document.body,
      props: { k: 'dispatch-bash-diff', call: dispatchLeaf, open: true, dispatch: binding },
    });
    try {
      flushSync();
      const rows = [...document.querySelectorAll('.sg-tl details.leaf')];
      const diffRow = rows.find((row) => row.getAttribute('data-callid') === 'c-bash-diff');
      const plainRow = rows.find((row) => row.getAttribute('data-callid') === 'c-bash-plain');
      expect(diffRow, 'the nested diff row drew').toBeDefined();
      expect(plainRow, 'the nested plain row drew').toBeDefined();
      expect(
        diffRow instanceof HTMLDetailsElement && diffRow.open,
        'a nested Bash diff row opens by default',
      ).toBe(true);
      expect(
        plainRow instanceof HTMLDetailsElement && plainRow.open,
        'a nested Bash row with no diff stays closed',
      ).toBe(false);
    } finally {
      void unmount(app);
      subagents.sync(null);
    }
  });

  it('draws output before the patch panel, one header per file, chips, headers, numbers and per-file grammar', async () => {
    const app = mount(Call, {
      target: document.body,
      props: { k: 'bash-diff-open', call: bashLeaf(), open: true },
    });
    try {
      flushSync();
      const body = document.querySelector('.body');
      if (body === null) throw new Error('the open row drew no body');
      const output = body.querySelector('.panel.bodytext');
      const panel = body.querySelector('.code.panel');
      if (output === null || panel === null) {
        throw new Error('the output panel or the patch panel did not draw');
      }
      expect(output.textContent ?? '', 'the command output draws').toContain('retuned 3 files');
      expect(
        output.compareDocumentPosition(panel) & Node.DOCUMENT_POSITION_FOLLOWING,
        'the output precedes the patch panel',
      ).toBeTruthy();

      const heads = [...panel.querySelectorAll('.filehead')];
      expect(
        heads.map((head) => head.querySelector('.fh-path')?.textContent),
        'one header per listed file',
      ).toEqual(['src/theme.ts', 'src/bash-diff.ts', 'src/old-diff.ts', 'docs/notes.md']);
      expect(heads[0]?.querySelector('.fh-chip'), 'a modified file carries no chip').toBeNull();
      expect(heads[1]?.querySelector('.fh-chip.new')?.textContent, 'the created chip').toBe(
        'created',
      );
      expect(heads[2]?.querySelector('.fh-chip.del')?.textContent, 'the deleted chip').toBe(
        'deleted',
      );

      const grids = [...panel.querySelectorAll('.dif')];
      expect(grids, 'a grid per file').toHaveLength(4);
      expect(grids[0]?.querySelector('.h')?.textContent, 'the modified hunk header').toBe(
        '@@ -52,2 +52,2 @@',
      );
      expect(grids[1]?.querySelector('.h')?.textContent, 'the created hunk header').toBe(
        '@@ -0,0 +1,2 @@',
      );
      expect(grids[2]?.querySelector('.h')?.textContent, 'the deleted hunk header').toBe(
        '@@ -1,2 +0,0 @@',
      );
      expect(grids[3]?.querySelector('.h')?.textContent, 'the markdown hunk header').toBe(
        '@@ -1,1 +1,2 @@',
      );
      expect(grids[3]?.textContent ?? '', 'the markdown file draws its lines').toContain(
        '## Heading',
      );
      expect(grids[1]?.classList.contains('added'), 'a created file draws the added layout').toBe(
        true,
      );
      expect(
        grids[2]?.classList.contains('added'),
        'a deleted file keeps both number columns',
      ).toBe(false);

      const modifiedRows = [...(grids[0]?.querySelectorAll('.ln') ?? [])];
      expect(
        modifiedRows.map((row) =>
          [...row.querySelectorAll('.on, .nn')].map((cell) => cell.textContent),
        ),
        'line numbers on both sides of a modified file',
      ).toEqual([
        ['52', '52'],
        ['53', ''],
        ['', '53'],
      ]);
      const createdRows = [...(grids[1]?.querySelectorAll('.ln') ?? [])];
      expect(
        createdRows.map((row) => row.querySelector('.nn')?.textContent),
        'new numbers on a created file',
      ).toEqual(['1', '2']);
      const deletedRows = [...(grids[2]?.querySelectorAll('.ln') ?? [])];
      expect(
        deletedRows.map((row) => row.querySelector('.on')?.textContent),
        'old numbers on a deleted file',
      ).toEqual(['1', '2']);

      const caption = body.querySelector('.patchline');
      expect(caption?.textContent ?? '', 'the caption repeats the figure').toContain(
        '4 files \u{b7} +4 \u{2212}3',
      );

      await vi.waitFor(
        () => {
          flushSync();
          const coloured = grids[0]?.querySelector('.ln span[style*="color"]');
          if (coloured === null || coloured === undefined) {
            throw new Error('waiting for the highlighter');
          }
        },
        { timeout: 10_000 },
      );
      expect(
        grids[0]?.querySelector('.ln span[style*="color"]') ?? null,
        'the TypeScript grid colours its lines',
      ).not.toBeNull();
      expect(
        grids[3]?.querySelector('.ln span[style*="color"]') ?? null,
        'the markdown grid draws no syntax colour',
      ).toBeNull();
    } finally {
      void unmount(app);
    }
  });
});
