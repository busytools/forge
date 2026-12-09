import { describe, expect, it } from 'vitest';

import type { BackgroundTask, ProcessSnapshot } from '../session/wire';
import { joinFrom, outcomesOf } from './outcomes';
import { Processes } from './processes.svelte';

const walk = (processes: ProcessSnapshot['processes'], tick = 0): ProcessSnapshot => ({
  processes,
  scanned_at: { secs_since_epoch: tick, nanos_since_epoch: 0 },
});

const registryRow = (over: Partial<BackgroundTask> = {}): BackgroundTask => ({
  task_id: 't-1',
  is_backgrounded: true,
  task_type: 'local_bash',
  description: 'Run the full suite',
  command: 'cargo nextest run',
  tool_use_id: null,
  ...over,
});

describe('the batch rows', () => {
  it('adopts the process its command names, so the row carries memory and pid', () => {
    const store = new Processes();
    store.sync(
      walk([
        {
          pid: 8842,
          parent_pid: 1,
          name: 'cargo',
          command: 'cargo nextest run -p forge-web',
          memory_bytes: 512,
        },
      ]),
      [registryRow({ tool_use_id: 'tu-1' })],
      true,
    );

    const rows = store.rows();

    expect(rows, 'one call, one row').toHaveLength(1);
    expect(
      rows[0],
      'the description leads, the walk supplies the figure, and the call rides along',
    ).toMatchObject({
      headline: 'Run the full suite',
      memory_bytes: 512,
      pid: 8842,
      tool_use_id: 'tu-1',
    });
  });

  it('draws a call the walk missed, without a figure, under the measured', () => {
    const store = new Processes();
    store.sync(
      walk([
        {
          pid: 8842,
          parent_pid: 1,
          name: 'cargo',
          command: 'cargo nextest run',
          memory_bytes: 512,
        },
      ]),
      [
        registryRow({
          task_id: 't-2',
          command: 'setsid node watch.js',
          description: 'Watch flags',
        }),
        registryRow(),
      ],
      true,
    );

    const rows = store.rows();

    expect(rows, 'both calls draw').toHaveLength(2);
    expect(rows[0], 'the matched one carries its figure').toMatchObject({
      headline: 'Run the full suite',
      memory_bytes: 512,
    });
    // A row nothing measured sorts last and carries no figure: an absent
    // measurement is not a measurement of zero.
    expect(rows[1], 'the unmeasured row is last and figures nothing').toMatchObject({
      headline: 'Watch flags',
      memory_bytes: null,
      pid: null,
    });
  });

  it('never draws a walk process no call names - the row is batch work only', () => {
    const store = new Processes();
    store.sync(
      walk([
        {
          pid: 4401,
          parent_pid: 1,
          name: 'node',
          command: 'node /opt/mcp-servers/forge-server.js',
          memory_bytes: 96_000_000,
        },
        {
          pid: 4452,
          parent_pid: 1,
          name: 'cargo',
          command: 'cargo nextest run -p forge-server',
          memory_bytes: 400_000_000,
        },
      ]),
      [registryRow({ command: 'cargo nextest run', task_id: 't-run' })],
      true,
    );

    const rows = store.rows();

    expect(rows, 'only the registry relation draws').toHaveLength(1);
    expect(rows[0]?.pid, 'and it is the process the call names').toBe(4452);
    expect(
      rows.some((row) => row.pid === 4401),
      'the MCP server process does not appear',
    ).toBe(false);
  });

  it('keeps a call that settles until the turn closes, then cleans it', () => {
    const store = new Processes();
    store.sync(walk([]), [registryRow({ tool_use_id: 'tu-1' })], true);
    expect(store.running(), 'running while the registry holds it').toBe(1);

    // The task finishes: the registry arrives whole and no longer names it,
    // while its verdict has not arrived yet - the row must draw without one,
    // no cross and no invented end time.
    store.sync(walk([]), [], true);
    const bare = store.rows();
    expect(bare, 'the settled row is kept for the turn').toHaveLength(1);
    expect(bare[0], 'with its words and nothing it does not know').toMatchObject({
      headline: 'Run the full suite',
      settled: true,
      failed: false,
      ended_ms: null,
      memory_bytes: null,
      tool_use_id: 'tu-1',
    });
    expect(store.running(), 'and it no longer counts as running').toBe(0);

    // The verdict arrives a sync later and lands on the row already held.
    store.sync(walk([]), [], true, {
      calls: new Map([['tu-1', { failed: true, ended_ms: 1_700_000_000_000, stopped: false }]]),
      owners: new Map(),
      stoppedTasks: new Set(),
    });
    expect(store.rows()[0], 'the late outcome reaches the settled row').toMatchObject({
      failed: true,
      ended_ms: 1_700_000_000_000,
    });

    // The turn closes on a registry that EMPTIES with it: the cleaning must
    // not double as detection, or everything that left with the close lands
    // back in the settled list - the exact shape the close fix exists for.
    store.sync(walk([]), [registryRow({ task_id: 't-2' })], true);
    expect(store.running(), 'a second call runs into the close').toBe(1);
    store.sync(walk([]), [], false);
    expect(store.rows(), 'the closing sync cleans without re-settling').toHaveLength(0);
    expect(store.anything(), 'and an empty row draws nothing').toBe(false);
  });

  it('never settles an agent task: the agents row owns its own life', () => {
    // #settled's kind filter is a second gate, not a redundant one: the
    // settled list never passes through #batches, so without it an agent
    // leaving the registry would draw in BOTH strip rows.
    const store = new Processes();
    store.sync(walk([]), [registryRow({ task_id: 't-agent', task_type: 'local_agent' })], true);
    store.sync(walk([]), [], true);

    expect(store.rows(), 'the agent task left without settling here').toHaveLength(0);
    expect(store.anything(), 'and it draws nothing here either').toBe(false);
  });

  it("adopts a quoted command's own wrapper, the terminal's rule wired in", () => {
    // The finding's worked case end to end: the registry command carries
    // plain quotes, the scanned cmdline carries the wrapper's escape, and the
    // row must still wear the figure.
    const store = new Processes();
    store.sync(
      walk([
        {
          pid: 700,
          parent_pid: 1,
          name: 'zsh',
          command:
            "/bin/zsh -c source /x/snap.sh 2>/dev/null || true && eval 'git commit -m '\"'\"'fix auth timeout'\"'\"'' < /dev/null && pwd -P >| /tmp/claude-x-cwd",
          memory_bytes: 2048,
        },
      ]),
      [registryRow({ command: "git commit -m 'fix auth timeout'" })],
      true,
    );

    const rows = store.rows();
    expect(rows, 'one call').toHaveLength(1);
    expect(rows[0]?.memory_bytes, 'the quoted command still finds its process').toBe(2048);
    expect(rows[0]?.pid, 'adopted by that very process').toBe(700);
  });

  it('totals the running calls, a settled row excluded', () => {
    const store = new Processes();
    const pair = (suiteTick: number) =>
      walk(
        [
          {
            pid: 1,
            parent_pid: 0,
            name: 'cargo',
            command: 'cargo nextest run',
            memory_bytes: 512,
          },
          {
            pid: 2,
            parent_pid: 0,
            name: 'tail',
            command: 'tail -f watch.log',
            memory_bytes: 64,
          },
        ],
        suiteTick,
      );
    const rows = [
      registryRow({ task_id: 't-a', command: 'cargo nextest run' }),
      registryRow({ task_id: 't-b', command: 'tail -f watch.log' }),
    ];
    store.sync(pair(1), rows, true);
    expect(store.totalBytes(), 'both running families together').toBe(576);

    store.sync(pair(2), [rows[0] as BackgroundTask], true);
    expect(store.totalBytes(), "a settled call's memory is no longer consumed").toBe(512);
  });

  it("finds a row's call in the task_started link when its own id is null", () => {
    // The wire order is announce-then-link: the registry snapshot the client
    // holds predates the frame that names the call, so the row's own id is
    // null and the reveal would answer nothing without this join - the
    // reproduced "click registered, nothing happens".
    const store = new Processes();
    store.sync(walk([]), [registryRow({ tool_use_id: null })], true, {
      calls: new Map(),
      owners: new Map([['t-1', 'tu-linked']]),
      stoppedTasks: new Set(),
    });

    const rows = store.rows();

    expect(rows[0]?.tool_use_id, 'the link fills the row').toBe('tu-linked');
  });

  it('stops counting a task the TaskStop tool stopped, which the registry still lists', () => {
    // The tool path emits no `background_tasks_changed` and no task frame:
    // on the live seat (4b35ed0e) the strip read `1 running` over a bash with
    // no process behind it minutes after `TaskStop` answered "Successfully
    // stopped task". The conversation's own stop is the only thing that says
    // the task ended, and the launch result's sentence is the only link from
    // that task id to the call - no `task_started` fired.
    const LAUNCH = 'call_33a76dda7de84b5698ade3cafe64ddce';
    const STOP = 'call_6bab1bdfaa0c4c7785c2774040aa92a5';
    const TASK = 'bwhz36mlt';
    const command = 'nice -n 10 just check-feature-configs > /tmp/gate.log 2>&1';
    const launch = {
      type: 'assistant',
      message: {
        role: 'assistant',
        content: [
          {
            type: 'tool_use',
            id: LAUNCH,
            name: 'Bash',
            input: { command, description: 'Run the feature-config gate', run_in_background: true },
          },
        ],
      },
    };
    const launched = {
      type: 'user',
      message: {
        role: 'user',
        content: [
          {
            type: 'tool_result',
            tool_use_id: LAUNCH,
            is_error: false,
            content: `Command running in background with ID: ${TASK}. Output is being written to: /tmp/${TASK}.output.`,
          },
        ],
      },
    };
    const stop = {
      type: 'assistant',
      message: {
        role: 'assistant',
        content: [{ type: 'tool_use', id: STOP, name: 'TaskStop', input: { task_id: TASK } }],
      },
    };
    const stopped = {
      type: 'user',
      message: {
        role: 'user',
        content: [
          {
            type: 'tool_result',
            tool_use_id: STOP,
            content: JSON.stringify({
              message: `Successfully stopped task: ${TASK} (${command})`,
              task_id: TASK,
              task_type: 'local_bash',
              command,
            }),
          },
        ],
      },
    };
    const row = registryRow({
      task_id: TASK,
      description: 'Run the feature-config gate',
      command,
      tool_use_id: null,
    });
    const other = registryRow({ task_id: 't-other', description: 'Watch the release' });
    // Both calls' processes are in the walk, and stay there after the stop:
    // a stopped row must not adopt the process its command names, while a
    // live one beside it still does.
    const scanned = walk([
      { pid: 8842, parent_pid: 1, name: 'nice', command, memory_bytes: 512 },
      {
        pid: 9001,
        parent_pid: 1,
        name: 'cargo',
        command: 'cargo nextest run',
        memory_bytes: 900,
      },
    ]);
    const rowOf = (store: Processes, task: string) =>
      store.rows().find((held) => held.key === `task:${task}`);

    const store = new Processes();
    store.sync(
      scanned,
      [row, other],
      true,
      outcomesOf(joinFrom([{ messages: [launch, launched] }])),
    );
    expect(store.running(), 'the registry is the only voice before the stop').toBe(2);
    expect(rowOf(store, TASK), 'and the running row adopts its process').toMatchObject({
      pid: 8842,
      memory_bytes: 512,
      settled: false,
    });

    store.sync(
      scanned,
      [row, other],
      true,
      outcomesOf(joinFrom([{ messages: [launch, launched, stop, stopped] }])),
    );
    expect(store.running(), 'and the conversation ends the one it stopped').toBe(1);
    expect(store.settledCount(), 'the row it draws settled is counted as one').toBe(1);
    expect(rowOf(store, TASK), 'the stopped row is kept, saying what happened').toMatchObject({
      settled: true,
      failed: false,
      tool_use_id: LAUNCH,
      memory_bytes: null,
      pid: null,
    });
    expect(rowOf(store, 't-other'), 'a live row beside it still adopts its own').toMatchObject({
      settled: false,
      pid: 9001,
      memory_bytes: 900,
    });
    expect(store.totalBytes(), 'and the stopped family no longer counts').toBe(900);
  });

  it('stops counting a task whose launch left the page window', () => {
    // The record holds the newest turns only, so a dev server started earlier
    // in the session has no launch result in them and no owner resolves its
    // call. The stop's own task id is what settles the row.
    const TASK = 'blong0001';
    const STOP = 'call_stop_long';
    const stop = {
      type: 'assistant',
      message: {
        role: 'assistant',
        content: [{ type: 'tool_use', id: STOP, name: 'TaskStop', input: { task_id: TASK } }],
      },
    };
    const stopped = {
      type: 'user',
      message: {
        role: 'user',
        content: [
          {
            type: 'tool_result',
            tool_use_id: STOP,
            content: JSON.stringify({
              message: `Successfully stopped task: ${TASK}`,
              task_id: TASK,
            }),
          },
        ],
      },
    };
    const row = registryRow({
      task_id: TASK,
      description: 'Serve the dev stack',
      command: 'vite',
      tool_use_id: null,
    });

    const store = new Processes();
    store.sync(walk([]), [row], true, outcomesOf(joinFrom([])));
    expect(store.running(), 'the registry is the only voice before the stop').toBe(1);

    store.sync(walk([]), [row], true, outcomesOf(joinFrom([{ messages: [stop, stopped] }])));
    expect(store.running(), "the stop's own task id ends a task the page cannot link").toBe(0);
    expect(store.settledCount(), 'and the row it draws settled is counted').toBe(1);
    expect(store.rows()[0], 'the row is kept, with no call to reveal').toMatchObject({
      settled: true,
      tool_use_id: null,
    });
  });

  it("counts the matched process's whole family, not its own line", () => {
    const store = new Processes();
    store.sync(
      walk([
        {
          pid: 4210,
          parent_pid: 1,
          name: 'cargo',
          command: 'cargo nextest run',
          memory_bytes: 400,
        },
        {
          pid: 4211,
          parent_pid: 4210,
          name: 'rustc',
          command: 'rustc --crate-name a',
          memory_bytes: 310,
        },
        {
          pid: 4212,
          parent_pid: 4210,
          name: 'sccache',
          command: 'sccache --start-server',
          memory_bytes: 62,
        },
        { pid: 4300, parent_pid: 1, name: 'node', command: 'node other.js', memory_bytes: 999 },
      ]),
      [registryRow({ command: 'cargo nextest run', tool_use_id: 'tu-1' })],
      true,
    );

    const rows = store.rows();

    expect(rows, 'one call').toHaveLength(1);
    expect(rows[0]?.memory_bytes, 'the family total, not the own line, and not the stranger').toBe(
      772,
    );
  });

  it('never draws a non-batch kind: an agent belongs to the agents row', () => {
    const store = new Processes();
    store.sync(
      walk([]),
      [
        registryRow({ task_id: 't-agent', task_type: 'local_agent', description: 'audit a thing' }),
        registryRow({
          task_id: 't-wf',
          task_type: 'local_workflow',
          description: 'run a workflow',
        }),
        registryRow({ task_id: 't-bash' }),
      ],
      true,
    );

    const rows = store.rows();

    expect(rows, 'only the bash call draws here').toHaveLength(1);
    expect(rows[0]?.kind, 'and the kind is the one that draws here').toBe('local_bash');
    expect(store.running(), 'and the count agrees with the list').toBe(1);
  });

  it('gives one registry row to one process, so a shared command adopts once', () => {
    const store = new Processes();
    store.sync(
      walk([
        {
          pid: 1,
          parent_pid: 0,
          name: 'cargo',
          command: 'cargo nextest run -p forge-web',
          memory_bytes: 900,
        },
        {
          pid: 2,
          parent_pid: 1,
          name: 'cargo',
          command: 'cargo nextest run --release',
          memory_bytes: 100,
        },
      ]),
      [
        registryRow({ task_id: 't-a' }),
        registryRow({ task_id: 't-b', description: 'Run the suite again' }),
      ],
      true,
    );

    const rows = store.rows();

    expect(rows, 'both calls draw').toHaveLength(2);
    expect(rows[0]?.pid, 'each adopts its own process').not.toBe(rows[1]?.pid);
    const pids = rows.map((row) => row.pid).sort();
    expect(pids, 'and between them they take both processes').toEqual([1, 2]);
  });
});
