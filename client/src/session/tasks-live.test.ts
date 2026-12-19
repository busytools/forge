// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it } from 'vitest';

import { tasks } from '../chat/tasks.svelte';
import { boardWire, homeWire } from '../dev/fixture.data';
import { PROTOCOL_VERSION } from '../protocol';
import type { Connection } from '../socket';
import type { BoardRead, BoardWire } from '../wire/board';
import type { TaskStatus } from '../wire/home';
import type { SessionSlot } from '../wire/types';
import SpawnHarness from './SpawnHarness.svelte';

/**
 * The tasks sync as the PAGE drives it: the home moves under a mounted
 * session page, which is what re-runs the effect `Session.svelte` syncs
 * from. The store reads its rows back inside that effect, and a reactive
 * read of state the same run wrote makes the effect its own dependent - the
 * depth guard then ends the page on every frame the home lands. Measured
 * live: a moved task threw `effect_update_depth_exceeded` every second.
 */
const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

/** A board whose project carries one task, in the state named. */
function boardWith(status: TaskStatus): BoardRead {
  const project = boardWire.projects[0];
  if (project === undefined) throw new Error('the fixture holds no project');
  const wire: BoardWire = {
    projects: [
      {
        ...project,
        rows: [
          {
            task: {
              id: 't1',
              project_name: 'proj',
              subject: 'a task',
              active_form: null,
              detail: null,
              status,
              kind: 'finite',
              owner: null,
              parent: null,
              waiting_on: null,
              request: null,
              estimate: null,
              cadence: null,
              rank: null,
              verify: null,
              links: [],
              evidence: null,
              version: 0,
              archived_at: null,
              created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
              updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
            },
            worked_secs: 0,
            updated_secs_ago: 0,
            owner_live: true,
            wait_secs: null,
            marks: {
              ready: false,
              in_review: false,
              overdue: false,
              stale: false,
              to_close: false,
            },
            rollup: null,
            parent_subject: null,
            blocks: [],
            history: [],
            history_total: 0,
          },
        ],
      },
    ],
  };
  return { wire, refused: null };
}

/** A connection the page may hold without asking it for anything. */
function quiet(): Connection {
  let subscribed = false;
  return {
    subscribe: () => {
      subscribed = true;
      return {
        subject: { session: ORCHESTRATOR },
        value: { subscribe: () => () => {} },
        snapshot: () => null,
        updates: () => [],
        state: () => ({ kind: 'loading' }),
        dropped: () => 0,
        set: () => {},
        push: () => {},
        compact: () => {},
        compacted: () => false,
        generation: () => 0,
        refuse: () => {},
      };
    },
    unsubscribe: () => {},
    holds: () => subscribed,
    refresh: () => {},
    dispatch: () => null,
    more: () => false,
    commitDiff: () => false,
    frame: () => false,
    onMessage: () => () => {},
    onStatus: () => () => {},
    store: () => undefined,
    settings: () => null,
    skew: () => null,
    serverProtocol: () => PROTOCOL_VERSION,
    status: () => 'open',
    close: () => {},
  } as unknown as Connection;
}

let app: ReturnType<typeof mount> | null = null;

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
  tasks.sync(null);
});

describe('the tasks row under a moving board', () => {
  it('settles when the board moves the task, and lights the row that moved', () => {
    app = mount(SpawnHarness, {
      target: document.body,
      props: {
        slot: ORCHESTRATOR,
        connection: quiet(),
        home: homeWire,
        board: boardWith('in_progress'),
      },
    });
    flushSync();
    expect(
      tasks.rows().map((row) => row.status),
      'the first frame did not land',
    ).toEqual(['in_progress']);

    // The board moves the task, which is what its own read answers.
    const page = (app as unknown as { page: { board: BoardRead } }).page;
    page.board = boardWith('completed');
    flushSync();

    expect(tasks.rows().map((row) => row.status)).toEqual(['completed']);
    expect(tasks.lit('t1'), 'the moved task lit nothing').toBe(true);
  });
});
